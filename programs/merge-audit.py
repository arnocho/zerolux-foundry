"""Count merge evidence in a Foundry journal. Never contact the forge or print ticket data."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import sqlite3


def baseline(run):
    checkout = json.loads(run["checkout"] or "{}") or {}
    return checkout.get("baseline", checkout)


def evidence(db, item, runs):
    if not item["merged_at"]:
        return "not_merged"
    land = next((r for r in runs if r["id"] == item["from_run"]), None)
    if not land or land["pack_workflow"] != "land" or land["status"] != "completed":
        return "missing_landing_run"
    prior = [r for r in runs if r["seq"] < land["seq"]]
    review = next((r for r in reversed(prior) if r["pack_workflow"] == "stage-check"), None)
    if not review or review["status"] != "completed" or review["outcome"] != "approve":
        return "no_approval"
    rebuilt = any(r["seq"] > review["seq"] and r["pack_workflow"] == "stage-build" for r in prior)
    mark = baseline(review)
    if (mark.get("worktree") or {}).get("status") != "clean":
        return "review_not_clean"
    head = mark.get("commit")
    if not isinstance(head, str) or not re.fullmatch("[0-9a-f]{40}", head):
        return "missing_review_head"
    writes = []
    for row in db.execute("SELECT data FROM events WHERE run_id=? AND type='integration_operation'", (land["id"],)):
        event = json.loads(row[0])
        if event.get("operation") == "pr.merge" and event.get("result", {}).get("ok") is True:
            writes.append(event["result"].get("result", {}).get("value", {}))
    if len(writes) != 1:
        return "missing_or_ambiguous_receipt"
    value = writes[0]
    enforced = value.get("enforcedConditions")
    if not isinstance(enforced, list) or "head" not in enforced or value.get("outcome") != "applied":
        return "unconfirmed_pin"
    if not item["change"] or (value.get("pr") or {}).get("url") != item["change"]:
        return "missing_or_changed_pull_request"
    pin = (value.get("conditions") or {}).get("head")
    if not pin or (value.get("pr") or {}).get("head_revision") != pin:
        return "missing_or_changed_host_head"
    commit = item["merge_commit"]
    if not commit or (value.get("landed") or {}).get("commit") != commit:
        return "missing_or_changed_merge"
    if pin != head:
        return "different_head_after_build" if rebuilt else "different_head"
    if baseline(land).get("commit") != head:
        return "landing_head_changed"
    if rebuilt:
        return "same_head_after_build"
    return "verified"


def audit(db, since, until):
    db.row_factory = sqlite3.Row
    bounds = db.execute("SELECT julianday(?), julianday(?)", (since, until)).fetchone()
    if None in bounds or bounds[0] >= bounds[1]:
        raise ValueError("Invalid date range")
    summary = Counter()
    items = db.execute("""
        SELECT i.id, m.change, m.merged_at, m.merge_commit, m.from_run
        FROM items i LEFT JOIN item_merges m ON i.id=m.item_id
        WHERE julianday(i.created_at)>=? AND julianday(i.created_at)<?""", tuple(bounds))
    count = missing = 0
    usd = waiting = 0.0
    for item in items:
        runs = list(db.execute("""SELECT id, seq, pack_workflow, status, outcome, checkout, cost_usd
                                  FROM runs WHERE item_id=? ORDER BY seq""", (item["id"],)))
        count += len(runs)
        missing += sum(r["cost_usd"] is None for r in runs)
        usd += sum(r["cost_usd"] or 0 for r in runs)
        waiting += db.execute("""SELECT coalesce(sum(julianday(closed_at)-julianday(opened_at)),0)
            FROM asks WHERE item_id=? AND closed_at IS NOT NULL""", (item["id"],)).fetchone()[0] * 86400
        summary[evidence(db, item, runs)] += 1
    total = sum(summary.values())
    return {"items": total, "runs": count, "evidence": dict(summary),
            "recordedUsd": round(usd, 3), "runsWithoutCost": missing, "closedAskSeconds": round(waiting),
            "ok": total > 0 and summary["verified"] == total}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database", type=Path)
    parser.add_argument("--since", default="1970-01-01")
    parser.add_argument("--until", default="9999-12-31")
    args = parser.parse_args()
    connection = sqlite3.connect(args.database.resolve().as_uri() + "?mode=ro", uri=True)
    try:
        connection.execute("BEGIN")
        report = audit(connection, args.since, args.until)
        print(json.dumps(report, sort_keys=True))
    finally:
        connection.close()
    raise SystemExit(0 if report["ok"] else 1)
