//! Command nodes against the fake `claude` (`tests/fixtures/fake-claude.sh`): the flags the
//! driver passes, what it reads back, retries, sessions, cancelling and the timeout. No
//! model is called and no token exists in these tests.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use common::{TestDir, json, recorder};
use foundry_runner::command::{CommandSpec, PromptSource, SessionToContinue};
use foundry_runner::model::ModelRef;
use foundry_runner::retry::{OnError, RetryConfig};
use foundry_runner::template::NodeOutput;
use foundry_runner::{FailureClass, Json, NodeRef, NodeStatus};
use tokio_util::sync::CancellationToken;

const INIT: &str =
    r#"{"type":"system","subtype":"init","session_id":"s-1","model":"claude-sonnet"}"#;
const WORKING: &str = r#"{"type":"assistant","message":{"model":"claude-sonnet","content":[{"type":"text","text":"Looking. "}]}}"#;
const DONE: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"Recovered.","session_id":"s-1","total_cost_usd":0.1,"num_turns":1}"#;
const VERDICT: &str = r#"{"type":"object","properties":{"outcome":{"type":"string","enum":["approve","return"]},"summary":{"type":"string"}},"required":["outcome","summary"]}"#;
const SESSION: &str = "6f1c2a34-5b6d-4e7f-8a9b-0c1d2e3f4a5b";

/// A successful result line that carries `structured` and one model's cumulative usage.
fn result(structured: &str, cost: &str, input: u32, output: u32) -> String {
    format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"result":"Done.","session_id":"s-1","total_cost_usd":{cost},"num_turns":3,"stop_reason":"end_turn","structured_output":{structured},"modelUsage":{{"claude-sonnet":{{"inputTokens":{input},"outputTokens":{output},"cacheReadInputTokens":0,"cacheCreationInputTokens":0}}}}}}"#
    )
}

/// A `verdict` node that runs the command file `judge` and must return a verdict.
fn verdict(dir: &TestDir) -> CommandSpec {
    dir.write(
        "workflow/commands/judge.md",
        "Judge $build.output.change for $INPUTS.stage in run $WORKFLOW_ID.\n",
    );
    let source = PromptSource::CommandFile {
        workflow_dir: dir.path("workflow"),
        name: "judge".to_owned(),
    };
    let mut spec = CommandSpec::new(NodeRef::new("verdict"), source);
    spec.model = Some(ModelRef::List(vec![
        "@judge".to_owned(),
        "medium".to_owned(),
    ]));
    spec.output_format = Some(json(VERDICT));
    spec
}

fn gone(pid: &str) -> bool {
    !Path::new("/proc/self").exists() || !Path::new(&format!("/proc/{pid}")).exists()
}

#[tokio::test]
async fn a_command_node_returns_its_structured_output_and_keeps_the_raw_stream() {
    let dir = TestDir::new("ok");
    let fake = dir.claude();
    let last = result(r#"{"outcome":"approve","summary":"Fine."}"#, "0.25", 10, 20);
    fake.turn(1, &[INIT, WORKING, &last]);
    let (runner, launcher) = dir.runner();
    let mut run = dir.run();
    run.inputs = Some(BTreeMap::from([(
        "stage".to_owned(),
        Json::from("stage-check"),
    )]));
    run.outputs.insert(
        "build".to_owned(),
        NodeOutput::structured(json(r#"{"change":"pr-7"}"#), None),
    );
    let mut spec = verdict(&dir);
    spec.allowed_tools = Some(vec!["Read".to_owned(), "Grep".to_owned()]);
    spec.denied_tools = vec!["WebFetch".to_owned()];

    let report = runner
        .run_command(
            &run,
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;

    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    let structured = report.structured_output.as_ref().map(Json::to_json_text);
    assert_eq!(
        structured.as_deref(),
        Some(r#"{"outcome":"approve","summary":"Fine."}"#)
    );
    assert_eq!(report.output, r#"{"outcome":"approve","summary":"Fine."}"#);
    assert_eq!(report.session_id.as_deref(), Some("s-1"));
    assert_eq!(report.cost_usd, Some(0.25));
    assert_eq!(report.num_turns, Some(3));
    assert_eq!(
        report.tokens.map(|tokens| (tokens.input, tokens.output)),
        Some((10, 20))
    );
    assert_eq!(
        report.model.as_ref().map(|model| model.model.as_str()),
        Some("sonnet")
    );

    // What the binary was started with.
    assert_eq!(
        launcher.programs.lock().expect("programs").as_slice(),
        [common::FAKE_CLAUDE]
    );
    let prompt = fake.flag(1, "-p").expect("a prompt argument");
    assert!(
        prompt.contains("Judge pr-7 for stage-check in run run-1."),
        "{prompt}"
    );
    assert_eq!(
        fake.flag(1, "--output-format").as_deref(),
        Some("stream-json")
    );
    assert_eq!(
        fake.flag(1, "--permission-mode").as_deref(),
        Some("bypassPermissions")
    );
    assert_eq!(fake.flag(1, "--model").as_deref(), Some("sonnet"));
    assert_eq!(fake.flag(1, "--tools").as_deref(), Some("Read,Grep"));
    assert!(
        fake.flag(1, "--disallowedTools")
            .is_some_and(|tools| tools.split(',').any(|tool| tool == "WebFetch"))
    );
    assert_eq!(
        fake.flag(1, "--json-schema").map(|schema| json(&schema)),
        Some(json(VERDICT))
    );
    let args = fake.args(1);
    assert!(args.iter().any(|arg| arg == "--verbose"));
    assert!(!args.iter().any(|arg| arg == "--resume"));
    let env = fake.env(1);
    assert_eq!(env.get("WORKFLOW_ID").map(String::as_str), Some("run-1"));
    assert!(
        env.keys()
            .all(|key| !key.ends_with("TOKEN") && !key.ends_with("KEY")),
        "{:?}",
        env.keys()
    );

    // Every raw line, as the binary printed it.
    let stream = report.attempts[0]
        .stream_file
        .clone()
        .expect("a stream file");
    assert!(
        stream.starts_with(dir.path("streams")),
        "{}",
        stream.display()
    );
    let kept = std::fs::read_to_string(&stream).expect("the stream file");
    assert_eq!(
        kept.lines().collect::<Vec<_>>(),
        [INIT, WORKING, last.as_str()]
    );
}

#[tokio::test]
async fn a_result_that_misses_the_schema_is_retried_and_then_fits() {
    let dir = TestDir::new("schema");
    let fake = dir.claude();
    fake.turn(
        1,
        &[INIT, &result(r#"{"outcome":"maybe"}"#, "0.25", 10, 20)],
    );
    fake.turn(
        2,
        &[
            INIT,
            &result(
                r#"{"outcome":"return","summary":"A test is missing."}"#,
                "0.25",
                10,
                20,
            ),
        ],
    );
    let (runner, _) = dir.runner();
    let mut spec = verdict(&dir);
    spec.retry = Some(RetryConfig {
        max_attempts: 2,
        delay_ms: Some(1),
        on_error: OnError::parse("schema_unmet"),
    });
    let mut run = dir.run();
    run.inputs = Some(BTreeMap::from([(
        "stage".to_owned(),
        Json::from("stage-check"),
    )]));
    run.outputs.insert(
        "build".to_owned(),
        NodeOutput::structured(json(r#"{"change":"pr-7"}"#), None),
    );
    let (observer, events) = recorder();

    let report = runner
        .run_command(
            &run,
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            Some(&observer),
        )
        .await;

    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    assert_eq!(fake.calls(), 2);
    assert_eq!(report.attempts.len(), 2);
    let first = report.attempts[0]
        .failure
        .as_ref()
        .expect("the first attempt failed");
    assert_eq!(first.kind.as_str(), "schema_unmet");
    assert!(first.message.contains("/outcome"), "{}", first.message);
    assert_eq!(
        report
            .structured_output
            .as_ref()
            .and_then(|value| value.get("outcome"))
            .and_then(Json::as_str),
        Some("return")
    );
    let events = events.lock().expect("events").clone();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.starts_with("attempt "))
            .count(),
        2,
        "{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.starts_with("retry "))
            .count(),
        1,
        "{events:?}"
    );

    // Without the node's retry rule the same miss fails the node at once.
    let dir = TestDir::new("schema-once");
    dir.claude()
        .always(&[INIT, &result(r#"{"outcome":"maybe"}"#, "0.25", 10, 20)]);
    let (runner, _) = dir.runner();
    let report = runner
        .run_command(
            &run,
            &verdict(&dir),
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;
    assert_eq!(report.status, NodeStatus::Failed);
    assert_eq!(
        report.failure.as_ref().map(|failure| failure.kind.as_str()),
        Some("schema_unmet")
    );
    assert_eq!(dir.claude().calls(), 1);
}

#[tokio::test]
async fn a_rejected_usage_window_fails_with_its_reset_time_and_is_not_retried() {
    let dir = TestDir::new("limit");
    let fake = dir.claude();
    fake.always(&[
        INIT,
        r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1797246000,"rateLimitType":"five_hour"}}"#,
        r#"{"type":"assistant","error":"rate_limit","message":{"model":"<synthetic>","content":[{"type":"text","text":"You've hit your limit"}]}}"#,
        r#"{"type":"result","subtype":"success","is_error":true,"result":"You've hit your limit","session_id":"s-1","total_cost_usd":0}"#,
    ]);
    let (runner, _) = dir.runner();
    let spec = CommandSpec::new(
        NodeRef::new("build"),
        PromptSource::Inline("Build it.".to_owned()),
    );

    let report = runner
        .run_command(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;

    assert_eq!(report.status, NodeStatus::Failed);
    let failure = report.failure.expect("a failure");
    assert_eq!(failure.kind.as_str(), "fatal");
    assert_eq!(
        failure.provider.as_ref().map(|provider| provider.class),
        Some(FailureClass::QuotaExhausted)
    );
    assert_eq!(failure.reset_at(), Some("2026-12-14T11:00:00.000Z"));
    assert!(
        failure.message.contains("2026-12-14T11:00:00.000Z"),
        "{}",
        failure.message
    );
    assert_eq!(
        report.output, "",
        "the error prose is not the node's output"
    );
    assert_eq!(fake.calls(), 1);
}

#[tokio::test]
async fn an_overloaded_turn_is_retried() {
    let dir = TestDir::new("overloaded");
    let fake = dir.claude();
    fake.turn(
        1,
        &[
            INIT,
            r#"{"type":"assistant","error":"overloaded","message":{"model":"<synthetic>","content":[{"type":"text","text":"Overloaded"}]}}"#,
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"s-1","errors":["529 overloaded"]}"#,
        ],
    );
    fake.turn(2, &[INIT, DONE]);
    let (runner, _) = dir.runner();
    let spec = CommandSpec::new(
        NodeRef::new("build"),
        PromptSource::Inline("Build it.".to_owned()),
    );
    let (observer, events) = recorder();

    let report = runner
        .run_command(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            Some(&observer),
        )
        .await;

    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    assert_eq!(report.output, "Recovered.");
    assert_eq!(fake.calls(), 2);
    assert_eq!(
        report.attempts[0]
            .failure
            .as_ref()
            .map(|failure| failure.kind.as_str()),
        Some("overloaded")
    );
    let events = events.lock().expect("events").clone();
    assert!(
        events
            .iter()
            .any(|event| event.starts_with("retry overloaded 1/")),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_session_is_continued_forked_and_billed_for_its_own_share() {
    let dir = TestDir::new("resume");
    let fake = dir.claude();
    fake.always(&[
        INIT,
        &result(r#"{"outcome":"approve","summary":"Fine."}"#, "1.0", 10, 30),
    ]);
    // What the session had cost before this turn, as the binary's transcript records it.
    dir.write(
        &format!("home/.claude/projects/p/{SESSION}.jsonl"),
        &format!(
            "{{\"type\":\"cost-state\",\"sessionId\":\"{SESSION}\",\"totalCostUSD\":0.4,\"modelUsage\":{{\"claude-sonnet\":{{\"outputTokens\":10,\"inputTokens\":4,\"cacheReadInputTokens\":0,\"cacheCreationInputTokens\":0}}}}}}\n"
        ),
    );
    let (runner, _) = dir.runner();
    let mut run = dir.run();
    run.inputs = Some(BTreeMap::from([(
        "stage".to_owned(),
        Json::from("stage-check"),
    )]));
    run.outputs.insert(
        "build".to_owned(),
        NodeOutput::structured(json(r#"{"change":"pr-7"}"#), None),
    );
    let mut spec = verdict(&dir);
    spec.session = Some(SessionToContinue {
        session_id: SESSION.to_owned(),
        fork: true,
        model: Some("sonnet".to_owned()),
    });

    let report = runner
        .run_command(
            &run,
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;

    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    assert_eq!(fake.flag(1, "--resume").as_deref(), Some(SESSION));
    assert!(fake.args(1).iter().any(|arg| arg == "--fork-session"));
    assert_eq!(report.cost_usd, Some(0.6));
    assert_eq!(
        report.tokens.map(|tokens| (tokens.input, tokens.output)),
        Some((6, 20))
    );

    // A session that ran on another model is not continued: the node starts fresh and says so.
    spec.session = Some(SessionToContinue {
        session_id: SESSION.to_owned(),
        fork: false,
        model: Some("opus".to_owned()),
    });
    let report = runner
        .run_command(
            &run,
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;
    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    assert!(!fake.args(2).iter().any(|arg| arg == "--resume"));
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("started fresh")),
        "{:?}",
        report.warnings
    );
}

#[tokio::test]
async fn a_session_that_is_gone_gets_one_fresh_turn_in_the_same_attempt() {
    let dir = TestDir::new("stale");
    let fake = dir.claude();
    fake.file("1.stderr", "No conversation found with session ID\n");
    fake.file("1.exit", "1");
    fake.turn(2, &[INIT, DONE]);
    let (runner, _) = dir.runner();
    let mut spec = CommandSpec::new(
        NodeRef::new("build"),
        PromptSource::Inline("Build it.".to_owned()),
    );
    spec.session = Some(SessionToContinue {
        session_id: SESSION.to_owned(),
        fork: false,
        model: None,
    });

    let report = runner
        .run_command(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;

    assert_eq!(report.status, NodeStatus::Completed, "{:?}", report.failure);
    assert_eq!((fake.calls(), report.attempts.len()), (2, 1));
    assert_eq!(fake.flag(1, "--resume").as_deref(), Some(SESSION));
    assert!(!fake.args(2).iter().any(|arg| arg == "--resume"));
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("could not resume the prior session")),
        "{:?}",
        report.warnings
    );
}

#[tokio::test]
async fn a_running_node_is_cancelled_with_its_whole_process_tree() {
    let dir = TestDir::new("cancel");
    let fake = dir.claude();
    fake.turn(1, &[INIT]);
    fake.file("1.hang", "");
    let (runner, _) = dir.runner();
    let spec = CommandSpec::new(
        NodeRef::new("build"),
        PromptSource::Inline("Build it.".to_owned()),
    );
    let cancel = CancellationToken::new();
    let (trigger, started) = (cancel.clone(), dir.path("claude/1.env"));
    tokio::spawn(async move {
        // Once the binary is running, not before.
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        trigger.cancel();
    });
    let clock = Instant::now();

    let report = runner
        .run_command(&dir.run(), &spec, &dir.step_env(), &cancel, None)
        .await;

    assert_eq!(report.status, NodeStatus::Failed);
    let failure = report.failure.expect("a failure");
    assert_eq!(
        (failure.kind.as_str(), failure.message.as_str()),
        ("cancelled", "Cancelled by user")
    );
    assert_eq!(fake.calls(), 1, "a cancelled node is not retried");
    assert!(clock.elapsed() < Duration::from_secs(60));
    assert!(gone(&fake.pid(1)));
}

#[tokio::test]
async fn a_node_that_passes_its_timeout_fails_as_timeout() {
    let dir = TestDir::new("timeout");
    let fake = dir.claude();
    fake.always(&[INIT]);
    fake.file("1.hang", "");
    let (runner, _) = dir.runner();
    let mut spec = CommandSpec::new(
        NodeRef::new("build"),
        PromptSource::Inline("Build it.".to_owned()),
    );
    spec.timeout = Some(Duration::from_millis(700));
    // A timeout is a transient failure, which an agent node retries twice by default.
    spec.retry = Some(RetryConfig {
        max_attempts: 0,
        delay_ms: Some(1),
        on_error: None,
    });

    let report = runner
        .run_command(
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
    assert!(
        failure.message.contains("timed out after 700ms"),
        "{}",
        failure.message
    );
    assert_eq!(fake.calls(), 1);
    assert!(gone(&fake.pid(1)));
}
