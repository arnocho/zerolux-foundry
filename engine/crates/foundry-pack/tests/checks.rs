//! Each check of `foundry_pack::check` against a small pack that is sound until one line of it
//! is changed.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use foundry_pack::{Finding, Severity, check, load};

const FILES: [(&str, &str); 8] = [
    (
        "foundry-plugin.json",
        r#"{"schemaVersion":1,"kind":"workflow-pack","name":"mini","owner":"acme","description":"A small pack.",
"entrypoints":{"make":"make/make.yaml","check":"check/check.yaml","note":"note/note.yaml"}}"#,
    ),
    (
        ".pack/pack.yaml",
        r#"inputs:
  policy: { description: A document., file: true, default: "" }
bindings:
  make:
    workflow: make
    resource: make
    overlap: queue
    item: { field: key }
  check-after-make:
    workflow: check
    resource: check
    overlap: queue
    run_ended: { workflow: make, outcome: built }
    inputs:
      change: { result: /change }
  make-after-check:
    workflow: make
    resource: make
    overlap: queue
    limit: { starts: 2 }
    run_ended: { workflow: check, outcome: return }
"#,
    ),
    (
        "make/make.yaml",
        r#"name: make
description: Builds the change.
inputs:
  item: { default: "" }
returns: { node: build, outcome: outcome }
nodes:
  - id: base
    bash: git rev-parse HEAD
  - id: build
    command: build
    depends_on: [base]
    output_format:
      type: object
      properties:
        outcome: { type: string, enum: [built, stop] }
        change: { type: string }
      required: [outcome, change]
"#,
    ),
    (
        "make/commands/build.md",
        "Build $INPUTS.item on top of $base.output, following $INPUTS.policy.\n",
    ),
    (
        "check/check.yaml",
        r#"name: check
description: Checks the change.
inputs:
  change: { required: true }
returns: { node: verdict, outcome: outcome }
nodes:
  - id: read
    include: note
    with: { change: $INPUTS.change }
  - id: verdict
    script: verdict
    runtime: bun
    depends_on: [read]
    when: "$read.output.ok == 'yes'"
    output_format:
      type: object
      properties:
        outcome: { type: string, enum: [approve, return] }
      required: [outcome]
"#,
    ),
    (
        "check/scripts/verdict.ts",
        "console.log(JSON.stringify({ outcome: 'approve' }));\n",
    ),
    (
        "note/note.yaml",
        r#"name: note
description: Reads the change.
inputs:
  change: {}
nodes:
  - id: read
    prompt: "Read $INPUTS.change."
    output_format:
      type: object
      properties:
        ok: { type: string }
      required: [ok]
"#,
    ),
    ("how-it-works.md", "---\nexit: check\n---\n\n# Mini\n"),
];

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// Writes the small pack with one text replaced in one file, and returns its folder.
fn mini(change: Option<(&str, &str, &str)>) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "foundry-pack-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    for (file, text) in FILES {
        let text = match change {
            Some((changed, from, to)) if changed == file => {
                assert!(text.contains(from), "{file} holds {from:?}");
                text.replace(from, to)
            }
            _ => text.to_string(),
        };
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().expect("a file has a folder"))
            .expect("the folder is created");
        std::fs::write(path, text).expect("the file is written");
    }
    dir
}

fn findings(change: (&str, &str, &str)) -> Vec<Finding> {
    let dir = mini(Some(change));
    let pack = load(&dir).expect("the changed pack still loads");
    let _ = std::fs::remove_dir_all(dir);
    check(&pack)
}

fn assert_finding(change: (&str, &str, &str), severity: Severity, code: &str, says: &str) {
    let found = findings(change);
    assert!(
        found
            .iter()
            .any(|f| f.severity == severity && f.code == code && f.message.contains(says)),
        "expected {code} saying {says:?}, found {found:#?}"
    );
}

#[test]
fn the_small_pack_is_sound() {
    let dir = mini(None);
    let pack = load(&dir).expect("the pack loads");
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(check(&pack), Vec::new());
    let ids: Vec<&str> = pack
        .workflow("check")
        .map(|w| w.nodes.iter().map(|n| n.id.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(ids, ["read__read", "verdict"]);
    let verdict = pack
        .workflow("check")
        .and_then(|w| w.node("verdict"))
        .expect("verdict is a node");
    assert_eq!(verdict.depends_on, ["read__read"]);
    assert_eq!(
        verdict.when.as_deref(),
        Some("$read__read.output.ok == 'yes'")
    );
    assert_eq!(
        pack.workflow("make").map(|w| w.file_setting_reads.clone()),
        Some(vec!["policy".to_string()])
    );
}

#[test]
fn a_binding_must_name_workflows_the_pack_has() {
    let pack_file = ".pack/pack.yaml";
    assert_finding(
        (pack_file, "workflow: check\n", "workflow: chek\n"),
        Severity::Error,
        "unknown-workflow",
        "starts workflow 'chek'",
    );
    assert_finding(
        (
            pack_file,
            "{ workflow: make, outcome: built }",
            "{ workflow: mak, outcome: built }",
        ),
        Severity::Error,
        "unknown-workflow",
        "is triggered by workflow 'mak'",
    );
    assert_finding(
        (
            pack_file,
            "limit: { starts: 2 }",
            "limit: { starts: 2, reset_on: gone }",
        ),
        Severity::Error,
        "unknown-workflow",
        "resets its limit on workflow 'gone'",
    );
}

#[test]
fn a_trigger_must_name_an_outcome_its_source_returns() {
    assert_finding(
        (".pack/pack.yaml", "outcome: built }", "outcome: done }"),
        Severity::Error,
        "unknown-outcome",
        "waits for outcome 'done' of 'make', which it cannot return (it returns: built, stop)",
    );
}

#[test]
fn inputs_must_be_declared_and_required_ones_provided() {
    let pack_file = ".pack/pack.yaml";
    assert_finding(
        (
            pack_file,
            "change: { result: /change }",
            "chnge: { result: /change }",
        ),
        Severity::Error,
        "undeclared-input",
        "maps input 'chnge', which workflow 'check' does not declare",
    );
    assert_finding(
        (
            pack_file,
            "    inputs:\n      change: { result: /change }\n",
            "",
        ),
        Severity::Error,
        "missing-input",
        "starts 'check' without its required input 'change'",
    );
}

#[test]
fn a_dag_must_be_sound() {
    assert_finding(
        ("make/make.yaml", "depends_on: [base]", "depends_on: [bse]"),
        Severity::Error,
        "unknown-dependency",
        "Node 'build' depends_on unknown node 'bse'",
    );
    assert_finding(
        (
            "make/make.yaml",
            "bash: git rev-parse HEAD\n",
            "bash: git rev-parse HEAD\n    depends_on: [build]\n",
        ),
        Severity::Error,
        "cycle",
        "Cycle detected among nodes: base, build",
    );
}

#[test]
fn commands_and_scripts_must_exist() {
    assert_finding(
        ("make/make.yaml", "command: build", "command: bild"),
        Severity::Error,
        "missing-file",
        "command 'bild' was not found at make/commands/bild.md",
    );
    assert_finding(
        ("check/check.yaml", "script: verdict", "script: verdct"),
        Severity::Error,
        "missing-file",
        "Named script 'verdct' was not found",
    );
}

#[test]
fn schemas_and_expressions_must_be_valid() {
    assert_finding(
        (
            "make/make.yaml",
            "change: { type: string }",
            "change: { type: strng }",
        ),
        Severity::Error,
        "invalid-schema",
        "Node 'build' declares an output_format that cannot be compiled",
    );
    assert_finding(
        (
            "check/check.yaml",
            "$read.output.ok == 'yes'",
            "$read.output.ok is yes",
        ),
        Severity::Error,
        "expression",
        "unsupported condition syntax",
    );
    assert_finding(
        (
            "check/check.yaml",
            "$read.output.ok == 'yes'",
            "$read.output.okay == 'yes'",
        ),
        Severity::Error,
        "workflow",
        "okay",
    );
    assert_finding(
        ("make/commands/build.md", "$base.output", "$bass.output"),
        Severity::Error,
        "workflow",
        "references unknown node '$bass.output'",
    );
}

#[test]
fn a_loop_without_a_limit_is_reported() {
    let pack_file = ".pack/pack.yaml";
    assert_finding(
        (pack_file, "    limit: { starts: 2 }\n", ""),
        Severity::Warning,
        "unbounded-loop",
        "stages make, check",
    );
    // A limit that a stage of the loop itself refills bounds nothing.
    assert_finding(
        (
            pack_file,
            "limit: { starts: 2 }",
            "limit: { starts: 2, reset_on: check }",
        ),
        Severity::Warning,
        "unbounded-loop",
        "make-after-check",
    );
    assert_eq!(
        findings((
            pack_file,
            "limit: { starts: 2 }",
            "limit: { starts: 2, reset_on: note }"
        )),
        Vec::new()
    );
}

#[test]
fn a_load_error_names_the_file_and_the_key() {
    let dir = mini(Some((
        ".pack/pack.yaml",
        "overlap: queue\n    item:",
        "overlap: sometimes\n    item:",
    )));
    let error = load(&dir).expect_err("an unknown overlap is refused");
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(error.file, PathBuf::from(".pack/pack.yaml"));
    assert_eq!(error.key.as_deref(), Some("bindings.make.overlap"));
    let dir = mini(Some((
        "make/make.yaml",
        "    bash: git rev-parse HEAD\n",
        "    bash: git rev-parse HEAD\n    loop: { until: DONE }\n",
    )));
    let error = load(&dir).expect_err("a node kind this engine does not run is refused");
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(
        (error.file, error.key.as_deref()),
        (PathBuf::from("make/make.yaml"), Some("nodes.base.loop"))
    );
}
