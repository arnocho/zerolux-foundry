pub(crate) mod bridge;
mod session;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) use session::{HostSession, HostSetup};

use crate::launcher::BoxFuture;
use crate::value::Json;

/// How a node's process reaches the engine.
#[derive(Clone, Default)]
pub enum HostCli {
    /// It cannot: `FOUNDRY_CLI_COMMAND` is empty and there is no `foundry` on the `PATH`.
    /// Every `foundry:script` host call then throws, as in a legacy container run.
    #[default]
    None,
    /// An executable serves the step commands. The first entry is its absolute path, the
    /// rest are arguments placed before the subcommand.
    Command(Vec<String>),
    /// The engine serves them in process.
    Bridge(Arc<dyn ScriptHost>),
}

impl std::fmt::Debug for HostCli {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Command(argv) => f.debug_tuple("Command").field(argv).finish(),
            Self::Bridge(_) => f.write_str("Bridge(..)"),
        }
    }
}

/// The node attempt a host call comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCaller {
    /// The run's id.
    pub run_id: String,
    /// The node's id in the run's graph.
    pub node_id: String,
    /// The node's path in the run: what Legacy records a notice or an item write under.
    pub node_path: String,
    /// The node invocation's id.
    pub invocation: String,
    /// The attempt's number, from 1.
    pub attempt: u32,
}

/// One command line a step ran against the host.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostRequest {
    /// The arguments after the host command: `["forge", "pr.view", "--json", ...]`.
    pub args: Vec<String>,
    /// What the step wrote to the command's stdin, for the commands that read it
    /// (`state put`, `state patch`, `state claim`, `workflow notice --json --stdin`).
    pub stdin: Option<String>,
    /// The text of each file an argument names (`--data-file <path>`, `--inputs <path>`),
    /// by the path as written: a request body never travels in an argument.
    pub files: BTreeMap<String, String>,
    /// The directory the command was run from.
    pub cwd: Option<PathBuf>,
}

/// What the host command prints and exits with.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostAnswer {
    /// The exit code.
    pub code: i32,
    /// Its stdout: for a JSON command, one document and a line break.
    pub stdout: String,
    /// Its stderr.
    pub stderr: String,
}

impl HostAnswer {
    fn json(code: i32, document: &Json) -> Self {
        Self {
            code,
            stdout: format!("{}\n", document.to_json_text()),
            stderr: String::new(),
        }
    }

    /// `{ ok: false, <before>, error, <after> }` with exit code 1: the members sit where
    /// the reference's documents have them.
    fn refused(
        before: Option<(&'static str, Json)>,
        error: &str,
        after: Option<(&'static str, Json)>,
    ) -> Self {
        let mut members = vec![("ok", Json::Bool(false))];
        members.extend(before);
        members.push(("error", Json::from(error)));
        members.extend(after);
        Self::json(1, &Json::object(members))
    }

    fn failed(message: &str) -> Self {
        Self {
            code: 1,
            stdout: String::new(),
            stderr: format!("Error: {message}\n"),
        }
    }
}

/// Why the host did not do what a step asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostFailure {
    /// The host refuses and wrote nothing. `error` is a fixed code a script acts on
    /// (`no_item`, `not_found`, `other_project`, `self_link`, `unknown_kind`) or the
    /// host's message; `reason` is the code of a refused notice.
    #[error("{error}")]
    Refused {
        /// The code or the message.
        error: String,
        /// A second code some refusals carry.
        reason: Option<String>,
    },
    /// The host could not answer. After a write, it may or may not have happened.
    #[error("{0}")]
    Failed(String),
}

impl HostFailure {
    /// A refusal with this code or message.
    pub fn refused(error: impl Into<String>) -> Self {
        Self::Refused {
            error: error.into(),
            reason: None,
        }
    }
}

/// One forge operation a step asks for (`forge(op, request)` in `foundry:script`,
/// `foundry forge <op> --json --data-file <file>` on the wire).
#[derive(Debug, Clone, PartialEq)]
pub struct ForgeCall {
    /// The operation, such as `pr.view` or `resolve`.
    pub op: String,
    /// The request: a JSON object, without the `op` and the operation id the host adds.
    pub request: Json,
}

/// The host's answer to a forge operation.
#[derive(Debug, Clone, PartialEq)]
pub struct ForgeAnswer {
    /// The response document, printed as it is: `{ ok: true, result: { op, value } }`, or
    /// `{ ok: false, error: { kind, message }, mutation?: { outcome, ... } }`, with
    /// `itemRecord` when a merge was or was not recorded on the run's item.
    pub response: Json,
    /// True when the operation was answered but the host could not record it on the run:
    /// the command exits 2 and the step still receives the result.
    pub unrecorded: bool,
    /// Lines for the step's stderr: why a record could not be written.
    pub stderr: Vec<String>,
}

/// A page of items a script asks for (`items(query)`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ItemsQuery {
    /// `--since`, in the syntax of the original `metrics` command.
    pub since: Option<String>,
    /// `--until`.
    pub until: Option<String>,
    /// `--limit`, as written.
    pub limit: Option<String>,
    /// `--after`: the `next` of the page before.
    pub after: Option<String>,
}

/// The other end of a link a script records from its run's item (`linkItem`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEnd {
    /// The run's item links to this item.
    To(String),
    /// This item links to the run's item.
    From(String),
}

/// What the engine does for a step. Each method is one function of `foundry:script`; the
/// functions that never reach the host (`input`, `emit`, `refuse`, `runId`,
/// `artifactsDir`, and `repository` when the run already knows its repository) travel in
/// the step's environment, its stdout and its exit code.
///
/// The JSON a method returns is printed to the step as it is, so its shape is the original:
/// the script reads it without this crate looking inside.
pub trait ScriptHost: Send + Sync {
    /// `item()`: the item the run belongs to, with its runs, asks, answers and links, or
    /// `None` when the run is on no item.
    fn item<'a>(
        &'a self,
        caller: &'a HostCaller,
    ) -> BoxFuture<'a, Result<Option<Json>, HostFailure>>;

    /// `items(query)`: a page of the project's items with a run started in a window.
    fn items<'a>(
        &'a self,
        caller: &'a HostCaller,
        query: &'a ItemsQuery,
    ) -> BoxFuture<'a, Result<Json, HostFailure>>;

    /// `forge(op, request)`, and `repository()` when the run knows only a remote URL.
    fn forge<'a>(
        &'a self,
        caller: &'a HostCaller,
        call: &'a ForgeCall,
    ) -> BoxFuture<'a, Result<ForgeAnswer, HostFailure>>;

    /// `notice(text, labels)`: one line for whoever watches the run. The returned object
    /// (the original `{ count, limit }`) is printed after `ok` and `action`.
    fn notice<'a>(
        &'a self,
        caller: &'a HostCaller,
        text: &'a str,
        labels: &'a [(String, String)],
    ) -> BoxFuture<'a, Result<Json, HostFailure>>;

    /// `runResult(id)`: another run of the caller's project. Refusal codes: `not_found`,
    /// `no_project`, `other_project`.
    fn run_result<'a>(
        &'a self,
        caller: &'a HostCaller,
        run_id: &'a str,
    ) -> BoxFuture<'a, Result<Json, HostFailure>>;

    /// `linkItem({ kind, to | from })`: record a link from or to the run's own item. The
    /// returned link carries `created`.
    fn link_item<'a>(
        &'a self,
        caller: &'a HostCaller,
        kind: &'a str,
        end: &'a LinkEnd,
    ) -> BoxFuture<'a, Result<Json, HostFailure>>;

    /// `recordLanding(branch)`: the branch the run's item's change lands on.
    fn record_landing<'a>(
        &'a self,
        caller: &'a HostCaller,
        branch: &'a str,
    ) -> BoxFuture<'a, Result<Json, HostFailure>>;

    /// `recordChange(change)`: the change proposed for the run's item, such as its pull
    /// request URL.
    fn record_change<'a>(
        &'a self,
        caller: &'a HostCaller,
        change: &'a str,
    ) -> BoxFuture<'a, Result<Json, HostFailure>>;

    /// Any other command line: what an agent types (`foundry forge --help`,
    /// `foundry workflow get <run> --json`), and the `foundry:script` functions the pack does
    /// not use (`state`, `trigger.fire`, `recordMerge`, `recordTitle`). The default refuses.
    fn other<'a>(
        &'a self,
        caller: &'a HostCaller,
        request: &'a HostRequest,
    ) -> BoxFuture<'a, HostAnswer> {
        let _ = caller;
        Box::pin(async move {
            HostAnswer {
                code: 1,
                stdout: String::new(),
                stderr: format!(
                    "Error: this engine does not serve '{}' to a step.\n",
                    request.args.join(" ")
                ),
            }
        })
    }
}

/// A command line of `foundry:script`, recognised in the exact form the module writes it.
#[derive(Debug, PartialEq)]
enum Call<'a> {
    Item,
    Items(ItemsQuery),
    Forge(ForgeCall),
    Notice {
        text: String,
        labels: Vec<(String, String)>,
    },
    RunResult {
        run_id: &'a str,
    },
    Link {
        kind: &'a str,
        end: LinkEnd,
    },
    Landing {
        branch: &'a str,
    },
    Change {
        change: &'a str,
    },
}

/// Recognise the command lines `foundry:script` writes. Anything else, including the same
/// command about another run, is the host's to parse.
fn parse_call<'a>(caller: &HostCaller, request: &'a HostRequest) -> Option<Call<'a>> {
    let args: Vec<&'a str> = request.args.iter().map(String::as_str).collect();
    let own = caller.run_id.as_str();
    match args.as_slice() {
        ["forge", op, "--json", "--data-file", path] => {
            let body = Json::parse(request.files.get(*path)?).ok()?;
            body.as_object()?;
            Some(Call::Forge(ForgeCall {
                op: (*op).to_owned(),
                request: body,
            }))
        }
        ["workflow", "runs", "--item-of", run, "--json"] if *run == own => Some(Call::Item),
        ["workflow", "items", "--json", rest @ ..] => {
            let mut query = ItemsQuery::default();
            // The module writes these flags in this order, each at most once.
            let mut expected = ["--since", "--until", "--limit", "--after"].into_iter();
            for pair in rest.chunks(2) {
                let [flag, value] = *pair else {
                    return None;
                };
                expected.find(|name| *name == flag)?;
                let slot = match flag {
                    "--since" => &mut query.since,
                    "--until" => &mut query.until,
                    "--limit" => &mut query.limit,
                    _ => &mut query.after,
                };
                *slot = Some(value.to_owned());
            }
            Some(Call::Items(query))
        }
        ["workflow", "result", run_id, "--project-of", run, "--json"] if *run == own => {
            Some(Call::RunResult { run_id })
        }
        ["workflow", "notice", "--json", "--stdin"] => {
            let (text, labels) = serde_json::from_str(request.stdin.as_deref()?).ok()?;
            Some(Call::Notice { text, labels })
        }
        ["workflow", "notice", "--json", rest @ ..] => {
            let [pairs @ .., "--", text] = rest else {
                return None;
            };
            let mut labels = Vec::new();
            for pair in pairs.chunks(2) {
                let ["--label", label] = *pair else {
                    return None;
                };
                let (key, value) = label.split_once('=')?;
                labels.push((key.to_owned(), value.to_owned()));
            }
            Some(Call::Notice {
                text: (*text).to_owned(),
                labels,
            })
        }
        [
            "workflow",
            "link",
            "--item-of",
            run,
            "--kind",
            kind,
            direction,
            key,
            "--json",
        ] if *run == own => {
            let end = match *direction {
                "--to" => LinkEnd::To((*key).to_owned()),
                "--from" => LinkEnd::From((*key).to_owned()),
                _ => return None,
            };
            Some(Call::Link { kind, end })
        }
        [
            "workflow",
            "landing",
            "--item-of",
            run,
            "--branch",
            branch,
            "--json",
        ] if *run == own => Some(Call::Landing { branch }),
        [
            "workflow",
            "change",
            "--item-of",
            run,
            "--change",
            change,
            "--json",
        ] if *run == own => Some(Call::Change { change }),
        _ => None,
    }
}

/// An item write or read: the document on success, `{ ok: false, error }` on a refusal.
fn document_or_refusal(result: Result<Json, HostFailure>) -> HostAnswer {
    match result {
        Ok(document) => HostAnswer::json(0, &document),
        Err(HostFailure::Refused { error, .. }) => HostAnswer::refused(None, &error, None),
        Err(HostFailure::Failed(message)) => HostAnswer::failed(&message),
    }
}

/// Answer one command line of a step: the `foundry:script` calls through the typed methods
/// of `host`, everything else through [`ScriptHost::other`].
pub async fn dispatch(
    host: &dyn ScriptHost,
    caller: &HostCaller,
    request: &HostRequest,
) -> HostAnswer {
    let Some(call) = parse_call(caller, request) else {
        return host.other(caller, request).await;
    };
    match call {
        Call::Item => match host.item(caller).await {
            Ok(Some(item)) => HostAnswer::json(0, &item),
            // A run on no item reads as an unknown run does.
            Ok(None) => HostAnswer::refused(
                None,
                "not_found",
                Some(("run", Json::from(caller.run_id.as_str()))),
            ),
            Err(HostFailure::Refused { error, .. }) => HostAnswer::refused(None, &error, None),
            Err(HostFailure::Failed(message)) => HostAnswer::failed(&message),
        },
        Call::Items(query) => document_or_refusal(host.items(caller, &query).await),
        Call::Forge(call) => match host.forge(caller, &call).await {
            Ok(answer) => {
                let ok = answer.response.get("ok").and_then(Json::as_bool) == Some(true);
                HostAnswer {
                    // 2: answered, but not recorded on the run. The result stays on stdout.
                    code: if answer.unrecorded { 2 } else { i32::from(!ok) },
                    stdout: format!("{}\n", answer.response.to_json_text()),
                    stderr: answer
                        .stderr
                        .iter()
                        .map(|line| format!("{line}\n"))
                        .collect(),
                }
            }
            // No document: the step must treat a write as possibly done.
            Err(failure) => HostAnswer::failed(&failure.to_string()),
        },
        Call::Notice { text, labels } => match host.notice(caller, &text, &labels).await {
            Ok(result) => {
                let mut members = vec![
                    ("ok".to_owned(), Json::Bool(true)),
                    ("action".to_owned(), Json::from("notice")),
                ];
                members.extend(result.as_object().unwrap_or(&[]).iter().cloned());
                HostAnswer::json(0, &Json::Object(members))
            }
            Err(HostFailure::Refused { error, reason }) => HostAnswer::refused(
                Some(("action", Json::from("notice"))),
                &error,
                reason.map(|reason| ("reason", Json::from(reason))),
            ),
            Err(HostFailure::Failed(message)) => HostAnswer::failed(&message),
        },
        Call::RunResult { run_id } => match host.run_result(caller, run_id).await {
            Ok(result) => HostAnswer::json(0, &result),
            Err(HostFailure::Refused { error, .. }) => {
                HostAnswer::refused(Some(("runId", Json::from(run_id))), &error, None)
            }
            Err(HostFailure::Failed(message)) => HostAnswer::failed(&message),
        },
        Call::Link { kind, end } => document_or_refusal(host.link_item(caller, kind, &end).await),
        Call::Landing { branch } => document_or_refusal(host.record_landing(caller, branch).await),
        Call::Change { change } => document_or_refusal(host.record_change(caller, change).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<String>>,
        refuse: bool,
    }

    impl Recorder {
        fn record<'a>(
            &'a self,
            call: String,
            document: &'static str,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(call);
                if self.refuse {
                    return Err(HostFailure::refused("no_item"));
                }
                Json::parse(document).map_err(|error| HostFailure::Failed(error.to_string()))
            })
        }
    }

    impl ScriptHost for Recorder {
        fn item<'a>(
            &'a self,
            caller: &'a HostCaller,
        ) -> BoxFuture<'a, Result<Option<Json>, HostFailure>> {
            Box::pin(async move {
                if self.refuse {
                    return Ok(None);
                }
                self.record(
                    format!("item {}", caller.run_id),
                    r#"{"item":{"key":"issue-7"}}"#,
                )
                .await
                .map(Some)
            })
        }
        fn items<'a>(
            &'a self,
            _: &'a HostCaller,
            query: &'a ItemsQuery,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            self.record(format!("items {query:?}"), r#"{"items":[],"next":null}"#)
        }
        fn forge<'a>(
            &'a self,
            _: &'a HostCaller,
            call: &'a ForgeCall,
        ) -> BoxFuture<'a, Result<ForgeAnswer, HostFailure>> {
            Box::pin(async move {
                let response = if self.refuse {
                    r#"{"ok":false,"error":{"kind":"not_found","message":"no such pull request"}}"#
                        .to_owned()
                } else {
                    format!(
                        r#"{{"ok":true,"result":{{"op":"{}","value":{}}}}}"#,
                        call.op,
                        call.request.to_json_text()
                    )
                };
                Ok(ForgeAnswer {
                    response: Json::parse(&response)
                        .map_err(|error| HostFailure::Failed(error.to_string()))?,
                    unrecorded: call.op == "pr.merge",
                    stderr: if call.op == "pr.merge" {
                        vec!["not recorded".to_owned()]
                    } else {
                        Vec::new()
                    },
                })
            })
        }
        fn notice<'a>(
            &'a self,
            caller: &'a HostCaller,
            text: &'a str,
            labels: &'a [(String, String)],
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            Box::pin(async move {
                if self.refuse {
                    return Err(HostFailure::Refused {
                        error: "too many".to_owned(),
                        reason: Some("limit".to_owned()),
                    });
                }
                self.record(
                    format!("notice {} {text} {labels:?}", caller.node_path),
                    r#"{"count":1,"limit":20}"#,
                )
                .await
            })
        }
        fn run_result<'a>(
            &'a self,
            _: &'a HostCaller,
            run_id: &'a str,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            Box::pin(async move {
                if self.refuse {
                    return Err(HostFailure::refused("other_project"));
                }
                self.record(
                    format!("result {run_id}"),
                    r#"{"id":"r-2","result":{"kind":"none"}}"#,
                )
                .await
            })
        }
        fn link_item<'a>(
            &'a self,
            _: &'a HostCaller,
            kind: &'a str,
            end: &'a LinkEnd,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            self.record(
                format!("link {kind} {end:?}"),
                r#"{"id":"l-1","created":true}"#,
            )
        }
        fn record_landing<'a>(
            &'a self,
            _: &'a HostCaller,
            branch: &'a str,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            self.record(format!("landing {branch}"), r#"{"branch":"main"}"#)
        }
        fn record_change<'a>(
            &'a self,
            _: &'a HostCaller,
            change: &'a str,
        ) -> BoxFuture<'a, Result<Json, HostFailure>> {
            self.record(
                format!("change {change}"),
                r#"{"change":"https://example.test/pr/1"}"#,
            )
        }
    }

    fn caller() -> HostCaller {
        HostCaller {
            run_id: "run-1".to_owned(),
            node_id: "limit".to_owned(),
            node_path: "limit".to_owned(),
            invocation: "inv-1".to_owned(),
            attempt: 1,
        }
    }

    fn request(args: &[&str]) -> HostRequest {
        HostRequest {
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            ..HostRequest::default()
        }
    }

    async fn answer(host: &Recorder, request: &HostRequest) -> (i32, String, String) {
        let answer = dispatch(host, &caller(), request).await;
        (answer.code, answer.stdout, answer.stderr)
    }

    #[tokio::test]
    async fn the_module_forms_reach_the_typed_methods() {
        let host = Recorder::default();
        let item = answer(
            &host,
            &request(&["workflow", "runs", "--item-of", "run-1", "--json"]),
        )
        .await;
        assert_eq!(
            item,
            (
                0,
                "{\"item\":{\"key\":\"issue-7\"}}\n".to_owned(),
                String::new()
            )
        );
        let items = request(&[
            "workflow", "items", "--json", "--since", "30d", "--limit", "5",
        ]);
        assert_eq!(answer(&host, &items).await.0, 0);
        let result = request(&[
            "workflow",
            "result",
            "r-2",
            "--project-of",
            "run-1",
            "--json",
        ]);
        assert_eq!(answer(&host, &result).await.0, 0);
        let notice = request(&[
            "workflow",
            "notice",
            "--json",
            "--label",
            "kind=landed",
            "--",
            "-- done",
        ]);
        assert_eq!(
            answer(&host, &notice).await,
            (
                0,
                "{\"ok\":true,\"action\":\"notice\",\"count\":1,\"limit\":20}\n".to_owned(),
                String::new()
            )
        );
        let link = [
            "workflow",
            "link",
            "--item-of",
            "run-1",
            "--kind",
            "depends_on",
            "--from",
            "issue-9",
            "--json",
        ];
        assert_eq!(answer(&host, &request(&link)).await.0, 0);
        let landing = [
            "workflow",
            "landing",
            "--item-of",
            "run-1",
            "--branch",
            "main",
            "--json",
        ];
        assert_eq!(answer(&host, &request(&landing)).await.0, 0);
        let change = [
            "workflow",
            "change",
            "--item-of",
            "run-1",
            "--change",
            "https://example.test/pr/1",
            "--json",
        ];
        assert_eq!(answer(&host, &request(&change)).await.0, 0);
        let calls = host
            .calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert_eq!(
            calls,
            [
                "item run-1",
                "items ItemsQuery { since: Some(\"30d\"), until: None, limit: Some(\"5\"), after: None }",
                "result r-2",
                "notice limit -- done [(\"kind\", \"landed\")]",
                "link depends_on From(\"issue-9\")",
                "landing main",
                "change https://example.test/pr/1",
            ]
        );
    }

    #[tokio::test]
    async fn a_forge_call_reads_its_request_file_and_keeps_the_exit_codes() {
        let host = Recorder::default();
        let mut view = request(&[
            "forge",
            "pr.view",
            "--json",
            "--data-file",
            "/tmp/x/request.json",
        ]);
        view.files.insert(
            "/tmp/x/request.json".to_owned(),
            r#"{"number":7}"#.to_owned(),
        );
        assert_eq!(
            answer(&host, &view).await,
            (
                0,
                "{\"ok\":true,\"result\":{\"op\":\"pr.view\",\"value\":{\"number\":7}}}\n"
                    .to_owned(),
                String::new()
            )
        );
        let mut merge = view.clone();
        merge.args[1] = "pr.merge".to_owned();
        let merged = answer(&host, &merge).await;
        assert_eq!((merged.0, merged.2.as_str()), (2, "not recorded\n"));
        let refusing = Recorder {
            refuse: true,
            ..Recorder::default()
        };
        let refused = answer(&refusing, &view).await;
        assert_eq!(refused.0, 1);
        assert!(
            refused
                .1
                .starts_with("{\"ok\":false,\"error\":{\"kind\":\"not_found\"")
        );
    }

    #[tokio::test]
    async fn refusals_print_the_reference_documents() {
        let host = Recorder {
            refuse: true,
            ..Recorder::default()
        };
        let item = answer(
            &host,
            &request(&["workflow", "runs", "--item-of", "run-1", "--json"]),
        )
        .await;
        assert_eq!(
            item,
            (
                1,
                "{\"ok\":false,\"error\":\"not_found\",\"run\":\"run-1\"}\n".to_owned(),
                String::new()
            )
        );
        let result = request(&[
            "workflow",
            "result",
            "r-2",
            "--project-of",
            "run-1",
            "--json",
        ]);
        assert_eq!(
            answer(&host, &result).await.1,
            "{\"ok\":false,\"runId\":\"r-2\",\"error\":\"other_project\"}\n"
        );
        let notice = request(&["workflow", "notice", "--json", "--", "text"]);
        assert_eq!(
            answer(&host, &notice).await.1,
            "{\"ok\":false,\"action\":\"notice\",\"error\":\"too many\",\"reason\":\"limit\"}\n"
        );
        let change = [
            "workflow",
            "change",
            "--item-of",
            "run-1",
            "--change",
            "x",
            "--json",
        ];
        assert_eq!(
            answer(&host, &request(&change)).await,
            (
                1,
                "{\"ok\":false,\"error\":\"no_item\"}\n".to_owned(),
                String::new()
            )
        );
    }

    #[tokio::test]
    async fn anything_else_is_the_hosts_to_parse() {
        let host = Recorder::default();
        for args in [
            &["forge", "--help"][..],
            &["workflow", "runs", "--item-of", "another-run", "--json"],
            &["workflow", "runs", "--item-of", "run-1"],
            &["workflow", "items", "--json", "--limit"],
            &[
                "workflow", "items", "--json", "--limit", "5", "--since", "1d",
            ],
            &["state", "get", "name"],
            &["forge", "pr.view", "--json", "--data-file", "/missing"],
        ] {
            let (code, stdout, stderr) = answer(&host, &request(args)).await;
            assert_eq!((code, stdout.as_str()), (1, ""), "{args:?}");
            assert!(stderr.contains("does not serve"), "{stderr}");
        }
        assert!(
            host.calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()
        );
    }
}
