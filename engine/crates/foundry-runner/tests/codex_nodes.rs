//! Exercise the Codex CLI protocol at the actual process boundary.
mod common;
use common::TestDir;
use foundry_runner::{
    CommandSpec, FailureClass, Json, NodeRef, PromptSource, Runner, RunnerConfig,
    SessionToContinue, model::ModelProfile,
};
use std::os::unix::fs::PermissionsExt;
use tokio_util::sync::CancellationToken;

const ID: &str = "01234567-89ab-cdef-0123-456789abcdef";
fn setup(extra: &str) -> (TestDir, Runner, CommandSpec) {
    let dir = TestDir::new("codex");
    let fake=dir.write("codex",&format!(r#"#!/usr/bin/env python3
import sys,json,pathlib
args=sys.argv
assert args[1]=="exec" and args[-1]=="-"
assert args[args.index("--model")+1]=="gpt-6-astra"
assert 'model_reasoning_effort="high"' in args
assert args[args.index("--sandbox")+1]=="workspace-write"
assert "test-prompt" not in str(args) and "test-prompt" in sys.stdin.read()
p=pathlib.Path(args[args.index("--output-schema")+1])
assert p.stat().st_mode & 0o777==0o600
schema=json.loads(p.read_bytes())
assert schema["additionalProperties"] is False
assert schema["properties"]["result"]["additionalProperties"] is False
pathlib.Path("../temp-path").write_text(str(p))
print(json.dumps(dict(type="thread.started",thread_id="{ID}")))
print(json.dumps(dict(type="turn.started")))
print(json.dumps(dict(type="item.completed",item=dict(type="reasoning",text="unreported"))))
print(json.dumps(dict(type="item.completed",item=dict(type="command_execution",id="call",aggregated_output="unreported"))))
{extra}
"#));
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = RunnerConfig::new("missing-claude");
    config.codex = fake;
    config.retries = false;
    config.models = ModelProfile::from_run_config(
        &Json::parse(
            r#"{"tiers":{"medium":{"provider":"codex","model":"gpt-6-astra","effort":"high"}}}"#,
        )
        .unwrap(),
    )
    .unwrap();
    config.stream_dir = Some(dir.path("streams"));
    let mut spec = CommandSpec::new(
        NodeRef::new("judge"),
        PromptSource::Inline("test-prompt".into()),
    );
    spec.output_format=Some(Json::parse(r#"{"type":"object","properties":{"result":{"type":"object","properties":{"passed":{"type":"boolean"}},"required":["passed"]}},"required":["result"]}"#).unwrap());
    (dir, Runner::local(config), spec)
}
const SUCCESS: &str = r#"
print(json.dumps(dict(type="item.completed",item=dict(type="agent_message",text=json.dumps(dict(result=dict(passed=True)))))))
print(json.dumps(dict(type="turn.completed",usage=dict(input_tokens=42,cached_input_tokens=20,output_tokens=2))))"#;

#[tokio::test]
async fn codex_uses_stdin_private_schema_and_reports_the_last_answer_and_usage() {
    let (dir, runner, spec) = setup(SUCCESS);
    let lines = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let copy = lines.clone();
    let observer: foundry_runner::NodeObserver = std::sync::Arc::new(move |event| {
        if let foundry_runner::NodeEvent::ProviderLine(text) = event {
            copy.lock().unwrap().push_str(text)
        }
    });
    let report = runner
        .run_command(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            Some(&observer),
        )
        .await;
    assert!(report.completed(), "{:?}", report.failure);
    assert_eq!(report.session_id.as_deref(), Some(ID));
    assert_eq!(report.resolved_model.as_deref(), Some("gpt-6-astra"));
    assert_eq!(report.tokens.unwrap().total, Some(44));
    assert_eq!(report.tokens.unwrap().cache_read, Some(20));
    assert!(report.structured_output.unwrap().to_value()["result"]["passed"] == true);
    let path = std::fs::read_to_string(dir.path("temp-path")).unwrap();
    assert!(!std::path::Path::new(&path).exists());
    let stream = lines.lock().unwrap();
    assert!(stream.contains("codex") && !stream.contains("unreported"));
}
#[tokio::test]
async fn codex_fork_and_resume_use_the_selected_session() {
    for fork in [true, false] {
        let mode = if fork { "fork" } else { "resume" };
        let (dir, runner, mut spec) =
            setup(&format!("assert args[-3:-1]==['{mode}','{ID}']\n{SUCCESS}"));
        spec.session = Some(SessionToContinue {
            session_id: ID.into(),
            fork,
            model: Some("gpt-6-astra".into()),
        });
        let r = runner
            .run_command(
                &dir.run(),
                &spec,
                &dir.step_env(),
                &CancellationToken::new(),
                None,
            )
            .await;
        assert!(r.completed(), "{:?}", r.failure);
    }
}
#[tokio::test]
async fn codex_cannot_turn_invalid_or_incomplete_output_into_success() {
    for reply in [
        "",
        "print(json.dumps(dict(type='turn.completed')))",
        "print(json.dumps(dict(type='item.completed',item=dict(type='agent_message',text='{}'))))\nprint(json.dumps(dict(type='turn.completed')))",
        &format!("{SUCCESS}\nsys.exit(1)"),
    ] {
        let (dir, runner, spec) = setup(reply);
        let report = runner
            .run_command(
                &dir.run(),
                &spec,
                &dir.step_env(),
                &CancellationToken::new(),
                None,
            )
            .await;
        assert!(!report.completed());
    }
}
#[tokio::test]
async fn codex_quota_is_classified_from_the_code_only() {
    let (dir, runner, spec) = setup(
        "print(json.dumps(dict(type='turn.failed',error=dict(code='usageLimitExceeded',resets_at=4102444800))))",
    );
    let r = runner
        .run_command(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;
    let f = r.failure.unwrap().provider.unwrap();
    assert_eq!(f.class, FailureClass::QuotaExhausted);
    assert_eq!(f.reset_at.as_deref(), Some("2100-01-01T00:00:00.000Z"));
}
#[tokio::test]
async fn codex_fails_closed_on_unsupported_tool_limits() {
    let (dir, runner, mut spec) = setup(SUCCESS);
    spec.allowed_tools = Some(vec!["Read".into()]);
    let r = runner
        .run_command(
            &dir.run(),
            &spec,
            &dir.step_env(),
            &CancellationToken::new(),
            None,
        )
        .await;
    assert_eq!(
        r.failure.unwrap().provider.unwrap().class,
        FailureClass::Misconfigured
    );
    assert!(!dir.path("temp-path").exists());
}
