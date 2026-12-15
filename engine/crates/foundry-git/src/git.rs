use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

use crate::credentials::{Credentials, scrub_urls};
use crate::error::GitError;

/// Seconds for a quick local read.
pub(crate) const SHORT: u64 = 10;
/// Seconds for a read that walks the working tree.
pub(crate) const READ: u64 = 120;
/// Seconds for a local write (`GIT_OPERATION_TIMEOUT_MS` in the reference).
pub(crate) const OPERATION: u64 = 300;
/// Seconds for a fetch.
pub(crate) const NETWORK: u64 = 60;
/// Seconds for a clone.
pub(crate) const CLONE: u64 = 120;

/// The variables the credential helper reads, set on the `git` process and nowhere else.
pub(crate) const USERNAME_ENV: &str = "FOUNDRY_GIT_USERNAME";
pub(crate) const PASSWORD_ENV: &str = "FOUNDRY_GIT_PASSWORD";

/// The credential helper: a shell function that answers `get` from the two variables above.
/// It holds no secret, so it can sit on the command line.
const CREDENTIAL_HELPER: &str = r#"!f() { test "$1" = get || exit 0; printf '%s\n' "username=$FOUNDRY_GIT_USERNAME" "password=$FOUNDRY_GIT_PASSWORD"; }; f"#;

/// What `git` may inherit from the engine's environment: where programs and temporary files
/// are, how to reach the network, which certificates to trust, and the ssh agent.
const INHERITED: [&str; 15] = [
    "PATH",
    "TMPDIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "GIT_SSL_CAINFO",
    "CURL_CA_BUNDLE",
    "SSH_AUTH_SOCK",
];

/// Set on every invocation.
const FIXED_ENV: [(&str, &str); 10] = [
    // No system or user configuration.
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    // No `~/.netrc`, no `~/.config/git/ignore` or `attributes`.
    ("HOME", "/dev/null"),
    // No prompt. An empty askpass outranks a `core.askPass` the repository names.
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_ASKPASS", ""),
    ("SSH_ASKPASS", ""),
    // Outranks a `core.sshCommand` the repository names, and never asks for a passphrase.
    ("GIT_SSH_COMMAND", "ssh -oBatchMode=yes"),
    ("GIT_EDITOR", ":"),
    // The failures this crate classifies are told apart by git's English messages.
    ("LC_ALL", "C"),
    ("LANG", "C"),
];

/// Given with `-c` on every invocation; the command line outranks the repository's config.
const FIXED_CONFIG: [&str; 4] = [
    // No hook of the checkout runs on the engine's behalf.
    "core.hooksPath=/dev/null",
    // Nor a file-system monitor program the repository names.
    "core.fsmonitor=false",
    // Forget every credential helper the repository configures.
    "credential.helper=",
    // A remote URL of the `ext::` kind would run a command.
    "protocol.ext.allow=never",
];

/// The `git` program and the part of the engine's environment it may see.
#[derive(Clone)]
pub(crate) struct Git {
    program: OsString,
    inherited: Vec<(OsString, OsString)>,
}

impl std::fmt::Debug for Git {
    // The inherited values stay out: a proxy URL may carry a password.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Git")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

impl Git {
    /// `git` as found on `PATH`.
    pub(crate) fn new() -> Self {
        let inherited = INHERITED
            .iter()
            .filter_map(|name| std::env::var_os(name).map(|value| (OsString::from(name), value)))
            .collect();
        Self {
            program: OsString::from("git"),
            inherited,
        }
    }

    /// One invocation: `git <args>`.
    pub(crate) fn cmd<I, S>(&self, args: I) -> Cmd<'_>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Cmd {
            git: self,
            dir: None,
            args: args
                .into_iter()
                .map(|arg| arg.as_ref().to_os_string())
                .collect(),
            seconds: SHORT,
            auth: None,
            input: None,
            writes: false,
        }
    }
}

/// What a finished `git` left.
#[derive(Debug)]
pub(crate) struct Output {
    /// Its exit status. For several commands a non-zero status is an answer, not a failure.
    pub code: i32,
    /// Standard output, as bytes: paths are not always UTF-8.
    pub stdout: Vec<u8>,
    /// Standard error, trimmed, with secrets and URL users removed.
    pub stderr: String,
}

impl Output {
    /// The exit status is zero.
    pub(crate) fn ok(&self) -> bool {
        self.code == 0
    }

    /// Standard output as trimmed text.
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_owned()
    }

    /// This output as the failure of `command`.
    pub(crate) fn failure(self, command: &str) -> GitError {
        GitError::Failed {
            command: command.to_owned(),
            code: self.code,
            stderr: self.stderr,
        }
    }
}

/// One `git` invocation being described.
#[derive(Debug, Clone)]
pub(crate) struct Cmd<'a> {
    git: &'a Git,
    dir: Option<PathBuf>,
    args: Vec<OsString>,
    seconds: u64,
    auth: Option<&'a Credentials>,
    input: Option<Vec<u8>>,
    writes: bool,
}

impl<'a> Cmd<'a> {
    /// Run in `dir` (`git -C <dir>`).
    pub(crate) fn dir(mut self, dir: &Path) -> Self {
        self.dir = Some(dir.to_path_buf());
        self
    }

    /// Add one argument.
    pub(crate) fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    /// Allow it `seconds` before it is killed.
    pub(crate) fn timeout(mut self, seconds: u64) -> Self {
        self.seconds = seconds;
        self
    }

    /// Let it answer an HTTPS credential request for the credentials' origin.
    pub(crate) fn auth(mut self, credentials: Option<&'a Credentials>) -> Self {
        self.auth = credentials;
        self
    }

    /// Feed it `bytes` on standard input.
    pub(crate) fn input(mut self, bytes: Vec<u8>) -> Self {
        self.input = Some(bytes);
        self
    }

    /// The command changes the repository. Every other command runs with optional locks off,
    /// so a read never rewrites the index as a side effect (the reference does this for its
    /// checkout observation, the workflow contract).
    pub(crate) fn writes(mut self) -> Self {
        self.writes = true;
        self
    }

    /// The subcommand, for messages and logs. Arguments are never logged.
    fn name(&self) -> String {
        self.args
            .first()
            .map(|arg| arg.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// The process to start: its arguments and its whole environment. A secret is only ever
    /// in the environment.
    fn command(&self) -> Command {
        let mut command = Command::new(&self.git.program);
        command.env_clear();
        for (key, value) in &self.git.inherited {
            command.env(key, value);
        }
        for (key, value) in FIXED_ENV {
            command.env(key, value);
        }
        if !self.writes {
            command
                .env("GIT_OPTIONAL_LOCKS", "0")
                .arg("--no-optional-locks");
        }
        for setting in FIXED_CONFIG {
            command.arg("-c").arg(setting);
        }
        if let Some(credentials) = self.auth {
            command.arg("-c").arg(format!(
                "credential.{}.helper={CREDENTIAL_HELPER}",
                credentials.origin()
            ));
            command.env(USERNAME_ENV, credentials.username());
            command.env(PASSWORD_ENV, credentials.password().expose());
        }
        if let Some(dir) = &self.dir {
            command.arg("-C").arg(dir);
        }
        command.args(&self.args);
        command
    }

    /// Run it and return what it left, whatever its exit status.
    pub(crate) async fn run(self) -> Result<Output, GitError> {
        let name = self.name();
        let mut command = self.command();
        command
            // Never inside a repository: a command given no directory must not read the
            // config of whatever repository the engine happens to stand in.
            .current_dir("/")
            .stdin(if self.input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own group, so a timeout reaches the helpers git started too.
            .process_group(0)
            .kill_on_drop(true);

        let started = Instant::now();
        let mut child = command.spawn().map_err(GitError::Start)?;
        let mut group = Group::of(&child);
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let input = self.input;
        let work = async {
            let feed = async {
                if let (Some(mut pipe), Some(bytes)) = (stdin, input.as_deref()) {
                    // A git that exits before reading everything reports it by its status.
                    let _ = pipe.write_all(bytes).await;
                    let _ = pipe.shutdown().await;
                }
            };
            let ((), out, err) = tokio::join!(feed, drain(stdout), drain(stderr));
            let status = child.wait().await?;
            Ok::<_, std::io::Error>((status, out?, err?))
        };
        let finished = tokio::time::timeout(Duration::from_secs(self.seconds), work).await;
        let (status, stdout, stderr) = match finished {
            Ok(Ok(parts)) => {
                group.release();
                parts
            }
            Ok(Err(source)) => {
                group.kill();
                return Err(GitError::Io {
                    command: name,
                    source,
                });
            }
            Err(_) => {
                group.kill();
                let _ = child.wait().await;
                tracing::warn!(command = %name, seconds = self.seconds, "git timed out");
                return Err(GitError::Timeout {
                    command: name,
                    seconds: self.seconds,
                });
            }
        };
        let Some(code) = status.code() else {
            return Err(GitError::Signal { command: name });
        };
        let mut stderr = scrub_urls(String::from_utf8_lossy(&stderr).trim());
        if let Some(credentials) = self.auth {
            stderr = credentials.redact(&stderr);
        }
        tracing::debug!(
            command = %name,
            dir = ?self.dir,
            code,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "git"
        );
        Ok(Output {
            code,
            stdout,
            stderr,
        })
    }

    /// Run it; a non-zero exit status is an error.
    pub(crate) async fn ok(self) -> Result<Output, GitError> {
        let name = self.name();
        let output = self.run().await?;
        if output.ok() {
            Ok(output)
        } else {
            Err(output.failure(&name))
        }
    }

    /// Run it and return its standard output as trimmed text; a non-zero exit is an error.
    pub(crate) async fn text(self) -> Result<String, GitError> {
        Ok(self.ok().await?.text())
    }
}

async fn drain<R: AsyncRead + Unpin>(pipe: Option<R>) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

/// The process group of a running `git`, killed when the call times out or is dropped.
struct Group(Option<Pid>);

impl Group {
    fn of(child: &Child) -> Self {
        Self(
            child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .map(Pid::from_raw),
        )
    }

    fn kill(&mut self) {
        if let Some(group) = self.0.take() {
            // The group may already be gone; there is nothing to do about a failure.
            let _ = killpg(group, Signal::SIGKILL);
        }
    }

    /// The process was reaped: its group id may be reused, so it must not be signalled.
    fn release(&mut self) {
        self.0 = None;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// How long a repeatable step waits out another writer (`LOCK_WAIT_MS` in the reference).
const LOCK_WAIT: Duration = Duration::from_secs(30);

/// Run a repeatable step again while another process may hold one of git's locks.
///
/// Follows `waitOutGitLocks` in the workflow contract: git has no exit
/// status of its own for a held `index.lock`, so any positive exit counts, and the step is
/// tried again after 200 ms, doubling to 2 s, for up to 30 s. Only a step that converges
/// when run again belongs here. A lock is never removed.
pub(crate) async fn wait_out_locks<'a>(step: impl Fn() -> Cmd<'a>) -> Result<Output, GitError> {
    let started = Instant::now();
    let mut delay = Duration::from_millis(200);
    loop {
        let output = step().run().await?;
        if output.code <= 0 || started.elapsed() + delay > LOCK_WAIT {
            return Ok(output);
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(2));
    }
}

/// Run a fetch up to three times, as `fetchWithRetry` in the workflow contract
/// does: a fetch that loses a ref lock to a concurrent one succeeds when tried again.
pub(crate) async fn with_retry<'a>(step: impl Fn() -> Cmd<'a>) -> Result<Output, GitError> {
    let mut attempt = 1u32;
    loop {
        let output = step().run().await?;
        if output.code <= 0 || attempt == 3 {
            return Ok(output);
        }
        tokio::time::sleep(Duration::from_millis(250) * attempt).await;
        attempt += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    async fn fresh_repository(git: &Git, dir: &Path) {
        git.cmd(["init", "--quiet", "--initial-branch=main"])
            .arg(dir)
            .writes()
            .ok()
            .await
            .expect("git init");
    }

    #[tokio::test]
    async fn only_the_command_line_and_the_repository_configure_git() {
        let tmp = TempDir::new("git-config");
        let git = Git::new();
        fresh_repository(&git, tmp.path()).await;
        let listed = git
            .cmd(["config", "--list", "--show-scope"])
            .dir(tmp.path())
            .text()
            .await
            .expect("git config");
        let scopes: std::collections::BTreeSet<&str> = listed
            .lines()
            .filter_map(|line| line.split('\t').next())
            .collect();
        assert!(
            scopes
                .iter()
                .all(|scope| ["command", "local"].contains(scope)),
            "unexpected config scope in:\n{listed}"
        );
        assert!(listed.contains("core.hookspath=/dev/null"), "{listed}");
    }

    #[tokio::test]
    async fn the_engine_environment_does_not_reach_git() {
        let tmp = TempDir::new("git-env");
        let git = Git::new();
        fresh_repository(&git, tmp.path()).await;
        // `git var -l` would print config; the environment is shown by an alias-free route:
        // a shell alias defined on the command line that prints its environment.
        let printed = git
            .cmd(["-c", "alias.env=!env", "env"])
            .dir(tmp.path())
            .text()
            .await
            .expect("git env");
        let names: Vec<&str> = printed
            .lines()
            .filter_map(|line| line.split('=').next())
            .collect();
        assert!(names.contains(&"GIT_TERMINAL_PROMPT"), "{printed}");
        assert!(printed.contains("HOME=/dev/null"), "{printed}");
        for leaked in [
            "USER",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "CARGO_MANIFEST_DIR",
            "XDG_CONFIG_HOME",
        ] {
            assert!(!names.contains(&leaked), "{leaked} reached git:\n{printed}");
        }
        assert!(!names.contains(&PASSWORD_ENV), "{printed}");
    }

    #[tokio::test]
    async fn credentials_reach_git_through_its_environment() {
        let git = Git::new();
        let credentials = Credentials::for_origin(
            "https://git.example.test",
            "x-access-token",
            "not-a-real-token",
        )
        .expect("an https origin");
        let request = b"protocol=https\nhost=git.example.test\n\n".to_vec();
        let filled = git
            .cmd(["credential", "fill"])
            .auth(Some(&credentials))
            .input(request.clone())
            .text()
            .await
            .expect("git credential fill");
        assert!(filled.contains("username=x-access-token"), "{filled}");
        assert!(filled.contains("password=not-a-real-token"), "{filled}");

        // The helper is scoped to its origin: another host gets nothing, and nothing prompts.
        let other = git
            .cmd(["credential", "fill"])
            .auth(Some(&credentials))
            .input(b"protocol=https\nhost=other.example.test\n\n".to_vec())
            .run()
            .await
            .expect("git credential fill");
        assert_ne!(other.code, 0);
        assert!(!String::from_utf8_lossy(&other.stdout).contains("not-a-real-token"));

        // Without credentials there is no helper at all.
        let none = git
            .cmd(["credential", "fill"])
            .input(request)
            .run()
            .await
            .expect("git credential fill");
        assert_ne!(none.code, 0);
    }

    #[test]
    fn a_secret_is_in_the_environment_of_git_and_never_on_its_command_line() {
        let git = Git::new();
        let credentials = Credentials::github_token("not-a-real-token");
        let with = git
            .cmd(["fetch", "--", "origin"])
            .auth(Some(&credentials))
            .command();
        let args: Vec<String> = with
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.iter().all(|arg| !arg.contains("not-a-real-token")),
            "{args:?}"
        );
        assert!(
            args.iter()
                .any(|arg| arg.starts_with("credential.https://github.com.helper=")),
            "{args:?}"
        );
        let env = |command: &Command, name: &str| {
            command
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == OsStr::new(name))
                .and_then(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
        };
        assert_eq!(
            env(&with, PASSWORD_ENV).as_deref(),
            Some("not-a-real-token")
        );
        assert_eq!(env(&with, USERNAME_ENV).as_deref(), Some("x-access-token"));

        let without = git.cmd(["fetch", "--", "origin"]).command();
        assert_eq!(env(&without, PASSWORD_ENV), None);
        assert!(
            without
                .as_std()
                .get_args()
                .all(|arg| !arg.to_string_lossy().contains("credential.https")),
        );
    }

    #[tokio::test]
    async fn a_command_that_outlives_its_limit_is_killed() {
        let tmp = TempDir::new("git-timeout");
        let git = Git::new();
        fresh_repository(&git, tmp.path()).await;
        let started = Instant::now();
        let result = git
            .cmd(["-c", "alias.wait=!sleep 30", "wait"])
            .dir(tmp.path())
            .timeout(1)
            .run()
            .await;
        assert!(
            matches!(result, Err(GitError::Timeout { seconds: 1, .. })),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_failure_keeps_its_status_and_message() {
        let tmp = TempDir::new("git-failure");
        let git = Git::new();
        let output = git
            .cmd(["rev-parse", "--git-dir"])
            .dir(tmp.path())
            .run()
            .await
            .expect("git ran");
        assert_eq!(output.code, 128);
        assert!(
            output.stderr.contains("not a git repository"),
            "{}",
            output.stderr
        );
        let error = git
            .cmd(["rev-parse", "--git-dir"])
            .dir(tmp.path())
            .ok()
            .await
            .expect_err("a failure");
        assert!(
            matches!(error, GitError::Failed { code: 128, .. }),
            "{error:?}"
        );
    }
}
