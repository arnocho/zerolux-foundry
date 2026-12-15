//! workflows/src/dag/run-layers.ts, checkout-guard.ts and run-terminal.ts.
use foundry_dag::*;
use foundry_git::{Checkouts, SharedWorktrees, Snapshot, changed_paths, guard_violation};
use foundry_pack::{Node, Pack};
use foundry_runner::{
    NodeRef, NodeReport, RunContext, Runner, RunnerConfig, StepEnv, launcher::BoxFuture,
    template::NodeOutput,
};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command, sync::Mutex};

struct Test {
    dir: PathBuf,
    git: SharedWorktrees,
    events: Mutex<Vec<String>>,
    runner: Runner,
}
impl Drop for Test {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Test {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(dir.join("repo")).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(dir.join("repo"))
                .status()
                .unwrap()
                .success()
        );
        Self {
            git: SharedWorktrees::open(dir.join("trees")).unwrap(),
            runner: Runner::local(RunnerConfig::new("no-agent")),
            events: Mutex::default(),
            dir,
        }
    }
    fn context(&self) -> RunContext {
        RunContext::new("test", self.dir.join("repo"), self.dir.join("artifacts"))
    }
    fn pack(&self, workflow: &str) -> Pack {
        for folder in [".pack", "trial", "echo"] {
            fs::create_dir_all(self.dir.join(folder)).unwrap();
        }
        fs::write(self.dir.join("foundry-plugin.json"),r#"{"schemaVersion":1,"kind":"workflow-pack","name":"mini","owner":"acme","description":"Tests","entrypoints":{"trial":"trial/trial.yaml","echo":"echo/echo.yaml"}}"#).unwrap();
        fs::write(
            self.dir.join(".pack/pack.yaml"),
            "inputs: {}\nbindings: {}\n",
        )
        .unwrap();
        fs::write(
            self.dir.join("trial/trial.yaml"),
            format!("name: trial\ndescription: Tests\n{workflow}"),
        )
        .unwrap();
        fs::write(
            self.dir.join("echo/echo.yaml"),
            r#"name: echo
description: Echo
inputs:
  item: { default: "" }
returns: say
nodes:
  - id: say
    mutates_checkout: false
    bash: 'test "$INPUTS_ITEM" != bad && echo "$INPUTS_ITEM"'
"#,
        )
        .unwrap();
        foundry_pack::load(&self.dir).unwrap()
    }
    async fn pass(&self, w: &str) -> Result<Completion, Error> {
        let p = self.pack(w);
        Dag::new(&p, &self.runner, self)
            .run(p.workflow("trial").unwrap(), self.context())
            .await
    }
    fn log(&self) -> String {
        self.events.lock().unwrap().join(" ")
    }
}
impl Host for Test {
    type Snapshot = Snapshot;
    fn snapshot<'a>(&'a self, r: &'a RunContext) -> BoxFuture<'a, Option<Snapshot>> {
        self.git.snapshot(&r.cwd, &[])
    }
    fn violation(&self, b: &Snapshot, a: &Snapshot, id: &str, s: &[&str]) -> Option<String> {
        guard_violation(id, &changed_paths(b, a), s)
    }
    fn start(&self, _: &Node, k: &mut NodeRef) -> Result<Step, Error> {
        self.events.lock().unwrap().push(format!("+{}", k.path));
        Ok(Step {
            session: None,
            observer: None,
            env: StepEnv::plain(
                [
                    ("PATH".into(), std::env::var("PATH").unwrap()),
                    ("HOME".into(), self.dir.display().to_string()),
                    ("IS_SANDBOX".into(), "1".into()),
                ]
                .into(),
            ),
        })
    }
    fn finish(&self, _: &Node, key: &NodeRef, r: &NodeReport) -> Result<(), Error> {
        self.events.lock().unwrap().push(format!(
            "-{}:{}:{}",
            key.path,
            r.attempts.len(),
            r.failure.as_ref().map_or("ok", |f| f.kind.as_str())
        ));
        Ok(())
    }
    fn skip(&self, k: &NodeRef, c: &Value, _: Option<&NodeOutput>) -> Result<(), Error> {
        self.events.lock().unwrap().push(format!(
            "{}:{}:{}",
            k.path,
            c["kind"].as_str().unwrap(),
            c["origin"].as_str().unwrap_or("")
        ));
        Ok(())
    }
}

#[tokio::test]
async fn real_pack_shadows_off_skips_agent_but_runs_bun() {
    let t = Test::new();
    let pack = foundry_pack::load(std::env::var("FOUNDRY_TEST_PACK").unwrap()).unwrap();
    let mut run = t.context();
    run.inputs = Some([("shadows".into(), "off".into())].into());
    let c = Dag::new(&pack, &t.runner, &t)
        .run(pack.workflow("complexity").unwrap(), run)
        .await
        .unwrap();
    assert_eq!(c.outcome.as_deref(), Some("none"));
    assert_eq!(c.result.unwrap()["metrics"], json!([]));
    assert!(t.log().starts_with("at_triage:condition: +end"));
}

#[tokio::test]
async fn skips_propagate_but_a_success_opens_a_join() {
    let t = Test::new();
    let c = t
        .pass(
            r#"returns: joined
nodes:
  - { id: a, bash: echo ok }
  - { id: b, bash: exit 1, depends_on: [a], when: "$a.output == 'bad'" }
  - { id: c, bash: exit 1, depends_on: [b] }
  - { id: joined, bash: echo good, depends_on: [a,c], trigger_rule: none_failed_min_one_success }
"#,
        )
        .await
        .unwrap();
    assert_eq!(c.result, Some(json!("good")));
    assert!(t.log().contains("c:upstream_skipped:b"));
}
#[tokio::test]
async fn failure_crosses_skips_but_all_done_runs() {
    let t = Test::new();
    let e = t
        .pass(
            r#"nodes:
  - { id: a, bash: exit 1 }
  - { id: b, bash: echo ok }
  - { id: c, bash: echo never, depends_on: [a] }
  - { id: d, bash: echo never, depends_on: [c,b], trigger_rule: none_failed_min_one_success }
  - { id: end, bash: echo end, depends_on: [d], trigger_rule: all_done }
"#,
        )
        .await
        .unwrap_err();
    assert!(matches!(e,Error::Nodes{roots,..} if roots.len()==1));
    assert!(t.log().contains("d:upstream_failed:a +end"));
}
#[tokio::test]
async fn skipped_return_is_not_an_outcome() {
    let t = Test::new();
    let c = t
        .pass(
            r#"returns: { node: noresult, outcome: ok }
nodes:
  - { id: a, bash: echo ok }
  - id: noresult
    bash: exit 1
    depends_on: [a]
    when: "$a.output != 'ok'"
    output_format: { type: object, properties: { ok: { type: boolean } }, required: [ok] }
"#,
        )
        .await
        .unwrap();
    assert!(c.outcome.is_none() && c.result.is_none());
}
#[tokio::test]
async fn guard_fails_outside_retry_loop() {
    let t = Test::new();
    let e = t
        .pass(
            r#"nodes:
  - id: wrong
    bash: echo bad > changed
    mutates_checkout: false
    retry: { max_attempts: 2, delay_ms: 1, on_error: all }
"#,
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("output_contract"), "{e}");
    assert!(t.log().contains("-wrong:1:output_contract"));
}
#[tokio::test]
async fn mixed_layer_is_serialized() {
    let t = Test::new();
    t.pass(
        r#"nodes:
  - { id: check, bash: sleep 0.1, mutates_checkout: false }
  - { id: write, bash: touch file }
"#,
    )
    .await
    .unwrap();
    assert_eq!(t.log(), "+check -check:1:ok +write -write:1:ok");
}
#[tokio::test]
async fn guarded_peers_overlap() {
    let t = Test::new();
    t.pass(
        r#"nodes:
  - { id: one, bash: sleep 0.1, mutates_checkout: false }
  - { id: two, bash: sleep 0.1, mutates_checkout: false }
"#,
    )
    .await
    .unwrap();
    assert!(t.log().starts_with("+one +two"));
}
#[tokio::test]
async fn detached_stdio_does_not_leave_a_writer() {
    let t = Test::new();
    t.pass(
        r#"nodes:
  - id: background
    bash: |
      (sleep 0.25; touch leak) </dev/null >/dev/null 2>&1 &
      echo done
  - { id: next, depends_on: [background], bash: 'sleep 0.5; test ! -f leak' }
"#,
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn fan_out_keeps_order_duplicates_and_failure_markers() {
    let t = Test::new();
    let result = t
        .pass(
            r#"returns: many
nodes:
  - id: list
    bash: |
      echo '["a","bad","a"]'
  - id: many
    depends_on: [list]
    include: echo
    fan_out: { items: "$list.output", as: item, max_parallel: 2 }
"#,
        )
        .await
        .unwrap()
        .result
        .unwrap();
    assert_eq!(result[0], "a");
    assert_eq!(result[1]["foundry_failed"], true);
    assert_eq!(result[2], "a");
    assert!(t.log().contains("-1__say"));
}
#[tokio::test]
async fn resume_invalidates_stale_join() {
    let t = Test::new();
    let pack = t.pack(
        r#"returns: joined
nodes:
  - { id: saved, bash: exit 1 }
  - { id: fresh, bash: echo new }
  - { id: joined, bash: echo current, depends_on: [saved,fresh] }
"#,
    );
    let mut d = Dag::new(&pack, &t.runner, &t);
    d.prior.insert("saved".into(), NodeOutput::text("cached"));
    d.prior.insert("joined".into(), NodeOutput::text("old"));
    let c = d
        .run(pack.workflow("trial").unwrap(), t.context())
        .await
        .unwrap();
    assert_eq!(c.result, Some(json!("current")));
    assert!(t.log().contains("saved:prior_success"));
}
#[tokio::test]
async fn retries_after_the_initial_attempt() {
    let t = Test::new();
    let _ = t
        .pass(
            r#"nodes:
  - id: fail
    bash: exit 1
    retry: { max_attempts: 2, delay_ms: 1, on_error: all }
"#,
        )
        .await
        .unwrap_err();
    assert!(t.log().contains("-fail:3:"), "{}", t.log());
}

#[tokio::test]
async fn returns_normalizes_asks_and_boolean_but_keeps_original_result() {
    let t = Test::new();
    let c=t.pass(r#"returns:
  node: ask
  outcome: ok
  summary: why
  asks: decisions
  options:
    - { id: keep, does: Keep, cost: Time }
    - { id: drop, does: Drop, cost: Work }
nodes:
  - id: ask
    bash: |
      echo '{"ok":false,"why":"  wait  ","decisions":[{"question":"Decide?","context":"Two paths","recommendation":{"option":null,"why":"Tied"},"artifacts":[]}]}'
    output_format:
      type: object
      properties:
        ok: { type: boolean }
        why: { type: string }
      required: [ok,why]
"#).await.unwrap();
    assert_eq!(c.outcome.as_deref(), Some("failed"));
    assert_eq!(c.summary.as_deref(), Some("wait"));
    assert_eq!(c.asks[0]["no_recommendation"], "Tied");
    assert_eq!(c.asks[0]["options"][0]["id"], "keep");
    assert!(c.result.unwrap()["decisions"][0].get("options").is_none());
}
#[tokio::test]
async fn cancelled_pass_never_starts_a_node() {
    let t = Test::new();
    let pack = t.pack("nodes:\n  - { id: task, bash: echo ok }");
    let d = Dag::new(&pack, &t.runner, &t);
    d.cancel.cancel();
    assert!(matches!(
        d.run(pack.workflow("trial").unwrap(), t.context()).await,
        Err(Error::Cancelled)
    ));
    assert!(t.log().is_empty());
}
#[tokio::test]
async fn include_condition_guards_its_entry() {
    let t = Test::new();
    let c = t
        .pass(
            r#"returns: first
nodes:
  - { id: first, bash: echo ok }
  - id: wrap
    include: echo
    with: { item: bad }
    depends_on: [first]
    when: "$first.output != 'ok'"
"#,
        )
        .await
        .unwrap();
    assert_eq!(c.result, Some(json!("ok")));
    assert!(t.log().contains("wrap__say:condition"));
}
#[tokio::test]
async fn schema_retry_allows_two_repairs_with_a_fake_agent() {
    use std::os::unix::fs::PermissionsExt;
    let mut t = Test::new();
    let fake = t.dir.join("fake");
    fs::write(&fake,r#"#!/bin/sh
echo '{"type":"system","subtype":"init","session_id":"s1","model":"test"}'
echo x >> attempts
if test "$(wc -l < attempts)" -eq 3; then
  echo '{"type":"result","subtype":"success","result":"ok","session_id":"s1","structured_output":{"ok":true}}'
else
  echo '{"type":"result","subtype":"success","result":"bad","session_id":"s1","structured_output":{}}'
fi
"#).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    t.runner = Runner::local(RunnerConfig::new(fake));
    let c = t
        .pass(
            r#"returns: { node: turn, outcome: ok }
nodes:
  - id: turn
    prompt: Try
    retry: { max_attempts: 2, delay_ms: 1, on_error: schema_unmet }
    output_format: { type: object, properties: { ok: { type: boolean } }, required: [ok] }
"#,
        )
        .await
        .unwrap();
    assert_eq!(c.outcome.as_deref(), Some("succeeded"));
    assert!(t.log().contains("-turn:3:ok"));
}
