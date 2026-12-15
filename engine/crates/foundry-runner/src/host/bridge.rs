//! The engine's end of the host bridge: one Unix socket per node attempt.
//!
//! A step's host command is a small client (`assets/host-client.ts`) that sends one line
//! of JSON, `{ args, stdin, files, cwd }`, and reads one line back,
//! `{ code, stdout, stderr }`. The socket sits in a directory only the engine's user can
//! enter, and it is the socket, not the request, that says which node is calling.

use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::files;
use crate::host::{HostAnswer, HostCaller, HostRequest, ScriptHost, dispatch};
use crate::value::Json;

/// The client's source, written into the run's engine directory on first use.
const CLIENT_SOURCE: &str = include_str!("../../assets/host-client.ts");

/// The most one request may hold: a forge request can carry a file as base64.
const MAX_REQUEST_BYTES: u64 = 64 * 1024 * 1024;

/// The exit code of a request the bridge itself could not serve; the client uses the same
/// one when it cannot reach the engine. No host command exits with it.
const BRIDGE_FAILURE: i32 = 70;

/// A listening bridge. Dropping it stops the listening and removes the socket; a call
/// already being answered still completes.
pub(crate) struct Bridge {
    directory: PathBuf,
    socket: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl Bridge {
    /// Listen for the calls of `caller` under `root`, answering them with `host`.
    pub(crate) fn open(
        host: Arc<dyn ScriptHost>,
        caller: HostCaller,
        root: &Path,
    ) -> std::io::Result<Self> {
        // A short name: a socket path holds about a hundred bytes.
        let name = uuid::Uuid::new_v4().simple().to_string();
        let directory = root.join(format!("foundry-host-{}", &name[..12]));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)?;
        let socket = directory.join("s");
        let listener = match UnixListener::bind(&socket) {
            Ok(listener) => listener,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&directory);
                return Err(error);
            }
        };
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let host = host.clone();
                let caller = caller.clone();
                tokio::spawn(async move { serve(stream, &*host, &caller).await });
            }
        });
        Ok(Self {
            directory,
            socket,
            task,
        })
    }

    /// The socket a client connects to.
    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// The client file for a run, written on first use under the engine's part of its
/// artifact directory, named after its content like the script preload.
pub(crate) fn install_client(engine_dir: &Path) -> std::io::Result<PathBuf> {
    let path = engine_dir.join("script-api").join(format!(
        "host-client-{}.ts",
        files::content_tag(CLIENT_SOURCE)
    ));
    files::install(&path, CLIENT_SOURCE, 0o644)?;
    Ok(path)
}

fn bridge_failure(reason: &str) -> HostAnswer {
    HostAnswer {
        code: BRIDGE_FAILURE,
        stdout: String::new(),
        stderr: format!("foundry: {reason}\n"),
    }
}

fn parse_request(line: &[u8]) -> Option<HostRequest> {
    let document = Json::parse(std::str::from_utf8(line).ok()?).ok()?;
    let args = document
        .get("args")?
        .as_array()?
        .iter()
        .map(|arg| arg.as_str().map(str::to_owned))
        .collect::<Option<Vec<String>>>()?;
    let files = document
        .get("files")
        .and_then(Json::as_object)
        .unwrap_or(&[])
        .iter()
        .filter_map(|(path, text)| Some((path.clone(), text.as_str()?.to_owned())))
        .collect();
    Some(HostRequest {
        args,
        stdin: document
            .get("stdin")
            .and_then(Json::as_str)
            .map(str::to_owned),
        files,
        cwd: document
            .get("cwd")
            .and_then(Json::as_str)
            .map(PathBuf::from),
    })
}

async fn serve(stream: UnixStream, host: &dyn ScriptHost, caller: &HostCaller) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read).take(MAX_REQUEST_BYTES + 1);
    let mut line = Vec::new();
    let answer = match reader.read_until(b'\n', &mut line).await {
        Err(error) => bridge_failure(&format!("the request could not be read: {error}")),
        Ok(_) if line.len() as u64 > MAX_REQUEST_BYTES => {
            bridge_failure("the request is larger than 64 MiB")
        }
        Ok(_) => match parse_request(&line) {
            Some(request) => dispatch(host, caller, &request).await,
            None => bridge_failure("the request is not the JSON the host client sends"),
        },
    };
    let document = Json::object([
        ("code", Json::from(i64::from(answer.code))),
        ("stdout", Json::from(answer.stdout)),
        ("stderr", Json::from(answer.stderr)),
    ]);
    // A step that went away before its answer is not the engine's failure.
    let _ = write
        .write_all(format!("{}\n", document.to_json_text()).as_bytes())
        .await;
    let _ = write.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{ForgeAnswer, ForgeCall, HostFailure, ItemsQuery, LinkEnd};
    use crate::launcher::BoxFuture;

    struct Echo;

    fn unused<'a, T: Send + 'a>() -> BoxFuture<'a, Result<T, HostFailure>> {
        Box::pin(async { Err(HostFailure::Failed("not used by this test".to_owned())) })
    }

    impl ScriptHost for Echo {
        fn item<'a>(
            &'a self,
            caller: &'a HostCaller,
        ) -> BoxFuture<'a, Result<Option<Json>, HostFailure>> {
            Box::pin(async move {
                Ok(Some(Json::object([(
                    "node",
                    Json::from(caller.node_path.as_str()),
                )])))
            })
        }
        fn items<'a>(
            &'a self,
            _: &'a HostCaller,
            _: &'a ItemsQuery,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            unused()
        }
        fn forge<'a>(
            &'a self,
            _: &'a HostCaller,
            _: &'a ForgeCall,
        ) -> BoxFuture<'a, Result<ForgeAnswer, HostFailure>> {
            unused()
        }
        fn notice<'a>(
            &'a self,
            _: &'a HostCaller,
            _: &'a str,
            _: &'a [(String, String)],
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            unused()
        }
        fn run_result<'a>(
            &'a self,
            _: &'a HostCaller,
            _: &'a str,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            unused()
        }
        fn link_item<'a>(
            &'a self,
            _: &'a HostCaller,
            _: &'a str,
            _: &'a LinkEnd,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            unused()
        }
        fn record_landing<'a>(
            &'a self,
            _: &'a HostCaller,
            _: &'a str,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            unused()
        }
        fn record_change<'a>(
            &'a self,
            _: &'a HostCaller,
            _: &'a str,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            unused()
        }
    }

    async fn exchange(socket: &Path, request: &str) -> Json {
        let mut stream = UnixStream::connect(socket)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        stream
            .write_all(request.as_bytes())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let mut answer = String::new();
        stream
            .read_to_string(&mut answer)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        Json::parse(&answer).unwrap_or_else(|error| panic!("{error}: {answer}"))
    }

    #[tokio::test]
    async fn a_request_is_answered_as_the_node_that_owns_the_socket() {
        let caller = HostCaller {
            run_id: "run-1".to_owned(),
            node_id: "limit".to_owned(),
            node_path: "check.limit".to_owned(),
            invocation: "inv".to_owned(),
            attempt: 1,
        };
        let bridge = Bridge::open(Arc::new(Echo), caller, &std::env::temp_dir())
            .unwrap_or_else(|error| panic!("{error}"));
        let socket = bridge.socket().to_owned();
        let request = "{\"args\":[\"workflow\",\"runs\",\"--item-of\",\"run-1\",\"--json\"],\"stdin\":null,\"files\":{}}\n";
        let answer = exchange(&socket, request).await;
        assert_eq!(answer.get("code").and_then(Json::as_f64), Some(0.0));
        assert_eq!(
            answer.get("stdout").and_then(Json::as_str),
            Some("{\"node\":\"check.limit\"}\n")
        );
        let malformed = exchange(&socket, "not json\n").await;
        assert_eq!(malformed.get("code").and_then(Json::as_f64), Some(70.0));
        let unknown = exchange(&socket, "{\"args\":[\"state\",\"get\",\"x\"]}\n").await;
        assert_eq!(unknown.get("code").and_then(Json::as_f64), Some(1.0));
        drop(bridge);
        assert!(!socket.exists(), "the socket leaves with the bridge");
    }

    #[test]
    fn the_client_is_installed_under_the_engine_directory() {
        let engine_dir =
            std::env::temp_dir().join(format!("foundry-client-{}", uuid::Uuid::new_v4()));
        let path = install_client(&engine_dir).unwrap_or_else(|error| panic!("{error}"));
        assert!(path.starts_with(engine_dir.join("script-api")));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap_or_default(),
            CLIENT_SOURCE
        );
        assert_eq!(install_client(&engine_dir).ok(), Some(path));
        let _ = std::fs::remove_dir_all(&engine_dir);
    }
}
