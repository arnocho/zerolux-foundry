"""Offline cases for scripts/quality.py: a database in a temporary file, GitHub answered from a table. Run: python3 -I tests/test_quality.py scripts/quality.py"""
import importlib.util, io, json, os, re, sqlite3, sys, tempfile, contextlib

spec = importlib.util.spec_from_file_location("q", sys.argv[1]); q = importlib.util.module_from_spec(spec); spec.loader.exec_module(q)
q.told_since = lambda: None
PACK = "zerolux/software"
FAILED = []


def check(name, got, want):
    if got != want:
        FAILED.append(name)
        print(f"FAIL {name}: got {got!r}, want {want!r}")
    else:
        print(f"ok   {name}")


class World:
    """A database written one run at a time; the clock moves one minute per run."""

    def __init__(self):
        self.path = os.path.join(tempfile.mkdtemp(), "foundry.db")
        self.db = sqlite3.connect(self.path)
        self.minute = 0
        for table in ("runs (id, item_id, workflow, status, outcome, started_at, completed_at, checkout)",
                      "items (id, project_key, key)", "item_merges (item_id, change, merge_commit, merged_at)",
                      "item_landings (item_id, branch, recorded_at)",
                      "asks (run_id, workflow, closed_as, answer, opened_at)",
                      "streams (run_id, path, bytes)", "events (run_id, run_seq, type, data)"):
            self.db.execute(f"create table {table}")

    def stamp(self):
        self.minute += 1
        return f"2026-01-{1 + self.minute // 600:02d} {10 + (self.minute % 600) // 60:02d}:{self.minute % 60:02d}:00"

    def item(self, number, project="o/r", branch="main"):
        self.db.execute("insert into items values (?, ?, ?)", (f"{project}-{number}", project, f"issue-{number}"))
        self.db.execute("insert into item_landings values (?, ?, '2026-01-01')", (f"{project}-{number}", branch))
        return f"{project}-{number}"

    def run(self, item, stage, outcome, commit="c1", value=None, status="completed", tool=None, raw=None):
        at = self.stamp()
        run_id = f"run-{self.minute}"
        self.db.execute("insert into runs values (?, ?, ?, ?, ?, ?, ?, ?)",
                        (run_id, item, f"{PACK}:{stage}", status, outcome, at, at, json.dumps({"commit": commit})))
        if value is not None or raw is not None:
            self.db.execute("insert into events values (?, 9, 'workflow_completed', ?)",
                            (run_id, raw[0] if raw is not None else json.dumps({"terminal_record": {"returns": {"value": value}}})))
        if tool:
            self.db.execute("insert into events values (?, 2, 'provider_event', ?)",
                            (run_id, json.dumps({"event": {"type": "tool_call", "rawInput": {"command": tool}}})))
        return run_id

    def merge(self, item, pull, commit, repo="o/r"):
        self.db.execute("insert into item_merges values (?, ?, ?, ?)",
                        (item, f"https://github.com/{repo}/pull/{pull}", commit, self.stamp().replace(" ", "T") + ".000Z"))

    def ask(self, run_id, decision=None, closed="answered"):
        self.db.execute("insert into asks values (?, ?, ?, ?, ?)",
                        (run_id, f"{PACK}:landgate", closed, json.dumps({"decision": decision}) if decision else None, self.stamp()))

    def done(self):
        self.db.commit()
        q.DB = self.path
        return self


def host(commits=(), issues=(), fail=(), by_repo=None):
    """GitHub's answers: lists of commits as (sha, message) and of issues, the same for every repository unless `by_repo` says."""
    asked = []

    def answer(path):
        asked.append(path)
        if any(part in path for part in fail):
            return None
        repo = "/".join(path.split("/")[1:3])
        mine = (by_repo or {}).get(repo, {"commits": commits, "issues": issues})
        page = int(re.search(r"&page=(\d+)", path).group(1)) if "&page=" in path else 1
        if "/commits?" in path:
            return [{"sha": sha, "commit": {"message": message}} for sha, message in mine["commits"]][(page - 1) * 100:page * 100]
        if "/issues?" in path:
            return list(mine["issues"])[(page - 1) * 100:page * 100]
        return {"default_branch": "main"}
    q.gh = answer
    return asked


def measure(**more):
    return q.measure(sqlite3.connect(f"file:{q.DB}?mode=ro", uri=True), **more)


def gate_value(*failed):
    return {"policy": "named", "failed": [{"line": line, "why": "because"} for line in failed]}


def keep(run_id, **lines):
    with open(os.path.join(q.AUDIT, run_id + ".json"), "w") as handle:
        json.dump({"run": run_id, "lines": {name.replace("_", " ") + ".": {"verdict": word, "why": f"why {name}"} for name, word in lines.items()}}, handle)


def landing(w, item, pull, commit, landed="clear", filed=(), repo="o/r"):
    w.run(item, "stage-check", "approve"); w.run(item, "landgate", "land", value=gate_value()); w.run(item, "land", "landed")
    w.merge(item, pull, commit, repo)
    if landed:
        w.run(item, "landed", landed)
    w.run(item, "discoveries", "", value={"filed": list(filed)})


# 1. Approvals that held: one clean change, and one for each thing that can stand against a merge.
w = World(); q.AUDIT = tempfile.mkdtemp()
for number, pull in ((1, 11), (2, 12), (3, 13), (4, 14), (5, 15), (6, 16)):
    landing(w, w.item(number), pull, f"{number}" * 40, landed="red" if number == 2 else "" if number == 6 else "clear",
            filed=[{"title": "A button vanishes", "kind": "defect"}] if number == 3 else [{"title": "An idea", "kind": "idea"}] if number == 1 else [])
w.done()
host(commits=[("abc1234def", 'Revert "Export: array (#14)"\n\nThis reverts commit 4444444444.'), ("fff", "Add a thing (#11)")],
     issues=[{"number": 90, "title": "Copy fails", "body": "Since #15 landed, copy fails.", "created_at": "2026-01-02T00:00:00Z"},
             {"number": 91, "title": "Older bug", "body": "About #11.", "created_at": "2025-01-01T00:00:00Z"},
             {"number": 92, "title": "A pull request", "body": "#11", "created_at": "2026-01-02T00:00:00Z", "pull_request": {}},
             {"number": 11, "title": "The item itself", "body": "#11", "created_at": "2026-01-02T00:00:00Z"},
             {"number": 93, "title": "Another number", "body": "See #115 and #150.", "created_at": "2026-01-02T00:00:00Z"}])
a = measure()["approvals"]
check("six merged, one with nothing against it", (a["merged"], a["nothing_against"]), (6, 1))
check("each kind counted once", (a["left_the_branch_red"], a["defect_filed_at_landing"], a["reverted"], a["named_by_a_bug_issue"], a["landing_not_checked_yet"]), (1, 1, 1, 1, 1))
check("which change and why", {m["item"]: [x["kind"] for x in m["against"]] for m in a["which"]},
      {"issue-2": ["branch"], "issue-3": ["defect"], "issue-4": ["revert"], "issue-5": ["bug"], "issue-6": ["unchecked"]})
host(issues=[{"number": 94, "title": "Regression", "body": "Broken since #1.", "created_at": "2026-01-02T00:00:00Z"}])
check("a bug issue that names the item's own number counts", [m["item"] for m in measure()["approvals"]["which"] if any(x["kind"] == "bug" for x in m["against"])], ["issue-1"])
a = measure(offline=True)["approvals"]
check("offline: reverts and bugs are not read, never none", (a["reverted"], a["named_by_a_bug_issue"], a["nothing_against"]), ("not read", "not read", 3))
host(fail=("/commits?", "/issues?"))
a = measure()["approvals"]
check("GitHub does not answer: not read, never none", (a["reverted"], a["named_by_a_bug_issue"]), ("not read", "not read"))
host(commits=[(f"{i:040d}", "A change") for i in range(100 * q.PAGES)])
check("more commits than the script reads: not read, never a number", measure()["approvals"]["reverted"], "not read")
asked = host(commits=[(f"{i:040d}", "A change") for i in range(150)] + [("abc", "Revert a thing (#14)")])
check("a revert on the second page of commits is found", (measure()["approvals"]["reverted"], sum("/commits?" in path for path in asked)), (1, 2))
host()
check("a project filter that matches nothing counts nothing", measure(project="x/y")["approvals"]["merged"], 0)
check("a project filter that matches counts all", measure(project="o/r")["approvals"]["merged"], 6)
check("since a later day: nothing", measure(since="2026-02-01")["approvals"]["merged"], 0)

# 2. Merges that must not be confused: the same item merged twice, a merge that is itself a revert, two repositories.
w = World(); q.AUDIT = tempfile.mkdtemp()
twice = w.item(1)
landing(w, twice, 11, "1" * 40)
landing(w, twice, 12, "2" * 40, filed=[{"title": "Second landing's defect", "kind": "defect"}])
undo = w.item(2); landing(w, undo, 20, "9" * 40)
other = w.item(1, project="p/s"); landing(w, other, 11, "7" * 40, repo="p/s")
w.done()
host(by_repo={"o/r": {"commits": [("9" * 40, 'Revert "A thing (#3) (#11)" (#20)')], "issues": []},
              "p/s": {"commits": [], "issues": [{"number": 5, "title": "Bug", "body": "since #11", "created_at": "2026-01-02T00:00:00Z"}]}})
a = measure()["approvals"]
by_change = {m["change"]: [x["kind"] for x in m["against"]] for m in a["which"]}
check("a defect filed at the second landing counts against the second merge only", by_change.get("https://github.com/o/r/pull/12"), ["defect"])
check("a revert names the change it reverts, and a merge is not reverted by itself", by_change.get("https://github.com/o/r/pull/11"), ["revert"])
check("the reverting merge has nothing against it", "https://github.com/o/r/pull/20" in by_change, False)
check("a bug in one repository is not counted against the same number in another", by_change.get("https://github.com/p/s/pull/11"), ["bug"])
check("four merges, three with something against them", (a["merged"], a["nothing_against"], a["reverted"], a["named_by_a_bug_issue"]), (4, 1, 1, 1))

# 3. Findings acted on: what follows a check round that sent the change back.
w = World(); q.AUDIT = tempfile.mkdtemp(); host()
one = w.item(1); w.run(one, "stage-check", "return", "c1"); w.run(one, "stage-build", "built", "c1"); w.run(one, "stage-check", "approve", "c2")
two = w.item(2); w.run(two, "stage-check", "return", "c1"); w.run(two, "stage-check", "return", "c2"); w.run(two, "stage-check", "approve", "c3")
three = w.item(3); w.run(three, "stage-check", "return", "c1")
four = w.item(4); w.run(four, "stage-check", "return", "c1"); w.run(four, "stage-check", "approve", "c1")
five = w.item(5); w.run(five, "stage-check", "approve", "c1"); w.run(five, "stage-check", "running-still", "c2", status="running")
w.done()
f = measure()["findings"]
check("rounds, approved, sent back", (f["check_rounds"], f["approved"], f["sent_back"]), (9, 4, 5))
check("followed by a round on another commit, and approved there", (f["followed_by_another_commit"], f["then_approved"]), (3, 2))
check("the rounds nothing followed: no later round, or the same commit again", sorted(x["item"] for x in f["not_followed"]), ["issue-3", "issue-4"])

# 4. The gate: decisions, asks by line, answers, and the program's words beside the gate's.
w = World(); q.AUDIT = tempfile.mkdtemp(); host()
item = w.item(1)
early = w.run(item, "landgate", "ask", value=gate_value("Checks", "**Size and reach.** 412 lines")); w.ask(early, "land")
landed = w.run(item, "landgate", "land", value=gate_value()); w.run(item, "land", "behind")
agree = w.run(item, "landgate", "ask", value=gate_value("`Checks.`: the head moved"), tool="factory-land-facts --change x"); w.ask(agree, "send-back")
passed = w.run(item, "landgate", "land", value=gate_value(), tool="factory-land-facts --change x"); w.run(item, "land", "landed")
strict = w.run(item, "landgate", "ask", value=gate_value("Tests: an assertion changed", "It merges."), tool="factory-land-facts --change x"); w.ask(strict, closed=None)
skipped = w.run(item, "landgate", "land", value=gate_value())
broke = w.run(item, "landgate", "ask", value=gate_value("Checks."), tool="factory-land-facts --change x")
foreign = w.run(item, "landgate", "land", value=gate_value())
odd = [w.run(item, "landgate", "land", raw=(raw,), tool="factory-land-facts --change x") for raw in (None, "null", "[]", json.dumps({"terminal_record": {"returns": "text"}}))]
w.run(item, "landgate", "", status="running")
w.done()
keep(agree, Checks="fails", Tests="yours", Size_and_reach="yours", It_merges="not read")
keep(passed, Checks="unknown", Protected_paths="fails", Tests="yours")
keep(strict, It_merges="holds", Checks="holds", Tests="yours")
keep(foreign, Checks="holds")
with open(os.path.join(q.AUDIT, odd[0] + ".json"), "w") as handle:
    json.dump({"lines": ["not", "a", "table"]}, handle)
g = measure()["gate"]
check("decisions, odd records included", (g["decisions"], g["land"], g["ask"]), (12, 8, 4))
check("what the operator answered", g["answers"], {"land": 1, "send-back": 1, "waiting": 1, "no ask recorded": 1})
check("asks by line, whatever way the gate wrote the line's name", g["asks_by_line"],
      {"checks": {"asks": 3, "answered_land": 1}, "size and reach": {"asks": 1, "answered_land": 1},
       "tests": {"asks": 1, "answered_land": 0}, "it merges": {"asks": 1, "answered_land": 0}})
check("said land, then the land stage found it behind", g["said_land_then_behind"], 1)
check("compared with the program: the runs that ran it and kept its words", (g["compared_with_the_program"], g["before_the_program"]), (3, 2))
check("the gate passed a line the program did not", sorted((d["line"], d["run"]) for d in g["gate_passed_what_the_program_did_not"]),
      [("checks", passed), ("protected paths", passed)])
check("the gate failed a line the program holds", [(d["line"], d["run"]) for d in g["gate_failed_what_the_program_holds"]], [("it merges", strict)])
check("`yours` and `not read` conclude nothing", [d for d in g["gate_passed_what_the_program_did_not"] + g["gate_failed_what_the_program_holds"] if d["run"] == agree], [])
check("the gate runs that did not follow the rule, and how", {m["run"]: m["how"] for m in g["program_not_followed"]},
      dict({skipped: "not run", broke: "ran, kept nothing", foreign: "kept by another caller"}, **{run: "ran, kept nothing" for run in odd}))
q.replayed = lambda run_id: {"lines": {"Checks.": {"verdict": "fails", "why": "replayed"}}}
g = measure(replay=True)["gate"]
check("replay: only the runs before the program are worked out", (g["compared_with_the_program"], g["before_the_program"], len(g["program_not_followed"])), (5, 0, 7))
check("replay: a past gate that passed what the program fails is named", [d["run"] for d in g["gate_passed_what_the_program_did_not"] if d["program"] == "replayed"], [landed])

# 5. A gate that never runs the program is named, from the start of the container that holds the policy.
w = World(); q.AUDIT = tempfile.mkdtemp(); host()
item = w.item(1)
old = w.run(item, "landgate", "land", value=gate_value())
new = w.run(item, "landgate", "land", value=gate_value())
w.done()
check("no gate ever ran it and the policy does not name it: all before the program", (measure()["gate"]["before_the_program"], measure()["gate"]["program_not_followed"]), (2, []))
q.told_since = lambda: "2026-01-01 10:02:00"
g = measure()["gate"]
check("the policy names it since the second run: that run did not run it", ([m["run"] for m in g["program_not_followed"]], g["before_the_program"]), ([new], 1))
q.told_since = lambda: None
policy = os.path.join(tempfile.mkdtemp(), "land.md"); open(policy, "w").write("run factory-land-facts first")
module = importlib.util.module_from_spec(spec); spec.loader.exec_module(module); module.POLICY = policy
check("told since: a time when the policy names the program, nothing when it does not or is missing",
      (bool(re.match(r"^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$", module.told_since() or "")) or not os.path.exists("/proc/1"),
       [setattr(module, "POLICY", path) or module.told_since() for path in (__file__.replace("test_quality.py", "nothing-here.md"),)]), (True, [None]))

# 6. What is printed, and what the script may touch.
out = io.StringIO()
with contextlib.redirect_stdout(out):
    code = q.main(["--offline"])
text = out.getvalue()
check("the text names the three questions", (code, all(part in text for part in ("Approvals that held", "Findings acted on", "The gate", "did not follow the program's rule"))), (0, True))
out = io.StringIO()
with contextlib.redirect_stdout(out):
    q.main(["--offline", "--json"])
check("--json prints the figures as JSON", sorted(json.loads(out.getvalue())), ["approvals", "findings", "gate", "project", "since"])
World().done(); host()
out = io.StringIO()
with contextlib.redirect_stdout(out):
    code = q.main([])
check("an empty factory prints, with no division by nothing", (code, "none yet" in out.getvalue(), "reverted: not read" in out.getvalue()), (0, True, True))
try:
    with contextlib.redirect_stderr(io.StringIO()):
        q.main(["--since", "yesterday"])
    refused = False
except SystemExit:
    refused = True
check("a date that is not one is refused", refused, True)
stream_root = tempfile.mkdtemp()
q.DB = os.path.join(stream_root, "foundry.db")
stream_db = sqlite3.connect(q.DB)
stream_db.execute("create table events (run_id, type, data)")
stream_db.execute("create table streams (run_id, path, bytes)")
os.mkdir(q.DB + ".streams")
with open(q.DB + ".streams/test.jsonl", "wb") as stream:
    stream.write(b'{"event":{"command":"factory-land-facts"}}\n')
stream_db.execute("insert into streams values ('short', 'test.jsonl', 4), ('full', 'test.jsonl', 43)")
check("only committed stream bytes count", (q.ran_program(stream_db, "short"), q.ran_program(stream_db, "full")), (False, True))
stream_db.close()
source = open(sys.argv[1]).read()
check("the database is opened read-only", "mode=ro" in source and not re.search(r"\b(insert|update|delete|drop|create)\s", source, re.I), True)
check("gh is only called as `gh api` with a header and a path", ('["gh", "api", "-H", "Accept: application/vnd.github+json", path]' in source,
      bool(re.search(r"""["'](-X|--method|-f|-F|--field|--raw-field|--input)["']|shell=True|os\.system|Popen""", source))), (True, False))
check("no file is written", bool(re.search(r"open\([^)]*[\"'][wa]", source) or "os.replace" in source or "os.remove" in source), False)

print("FAILED: " + ", ".join(FAILED) if FAILED else "all passed")
sys.exit(1 if FAILED else 0)
