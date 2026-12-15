//! Exercise the built binary, including the invocation forms of script-api/src/module.ts.
use foundry_store as db;
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf, process::Command};
struct Test {
    root: PathBuf,
    repo: PathBuf,
}
impl Drop for Test {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Test {
    fn new() -> Self {
        let root = env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let repo = root.join("sample");
        fs::create_dir_all(&repo).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
        Self { root, repo }
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_foundry"));
        let pack = PathBuf::from(env::var("FOUNDRY_TEST_PACK").unwrap());
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        c.env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("HOME", &self.root)
            .env("FOUNDRY_HOME", &self.root)
            .env("FOUNDRY_PACKS", pack.parent().unwrap())
            .env("FOUNDRY_CONFIG", base.join("config"))
            .env("FOUNDRY_PROGRAMS", base.join("programs"))
            .current_dir(&self.repo);
        c
    }
    fn run(&self, args: &[&str]) -> Value {
        self.exec(args, None)
    }
    fn exec(&self, args: &[&str], caller: Option<&str>) -> Value {
        let mut cmd = self.cmd();
        if let Some(id) = caller {
            cmd.env("WORKFLOW_ID", id).env(
                "FOUNDRY_NODE_EXECUTION",
                json!({"runId":id,"path":"read"}).to_string(),
            );
        }
        let output = cmd.args(args).arg("--json").output().unwrap();
        assert!(
            output.status.success(),
            "{:?} {} {}",
            args,
            String::from_utf8_lossy(&output.stdout)
                .chars()
                .take(200)
                .collect::<String>(),
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(200)
                .collect::<String>()
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn project(&self) -> Value {
        self.run(&["project", "add", self.repo.to_str().unwrap()])
    }
    fn start(&self) -> String {
        self.project();
        self.run(&["item", "start", "issue-7", "--workflow", "triage"])["id"]
            .as_str()
            .unwrap()
            .into()
    }
    fn store(&self) -> db::Store {
        db::Store::open(self.root.join("foundry.db")).unwrap()
    }
}
#[test]
fn pack_and_forge_help_are_independent_of_a_store() {
    let t = Test::new();
    let folder = env::var("FOUNDRY_TEST_PACK").unwrap();
    assert_eq!(t.run(&["pack", "check", &folder])["ok"], true);
    let output = t.cmd().args(["forge", "--help"]).output().unwrap();
    assert!(output.status.success());
    assert!(!t.root.join("foundry.db").exists())
}
#[test]
fn registration_and_project_check() {
    let t = Test::new();
    assert_eq!(t.project()["created"], true);
    assert_eq!(t.project()["created"], false);
    assert_eq!(t.run(&["project", "list"])[0]["name"], "sample");
    assert_eq!(t.run(&["project", "check", "sample"])["ok"], true);
    assert_eq!(t.run(&["identity", "check"])["identities"], json!([]));
}
#[test]
fn holding_before_a_start_is_durable() {
    let t = Test::new();
    t.project();
    let hold = t.run(&["hold", "set", "--item", "issue-7", "--reason", "testing"]);
    assert_eq!(t.run(&["item", "start", "issue-7"])["status"], "held");
    assert_eq!(t.run(&["status"])["holds"][0]["id"], hold["id"]);
    assert_eq!(
        t.run(&["hold", "lift", hold["id"].as_str().unwrap()])["released"],
        1
    );
    assert_eq!(t.run(&["hold", "list"])["held"], json!([]))
}
#[test]
fn reports_and_journal_backup() {
    let t = Test::new();
    let id = t.start();
    assert_eq!(t.run(&["run", "show", &id])["run"]["id"], id);
    assert_eq!(t.run(&["run", "cancel", &id])["run"]["status"], "cancelled");
    assert_eq!(t.run(&["item", "end", "issue-7"])["kind"], "ended");
    assert_eq!(
        t.run(&["metrics", "--project", "sample", "--compare", "2020-01-01"])["stages"][0]["after"]
            ["runs"],
        1
    );
    assert!(t.run(&["quality", "--offline"])["gate"].is_object());
    let saved = t.run(&["backup"]);
    assert!(saved["events"].as_i64().unwrap() > 0);
    let copy = db::Store::open(saved["backup"].as_str().unwrap()).unwrap();
    assert!(copy.reader().unwrap().run(&id).unwrap().is_some())
}
#[test]
fn script_calls_use_the_calling_item() {
    let t = Test::new();
    let id = t.start();
    let copy = id.clone();
    let store = t.store();
    store
        .transact(move |tx| tx.claim_run(&copy, json!({})))
        .unwrap();
    let call = |args: &[&str]| t.exec(args, Some(&id));
    assert_eq!(
        call(&["workflow", "runs", "--item-of", &id])["item"]["key"],
        "issue-7"
    );
    assert_eq!(
        call(&["workflow", "landing", "--item-of", &id, "--branch", "next"])["branch"],
        "next"
    );
    assert_eq!(
        call(&[
            "workflow",
            "link",
            "--item-of",
            &id,
            "--kind",
            "depends_on",
            "--to",
            "issue-8"
        ])["created"],
        true
    );
    assert_eq!(
        call(&[
            "workflow",
            "change",
            "--item-of",
            &id,
            "--change",
            "https://github.com/acme/app/pull/7"
        ])["fromRun"]["runId"],
        id
    );
    let notice = call(&[
        "workflow",
        "notice",
        "--json",
        "--label",
        "phase=test",
        "--",
        "Ready",
    ]);
    assert_eq!(notice["count"], 1);
    {
        use std::{io::Write, process::Stdio};
        let mut cmd = t.cmd();
        let mut child = cmd
            .env("WORKFLOW_ID", &id)
            .env(
                "FOUNDRY_NODE_EXECUTION",
                json!({"runId":id,"path":"read"}).to_string(),
            )
            .env("GH_TOKEN", "synthetic-private-value")
            .args(["workflow", "notice", "--json", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(
                br#"["notice synthetic-private-value",[["value","synthetic-private-value"]]]"#,
            )
            .unwrap();
        assert!(child.wait_with_output().unwrap().status.success());
        let rows = store
            .reader()
            .unwrap()
            .run_events_of(&id, &["workflow_notice"])
            .unwrap();
        assert_eq!(rows[1].data["text"], "notice [REDACTED]");
        assert_eq!(rows[1].data["labels"]["value"], "[REDACTED]");
    }
    assert_eq!(call(&["workflow", "get", &id, "--verbose"])["id"], id);
    assert_eq!(
        call(&["workflow", "items", "--json", "--limit", "1"])["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    )
}
#[test]
fn ask_answer_and_duplicate() {
    let t = Test::new();
    let id = t.start();
    let store = t.store();
    let ask=store.transact(move|tx|{
        tx.claim_run(&id,json!({}))?;
        let mut end=db::RunEnd::new(db::RunStatus::Completed);
        end.outcome=Some("ask".into());tx.end_run(&id,end)?;
        let q=serde_json::from_value(json!({"question":"Choose","context":"Decide","options":[{"id":"build","does":"Implement","cost":"Work"}],"recommendation":null,"artifacts":[]}))?;
        Ok(tx.open_asks_for_run(&id,vec![q])?[0].attention_ref())
    }).unwrap();
    assert_eq!(t.run(&["ask", "list"])["items"][0]["ref"], ask);
    for changed in [false, true] {
        assert_eq!(
            t.run(&["ask", "answer", &ask, "build", "--text", "ok"])["unchanged"],
            changed
        )
    }
}

#[test]
fn alias_names_the_same_forge_operations() {
    let t = Test::new();
    let alias = t.root.join("foundry");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_foundry"), &alias).unwrap();
    let output = Command::new(alias)
        .env_clear()
        .args(["forge", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("foundry forge"));
}
#[test]
fn serves_loopback_health_and_rejects_a_second_owner() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpStream,
        process::Stdio,
        time::Duration,
    };
    let t = Test::new();
    let args = ["serve", "--offline", "--listen", "127.0.0.1:0", "--json"];
    let mut child = t.cmd().args(args).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let value: Value = serde_json::from_str(&line).unwrap();
    let addr = value["listening"].as_str().unwrap();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET /api/health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let out = t.cmd().args(args).output().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(reply.contains("\"status\":\"ok\""));
    assert!(!out.status.success());
}
#[test]
fn retention_only_retires_older_foundry_copies() {
    let t = Test::new();
    t.project();
    let dir = t.root.join("backups");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("operator.db"), "keep").unwrap();
    for _ in 0..15 {
        fs::write(dir.join(format!("{}.db", uuid::Uuid::new_v4())), b"old").unwrap();
    }
    let newest = t.run(&["backup"]);
    assert!(std::path::Path::new(newest["backup"].as_str().unwrap()).is_file());
    assert_eq!(fs::read_to_string(dir.join("operator.db")).unwrap(), "keep");
    assert_eq!(
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|s| s == "db"))
            .count(),
        15
    );
}
#[test]
fn public_defaults_disable_polling_until_an_owner_is_set() {
    let t = Test::new();
    t.project();
    assert_eq!(
        t.run(&["project", "check", "sample"])["ownersConfigured"],
        false
    );
    let response = t
        .cmd()
        .env("FOUNDRY_OWNERS", " , maintainer, other ")
        .args(["project", "check", "sample", "--json"])
        .output()
        .unwrap();
    assert!(response.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&response.stdout).unwrap()["ownersConfigured"],
        true
    );
}

#[test]
fn offline_archive_reports_a_missing_successor_and_never_queues_work() {
    let t = Test::new();
    let source = t.root.join("archive.db");
    let connection = rusqlite::Connection::open(&source).unwrap();
    connection.execute_batch("
CREATE TABLE remote_agent_codebases(id,name,repository_url,default_cwd,default_branch,created_at,updated_at);
CREATE TABLE remote_agent_items(id,project_key,key,created_at,title);
CREATE TABLE remote_agent_workflow_runs(id,codebase_id,workflow_name,status,outcome,metadata,parent_run_id,started_at,completed_at,last_activity_at,working_path,checkout_baseline,item_id,completed_outcome);
CREATE TABLE remote_agent_workflow_events(id,workflow_run_id,event_order,event_type,step_index,step_name,data,created_at);
INSERT INTO remote_agent_codebases VALUES ('p','acme/app',NULL,'/absent','main',NULL,NULL);
INSERT INTO remote_agent_items VALUES ('i','acme/app','issue-5','2026-03-01 01:00:00','Example');
INSERT INTO remote_agent_workflow_runs VALUES ('r','p','zerolux/software:order','completed','ready','{}',NULL,'2026-03-01 01:00:00','2026-03-01 01:01:00','2026-03-01 01:01:00',NULL,NULL,'i','ready');
").unwrap();
    drop(connection);
    let output = t
        .cmd()
        .args(["replay", source.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let v: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(v["dispatch"]["differences"]["order"], 1, "{v}");
    assert_eq!(v["dispatch"]["predictedStarts"], 1);
    assert_eq!(v["dispatch"]["recordedStarts"], 0);
    let forge = t
        .cmd()
        .args(["forge", "resolve", "--json"])
        .output()
        .unwrap();
    assert!(!forge.status.success());
    assert!(String::from_utf8_lossy(&forge.stdout).contains("imported history"));
    assert_eq!(t.run(&["status"])["runs"], json!([]));
    assert!(
        !t.cmd()
            .args(["item", "start", "issue-6"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !t.cmd()
            .args(["replay", source.to_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn cli_uses_the_locked_service_limit_and_ignores_stale_values() {
    let t = Test::new();
    t.project();
    let path = t.root.join("service.lock");
    let lock = fs::File::create(path).unwrap();
    lock.lock().unwrap();
    serde_json::to_writer(&lock, &1).unwrap();
    assert_eq!(t.run(&["item", "start", "one"])["status"], "started");
    assert_eq!(t.run(&["item", "start", "two"])["status"], "queued");
    drop(lock);
    assert_eq!(
        t.run(&["item", "start", "three", "--workflow", "plan"])["status"],
        "started"
    );
}
