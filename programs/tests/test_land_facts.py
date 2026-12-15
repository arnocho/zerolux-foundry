"""Offline cases for scripts/land-facts.py: a database in a temporary file, and GitHub answered from a table. Run: python3 -I tests/test_land_facts.py scripts/land-facts.py"""
import importlib.util, io, json, os, re, sqlite3, sys, tempfile, contextlib

spec = importlib.util.spec_from_file_location("lf", sys.argv[1]); lf = importlib.util.module_from_spec(spec); spec.loader.exec_module(lf)
lf.time.sleep = lambda seconds: None
PACK = "zerolux/software"
REPO, PULL = "o/r", "https://github.com/o/r/pull/7"
A, B, MAIN0 = "a" * 40, "b" * 40, "0" * 40
FAILED = []


def check(name, got, want):
    if got != want:
        FAILED.append(name)
        print(f"FAIL {name}: got {got!r}, want {want!r}")
    else:
        print(f"ok   {name}")


def database(runs, landing="main", changes=(PULL,), gate_status="running"):
    """One item: its finished runs as (stage, outcome, commit[, checkout status]), then its gate run."""
    path = os.path.join(tempfile.mkdtemp(), "foundry.db")
    db = sqlite3.connect(path)
    db.execute("create table runs (id, item_id, workflow, status, outcome, started_at, completed_at, checkout)")
    db.execute("create table items (id, project_key, key)")
    db.execute("create table item_changes (item_id, change, recorded_at)")
    db.execute("create table item_landings (item_id, branch, recorded_at)")
    db.execute("insert into items values ('item', 'o/r', 'issue-3')")
    db.execute("insert into items values ('other-item', 'o/r', 'issue-9')")
    for index, change in enumerate(changes):
        db.execute("insert into item_changes values ('item', ?, ?)", (change, f"2026-01-01T00:0{index}:00Z"))
    db.execute("insert into item_changes values ('other-item', 'https://github.com/o/r/pull/99', '2026-01-01T00:00:00Z')")
    if landing:
        db.execute("insert into item_landings values ('item', ?, '2026-01-01T00:00:00Z')", (landing,))
    minute = 0
    for stage, outcome, commit, *more in runs:
        minute += 1
        base = {"kind": "git", "commit": commit, "worktree": {"status": more[0] if more else "clean"}}
        db.execute("insert into runs values (?, 'item', ?, 'completed', ?, ?, ?, ?)",
                   (f"run-{minute}", f"{PACK}:{stage}", outcome, f"2026-01-01 10:{minute:02d}:00", f"2026-01-01 10:{minute:02d}:30", json.dumps(base)))
    db.execute("insert into runs values ('gate', 'item', ?, ?, null, ?, null, ?)",
               (f"{PACK}:landgate", gate_status, f"2026-01-01 10:{minute + 1:02d}:00", json.dumps({"commit": runs[-1][2] if runs else ""})))
    db.execute("insert into runs values ('other', 'item', ?, 'running', null, '2026-01-01 09:00:00', null, '{}')", (f"{PACK}:plan",))
    db.commit(); db.close()
    return path


def entry(name, added=(), removed=(), status="modified", **more):
    patch = "@@ -1 +1 @@\n" + "\n".join(["-" + line for line in removed] + ["+" + line for line in added])
    return {"filename": name, "status": status, "additions": len(added), "deletions": len(removed),
            "changes": len(added) + len(removed), "patch": patch, "sha": "blob-" + name, **more}


CHANGE = [entry("src/a.ts", added=["let a = 1;"]), entry("src/a.test.ts", added=["it('a', () => {});"])]


def host(head=A, files=None, checks=("success",), state="clean", mergeable=True, base="main", draft=False, pull_state="open",
         statuses=(), flows=("completed",), fail=(), counts=None, mergeable_after=None, files_key=True, tf_check=False):
    """GitHub's answers, from a table. Returns the list of what was asked."""
    counts = counts or {}
    reads = {"pull": 0}
    pull = lambda: {"state": pull_state, "draft": draft, "mergeable_state": state, "head": {"sha": head}, "base": {"ref": base},
                    "mergeable": mergeable if mergeable_after is None or reads["pull"] <= mergeable_after else True}
    table = {
        f"repos/{REPO}": {"default_branch": "main"},
        f"repos/{REPO}/commits/{head}/check-runs?per_page=100": {
            "total_count": counts.get("checks", len(checks)),
            "check_runs": [{"name": "foundry/terraform" if tf_check and i == 0 else f"check{i}", "status": "in_progress" if c == "running" else "completed",
                            "conclusion": None if c == "running" else c} for i, c in enumerate(checks)]},
        f"repos/{REPO}/commits/{head}/status?per_page=100": {"total_count": counts.get("statuses", len(statuses)),
                                                            "statuses": [{"context": "legacy", "state": s} for s in statuses]},
        f"repos/{REPO}/actions/runs?head_sha={head}&per_page=100": {"total_count": counts.get("flows", len(flows)),
                                                                   "workflow_runs": [{"name": "CI", "status": s} for s in flows]},
        f"repos/{REPO}/compare/main...{head}": {"files": CHANGE if files is None else files} if files_key else {"commits": []},
    }
    asked = []

    def answer(path):
        asked.append(path)
        if any(part in path for part in fail):
            raise lf.Unreadable(f"GitHub did not answer for {path}")
        if path == f"repos/{REPO}/pulls/7":
            reads["pull"] += 1
            return pull()
        if path not in table:
            raise lf.Unreadable(f"GitHub did not answer for {path}")
        return table[path]
    lf.gh = answer
    return asked


def settle(runs, arguments=("--run", "gate"), **more):
    lf.DB = database(runs, **{k: more.pop(k) for k in ("landing", "changes", "gate_status") if k in more})
    lf.AUDIT = tempfile.mkdtemp()
    host(**more)
    out = io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
        code = lf.main(list(arguments))
    return code, (json.loads(out.getvalue()) if out.getvalue().strip() else {})


def verdicts(result):
    return {name: line["verdict"] for name, line in result["lines"].items()}


def word(line, runs=None, **more):
    return verdicts(settle(BUILT if runs is None else runs, **more)[1])[line]


def exits(arguments):
    """The exit code, or the refusal's words when the program refuses to answer."""
    try:
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return lf.main(arguments)
    except SystemExit as stop:
        return str(stop.code)


BUILT = [("plan", "planned", MAIN0), ("stage-build", "built", MAIN0), ("stage-check", "approve", A), ("stage-host", "ready", A)]
CLEAN = {"Checks.": "holds", "It merges.": "holds", "Not going round.": "holds", "Size and reach.": "yours", "Tests.": "yours", "Protected paths.": "yours"}
check("Foundry checkout with nested baseline", lf.baseline(json.dumps({"baseline": {"commit": A, "worktree": {"status": "clean"}}})), (A, True))
SOURCE = open(sys.argv[1]).read()

for name in ["main.tf", "vars.tfvars.json", "old.hcl"]:
    tf = [entry("renamed.txt", previous_filename=name)]
    check("renaming " + name + " requires plan evidence", verdicts(settle(BUILT, files=tf)[1])["Checks."], "unknown")
    check("passing plan for " + name, verdicts(settle(BUILT, files=tf, tf_check=True)[1])["Checks."], "holds")
check("skipped plan is no review", verdicts(settle(BUILT, files=[entry("main.tf")], checks=("skipped", "success"), tf_check=True)[1])["Checks."], "unknown")
check("Terraform state is protected", verdicts(settle(BUILT, files=[entry("prod.tfstate")])[1])["Protected paths."], "fails")

# 1. The plain case: the head is the approved commit, green, no conflict, small.
code, result = settle(BUILT)
check("plain: exit code", code, 0)
check("plain: every line", verdicts(result), CLEAN)
check("plain: the facts", (result["facts"]["head"], result["facts"]["approved"], result["facts"]["landing"], result["facts"]["lines_outside_tests"]), (A, A, "main", 1))
check("plain: the item, the run and the change", (result["item"], result["project"], result["run"], result["change"]), ("issue-3", "o/r", "gate", PULL))
check("plain: it says whom it answers and that it was kept", (result["answer_for"], result["kept"]), ("the land gate's run gate", True))
check("plain: kept for the audit", json.load(open(os.path.join(lf.AUDIT, "gate.json")))["lines"], result["lines"])

# 2. Checks: the head must be exactly the commit the newest check round approved.
code, result = settle(BUILT, head=B)
check("a head the checks did not read fails, even when the change is the same", result["lines"]["Checks."]["verdict"], "fails")
check("and the line names both commits", all(part in result["lines"]["Checks."]["why"] for part in (A[:7], B[:7], "no check round read")), True)
check("the program compares no two commits", [path for path in host() or [] if "compare" in path and A in path and B in path], [])
reread = BUILT + [("landgate", "land", A), ("land", "behind", A), ("stage-build", "built_for_land", A), ("catchup", "changed", B),
                  ("stage-check", "approve", B), ("stage-host", "ready", B)]
code, result = settle(reread, head=B)
check("a rewrite the checks read again holds", (result["lines"]["Checks."]["verdict"], result["facts"]["approved"]), ("holds", B))
returned = reread[:-2] + [("stage-check", "return", B)]
code, result = settle(returned, head=A)
check("the newest check round returned: the older approval does not count", result["lines"]["Checks."]["verdict"], "fails")
check("and the line says so", "ended ?return?" in result["lines"]["Checks."]["why"] or "ended `return`" in result["lines"]["Checks."]["why"], True)
check("no check round at all fails", word("Checks.", [("plan", "planned", MAIN0), ("stage-build", "built", A)]), "fails")
check("an inspect round is not a check round", word("Checks.", [("plan", "planned", MAIN0), ("inspect", "approve", A)]), "fails")
check("the approving round read a checkout that was not clean: unknown",
      word("Checks.", [("plan", "planned", MAIN0), ("stage-check", "approve", A, "dirty")]), "unknown")
check("the approving round recorded no commit: unknown", word("Checks.", [("plan", "planned", MAIN0), ("stage-check", "approve", "")], head=A), "unknown")
lf.DB = database(BUILT)
db = sqlite3.connect(lf.DB)
db.execute("update runs set completed_at = '2026-01-01T10:59:00.000Z' where id = 'run-1'")
db.execute("insert into runs values ('late', 'item', ?, 'completed', 'return', '2026-01-01 10:40:00', '2026-01-01 10:40:30', ?)",
           (f"{PACK}:stage-check", json.dumps({"commit": A, "worktree": {"status": "clean"}})))
db.commit(); db.close()
host()
order = [run["stage"] for run in lf.read_runs(sqlite3.connect(lf.DB), "item")]
check("runs are put in order whatever the shape of their time stamps", (order[-1], order[-2]), ("plan", "stage-check"))

# 3. Checks: the project checks at the head.
for label, more, want in (
        ("no check ran", {"checks": ()}, "fails"), ("one failed", {"checks": ("success", "failure")}, "fails"),
        ("one cancelled", {"checks": ("cancelled",)}, "fails"), ("one timed out", {"checks": ("timed_out",)}, "fails"),
        ("one still runs", {"checks": ("success", "running")}, "unknown"),
        ("every check was skipped: none ran", {"checks": ("skipped", "neutral")}, "fails"),
        ("skipped beside one that passed", {"checks": ("skipped", "neutral", "success")}, "holds"),
        ("an older status passed", {"checks": (), "statuses": ("success",)}, "holds"), ("an older status failed", {"statuses": ("failure",)}, "fails"),
        ("an older status is pending", {"statuses": ("pending",)}, "unknown"),
        ("more checks than the program reads", {"counts": {"checks": 150}}, "unknown"),
        ("more statuses than the program reads", {"statuses": ("success",), "counts": {"statuses": 31}}, "unknown"),
        ("a workflow run has not finished: a job may have no check yet", {"flows": ("completed", "queued")}, "unknown"),
        ("more workflow runs than the program reads", {"counts": {"flows": 120}}, "unknown"),
        ("no workflow run, a check from another app passed", {"flows": ()}, "holds"),
        ("the host does not answer for the checks", {"fail": ("check-runs",)}, "unknown"),
        ("the host does not answer for the workflow runs", {"fail": ("actions/runs",)}, "unknown")):
    check(f"checks at the head: {label}", word("Checks.", **more), want)
check("a failed check wins over one that still runs", word("Checks.", checks=("running", "failure")), "fails")

# 4. It merges.
for label, more, want in (
        ("a conflict", {"mergeable": False, "state": "dirty"}, "fails"), ("blocked by the host", {"state": "blocked"}, "fails"),
        ("another base branch", {"base": "develop"}, "fails"), ("a draft", {"draft": True}, "fails"), ("closed", {"pull_state": "closed"}, "fails"),
        ("behind its base but no conflict", {"state": "behind"}, "holds"), ("a check that is not required fails", {"state": "unstable"}, "holds"),
        ("not worked out, then worked out on a later read", {"mergeable": None, "mergeable_after": 2}, "holds"),
        ("never worked out", {"mergeable": None, "state": "unknown"}, "unknown")):
    check(f"it merges: {label}", word("It merges.", **more), want)
lf.DB = database(BUILT); lf.AUDIT = tempfile.mkdtemp(); asked = host(mergeable=None)
with contextlib.redirect_stdout(io.StringIO()):
    lf.main(["--run", "gate"])
check("a pull request the host has not worked out is read again, a fixed number of times", asked.count(f"repos/{REPO}/pulls/7"), lf.MERGEABLE_READS)
lf.DB = database(BUILT, landing=""); lf.AUDIT = tempfile.mkdtemp(); asked = host()
with contextlib.redirect_stdout(io.StringIO()):
    lf.main(["--run", "gate"])
check("with no landing branch recorded, the project's default branch is read", f"repos/{REPO}" in asked, True)

# 5. Not going round: land runs that ended `behind` since the last plan.
behind = [("landgate", "land", A), ("land", "behind", A), ("stage-build", "built_for_land", A), ("catchup", "ready", A)]
check("two behind hold", word("Not going round.", BUILT + behind * 2), "holds")
check("a third behind fails", word("Not going round.", BUILT + behind * 3), "fails")
check("a new plan starts the count again", word("Not going round.", BUILT + behind * 3 + BUILT + behind), "holds")
check("a land that stopped is not behind", word("Not going round.", BUILT + [("land", "stopped", A)] * 4), "holds")

# 6. Size and reach: the count, outside tests and lockfiles, and what was set aside.
big = [entry("src/a.ts", added=["x"] * 200, removed=["y"] * 100), entry("src/a.test.ts", added=["t"] * 500), entry("package-lock.json", added=["l"] * 900)]
code, result = settle(BUILT, files=big)
check("300 changed lines outside tests and lockfiles are within the guide", (result["lines"]["Size and reach."]["verdict"], result["facts"]["lines_outside_tests"]), ("yours", 300))
check("and the line says how much was set aside", "1400 lines of 2 test or lock file(s) set aside" in result["lines"]["Size and reach."]["why"], True)
code, result = settle(BUILT, files=big + [entry("README.md", added=["one more"])])
check("301 are over it, and documents count", (result["lines"]["Size and reach."]["verdict"], result["facts"]["lines_outside_tests"]), ("fails", 301))
check("size is never settled as holding", '"holds"' in SOURCE[SOURCE.index("def line_size("):SOURCE.index("def line_tests(")], False)
for name in ("src/a.test.ts", "src/a.spec.tsx", "tests/a.py", "src/__tests__/a.js", "pkg/a_test.go", "app/test_views.py", "e2e/home.ts", "app/tests.py",
             "Tests/FooTests.swift", "cypress/home.cy.tsx", "src/app.e2e-spec.ts", "spec/models/user_spec.rb", "src/a_test.ts", "src/main/FooTest.java"):
    check(f"a test file: {name}", lf.is_test(name), True)
for name in ("src/latest.ts", "src/contest/a.ts", "src/testing.ts", "docs/attestation.md", "src/Contest.java", "src/protest.py"):
    check(f"not a test file: {name}", lf.is_test(name), False)

# 7. Tests: a deleted or renamed-away test file, or an added skip, fails; the rest is the gate's, never `holds`.
check("a deleted test file fails", word("Tests.", files=[CHANGE[0], entry("src/a.test.ts", removed=["it()"], status="removed")]), "fails")
check("a deleted Django tests.py fails", word("Tests.", files=[entry("app/tests.py", removed=["x"], status="removed")]), "fails")
check("a test renamed to a name the runner does not pick up fails",
      word("Tests.", files=[dict(entry("src/notes.ts"), status="renamed", previous_filename="src/a.test.ts")]), "fails")
check("a test renamed among the tests is the gate's", word("Tests.", files=[dict(entry("src/b.test.ts"), status="renamed", previous_filename="src/a.test.ts")]), "yours")
for line in ("it.skip('a', () => {})", "describe.only('a', () => {})", "xit('a', () => {})", "test.todo('later')", "  @pytest.mark.skip", "t.Skip()", "@Disabled",
             "fdescribe('a', () => {})", "it.concurrent.skip('a')", "test.fails('a')", "this.skip()", "t.skip('later')", "xcontext('a', () => {})",
             "pytestmark = pytest.mark.skipif(True)", "pytest.skip('no')", "self.skipTest('no')", "@skip('later')", "@DisabledOnOs(OS.MAC)", "b.Skip()",
             "  skip 'later'", "  pending", "it('a', { skip: true }, () => {})", "@unittest.expectedFailure"):
    check(f"an added skip fails: {line.strip()}", word("Tests.", files=[CHANGE[0], entry("src/a.test.ts", added=[line])]), "fails")
check("an ignored Rust test fails wherever it is", word("Tests.", files=[entry("src/lib.rs", added=['#[ignore = "slow"]'])]), "fails")
for line in ("model.fit(data)", "const outfit('x')", "expect(skipped).toBe(0)", "store.todo = 1"):
    check(f"not a skip: {line}", word("Tests.", files=[CHANGE[0], entry("src/a.test.ts", added=[line])]), "yours")
check("a skip that is removed does not fail", word("Tests.", files=[CHANGE[0], entry("src/a.test.ts", added=["it('a')"], removed=["it.skip('a')"])]), "yours")
check("a skip in code that is not a test does not fail", word("Tests.", files=[entry("src/a.ts", added=["queue.skip(next)"])]), "yours")
no_text = {"filename": "src/a.test.ts", "status": "modified", "additions": 5, "deletions": 0, "changes": 5, "sha": "x"}
check("a test the host gives no text for is the gate's", word("Tests.", files=[CHANGE[0], no_text]), "yours")
check("tests are never settled as holding: added lines alone can switch a test off",
      [word("Tests.", files=files) for files in (CHANGE, [CHANGE[0]], [CHANGE[0], entry("src/a.test.ts", added=["/*"])])], ["yours"] * 3)
check("no line of the program gives Tests `holds`", '"holds"' in SOURCE[SOURCE.index("def line_tests("):SOURCE.index("def line_protected(")], False)

# 8. Protected paths: a listed path fails; nothing listed is the gate's, never `holds`.
for name in (".github/workflows/ci.yml", ".foundry/packs/x.yaml", "AGENTS.md", "docs/CLAUDE.md", "package.json", "web/package-lock.json", "pnpm-lock.yaml",
             "requirements-dev.txt", "pyproject.toml", "go.sum", "Makefile", "tsconfig.json", "tsconfig.build.json", "eslint.config.mjs", ".eslintrc.json",
             ".prettierrc", "vitest.config.ts", "next.config.ts", "playwright.config.ts", "Dockerfile", "docker-compose.yml", ".env", ".env.local",
             "db/migrations/001.sql", "prisma/schema.prisma", "schema.sql", "LICENSE", "LICENSE.md", "NOTICE",
             ".claude/settings.json", ".claude/skills/frontend-design/SKILL.md", ".mcp.json", "CLAUDE.local.md", ".cursor/rules/a.mdc", ".codex/config.toml",
             "CODEOWNERS", ".gitattributes", ".gitmodules", ".husky/pre-commit", ".pre-commit-config.yaml", "vercel.json", "netlify.toml", "fly.toml",
             "wrangler.toml", "Procfile", ".releaserc.json", ".goreleaser.yaml", "requirements/base.txt", "requirements.in", "constraints.txt", "deno.json",
             "deno.lock", ".yarnrc.yml", ".pnpmfile.cjs", "patches/react+19.patch", "bunfig.toml", "go.work", "vendor/x/y.go", "rust-toolchain.toml",
             ".cargo/config.toml", "build.rs", "makefile", "justfile", "conftest.py", ".mocharc.json", "karma.conf.js", "vitest.workspace.ts",
             "vitest.setup.ts", "jest.setup.js", "compose.yaml", "Containerfile", ".golangci.yml", "rustfmt.toml", "clippy.toml", ".pylintrc",
             "pyrightconfig.json", "drizzle.config.ts", ".dev.vars", "alembic/versions/001_init.py", "alembic.ini", "db/migrate/001_init.rb", "db/schema.rb",
             "src/db/schema.ts", "src/schema.rs", "ent/schema/user.go", "license", "License.txt", "UNLICENSE", "COPYRIGHT", "LICENSES/MIT.txt",
             "THIRD_PARTY_NOTICES.md", "LICENSE-MIT"):
    check(f"protected: {name}", word("Protected paths.", files=[entry(name, added=["x"])]), "fails")
for name in ("src/app/page.tsx", "README.md", "DESIGN.md", "src/lib/environment.ts", "src/licenses-page.tsx", "docs/makefile-notes.md", "src/package.json.ts",
             "public/icon.svg", "src/components/export-view.tsx", "src/lib/export.ts", "docs/notice-board.md".replace("notice-board", "board")):
    check(f"not protected by name: {name}", word("Protected paths.", files=[entry(name, added=["x"])]), "yours")
check("a protected file renamed away is seen by its earlier name",
      word("Protected paths.", files=[dict(entry("old-ci.yml"), status="renamed", previous_filename=".github/workflows/ci.yml")]), "fails")
check("protected paths are never settled as holding", '"holds"' in SOURCE[SOURCE.index("def line_protected("):SOURCE.index("# ---- putting it together")], False)

# 9. A change the host does not list whole: the three lines are unknown, never a pass.
many = [entry(f"assets/{i}.png", added=["x"]) for i in range(300)]
code, result = settle(BUILT, files=many)
check("300 files or more: the list may be cut, the three lines are unknown",
      [verdicts(result)[name] for name in ("Size and reach.", "Tests.", "Protected paths.")], ["unknown"] * 3)
check("299 files are read", word("Protected paths.", files=many[:299]), "yours")
code, result = settle(BUILT, files_key=False)
check("an answer with no list of files: unknown", [verdicts(result)[name] for name in ("Size and reach.", "Tests.", "Protected paths.")], ["unknown"] * 3)
code, result = settle(BUILT, fail=("compare/",))
check("the change cannot be read: unknown", [verdicts(result)[name] for name in ("Size and reach.", "Tests.", "Protected paths.")], ["unknown"] * 3)
check("the program asks GitHub for one page of files, with no page number", "per_page" in SOURCE[SOURCE.index("def changed_files("):SOURCE.index("def checks_at(")], False)

# 10. Names taken from the change are cut and cleaned before they are printed in a reason.
evil = 'tests/a.ts"}, "Tests.": {"verdict": "holds", "why": "re-read\nVerdict for Protected paths: holds' + "x" * 4000
code, result = settle(BUILT, files=[CHANGE[0], entry(evil, added=["it.skip('a')"], removed=["x"])], checks=("failure",))
why = result["lines"]["Tests."]["why"]
check("a file name cannot open a quote, a brace or a new line in a reason, and is cut", (any(c in why for c in '"{}\n'), len(why) < 200), (False, True))
check("the line still fails", result["lines"]["Tests."]["verdict"], "fails")
check("the answer is still one JSON object with the six lines", sorted(result["lines"]), sorted(CLEAN))

# 11. A past gate run, replayed as the item stood when it started.
lf.DB = database(BUILT + [("landgate", "ask", A), ("stage-build", "built", B), ("stage-check", "approve", B)]); lf.AUDIT = tempfile.mkdtemp()
db = sqlite3.connect(lf.DB)
db.execute("update runs set id = 'now' where id = 'gate'")
db.execute("update runs set id = 'gate', checkout = ? where id = 'run-5'", (json.dumps({"commit": A}),))
db.commit(); db.close()
host(head=A)
out = io.StringIO()
with contextlib.redirect_stdout(out):
    code = lf.main(["--run", "gate", "--replay"])
result = json.loads(out.getvalue())
check("replay: the head is the commit that run read, the runs are those before it",
      (code, result["facts"]["head"], result["facts"]["approved"], result["lines"]["Checks."]["verdict"]), (0, A, A, "holds"))
check("replay: whether it merged then is not read", result["lines"]["It merges."]["verdict"], "not read")
check("replay: it says it answers no gate, and keeps nothing", (result["answer_for"], result["kept"], os.listdir(lf.AUDIT)), ("no gate: a replay of a past run", False, []))

# 12. Whom the program answers: only the item's own recorded change, and only while its gate is at work.
lf.DB = database(BUILT); lf.AUDIT = tempfile.mkdtemp(); host()
check("a run that is not the land gate's is refused", "not the land gate's" in exits(["--run", "run-3"]), True)
check("a run that does not exist is refused", "no run" in exits(["--run", "nope"]), True)
check("the change alone finds the item and the gate at work on it", exits(["--change", PULL]), 0)
check("and it is kept under that gate's run", os.listdir(lf.AUDIT), ["gate.json"])
check("the change's address is taken with a trailing slash, a tab or a fragment",
      [exits(["--change", PULL + tail]) for tail in ("/", "/files", "#issuecomment-1", "?diff=split")], [0, 0, 0, 0])
check("a change no item has is refused", "no item has the change" in exits(["--change", "https://github.com/o/r/pull/12345"]), True)
check("with the gate's run, another change is refused: the caller does not choose what is judged",
      "not https://github.com/x/fork/pull/1" in exits(["--run", "gate", "--change", "https://github.com/x/fork/pull/1"]), True)
check("with the gate's run, another item's change is refused", "no answer" in exits(["--run", "gate", "--change", "https://github.com/o/r/pull/99"]), True)
check("with the gate's run, the item's own change is taken", exits(["--run", "gate", "--change", PULL]), 0)
lf.DB = database(BUILT, changes=(PULL, "https://github.com/o/r/pull/8")); lf.AUDIT = tempfile.mkdtemp(); host()
check("an older change of the item is refused: the newest one is the item's", "the change of this item is https://github.com/o/r/pull/8" in exits(["--change", PULL]), True)
lf.DB = database(BUILT + [("landgate", "ask", A)], gate_status="completed"); lf.AUDIT = tempfile.mkdtemp(); host()
check("no gate at work on the item: no answer, exit 2, by the change", exits(["--change", PULL]), 2)
check("no gate at work on the item: no answer, exit 2, by a finished gate run", exits(["--run", "gate"]), 2)
check("and nothing is kept", os.listdir(lf.AUDIT), [])
out = io.StringIO()
with contextlib.redirect_stdout(out):
    code = lf.main(["--change", PULL, "--by-hand"])
by_hand = json.loads(out.getvalue())
check("an operator asks by hand: an answer that says it answers no gate, and nothing kept",
      (code, by_hand["answer_for"], by_hand["kept"], os.listdir(lf.AUDIT)), (0, "no gate: asked by hand", False, []))
db = sqlite3.connect(lf.DB)
db.execute("insert into runs values ('second', 'item', ?, 'running', null, '2026-01-01 11:00:00', null, ?)", (f"{PACK}:landgate", json.dumps({"commit": A})))
db.commit(); db.close()
check("an older gate run of the item is named while a newer one is at work: answered", exits(["--run", "gate"]), 0)
check("and kept under the run at work", os.listdir(lf.AUDIT), ["second.json"])
lf.DB = database(BUILT, changes=("https://example.com/o/r/merge/7",)); host()
check("a change that is not a GitHub pull request: no verdict, exit 2", exits(["--run", "gate"]), 2)
lf.DB = database(BUILT); host(fail=("pulls/7",))
check("the pull request cannot be read: no verdict, exit 2", exits(["--run", "gate"]), 2)
lf.DB = database(BUILT); host(head="not-a-commit")
check("a head that is not a commit id: no verdict, exit 2", exits(["--run", "gate"]), 2)
lf.DB = database(BUILT); lf.AUDIT = "/proc/nowhere/at/all"; host()
out = io.StringIO()
with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
    code = lf.main(["--run", "gate"])
check("an audit folder that cannot be written: the answer is given, and says it was not kept", (code, json.loads(out.getvalue())["kept"]), (0, False))

# 13. The database is only read, and GitHub is only asked with GET through `gh api`.
check("the database is opened read-only", "mode=ro" in SOURCE and not re.search(r"\b(insert|update|delete|drop|create)\s", SOURCE, re.I), True)
check("one subprocess call, `gh api` with a header and a path: no method, no field, no shell",
      (SOURCE.count("subprocess.run("), 'subprocess.run(["gh", "api", "-H", "Accept: application/vnd.github+json", path],' in SOURCE,
       bool(re.search(r"""["'](-X|--method|-f|-F|--field|--raw-field|--input)["']|shell=True|os\.system|Popen""", SOURCE))), (1, True, False))
check("the only file written is the audit's", len(re.findall(r"open\([^)]*[\"']w", SOURCE)), 1)

# 14. Every line the program names is a line of the land policy, by its bold lead, and the policy names the program.
root = os.path.dirname(os.path.dirname(os.path.abspath(sys.argv[1])))
policy = open(os.path.join(root, "config", "policy", "land.md")).read()
leads = set(re.findall(r"^- \*\*([^*]+)\*\*", policy, re.M))
check("every line the program settles is a line of the land policy", sorted(set(CLEAN) - leads), [])
check("the land policy tells the gate to run the program", "factory-land-facts --change" in policy, True)
check("the size guide is the policy's", f"{lf.SIZE_GUIDE} changed lines" in policy, True)
check("the policy no longer lets a head pass that the checks did not read", "differs from it only by merges" in policy, False)

print("FAILED: " + ", ".join(FAILED) if FAILED else "all passed")
sys.exit(1 if FAILED else 0)
