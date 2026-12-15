"""Only synthetic journals. Run with python3 -IB tests/test_merge_audit.py."""
import importlib.util
import json
from pathlib import Path
import sqlite3
import unittest

spec = importlib.util.spec_from_file_location("audit", Path(__file__).resolve().parents[1] / "merge-audit.py")
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
A, B, C = "a" * 40, "b" * 40, "c" * 40


def mark(head):
    return {"commit": head, "worktree": {"status": "clean"}}


class Receipt(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.executescript("""
        create table items(id, created_at);
        create table runs(id,seq,item_id,pack_workflow,status,outcome,checkout,cost_usd);
        create table item_merges(item_id,merge_commit,merged_at,from_run,change);
        create table events(run_id,type,data);
        create table asks(item_id,opened_at,closed_at);
        insert into items values('i','2026-01-02T00:00:00Z');
        insert into item_merges values('i','commit','2026-01-02T00:02:00Z','land','https://github.com/acme/demo/pull/1');
        insert into asks values('i','2026-01-02T00:00:00Z','2026-01-02T00:01:00Z');
        """)
        self.db.execute("insert into runs values('review',1,'i','stage-check','completed','approve',?,0.25)",
                        (json.dumps(mark(A)),))
        self.db.execute("insert into runs values('land',3,'i','land','completed','landed',?,NULL)",
                        (json.dumps({"baseline": mark(A)}),))
        self.value = {"conditions": {"head": A}, "enforcedConditions": ["head"], "outcome": "applied",
                      "pr": {"head_revision": A, "url": "https://github.com/acme/demo/pull/1"}, "landed": {"commit": C}}
        self.db.execute("update item_merges set merge_commit=?", (C,))

    def event(self, ok=True):
        data = {"operation": "pr.merge", "result": {"ok": ok, "result": {"value": self.value}}}
        self.db.execute("insert into events values('land','integration_operation',?)", (json.dumps(data),))

    def report(self):
        return module.audit(self.db, "2026-01-02", "2026-01-03")

    def test_both_baseline_shapes_and_refused_attempt(self):
        self.event(False)
        self.event()
        result = self.report()
        self.assertTrue(result["ok"])
        self.assertEqual(result["closedAskSeconds"], 60)
        self.assertEqual(result["runsWithoutCost"], 1)
        self.assertNotIn(A, json.dumps(result))

    def test_different_commit_after_build(self):
        self.db.execute("insert into runs values('build',2,'i','stage-build','completed','built',NULL,0)")
        self.value["conditions"]["head"] = B
        self.value["pr"]["head_revision"] = B
        self.event()
        self.assertEqual(self.report()["evidence"], {"different_head_after_build": 1})

    def test_wrong_request(self):
        self.value["pr"]["url"] = "https://github.com/acme/demo/pull/2"
        self.event()
        self.assertFalse(self.report()["ok"])

    def test_changed_pin(self):
        self.value["conditions"]["head"] = B
        self.event()
        self.assertFalse(self.report()["ok"])

    def test_two_writes(self):
        self.event()
        self.event()
        self.assertFalse(self.report()["ok"])

    def test_missing_approval(self):
        self.db.execute("delete from runs where id='review'")
        self.event()
        self.assertFalse(self.report()["ok"])

    def test_no_verified_host_condition(self):
        self.value["enforcedConditions"] = []
        self.event()
        self.assertFalse(self.report()["ok"])

    def test_no_evidence_or_out_of_range(self):
        self.assertFalse(self.report()["ok"])
        self.assertFalse(module.audit(self.db, "2026-01-01", "2026-01-02")["ok"])
        with self.assertRaises(ValueError):
            module.audit(self.db, "malformed", "2026-01-02")


if __name__ == "__main__":
    unittest.main()
