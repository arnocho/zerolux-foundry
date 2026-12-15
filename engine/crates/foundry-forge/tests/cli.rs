//! `forge <operation>` as a step calls it: arguments, the JSON on stdout, errors, exit codes
//! and what is recorded on the run.

mod common;

use std::sync::Mutex;

use common::{Bench, REPO, bench};
use foundry_forge::{
    CliHost, ForgeFuture, MergeFacts, MergeRecord, OperationAudit, RunRecorder, run_forge_cli,
};
use serde_json::{Value, json};

/// A run's journal, as the engine will provide it.
#[derive(Default)]
struct Journal {
    audits: Mutex<Vec<Value>>,
    changes: Mutex<Vec<String>>,
    merges: Mutex<Vec<MergeFacts>>,
    refuse_audit: bool,
}

impl RunRecorder for Journal {
    fn record_audit<'a>(
        &'a self,
        run_id: &'a str,
        audit: &'a OperationAudit,
    ) -> ForgeFuture<'a, Result<(), String>> {
        Box::pin(async move {
            assert_eq!(run_id, "run-1");
            if self.refuse_audit {
                return Err("the journal is closed".to_owned());
            }
            let audit = serde_json::to_value(audit).map_err(|error| error.to_string())?;
            self.audits
                .lock()
                .expect("no test panics with the lock")
                .push(audit);
            Ok(())
        })
    }

    fn record_change<'a>(
        &'a self,
        _run_id: &'a str,
        change: &'a str,
    ) -> ForgeFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.changes
                .lock()
                .expect("no test panics with the lock")
                .push(change.to_owned());
            Ok(())
        })
    }

    fn record_merge<'a>(
        &'a self,
        _run_id: &'a str,
        facts: &'a MergeFacts,
    ) -> ForgeFuture<'a, Result<MergeRecord, String>> {
        Box::pin(async move {
            let mut merges = self.merges.lock().expect("no test panics with the lock");
            merges.push(facts.clone());
            Ok(if merges.len() == 1 {
                MergeRecord::Recorded
            } else {
                MergeRecord::AlreadyRecorded
            })
        })
    }
}

struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout is JSON ({error}): {}", self.stdout))
    }
}

/// Run `foundry forge <args>` outside a run: no variable of the test process is read.
async fn forge(bench: &Bench, args: &[&str]) -> Ran {
    run(bench, args, &[], None).await
}

async fn run(bench: &Bench, args: &[&str], env: &[(&str, &str)], journal: Option<&Journal>) -> Ran {
    let forge = bench.fake.forge().expect("the HTTP client builds");
    let env: Vec<(String, String)> = env
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    let mut host = CliHost::new(forge.as_ref())
        .with_program("foundry")
        .with_env(move |name| {
            env.iter()
                .find(|(known, _)| known == name)
                .map(|(_, value)| value.clone())
        });
    if let Some(journal) = journal {
        host = host.with_recorder(journal);
    }
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = run_forge_cli(&args, &host, &mut stdout, &mut stderr).await;
    Ran {
        code,
        stdout: String::from_utf8(stdout).expect("stdout is text"),
        stderr: String::from_utf8(stderr).expect("stderr is text"),
    }
}

#[tokio::test]
async fn prints_the_answer_as_foundry_does() {
    let bench = bench().await;
    let number = bench
        .fake
        .issue(REPO, "octocat", "Crash on start", "It crashes.");
    let data = json!({ "ref": bench.item(number) }).to_string();

    let ran = forge(&bench, &["workitem.view", "--data", &data]).await;
    assert_eq!(ran.code, 0, "{}", ran.stdout);
    assert_eq!(ran.stderr, "");
    let answer = ran.json();
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["op"], "workitem.view");
    assert_eq!(answer["result"]["value"]["title"], "Crash on start");
    assert_eq!(answer["credentialSource"], "GH_TOKEN");
    assert_eq!(
        answer["operationId"].as_str().map(str::len),
        Some(36),
        "a UUID names the operation"
    );
    assert!(
        ran.stdout.starts_with("{\n  \"operationId\": \""),
        "{}",
        ran.stdout
    );
    assert!(
        ran.stdout.ends_with("\n}\n") && !ran.stdout.ends_with("\n\n"),
        "{}",
        ran.stdout
    );
    let at = |key: &str| {
        ran.stdout
            .find(key)
            .unwrap_or_else(|| panic!("{key} is printed"))
    };
    assert!(
        at("\"operationId\"") < at("\"ok\"")
            && at("\"ok\"") < at("\"result\"")
            && at("\"result\"") < at("\"credentialSource\"")
    );

    // The request can come from a file, and `--json` changes nothing.
    let file = std::env::temp_dir().join(format!("foundry-forge-cli-{}.json", std::process::id()));
    std::fs::write(&file, &data).expect("the temporary file is written");
    let from_file = forge(
        &bench,
        &[
            "workitem.view",
            "--data-file",
            &file.to_string_lossy(),
            "--json",
        ],
    )
    .await;
    let _ = std::fs::remove_file(&file);
    assert_eq!(from_file.code, 0);
    assert_eq!(from_file.json()["result"], answer["result"]);

    // `checks` is the short name of `checks.state`.
    let pull = bench.fake.pull(REPO, "octocat", "feature", "Change", "");
    let checks = forge(
        &bench,
        &[
            "checks",
            "--data",
            &json!({ "ref": bench.item(pull) }).to_string(),
        ],
    )
    .await;
    assert_eq!(checks.code, 0, "{}", checks.stdout);
    assert_eq!(checks.json()["result"]["op"], "checks.state");
    assert_eq!(checks.json()["result"]["value"]["summary"]["state"], "none");

    // `resolve` needs no token and no request data beyond the remote.
    let resolved = forge(
        &bench,
        &[
            "resolve",
            "--data",
            r#"{"remote":"git@github.com:acme/widgets.git"}"#,
        ],
    )
    .await;
    assert_eq!(resolved.code, 0);
    assert_eq!(
        resolved.json()["result"]["value"]["repo"],
        json!({ "host": "github.com", "path": REPO })
    );
}

#[tokio::test]
async fn fails_with_exit_one_and_an_error_the_step_can_read() {
    let bench = bench().await;
    let missing = forge(
        &bench,
        &[
            "workitem.view",
            "--data",
            &json!({ "ref": bench.item(99) }).to_string(),
        ],
    )
    .await;
    assert_eq!(missing.code, 1);
    let answer = missing.json();
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["kind"], "not_found");
    assert_eq!(answer["error"]["status"], 404);
    assert_eq!(
        answer["error"]["message"],
        format!("GitHub API request failed with HTTP 404 (workitem.view on github.com/{REPO}#99)")
    );
    assert_eq!(answer["credentialSource"], "GH_TOKEN");
    assert_eq!(
        answer.get("mutation"),
        None,
        "a read leaves no mutation evidence"
    );

    let invalid = |ran: &Ran| {
        assert_eq!(ran.code, 1, "{}", ran.stdout);
        let answer = ran.json();
        assert_eq!(answer["error"]["kind"], "invalid_request", "{}", ran.stdout);
        assert_eq!(answer.get("credentialSource"), None);
        answer["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let both = forge(
        &bench,
        &[
            "workitem.view",
            "--data",
            "{}",
            "--data-file",
            "/nonexistent",
        ],
    )
    .await;
    assert_eq!(
        invalid(&both),
        "Invalid forge request or configuration; see foundry forge --help"
    );
    let unreadable = forge(
        &bench,
        &["workitem.view", "--data-file", "/nonexistent/request.json"],
    )
    .await;
    assert_eq!(
        invalid(&unreadable),
        "Invalid forge request or configuration; see foundry forge --help"
    );
    let array = forge(&bench, &["workitem.view", "--data", "[]"]).await;
    assert_eq!(
        invalid(&array),
        "Invalid forge request or configuration; see foundry forge --help"
    );
    let syntax = forge(&bench, &["workitem.view", "--data", "{"]).await;
    assert_eq!(invalid(&syntax), "Invalid JSON input or configuration");
    let shape = forge(&bench, &["workitem.view", "--data", "{}"]).await;
    let message = invalid(&shape);
    assert!(
        message.starts_with("Invalid forge request or configuration: ref: "),
        "{message}"
    );
    assert!(message.ends_with("; see foundry forge --help"), "{message}");
    let nothing = forge(&bench, &[]).await;
    assert_eq!(
        invalid(&nothing),
        "Invalid forge request or configuration: op: Invalid input; see foundry forge --help"
    );
    invalid(&forge(&bench, &["no.such.operation"]).await);

    let unported = forge(&bench, &["repo.file", "--data", "{}"]).await;
    assert_eq!(unported.code, 1);
    assert_eq!(unported.json()["error"]["kind"], "unsupported_op");
    assert!(
        unported.json()["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("does not support repo.file"))
    );
    assert!(
        bench.fake.count("GET", "/issues/99") == 1,
        "only the first call reached GitHub"
    );
}

#[tokio::test]
async fn prints_help_and_refuses_unknown_options() {
    let bench = bench().await;
    let help = forge(&bench, &["--help"]).await;
    assert_eq!(help.code, 0);
    assert!(
        help.stdout.contains("forge resolve") && help.stdout.contains("--data <json>"),
        "{}",
        help.stdout
    );
    let one = forge(&bench, &["pr.merge", "--help"]).await;
    assert_eq!(one.code, 0);
    assert!(
        one.stdout.contains("forge pr.merge") && one.stdout.contains("conditions"),
        "{}",
        one.stdout
    );

    let unknown = forge(&bench, &["workitem.view", "--nope", "--json"]).await;
    assert_eq!(unknown.code, 1);
    let answer = unknown.json();
    assert_eq!(answer["ok"], false);
    assert!(
        answer["error"].as_str().is_some_and(
            |error| error.starts_with("Error parsing arguments: Unknown option '--nope'")
        ),
        "{}",
        unknown.stdout
    );
    let plain = forge(&bench, &["workitem.view", "--nope"]).await;
    assert_eq!(plain.code, 1);
    assert!(
        plain.stderr.contains("Unknown option '--nope'"),
        "{}",
        plain.stderr
    );
    assert!(bench.fake.requests().is_empty());
}

#[tokio::test]
async fn checks_what_a_step_will_need_before_it_starts() {
    let bench = bench().await;
    let passes = json!({ "repo": bench.repo, "operations": ["pr.view", "pr.merge", "workitem.comment.upsert"] }).to_string();
    let ran = forge(&bench, &["check", "--data", &passes]).await;
    assert_eq!(ran.code, 0, "{}", ran.stdout);
    let answer = ran.json();
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["op"], "check");
    assert_eq!(answer["result"]["value"]["host"], "github.com");
    assert_eq!(
        answer["result"]["value"]["plugin"],
        json!({ "name": "github", "version": "1" })
    );
    assert_eq!(
        answer["result"]["value"]["operations"],
        json!(["pr.view", "pr.merge", "workitem.comment.upsert"])
    );
    assert_eq!(answer["result"]["value"]["credentialSource"], "GH_TOKEN");
    assert_eq!(
        bench
            .fake
            .count("GET", "/pulls?head=acme%3Afoundry-forge-check"),
        1,
        "one read proves the access"
    );

    let unknown =
        json!({ "host": "github.com", "operations": ["pr.view", "pr.teleport"] }).to_string();
    let ran = forge(&bench, &["check", "--data", &unknown]).await;
    assert_eq!(ran.code, 1);
    let answer = ran.json();
    assert_eq!(answer["error"]["kind"], "unsupported_op");
    assert_eq!(
        answer["error"]["message"],
        "plugin github 1 does not support pr.teleport"
    );
    assert_eq!(answer["unsupported"], json!(["pr.teleport"]));

    let elsewhere = json!({ "host": "gitlab.example", "operations": ["pr.view"] }).to_string();
    let ran = forge(&bench, &["check", "--data", &elsewhere]).await;
    assert_eq!(ran.code, 1);
    assert_eq!(ran.json()["error"]["kind"], "no_plugin_for_host");
    assert_eq!(
        ran.json()["error"]["message"],
        "no forge plugin claims gitlab.example"
    );
}

#[tokio::test]
async fn records_the_operation_on_the_run_without_its_content() {
    let bench = bench().await;
    let number = bench
        .fake
        .issue(REPO, "octocat", "A private title", "A private body.");
    let data = json!({ "ref": bench.item(number) }).to_string();
    let journal = Journal::default();

    // Outside a run nothing is recorded.
    run(
        &bench,
        &["workitem.view", "--data", &data],
        &[],
        Some(&journal),
    )
    .await;
    assert!(journal.audits.lock().expect("lock").is_empty());

    let declared = [
        ("WORKFLOW_ID", "run-1"),
        ("FOUNDRY_FORGE_OPERATIONS", "workitem.view,pr.view"),
    ];
    let ran = run(
        &bench,
        &["workitem.view", "--data", &data],
        &declared,
        Some(&journal),
    )
    .await;
    assert_eq!(ran.code, 0);
    let audit = journal.audits.lock().expect("lock")[0].clone();
    assert_eq!(audit["operation"], "workitem.view");
    assert_eq!(audit["operationId"], ran.json()["operationId"]);
    assert_eq!(audit["retries"], 0);
    assert_eq!(audit.get("undeclared"), None);
    let text = audit.to_string();
    assert!(
        !text.contains("private"),
        "titles and bodies are recorded as a digest: {text}"
    );
    assert!(text.contains("\"digest\""), "{text}");

    // An operation the step did not declare runs today and is reported on the run.
    let undeclared = [
        ("WORKFLOW_ID", "run-1"),
        ("FOUNDRY_FORGE_OPERATIONS", "pr.view"),
    ];
    let ran = run(
        &bench,
        &["workitem.view", "--data", &data],
        &undeclared,
        Some(&journal),
    )
    .await;
    assert_eq!(ran.code, 0);
    assert_eq!(journal.audits.lock().expect("lock")[1]["undeclared"], true);

    // The operation ran but the run could not record it: exit 2, the answer still printed.
    let closed = Journal {
        refuse_audit: true,
        ..Journal::default()
    };
    let ran = run(
        &bench,
        &["workitem.view", "--data", &data],
        &declared,
        Some(&closed),
    )
    .await;
    assert_eq!(ran.code, 2);
    assert_eq!(ran.json()["ok"], true);
    assert!(
        ran.stderr
            .contains("completed but its run audit could not be persisted."),
        "{}",
        ran.stderr
    );
}

#[tokio::test]
async fn records_an_opened_and_a_merged_pull_request_on_the_item() {
    let bench = bench().await;
    let head = bench.fake.branch(REPO, "feature");
    let journal = Journal::default();
    let in_run = [("WORKFLOW_ID", "run-1")];
    let create = json!({
        "repo": bench.repo,
        "headRepo": bench.repo,
        "head": "feature",
        "headRevision": head,
        "base": "main",
        "title": "Add a widget",
        "body": "Closes #1",
        "draft": false,
    })
    .to_string();
    let opened = run(
        &bench,
        &["pr.create", "--data", &create],
        &in_run,
        Some(&journal),
    )
    .await;
    assert_eq!(opened.code, 0, "{}", opened.stdout);
    let answer = opened.json();
    let url = answer["result"]["value"]["pr"]["url"]
        .as_str()
        .expect("the answer links the pull request")
        .to_owned();
    let number = answer["result"]["value"]["pr"]["number"]
        .as_u64()
        .expect("the answer names the pull request");
    assert_eq!(*journal.changes.lock().expect("lock"), vec![url.clone()]);

    let merge =
        json!({ "ref": bench.item(number), "method": "squash", "conditions": { "head": head } })
            .to_string();
    let merged = run(
        &bench,
        &["pr.merge", "--data", &merge],
        &in_run,
        Some(&journal),
    )
    .await;
    assert_eq!(merged.code, 0, "{}", merged.stdout);
    let answer = merged.json();
    assert_eq!(answer["result"]["value"]["outcome"], "applied");
    assert_eq!(
        answer["itemRecord"],
        json!({ "recorded": true, "landing": "recorded" })
    );
    let commit = bench
        .fake
        .pull_json(REPO, number)
        .expect("the pull request exists")["merge_commit_sha"]
        .clone();
    {
        let merges = journal.merges.lock().expect("lock");
        assert_eq!(merges[0].change, url);
        assert_eq!(merges[0].commit.as_deref(), commit.as_str());
        assert_eq!(merges[0].branch, "main");
        assert!(merges[0].at.is_some());
    }

    // Asked again, the merge is found done and the item is not recorded twice.
    let again = run(
        &bench,
        &["pr.merge", "--data", &merge],
        &in_run,
        Some(&journal),
    )
    .await;
    assert_eq!(
        again.json()["itemRecord"],
        json!({ "recorded": false, "reason": "already_recorded" }),
        "{}",
        again.stdout
    );
    assert_eq!(bench.fake.count("PUT", "/merge"), 1);

    // A merge on conditions GitHub cannot enforce is refused before anything is sent.
    let other = bench.fake.pull(REPO, "octocat", "second", "Another", "");
    let strict = json!({ "ref": bench.item(other), "method": "squash", "conditions": { "head": bench.fake.head_of(REPO, other), "base": "0".repeat(40) } }).to_string();
    let refused = forge(&bench, &["pr.merge", "--data", &strict]).await;
    assert_eq!(refused.code, 1);
    assert_eq!(refused.json()["error"]["kind"], "unsupported_op");
    assert!(
        refused.json()["error"]["message"]
            .as_str()
            .is_some_and(|message| message
                .starts_with("Plugin does not enforce the requested merge conditions"))
    );
    assert_eq!(refused.json()["mutation"]["outcome"], "refused");
}
