use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// A boxed future, for traits that must stay usable as `dyn`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The most a node's process may write to each of stdout and stderr
/// (`NODE_OUTPUT_MAX_BYTES` in the reference): the whole of stdout is held as its value.
pub const NODE_OUTPUT_MAX_BYTES: usize = 64 * 1024 * 1024;

/// One process to start.
#[derive(Clone)]
pub struct ProcessSpec {
    /// The executable: an absolute path, or a name looked up in the `PATH` of `env`.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<String>,
    /// Its working directory.
    pub cwd: PathBuf,
    /// Its whole environment: nothing is inherited from the engine's own.
    pub env: BTreeMap<String, String>,
    /// What it reads on stdin, then end of file; `None` gives it an empty stdin.
    pub stdin: Option<Vec<u8>>,
}

impl std::fmt::Debug for ProcessSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The environment holds the step's secrets and stdin may hold a prompt: names only.
        f.debug_struct("ProcessSpec")
            .field("program", &self.program)
            .field("args", &self.args.len())
            .field("cwd", &self.cwd)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("stdin", &self.stdin.as_ref().map(Vec::len))
            .finish()
    }
}

/// Why a process could not be started.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    /// The executable does not exist or is not on the step's `PATH`.
    #[error("'{program}' executable not found")]
    NotFound {
        /// The program that was asked for.
        program: String,
    },
    /// The working directory is missing or is not a directory. A spawn in a missing
    /// directory reports the executable as missing, so this is checked apart.
    #[error("working directory '{cwd}' does not exist or is not a directory")]
    WorkingDirectory {
        /// The directory that was asked for.
        cwd: String,
    },
    /// The executable or the working directory may not be used by this user.
    #[error(
        "permission denied starting '{program}' (check the executable and the working directory)"
    )]
    PermissionDenied {
        /// The program that was asked for.
        program: String,
    },
    /// Any other spawn failure.
    #[error("could not start '{program}': {source}")]
    Other {
        /// The program that was asked for.
        program: String,
        /// The operating system's error.
        source: std::io::Error,
    },
}

/// A signal for a step's whole process tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeSignal {
    /// Ask the tree to stop (SIGTERM).
    Terminate,
    /// End the tree now (SIGKILL).
    Kill,
}

/// How a process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExitState {
    /// Its exit code, when it exited by itself.
    pub code: Option<i32>,
    /// The signal that ended it, when one did.
    pub signal: Option<i32>,
}

impl ExitState {
    /// True for exit code 0.
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// A started process, as its launcher lets the runner drive it.
pub trait ProcessHandle: Send {
    /// Wait for the process to exit. Dropping the future and calling again is safe.
    fn wait(&mut self) -> BoxFuture<'_, std::io::Result<ExitState>>;
    /// Signal the whole tree of the process. A tree that is already gone is not an error.
    fn signal_tree(&mut self, signal: TreeSignal);
}

/// A started process and its output streams.
pub struct Launched {
    /// The process's stdout.
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
    /// The process's stderr.
    pub stderr: Box<dyn AsyncRead + Send + Unpin>,
    /// The handle to wait for it and to signal its tree.
    pub process: Box<dyn ProcessHandle>,
}

/// Starts a step's process. Architecture section 8: the one place that decides as whom,
/// and how, a step runs.
pub trait ProcessLauncher: Send + Sync {
    /// Start `spec` in its own process group, with exactly its environment.
    fn launch(&self, spec: ProcessSpec) -> Result<Launched, LaunchError>;
}

/// Starts the process as the engine's own user, on this machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalLauncher;

struct LocalProcess {
    child: tokio::process::Child,
    /// The process group, which is the child's pid; `None` once nothing may be signalled.
    group: Option<nix::unistd::Pid>,
}

impl ProcessHandle for LocalProcess {
    fn wait(&mut self) -> BoxFuture<'_, std::io::Result<ExitState>> {
        Box::pin(async move {
            let status = self.child.wait().await?;
            // A background child can close both pipes and still be writing in the
            // checkout. Retire the group immediately, before the next node starts.
            self.signal_tree(TreeSignal::Kill);
            self.group = None;
            use std::os::unix::process::ExitStatusExt;
            Ok(ExitState {
                code: status.code(),
                signal: status.signal(),
            })
        })
    }

    fn signal_tree(&mut self, signal: TreeSignal) {
        let Some(group) = self.group else { return };
        let signal = match signal {
            TreeSignal::Terminate => nix::sys::signal::Signal::SIGTERM,
            TreeSignal::Kill => nix::sys::signal::Signal::SIGKILL,
        };
        // ESRCH (the tree is gone) is the expected outcome of a late signal.
        let _ = nix::sys::signal::killpg(group, signal);
    }
}

impl Drop for LocalProcess {
    fn drop(&mut self) {
        // A dropped run (a cancelled future, a panic) must not leave a step's tree behind.
        self.signal_tree(TreeSignal::Kill);
    }
}

impl ProcessLauncher for LocalLauncher {
    fn launch(&self, spec: ProcessSpec) -> Result<Launched, LaunchError> {
        let program = spec.program.to_string_lossy().into_owned();
        if !spec.cwd.is_dir() {
            return Err(LaunchError::WorkingDirectory {
                cwd: spec.cwd.to_string_lossy().into_owned(),
            });
        }
        let mut command = tokio::process::Command::new(&spec.program);
        command
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .env_clear()
            .envs(&spec.env)
            .stdin(if spec.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own group, so that the whole tree can be signalled and the engine's own
            // group never is.
            .process_group(0)
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|source| match source.kind() {
            std::io::ErrorKind::NotFound => LaunchError::NotFound {
                program: program.clone(),
            },
            std::io::ErrorKind::PermissionDenied => LaunchError::PermissionDenied {
                program: program.clone(),
            },
            _ => LaunchError::Other {
                program: program.clone(),
                source,
            },
        })?;
        if let (Some(bytes), Some(mut stdin)) = (spec.stdin, child.stdin.take()) {
            // Written apart so a process that reads late, or never, cannot block the runner.
            tokio::spawn(async move {
                let _ = stdin.write_all(&bytes).await;
                let _ = stdin.shutdown().await;
            });
        }
        let missing = |stream: &str| LaunchError::Other {
            program: program.clone(),
            source: std::io::Error::other(format!("no {stream} pipe")),
        };
        let stdout = child.stdout.take().ok_or_else(|| missing("stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| missing("stderr"))?;
        let group = child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            .map(nix::unistd::Pid::from_raw);
        Ok(Launched {
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
            process: Box::new(LocalProcess { child, group }),
        })
    }
}

/// The limits one captured run observes.
#[derive(Debug, Clone)]
pub struct RunLimits {
    /// The wall-clock deadline; `None` for none.
    pub timeout: Option<Duration>,
    /// Cancelling it ends the tree at once.
    pub cancel: CancellationToken,
    /// The most each of stdout and stderr may hold.
    pub max_output_bytes: usize,
    /// How long a tree gets after SIGTERM before SIGKILL.
    pub term_grace: Duration,
    /// How long the output pipes may stay open after the process exited (a child it left
    /// behind still holds them) before the tree is ended.
    pub drain_grace: Duration,
}

impl RunLimits {
    /// No deadline, the reference output limit, and the default grace periods.
    pub fn new(cancel: CancellationToken) -> Self {
        Self {
            timeout: None,
            cancel,
            max_output_bytes: NODE_OUTPUT_MAX_BYTES,
            term_grace: Duration::from_secs(5),
            drain_grace: Duration::from_secs(2),
        }
    }

    /// The same limits with a deadline.
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }
}

/// Why a captured run stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// The process exited by itself.
    Exited,
    /// The deadline passed and the tree was ended.
    TimedOut,
    /// The run was cancelled and the tree was ended.
    Cancelled,
    /// A stream passed the output limit and the tree was ended.
    OutputLimit {
        /// `stdout` or `stderr`.
        stream: &'static str,
        /// Bytes received on that stream before it was stopped.
        received: usize,
    },
}

/// A finished process and everything it wrote.
#[derive(Debug, Clone)]
pub struct Captured {
    /// Its stdout, as text (invalid UTF-8 replaced).
    pub stdout: String,
    /// Its stderr, as text (invalid UTF-8 replaced).
    pub stderr: String,
    /// How it exited.
    pub exit: ExitState,
    /// Why it stopped.
    pub ending: Ending,
}

/// What one stream reader shares with the run: the bytes so far, and whether it stopped
/// at the limit.
#[derive(Default)]
struct StreamBuffer {
    bytes: Vec<u8>,
    received: usize,
}

async fn read_capped(
    mut stream: Box<dyn AsyncRead + Send + Unpin>,
    buffer: Arc<Mutex<StreamBuffer>>,
    limit: usize,
    name: &'static str,
    overflow: tokio::sync::mpsc::Sender<(&'static str, usize)>,
) {
    let mut chunk = vec![0_u8; 64 * 1024];
    loop {
        let read = match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        let received = {
            let Ok(mut shared) = buffer.lock() else {
                return;
            };
            shared.received += read;
            if shared.received <= limit {
                shared.bytes.extend_from_slice(&chunk[..read]);
            }
            shared.received
        };
        if received > limit {
            let _ = overflow.send((name, received)).await;
            return;
        }
    }
}

fn take_text(buffer: &Arc<Mutex<StreamBuffer>>) -> String {
    match buffer.lock() {
        Ok(mut shared) => String::from_utf8_lossy(&std::mem::take(&mut shared.bytes)).into_owned(),
        Err(_) => String::new(),
    }
}

/// Start `spec`, hold everything it writes, and wait for it under `limits`.
pub async fn run_captured(
    launcher: &dyn ProcessLauncher,
    spec: ProcessSpec,
    limits: &RunLimits,
) -> Result<Captured, LaunchError> {
    let Launched {
        stdout,
        stderr,
        mut process,
    } = launcher.launch(spec)?;
    let (overflow_tx, mut overflow_rx) = tokio::sync::mpsc::channel(2);
    let stdout_buffer = Arc::new(Mutex::new(StreamBuffer::default()));
    let stderr_buffer = Arc::new(Mutex::new(StreamBuffer::default()));
    let limit = limits.max_output_bytes;
    let mut stdout_task = tokio::spawn(read_capped(
        stdout,
        stdout_buffer.clone(),
        limit,
        "stdout",
        overflow_tx.clone(),
    ));
    let mut stderr_task = tokio::spawn(read_capped(
        stderr,
        stderr_buffer.clone(),
        limit,
        "stderr",
        overflow_tx,
    ));

    let deadline = limits
        .timeout
        .map(|timeout| tokio::time::Instant::now() + timeout);
    let mut kill_at: Option<tokio::time::Instant> = None;
    let mut ending = Ending::Exited;
    let far = tokio::time::Instant::now() + Duration::from_secs(60 * 60 * 24 * 365);
    let exit = loop {
        let undecided = ending == Ending::Exited;
        tokio::select! {
            status = process.wait() => break status.unwrap_or_default(),
            () = limits.cancel.cancelled(), if undecided => {
                ending = Ending::Cancelled;
                process.signal_tree(TreeSignal::Kill);
            }
            () = tokio::time::sleep_until(deadline.unwrap_or(far)), if undecided && deadline.is_some() => {
                ending = Ending::TimedOut;
                process.signal_tree(TreeSignal::Terminate);
                kill_at = Some(tokio::time::Instant::now() + limits.term_grace);
            }
            () = tokio::time::sleep_until(kill_at.unwrap_or(far)), if kill_at.is_some() => {
                // A tree that ignores SIGTERM must not outlive its deadline.
                process.signal_tree(TreeSignal::Kill);
                kill_at = None;
            }
            Some((stream, received)) = overflow_rx.recv(), if undecided => {
                ending = Ending::OutputLimit { stream, received };
                process.signal_tree(TreeSignal::Kill);
            }
        }
    };

    // The process is gone. Its pipes close with it unless a child it left behind still
    // holds them: such a child gets the grace period, then the tree is ended.
    let drained = tokio::time::timeout(limits.drain_grace, async {
        let _ = (&mut stdout_task).await;
        let _ = (&mut stderr_task).await;
    })
    .await;
    if drained.is_err() {
        process.signal_tree(TreeSignal::Kill);
        let closed = tokio::time::timeout(Duration::from_millis(500), async {
            let _ = (&mut stdout_task).await;
            let _ = (&mut stderr_task).await;
        })
        .await;
        if closed.is_err() {
            stdout_task.abort();
            stderr_task.abort();
        }
    }
    Ok(Captured {
        stdout: take_text(&stdout_buffer),
        stderr: take_text(&stderr_buffer),
        exit,
        ending,
    })
}

/// The operator-facing text of an output-limit failure (`describeOutputLimit` in the
/// reference); it quotes none of the output.
pub fn describe_output_limit(stream: &str, limit_bytes: usize, received_bytes: usize) -> String {
    let mebibytes = crate::value::js_float_text(limit_bytes as f64 / (1024.0 * 1024.0));
    format!(
        "{stream} passed the node output limit of {limit_bytes} bytes ({mebibytes} MiB); {received_bytes} bytes were received before it was stopped"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> ProcessSpec {
        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), "/usr/local/bin:/usr/bin:/bin".to_owned());
        env.insert("ONLY_THIS".to_owned(), "yes".to_owned());
        ProcessSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_owned(), script.to_owned()],
            cwd: std::env::temp_dir(),
            env,
            stdin: None,
        }
    }

    fn limits() -> RunLimits {
        RunLimits::new(CancellationToken::new())
    }

    #[tokio::test]
    async fn output_exit_code_and_stdin_are_captured() {
        let mut spec = shell("cat; echo err >&2; exit 3");
        spec.stdin = Some(b"from stdin\n".to_vec());
        let captured = run_captured(&LocalLauncher, spec, &limits())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(captured.stdout, "from stdin\n");
        assert_eq!(captured.stderr, "err\n");
        assert_eq!(captured.exit.code, Some(3));
        assert_eq!(captured.ending, Ending::Exited);
    }

    #[tokio::test]
    async fn the_environment_is_exactly_what_was_given() {
        let captured = run_captured(
            &LocalLauncher,
            shell("echo \"${ONLY_THIS}:${HOME:-unset}\""),
            &limits(),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(captured.stdout, "yes:unset\n");
    }

    #[tokio::test]
    async fn a_deadline_ends_the_whole_tree() {
        let limits = limits().with_timeout(Some(Duration::from_millis(200)));
        let started = std::time::Instant::now();
        let captured = run_captured(
            &LocalLauncher,
            shell("echo started; sleep 30 & sleep 30; echo never"),
            &limits,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(captured.ending, Ending::TimedOut);
        assert_eq!(captured.stdout, "started\n");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_cancel_kills_at_once() {
        let limits = limits();
        let cancel = limits.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            cancel.cancel();
        });
        let captured = run_captured(&LocalLauncher, shell("trap '' TERM; sleep 30"), &limits)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(captured.ending, Ending::Cancelled);
        assert_eq!(captured.exit.code, None);
    }

    #[tokio::test]
    async fn the_output_limit_stops_a_flood() {
        let mut limits = limits();
        limits.max_output_bytes = 4096;
        let captured = run_captured(
            &LocalLauncher,
            shell("while :; do echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa; done"),
            &limits,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            matches!(
                captured.ending,
                Ending::OutputLimit {
                    stream: "stdout",
                    ..
                }
            ),
            "{:?}",
            captured.ending
        );
        assert_eq!(
            describe_output_limit("stdout", 64 * 1024 * 1024, 70_000_000),
            "stdout passed the node output limit of 67108864 bytes (64 MiB); 70000000 bytes were received before it was stopped"
        );
    }

    #[tokio::test]
    async fn a_child_left_behind_does_not_hang_the_run() {
        let mut limits = limits();
        limits.drain_grace = Duration::from_millis(200);
        let started = std::time::Instant::now();
        let captured = run_captured(&LocalLauncher, shell("sleep 30 & echo done"), &limits)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(captured.stdout, "done\n");
        assert_eq!(captured.exit.code, Some(0));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn missing_programs_and_directories_are_told_apart() {
        let mut spec = shell("true");
        spec.program = PathBuf::from("/nonexistent/program");
        assert!(matches!(
            LocalLauncher.launch(spec),
            Err(LaunchError::NotFound { .. })
        ));
        let mut spec = shell("true");
        spec.cwd = PathBuf::from("/nonexistent/directory");
        assert!(matches!(
            LocalLauncher.launch(spec),
            Err(LaunchError::WorkingDirectory { .. })
        ));
    }

    #[test]
    fn a_spec_does_not_print_its_secrets() {
        let mut spec = shell("true");
        spec.env
            .insert("GH_TOKEN".to_owned(), "very-secret".to_owned());
        spec.stdin = Some(b"private prompt".to_vec());
        let printed = format!("{spec:?}");
        assert!(
            !printed.contains("very-secret") && !printed.contains("private prompt"),
            "{printed}"
        );
    }
}
