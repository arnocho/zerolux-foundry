//! What the integration tests share: a scratch directory, a launcher that puts the fake
//! `claude` behind the configured binary, a step environment without any secret, and a
//! recorder of node events.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use foundry_runner::launcher::{
    LaunchError, Launched, LocalLauncher, ProcessLauncher, ProcessSpec,
};
use foundry_runner::model::ModelProfile;
use foundry_runner::retry::RetryTiming;
use foundry_runner::{Json, NodeEvent, NodeObserver, RunContext, Runner, RunnerConfig, StepEnv};

/// The configured path of the `claude` binary. Nothing exists there: the test launcher
/// runs the fake instead.
pub const FAKE_CLAUDE: &str = "/opt/fake/claude";

/// A scratch directory, removed when the test ends.
pub struct TestDir(pub PathBuf);

impl TestDir {
    pub fn new(name: &str) -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let path = std::env::temp_dir().join(format!("fr-{name}-{}", &id[..8]));
        for sub in ["home", "claude", "checkout", "artifacts"] {
            std::fs::create_dir_all(path.join(sub)).expect("scratch directory");
        }
        Self(path)
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.0.join(relative)
    }

    pub fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("directory");
        std::fs::write(&path, content).expect("file");
        path
    }

    /// The run every test uses: `run-1`, in the scratch checkout.
    pub fn run(&self) -> RunContext {
        RunContext::new("run-1", self.path("checkout"), self.path("artifacts"))
    }

    /// A step environment with what a process needs to start and no secret: the test's
    /// own `PATH` (sh, bash, bun), a private home, and the sandbox mark the driver asks
    /// for when the tests run as root.
    pub fn step_env(&self) -> StepEnv {
        let mut vars = BTreeMap::new();
        let path =
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_owned());
        vars.insert("PATH".to_owned(), path);
        vars.insert("HOME".to_owned(), self.path("home").display().to_string());
        vars.insert("IS_SANDBOX".to_owned(), "1".to_owned());
        vars.insert(
            "FAKE_CLAUDE_DIR".to_owned(),
            self.path("claude").display().to_string(),
        );
        StepEnv::plain(vars)
    }

    /// A runner whose `claude` is the fake, with test-sized retry delays.
    pub fn runner(&self) -> (Runner, Arc<TestLauncher>) {
        let mut config = RunnerConfig::new(FAKE_CLAUDE);
        config.retry_timing = RetryTiming::immediate();
        config.stream_dir = Some(self.path("streams"));
        let aliases =
            Json::parse(r#"{"aliases":{"@judge":{"provider":"claude","model":"sonnet"}}}"#)
                .expect("json");
        config.models = ModelProfile::from_run_config(&aliases).expect("a profile");
        let launcher = Arc::new(TestLauncher::default());
        (Runner::new(config, launcher.clone()), launcher)
    }

    /// The scenario of the fake `claude`.
    pub fn claude(&self) -> FakeClaude {
        FakeClaude(self.path("claude"))
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Starts every process on this machine, and the fake in place of the `claude` binary.
#[derive(Default)]
pub struct TestLauncher {
    /// Every program that was asked for, in order.
    pub programs: Mutex<Vec<String>>,
}

impl ProcessLauncher for TestLauncher {
    fn launch(&self, mut spec: ProcessSpec) -> Result<Launched, LaunchError> {
        self.programs
            .lock()
            .expect("programs")
            .push(spec.program.display().to_string());
        if spec.program == Path::new(FAKE_CLAUDE) {
            let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude.sh");
            let mut args = vec![fake.display().to_string()];
            args.append(&mut spec.args);
            spec.args = args;
            spec.program = PathBuf::from("/bin/sh");
        }
        LocalLauncher.launch(spec)
    }
}

/// The scenario directory of the fake `claude`, and what its invocations recorded.
pub struct FakeClaude(pub PathBuf);

impl FakeClaude {
    /// What invocation `n` prints.
    pub fn turn(&self, n: u32, lines: &[&str]) {
        self.file(&format!("{n}.jsonl"), &format!("{}\n", lines.join("\n")));
    }

    /// What every invocation without its own lines prints.
    pub fn always(&self, lines: &[&str]) {
        self.file("default.jsonl", &format!("{}\n", lines.join("\n")));
    }

    pub fn file(&self, name: &str, content: &str) {
        std::fs::write(self.0.join(name), content).expect("scenario file");
    }

    pub fn calls(&self) -> u32 {
        std::fs::read_to_string(self.0.join("count"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0)
    }

    pub fn args(&self, n: u32) -> Vec<String> {
        let count: u32 = std::fs::read_to_string(self.0.join(format!("{n}.argc")))
            .expect("argc")
            .trim()
            .parse()
            .expect("a count");
        (1..=count)
            .map(|i| {
                std::fs::read_to_string(self.0.join(format!("{n}.arg.{i}"))).expect("an argument")
            })
            .collect()
    }

    /// The value that follows `flag` in the arguments of invocation `n`.
    pub fn flag(&self, n: u32, flag: &str) -> Option<String> {
        let args = self.args(n);
        args.iter()
            .position(|arg| arg == flag)
            .and_then(|at| args.get(at + 1).cloned())
    }

    pub fn env(&self, n: u32) -> BTreeMap<String, String> {
        std::fs::read_to_string(self.0.join(format!("{n}.env")))
            .expect("env")
            .lines()
            .filter_map(|line| {
                line.split_once('=')
                    .map(|(key, value)| (key.to_owned(), value.to_owned()))
            })
            .collect()
    }

    pub fn pid(&self, n: u32) -> String {
        std::fs::read_to_string(self.0.join(format!("{n}.pid")))
            .expect("pid")
            .trim()
            .to_owned()
    }
}

/// An observer that keeps one line per attempt, warning and retry.
pub fn recorder() -> (NodeObserver, Arc<Mutex<Vec<String>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let observer: NodeObserver = Arc::new(move |event: &NodeEvent<'_>| {
        let line = match event {
            NodeEvent::AttemptStarted { attempt, .. } => format!("attempt {attempt}"),
            NodeEvent::Claude(_) | NodeEvent::ProviderLine(_) => return,
            NodeEvent::Warning(text) => format!("warning {text}"),
            NodeEvent::RetryScheduled { retry, .. } => {
                format!(
                    "retry {} {}/{}",
                    retry.retry_class.as_str(),
                    retry.retry_attempt,
                    retry.max_retries
                )
            }
        };
        sink.lock().expect("events").push(line);
    });
    (observer, events)
}

/// The pack the tests read scripts from (`$FOUNDRY_TEST_PACK`, else the repository's own).
pub fn pack_dir() -> PathBuf {
    match std::env::var("FOUNDRY_TEST_PACK") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/software"),
    }
}

pub fn json(text: &str) -> Json {
    Json::parse(text).expect("valid JSON")
}

/// A host that records every call a step makes and answers with canned documents.
#[derive(Default)]
pub struct FakeHost {
    /// One line per call, in order.
    pub calls: Mutex<Vec<String>>,
    /// What `item()` reads; none when the run is on no item.
    pub item: Option<Json>,
}

impl FakeHost {
    pub fn with_item(item: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            item: Some(json(item)),
        })
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }

    fn note(&self, call: String) {
        self.calls.lock().expect("calls").push(call);
    }
}

use foundry_runner::launcher::BoxFuture;
use foundry_runner::{
    ForgeAnswer, ForgeCall, HostCaller, HostFailure, ItemsQuery, LinkEnd, ScriptHost,
};

impl ScriptHost for FakeHost {
    fn item<'a>(
        &'a self,
        caller: &'a HostCaller,
    ) -> BoxFuture<'a, Result<Option<Json>, HostFailure>> {
        Box::pin(async move {
            self.note(format!(
                "item {} {} #{}",
                caller.run_id, caller.node_id, caller.attempt
            ));
            Ok(self.item.clone())
        })
    }

    fn items<'a>(
        &'a self,
        _caller: &'a HostCaller,
        query: &'a ItemsQuery,
    ) -> BoxFuture<'a, Result<Json, HostFailure>> {
        Box::pin(async move {
            self.note(format!(
                "items {:?} {:?} {:?} {:?}",
                query.since, query.until, query.limit, query.after
            ));
            Ok(json(r#"{"items":[{"item":{"key":"T-1"}}],"next":null}"#))
        })
    }

    fn forge<'a>(
        &'a self,
        _caller: &'a HostCaller,
        call: &'a ForgeCall,
    ) -> BoxFuture<'a, Result<ForgeAnswer, HostFailure>> {
        Box::pin(async move {
            self.note(format!("forge {} {}", call.op, call.request.to_json_text()));
            let response = format!(
                r#"{{"ok":true,"result":{{"op":"{}","value":{{"number":7,"state":"open"}}}}}}"#,
                call.op
            );
            Ok(ForgeAnswer {
                response: json(&response),
                unrecorded: false,
                stderr: Vec::new(),
            })
        })
    }

    fn notice<'a>(
        &'a self,
        _caller: &'a HostCaller,
        text: &'a str,
        labels: &'a [(String, String)],
    ) -> BoxFuture<'a, Result<Json, HostFailure>> {
        Box::pin(async move {
            self.note(format!("notice {text} {labels:?}"));
            Ok(json(r#"{"ok":true,"action":"notice"}"#))
        })
    }

    fn run_result<'a>(
        &'a self,
        _caller: &'a HostCaller,
        run_id: &'a str,
    ) -> BoxFuture<'a, Result<Json, HostFailure>> {
        Box::pin(async move {
            self.note(format!("result {run_id}"));
            Ok(json(&format!(
                r#"{{"id":"{run_id}","status":"completed","outcome":"built","result":{{"kind":"none"}}}}"#
            )))
        })
    }

    fn link_item<'a>(
        &'a self,
        _caller: &'a HostCaller,
        kind: &'a str,
        end: &'a LinkEnd,
    ) -> BoxFuture<'a, Result<Json, HostFailure>> {
        Box::pin(async move {
            self.note(format!("link {kind} {end:?}"));
            Ok(json(&format!(r#"{{"kind":"{kind}","created":true}}"#)))
        })
    }

    fn record_landing<'a>(
        &'a self,
        _caller: &'a HostCaller,
        branch: &'a str,
    ) -> BoxFuture<'a, Result<Json, HostFailure>> {
        Box::pin(async move {
            self.note(format!("landing {branch}"));
            Ok(json(&format!(r#"{{"branch":"{branch}"}}"#)))
        })
    }

    fn record_change<'a>(
        &'a self,
        _caller: &'a HostCaller,
        change: &'a str,
    ) -> BoxFuture<'a, Result<Json, HostFailure>> {
        Box::pin(async move {
            self.note(format!("change {change}"));
            if change == "refuse-me" {
                return Err(HostFailure::refused("no_item"));
            }
            Ok(json(&format!(r#"{{"change":"{change}"}}"#)))
        })
    }
}
