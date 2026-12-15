#!/usr/bin/env python3
"""Did the factory's checks and its land gate decide well? Counted from what is already recorded.

No model runs here: the script reads Foundry's database (read-only), the files the gate's program
kept (scripts/land-facts.py), and GitHub with a few GETs. It changes nothing and writes no file.

Three questions:

1. Approvals that held. Of the changes the factory merged, how many had nothing against them later:
   the landing branch stayed green, nobody reverted the merge, no bug issue names the change, and no
   defect was filed when it landed. A bug issue names a change when it carries the label `bug`, was
   opened after the merge and mentions the item or its pull request (`#77`). A merge whose landed
   check has not finished is counted apart, not as held.
2. Findings acted on. Of the check rounds that sent a change back, how many were followed by a round
   on another commit, and how many of those approved.
3. The gate. How often it asked, on which line of the land policy, and what the operator answered:
   a line whose asks are answered `land` every time asks for nothing. Then where the gate and the
   program said different things about the same line, and the gate runs that did not run the program
   (as the run's own record of its tool calls says, not as the gate says).

What could not be read (GitHub does not answer, more than it lists) is printed as `not read`, never
counted as none.

Usage: factory-quality [--project owner/name] [--since YYYY-MM-DD] [--json] [--offline] [--replay]
  --offline  leave GitHub out: reverts and bug issues are then `not read`
  --replay   also work out the program's words for gate runs older than the program (GETs on GitHub)
"""

import argparse
import json
import os
import re
import sqlite3
import subprocess
import sys
import time

HOME = os.environ.get("FOUNDRY_HOME", "/foundry")
DB = os.environ.get("FOUNDRY_DB", os.path.join(HOME, "foundry.db"))
AUDIT = os.environ.get("FACTORY_LAND_FACTS_DIR", os.path.join(HOME, "land-facts"))
PROGRAM = os.environ.get("FACTORY_LAND_FACTS_BIN", "factory-land-facts")
POLICY = os.environ.get("FACTORY_LAND_POLICY", os.path.join(os.environ.get("FOUNDRY_CONFIG", "/opt/foundry/config"), "policy/land.md"))
# The landed check's outcomes that leave nothing against the merge: the branch is green, or the
# project has no check to wait for.
GREEN = {"clear", "none"}
# The words of the program that put a line in the gate's `failed` list.
MUST_FAIL = {"fails", "unknown"}
# The lines of the land policy by their lead, as a gate may write them (`Checks`, `**Checks.**`,
# `Size and reach: 412 lines`).
LEADS = ("checks", "it merges", "size and reach", "tests", "protected paths", "no new outside reach",
         "it can be undone", "not going round", "nothing is open")
# How many pages of 100 the script reads from GitHub before it says `not read`.
PAGES = 10


def stage_of(workflow):
    return str(workflow or "").rsplit(":", 1)[-1]


def when(stamp):
    """One shape for the two the database holds (`2026-12-14 09:51:43`, `2026-12-14T09:52:09.000Z`)."""
    return str(stamp or "").replace("T", " ")[:19]


def line_name(name):
    text = re.sub(r"[*`_]", "", str(name or "")).strip().lower()
    return next((lead for lead in LEADS if text.startswith(lead)), text.rstrip(".:").strip())


def number_of(text, pattern):
    found = re.search(pattern, text or "")
    return int(found.group(1)) if found else None


def repo_of(change):
    found = re.match(r"https://github\.com/([^/\s]+/[^/\s]+)/pull/\d+", change or "")
    return found.group(1) if found else ""


# ---- reading ------------------------------------------------------------------------------------

def read(db, project=None, since=None):
    """Everything the measure needs, as plain lists, for one project or all of them."""
    items = {row[0]: {"project": row[1], "key": row[2]} for row in db.execute("select id, project_key, key from items")}
    wanted = {item for item, about in items.items() if project in (None, about["project"])}
    runs = []
    for row in db.execute("select id, item_id, workflow, outcome, started_at, completed_at, checkout, rowid "
                          "from runs where status = 'completed' and item_id is not null"):
        if row[1] in wanted and (since is None or when(row[4]) >= since):
            try:
                checkout = json.loads(row[6] or "{}") or {}
                commit = str(checkout.get("baseline", checkout).get("commit") or "")
            except (ValueError, AttributeError):
                commit = ""
            runs.append({"id": row[0], "item": row[1], "stage": stage_of(row[2]), "outcome": row[3] or "",
                         "started": when(row[4]), "completed": when(row[5]), "commit": commit, "order": row[7]})
    runs.sort(key=lambda run: (run["completed"], run["started"], run["order"]))
    branches = {row[0]: row[1] for row in db.execute("select item_id, branch from item_landings order by recorded_at")}
    merges = [{"item": row[0], "change": row[1] or "", "commit": row[2] or "", "at": when(row[3]),
               "repo": repo_of(row[1]), "branch": branches.get(row[0], "")}
              for row in db.execute("select item_id, change, merge_commit, merged_at from item_merges")
              if row[0] in wanted and (since is None or when(row[3]) >= since)]
    merges.sort(key=lambda merge: merge["at"])
    asks = {}
    for row in db.execute("select run_id, closed_as, answer from asks where workflow like '%:landgate' order by opened_at"):
        try:
            decision = (json.loads(row[2] or "{}") or {}).get("decision") or ""
        except (ValueError, AttributeError):
            decision = ""
        asks[row[0]] = decision if row[1] == "answered" else "waiting" if not row[1] else str(row[1])
    return {"items": items, "runs": runs, "merges": merges, "asks": asks}


def returned(db, run_id):
    """What a run returned, from the record of its end. Nothing, when that record is odd."""
    row = db.execute("select data from events where run_id = ? and type = 'workflow_completed' "
                     "order by run_seq desc limit 1", (run_id,)).fetchone()
    try:
        value = json.loads(row[0])["terminal_record"]["returns"]["value"]
    except (TypeError, ValueError, KeyError, IndexError):
        value = None
    return value if isinstance(value, dict) else {}


def ran_program(db, run_id):
    """Whether the gate's agent called the program in that run, as the record of its tool calls says."""
    row = db.execute("select 1 from events where run_id = ? and type = 'provider_event' "
                     "and data like '%factory-land-facts%' limit 1", (run_id,)).fetchone()
    if row:
        return True
    # Foundry keeps agent lines outside the event journal. Read only indexed bytes.
    root = os.path.realpath(DB + ".streams")
    for path, size in db.execute("select path, bytes from streams where run_id = ?", (run_id,)):
        target = os.path.realpath(os.path.join(root, path))
        if not target.startswith(root + os.sep) or not target.endswith(".jsonl"):
            continue
        try:
            with open(target, "rb") as stream:
                while size > 0:
                    line = stream.readline(size)
                    if not line:
                        break
                    size -= len(line)
                    if b"factory-land-facts" in line:
                        return True
        except OSError:
            continue
    return False


def told_since():
    """Since when a gate is told to run the program, for sure: the start of this container, when the
    land policy it holds names the program. Before that, only a gate run that called it tells."""
    try:
        with open(POLICY) as handle:
            if "factory-land-facts" not in handle.read():
                return None
        return time.strftime("%Y-%m-%d %H:%M:%S", time.gmtime(os.stat("/proc/1").st_mtime))
    except OSError:
        return None


def kept(run_id):
    """The program's words for one gate run, as it kept them, or nothing."""
    try:
        with open(os.path.join(AUDIT, run_id + ".json")) as handle:
            words = json.load(handle)
    except (OSError, ValueError):
        return None
    return words if isinstance(words, dict) and isinstance(words.get("lines"), dict) else None


def replayed(run_id):
    try:
        ran = subprocess.run([PROGRAM, "--run", run_id, "--replay"], capture_output=True, text=True, timeout=180)
        words = json.loads(ran.stdout) if ran.returncode == 0 else None
    except (OSError, ValueError, subprocess.SubprocessError):
        return None
    return words if isinstance(words, dict) and isinstance(words.get("lines"), dict) else None


def gh(path):
    try:
        ran = subprocess.run(["gh", "api", "-H", "Accept: application/vnd.github+json", path], capture_output=True, text=True, timeout=60)
        return json.loads(ran.stdout) if ran.returncode == 0 else None
    except (OSError, ValueError, subprocess.SubprocessError):
        return None


def listed(path):
    """Every entry of a GitHub list, page after page, or None when it cannot be read whole."""
    out = []
    for page in range(1, PAGES + 1):
        batch = gh(f"{path}&per_page=100&page={page}")
        if not isinstance(batch, list):
            return None
        out += batch
        if len(batch) < 100:
            return out
    return None


def host_side(repo, branch):
    """Reverts on the landing branch and bug issues of one repository, or None for what was not read."""
    commits = listed(f"repos/{repo}/commits?sha={branch}")
    issues = listed(f"repos/{repo}/issues?state=all&labels=bug")
    reverts = None if commits is None else [
        {"sha": c.get("sha", ""), "message": (c.get("commit") or {}).get("message", "")}
        for c in commits if isinstance(c, dict) and (c.get("commit") or {}).get("message", "").lstrip().lower().startswith("revert")]
    bugs = None if issues is None else [
        {"number": i.get("number"), "title": i.get("title", ""), "text": f"{i.get('title', '')}\n{i.get('body') or ''}",
         "at": when(i.get("created_at"))} for i in issues if isinstance(i, dict) and "pull_request" not in i]
    return reverts, bugs


# ---- the three questions ------------------------------------------------------------------------

def approvals(db, data, hosts):
    """One entry per merged change: what stands against it, if anything."""
    out = []
    for merge in data["merges"]:
        again = min((other["at"] for other in data["merges"] if other["item"] == merge["item"] and other["at"] > merge["at"]), default="9")
        later = [run for run in data["runs"] if run["item"] == merge["item"] and merge["at"] <= run["completed"] < again]
        about = data["items"].get(merge["item"], {})
        reverts, bugs = hosts.get(merge["repo"], (None, None))
        pull = number_of(merge["change"], r"/pull/(\d+)")
        issue = number_of(about.get("key", ""), r"^issue-(\d+)$")
        against = []
        landed = next((run for run in later if run["stage"] == "landed"), None)
        if not landed:
            against.append({"kind": "unchecked", "what": "its landed check has not finished"})
        elif landed["outcome"] not in GREEN:
            against.append({"kind": "branch", "what": f"the landed check ended `{landed['outcome'] or 'with no outcome'}`"})
        for run in later:
            if run["stage"] == "discoveries":
                for entry in returned(db, run["id"]).get("filed") or []:
                    if isinstance(entry, dict) and entry.get("kind") == "defect":
                        against.append({"kind": "defect", "what": str(entry.get("title", ""))[:120]})
        for revert in reverts or []:
            if merge["commit"] and revert["sha"] == merge["commit"]:
                continue  # the merge is itself a revert, of another change
            names_it = (merge["commit"] and merge["commit"][:10] in revert["message"]) or (pull and re.search(rf"#{pull}\b", revert["message"]))
            if names_it:
                against.append({"kind": "revert", "what": f"reverted by {revert['sha'][:7]}"})
        for bug in bugs or []:
            numbers = [n for n in (pull, issue) if n and n != bug["number"]]
            if bug["at"] >= merge["at"] and any(re.search(rf"#{n}\b", bug["text"]) for n in numbers):
                against.append({"kind": "bug", "what": f"#{bug['number']} {bug['title']}"[:120]})
        out.append({"item": about.get("key", ""), "change": merge["change"], "merged": merge["at"], "repo": merge["repo"], "against": against})
    return out


def findings(data):
    """One entry per check round that sent a change back: was it followed, and by what."""
    out = []
    by_item = {}
    for run in data["runs"]:
        if run["stage"] == "stage-check":
            by_item.setdefault(run["item"], []).append(run)
    for item, rounds in by_item.items():
        for index, this in enumerate(rounds):
            if this["outcome"] != "return":
                continue
            after = next((r for r in rounds[index + 1:] if r["commit"] and r["commit"] != this["commit"]), None)
            out.append({"item": data["items"].get(item, {}).get("key", ""), "at": this["completed"],
                        "then": "no later round" if not after else "approved" if after["outcome"] == "approve" else "sent back again"})
    return out


def gate(db, data, replay=False):
    """One entry per finished gate run: what it decided, on which lines, what the operator answered,
    and what the program said about the same lines.

    `program` says where the program's words come from: `kept` (the gate ran it, and it kept them),
    `replayed`, `before the program` (no gate had run it yet), or one of the three that are named as
    a gate that did not follow the rule: `not run`, `ran, kept nothing`, `kept by another caller`."""
    gates = [run for run in data["runs"] if run["stage"] == "landgate"]
    called = {run["id"]: ran_program(db, run["id"]) for run in gates}
    files = {run["id"]: kept(run["id"]) for run in gates}
    since = min([run["started"] for run in gates if called[run["id"]] or files[run["id"]]] + [told_since() or "9"])
    out = []
    for run in gates:
        value = returned(db, run["id"])
        failed = [line_name(entry.get("line")) for entry in value.get("failed") or [] if isinstance(entry, dict)]
        following = [r for r in data["runs"] if r["item"] == run["item"] and r["stage"] in ("land", "landgate")
                     and (r["completed"], r["started"], r["order"]) > (run["completed"], run["started"], run["order"])]
        entry = {"run": run["id"], "item": data["items"].get(run["item"], {}).get("key", ""), "at": run["started"],
                 "decided": run["outcome"], "failed": failed, "answer": data["asks"].get(run["id"], "") if run["outcome"] == "ask" else "",
                 "then_behind": bool(run["outcome"] == "land" and following and following[0]["stage"] == "land" and following[0]["outcome"] == "behind")}
        words = None
        if files[run["id"]] and called[run["id"]]:
            words, entry["program"] = files[run["id"]], "kept"
        elif files[run["id"]]:
            entry["program"] = "kept by another caller"
        elif called[run["id"]]:
            entry["program"] = "ran, kept nothing"
        elif run["started"] >= since:
            entry["program"] = "not run"
        else:
            entry["program"] = "before the program"
            words = replayed(run["id"]) if replay else None
            if words:
                entry["program"] = "replayed"
        entry["differs"] = []
        for name, line in ((words or {}).get("lines") or {}).items():
            word = line.get("verdict") if isinstance(line, dict) else None
            listed_by_gate = line_name(name) in failed
            why = str(line.get("why", ""))[:200] if isinstance(line, dict) else ""
            if word in MUST_FAIL and not listed_by_gate:
                entry["differs"].append({"line": line_name(name), "how": "the gate passed a line the program did not", "program": why})
            elif word == "holds" and listed_by_gate:
                entry["differs"].append({"line": line_name(name), "how": "the gate failed a line the program holds", "program": why})
        out.append(entry)
    return out


def measure(db, project=None, since=None, offline=False, replay=False):
    data = read(db, project, since)
    hosts = {}
    if not offline:
        for merge in data["merges"]:
            if merge["repo"] and merge["repo"] not in hosts:
                branch = merge["branch"] or (gh(f"repos/{merge['repo']}") or {}).get("default_branch", "")
                hosts[merge["repo"]] = host_side(merge["repo"], branch) if branch else (None, None)
    merged = approvals(db, data, hosts)
    sent_back = findings(data)
    gates = gate(db, data, replay)
    rounds = [run for run in data["runs"] if run["stage"] == "stage-check"]
    lines, answers = {}, {}
    for entry in gates:
        if entry["decided"] == "ask":
            answer = entry["answer"] or "no ask recorded"
            answers[answer] = answers.get(answer, 0) + 1
            for name in entry["failed"] or ["no line named"]:
                slot = lines.setdefault(name, {"asks": 0, "answered_land": 0})
                slot["asks"] += 1
                slot["answered_land"] += entry["answer"] == "land"
    compared = [entry for entry in gates if entry["program"] in ("kept", "replayed")]
    count = lambda kind: sum(any(a["kind"] == kind for a in m["against"]) for m in merged)
    read_all = lambda index: bool(merged) and all(hosts.get(m["repo"], (None, None))[index] is not None for m in merged)
    return {
        "project": project or "every project", "since": since or "the start",
        "approvals": {
            "merged": len(merged), "nothing_against": sum(not m["against"] for m in merged),
            "left_the_branch_red": count("branch"), "defect_filed_at_landing": count("defect"),
            "landing_not_checked_yet": count("unchecked"),
            "reverted": count("revert") if read_all(0) else "not read",
            "named_by_a_bug_issue": count("bug") if read_all(1) else "not read",
            "which": [m for m in merged if m["against"]],
        },
        "findings": {
            "check_rounds": len(rounds), "approved": sum(r["outcome"] == "approve" for r in rounds), "sent_back": len(sent_back),
            "followed_by_another_commit": sum(f["then"] != "no later round" for f in sent_back),
            "then_approved": sum(f["then"] == "approved" for f in sent_back),
            "not_followed": [f for f in sent_back if f["then"] == "no later round"],
        },
        "gate": {
            "decisions": len(gates), "land": sum(g["decided"] == "land" for g in gates), "ask": sum(g["decided"] == "ask" for g in gates),
            "answers": answers, "asks_by_line": dict(sorted(lines.items(), key=lambda kv: -kv[1]["asks"])),
            "said_land_then_behind": sum(g["then_behind"] for g in gates),
            "compared_with_the_program": len(compared),
            "gate_passed_what_the_program_did_not": [dict(d, item=g["item"], at=g["at"], run=g["run"]) for g in compared for d in g["differs"] if "passed" in d["how"]],
            "gate_failed_what_the_program_holds": [dict(d, item=g["item"], at=g["at"], run=g["run"]) for g in compared for d in g["differs"] if "failed" in d["how"]],
            "program_not_followed": [{"item": g["item"], "at": g["at"], "run": g["run"], "how": g["program"]} for g in gates
                                     if g["program"] in ("not run", "ran, kept nothing", "kept by another caller")],
            "before_the_program": sum(g["program"] == "before the program" for g in gates),
        },
    }


# ---- saying it ----------------------------------------------------------------------------------

def share(part, whole):
    return f"{part} of {whole} ({round(100 * part / whole)} %)" if whole else "none yet"


def say(result):
    a, f, g = result["approvals"], result["findings"], result["gate"]
    out = [f"Quality of {result['project']}, since {result['since']}", "",
           "Approvals that held",
           f"  nothing against them later: {share(a['nothing_against'], a['merged'])} merged changes",
           f"  left the landing branch red: {a['left_the_branch_red']}   reverted: {a['reverted']}   "
           f"named by a bug issue: {a['named_by_a_bug_issue']}   a defect filed at landing: {a['defect_filed_at_landing']}   "
           f"landed check not finished: {a['landing_not_checked_yet']}"]
    for merge in a["which"][:12]:
        out.append(f"    {merge['item']}: " + "; ".join(x["what"] for x in merge["against"]))
    out += ["", "Findings acted on",
            f"  {f['check_rounds']} check rounds: {f['approved']} approved, {f['sent_back']} sent the change back",
            f"  sent back, then read again on another commit: {share(f['followed_by_another_commit'], f['sent_back'])}, "
            f"{f['then_approved']} approved on that next round"]
    for round_ in f["not_followed"][:8]:
        out.append(f"    {round_['item']}: sent back at {round_['at']}, no later round")
    out += ["", "The gate",
            f"  {g['decisions']} decisions: {g['land']} land, {g['ask']} ask",
            "  what you answered: " + (", ".join(f"{count} {answer}" for answer, count in sorted(g["answers"].items(), key=lambda kv: -kv[1])) or "nothing yet")]
    for name, slot in g["asks_by_line"].items():
        out.append(f"    {name}: {slot['asks']} ask(s), {slot['answered_land']} answered land")
    out.append(f"  said land, and the land stage then found the change behind: {g['said_land_then_behind']}")
    out.append(f"  gate runs compared with the program: {g['compared_with_the_program']}"
               + (f" ({g['before_the_program']} ran before it: --replay works them out)" if g["before_the_program"] else ""))
    for label, key in (("the gate passed a line the program did not", "gate_passed_what_the_program_did_not"),
                       ("the gate failed a line the program holds", "gate_failed_what_the_program_holds")):
        out.append(f"  {label}: {len(g[key])}")
        for d in g[key][:10]:
            out.append(f"    {d['item']} at {d['at']}, {d['line']}: {d['program']}")
    out.append(f"  gate runs that did not follow the program's rule: {len(g['program_not_followed'])}")
    for miss in g["program_not_followed"][:10]:
        out.append(f"    {miss['item']} at {miss['at']}: {miss['how']} ({miss['run']})")
    return "\n".join(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description="What the factory's checks and its land gate decided, counted.")
    parser.add_argument("--project", help="owner/name; every project when left out")
    parser.add_argument("--since", help="YYYY-MM-DD; from the start when left out")
    parser.add_argument("--json", action="store_true", help="the figures as JSON")
    parser.add_argument("--offline", action="store_true", help="leave GitHub out")
    parser.add_argument("--replay", action="store_true", help="work out the program's words for gate runs older than the program")
    args = parser.parse_args(argv)
    if args.since and not re.match(r"^\d{4}-\d{2}-\d{2}$", args.since):
        parser.error("--since takes a date as YYYY-MM-DD")
    db = sqlite3.connect(f"file:{DB}?mode=ro", uri=True)
    result = measure(db, args.project, args.since, args.offline, args.replay)
    print(json.dumps(result, indent=1) if args.json else say(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
