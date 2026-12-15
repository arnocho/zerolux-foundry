mod common;

use std::sync::Arc;

use common::{FakeHost, TestDir, json};
use foundry_runner::template::Binding;
use foundry_runner::{HostCli, Json, NodeRef, NodeReport, NodeStatus, ScriptSpec};
use tokio_util::sync::CancellationToken;

const ITEM: &str = r#"{"item":{"key":"T-1"},"runs":[
  {"id":"p1","status":"completed","workflow":"plan","pack":{"key":"software","workflow":"plan"},"startedAt":"2026-12-01T09:00:00Z","completedAt":"2026-12-01T10:00:00Z"},
  {"id":"b0","status":"completed","workflow":"stage-build","pack":{"key":"software","workflow":"stage-build"},"startedAt":"2026-12-01T08:00:00Z","completedAt":"2026-12-01T08:30:00Z"},
  {"id":"b1","status":"completed","workflow":"stage-build","pack":{"key":"software","workflow":"stage-build"},"startedAt":"2026-12-01T11:00:00Z","completedAt":"2026-12-01T11:30:00Z"},
  {"id":"x1","status":"completed","workflow":"stage-build","pack":{"key":"other","workflow":"stage-build"},"startedAt":"2026-12-01T12:00:00Z","completedAt":"2026-12-01T12:30:00Z"},
  {"id":"run-1","status":"running","workflow":"stage-build","pack":{"key":"software","workflow":"stage-build"},"startedAt":"2026-12-01T13:00:00Z"}
],"startLimits":[{"left":0,"bindings":[{"runEnded":{"workflowName":"stage-build","outcome":"replan"}}]}]}"#;

fn with(pairs: &[(&str, &str)]) -> Vec<(String, Binding)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), Binding::Value(Json::from(*value))))
        .collect()
}

async fn run_script(dir: &TestDir, host: &Arc<FakeHost>, spec: &ScriptSpec) -> NodeReport {
    let (runner, _) = dir.runner();
    let mut run = dir.run();
    run.host = HostCli::Bridge(host.clone());
    run.repository = json(r#"{"repo":{"host":"github.com","owner":"acme","name":"shop"}}"#);
    runner
        .run_script(&run, spec, &dir.step_env(), &CancellationToken::new(), None)
        .await
}

/// One of the pack's shared scripts, found by name as a workflow's node names it.
#[tokio::test]
async fn every_script_api_function_reaches_the_host() {
    let dir = TestDir::new("api");
    let host = FakeHost::with_item(ITEM);
    let mut spec = ScriptSpec::new(
        NodeRef::new("probe"),
        r#"import { artifactsDir, emit, forge, input, item, items, linkItem, notice, recordChange, recordLanding, repository, runId, runResult } from 'foundry:script';
const read = item();
const page = items({ since: '7d', limit: 5 });
const pr = forge('pr.view', { repo: repository(), number: 7 });
notice('built the change', { stage: 'build' });
const other = runResult('run-0');
const link = linkItem({ kind: 'blocks', to: 'T-2' });
const landing = recordLanding('main');
const change = recordChange('pr-7');
emit({
  stage: input('stage'), missing: input('absent'), run: runId(), artifacts: artifactsDir(),
  key: read.item.key, items: page.items.length, pr, repo: repository(), other: other.status,
  created: link.created, landing: landing.branch, change: change.change,
});
"#,
    );
    spec.with = with(&[("stage", "stage-build")]);

    let report = run_script(&dir, &host, &spec).await;

    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    let expected = format!(
        r#"{{"stage":"stage-build","missing":"","run":"run-1","artifacts":"{}","key":"T-1","items":1,"pr":{{"number":7,"state":"open"}},"repo":{{"host":"github.com","owner":"acme","name":"shop"}},"other":"completed","created":true,"landing":"main","change":"pr-7"}}"#,
        dir.path("artifacts").display()
    );
    assert_eq!(report.output, expected);
    assert_eq!(
        host.calls(),
        [
            "item run-1 probe #1",
            r#"items Some("7d") None Some("5") None"#,
            r#"forge pr.view {"repo":{"host":"github.com","owner":"acme","name":"shop"},"number":7}"#,
            r#"notice built the change [("stage", "build")]"#,
            "result run-0",
            r#"link blocks To("T-2")"#,
            "landing main",
            "change pr-7",
        ]
    );
}

#[tokio::test]
async fn refusals_travel_both_ways() {
    let dir = TestDir::new("refuse");
    // The host refuses a write, and the run is on no item: the script sees both as the
    // module documents them.
    let host = Arc::new(FakeHost::default());
    let caught = ScriptSpec::new(
        NodeRef::new("caught"),
        r#"import { emit, item, recordChange } from 'foundry:script';
let refused = null;
try { recordChange('refuse-me'); } catch (error) { refused = { name: error.name, reason: error.reason }; }
emit({ item: item(), refused });
"#,
    );
    let report = run_script(&dir, &host, &caught).await;
    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    assert_eq!(
        report.output,
        r#"{"item":null,"refused":{"name":"ItemWriteError","reason":"no_item"}}"#
    );

    // The script refuses: the node fails with the reason and exit code 1.
    let refusing = ScriptSpec::new(
        NodeRef::new("refusing"),
        "import { refuse } from 'foundry:script';\nrefuse('nothing to land');\n",
    );
    let report = run_script(&dir, &host, &refusing).await;
    assert_eq!(report.status, NodeStatus::Failed);
    let failure = report.failure.expect("a failure");
    assert_eq!(
        (failure.kind.as_str(), failure.exit_code),
        ("exec_failed", Some(1))
    );
    assert!(
        failure.message.contains("nothing to land"),
        "{}",
        failure.message
    );
}
