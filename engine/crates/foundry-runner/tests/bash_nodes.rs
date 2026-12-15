mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::{FakeHost, TestDir, json};
use foundry_runner::template::NodeOutput;
use foundry_runner::{BashSpec, HostCli, Json, NodeRef, NodeStatus, OnTimeout};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn the_body_sees_inputs_and_outputs_and_stdout_is_the_result() {
    let dir = TestDir::new("bash");
    let (runner, _) = dir.runner();
    let mut run = dir.run();
    run.inputs = Some(BTreeMap::from([
        ("stage".to_owned(), Json::from("stage-host")),
        ("retry-count".to_owned(), json("2")),
    ]));
    run.outputs
        .insert("build".to_owned(), NodeOutput::text("it's done; $(exit 9)"));
    let spec = BashSpec::new(
        NodeRef::new("say"),
        "printf '%s|%s|%s|%s\\n\\n' \"$INPUTS_STAGE\" \"$INPUTS_RETRY_COUNT\" \"$WORKFLOW_ID\" $build.output\ncd \"$ARTIFACTS_DIR\" && pwd >&2\n",
    );

    let report = runner
        .run_bash(
            &run,
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;

    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    // An upstream output is quoted for the shell, so it stays data; one final line break
    // is dropped.
    assert_eq!(report.output, "stage-host|2|run-1|it's done; $(exit 9)\n");
    assert_eq!(report.attempts.len(), 1);
    assert_eq!(report.attempts[0].exit_code, Some(0));
}

#[tokio::test]
async fn a_failing_body_fails_the_node_with_its_exit_code_and_stderr() {
    let dir = TestDir::new("bash-fail");
    let (runner, _) = dir.runner();
    let spec = BashSpec::new(
        NodeRef::new("check"),
        "echo partial\necho 'the tree is dirty' >&2\nexit 3\n",
    );

    let report = runner
        .run_bash(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;

    assert_eq!(report.status, NodeStatus::Failed);
    let failure = report.failure.expect("a failure");
    assert_eq!(
        (failure.kind.as_str(), failure.exit_code),
        ("exec_failed", Some(3))
    );
    assert!(
        failure.message.starts_with("Bash node 'check' failed"),
        "{}",
        failure.message
    );
    assert!(
        failure.message.contains("the tree is dirty"),
        "{}",
        failure.message
    );
}

#[tokio::test]
async fn a_timeout_fails_the_node_or_skips_it() {
    let dir = TestDir::new("bash-timeout");
    let (runner, _) = dir.runner();
    let mut spec = BashSpec::new(NodeRef::new("wait"), "sleep 30\n");
    spec.options.timeout = Some(Duration::from_millis(300));

    let report = runner
        .run_bash(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;
    assert_eq!(report.status, NodeStatus::Failed);
    let failure = report.failure.expect("a failure");
    assert_eq!(failure.kind.as_str(), "timeout");
    assert_eq!(failure.message, "Bash node 'wait' timed out after 300ms");

    spec.options.on_timeout = OnTimeout::Skip;
    let report = runner
        .run_bash(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;
    assert_eq!(report.status, NodeStatus::Skipped);
}

#[tokio::test]
async fn a_declared_output_format_is_a_contract_on_stdout() {
    let dir = TestDir::new("bash-contract");
    let (runner, _) = dir.runner();
    let mut spec = BashSpec::new(
        NodeRef::new("facts"),
        "echo '{\"ok\": true, \"count\": 2}'\n",
    );
    spec.options.output_format = Some(json(
        r#"{"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]}"#,
    ));

    let report = runner
        .run_bash(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;
    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    let structured = report.structured_output.as_ref().map(Json::to_json_text);
    assert_eq!(structured.as_deref(), Some(r#"{"ok":true,"count":2}"#));

    spec.body = "echo '{\"ok\": \"yes\"}'\n".to_owned();
    let report = runner
        .run_bash(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;
    assert_eq!(report.status, NodeStatus::Failed);
    let failure = report.failure.expect("a failure");
    assert_eq!(failure.kind.as_str(), "output_contract");
    assert!(
        failure.message.contains("/ok: must be boolean"),
        "{}",
        failure.message
    );
    assert_eq!(
        report.output, "",
        "a result that broke its contract is not kept"
    );
}

#[tokio::test]
async fn the_foundry_command_of_a_step_reaches_the_host() {
    let dir = TestDir::new("bash-host");
    let (runner, _) = dir.runner();
    let host = FakeHost::with_item(r#"{"item":{"key":"T-1"}}"#);
    let mut run = dir.run();
    run.host = HostCli::Bridge(host.clone());
    // The same command under both names, then one this crate does not serve.
    let spec = BashSpec::new(
        NodeRef::new("record"),
        "foundry workflow change --item-of \"$WORKFLOW_ID\" --change pr-9 --json\nfoundry workflow landing --item-of \"$WORKFLOW_ID\" --branch main --json\nfoundry workflow status --json 2>/dev/null || echo \"refused $?\"\n",
    );

    let report = runner
        .run_bash(
            &run,
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;

    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    assert_eq!(
        report.output,
        "{\"change\":\"pr-9\"}\n{\"branch\":\"main\"}\nrefused 1"
    );
    assert_eq!(host.calls(), ["change pr-9", "landing main"]);
}
