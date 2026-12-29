"""Multi-batch library-sources.v2 union, conflict fail-closed, and study_scope diagnostics tests."""
import copy
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(Path(__file__).resolve().parent))
from scripts import research_library as lib  # noqa: E402
from test_research_library_sources import column, load, paragraph, save  # noqa: E402
from test_research_library_studies import mapping  # noqa: E402


def make_doc_export(parent_id, file_id, tab, revision, heading, body_line):
    return {
        "parent_id": parent_id,
        "file_id": file_id,
        "tab": tab,
        "title": heading,
        "observed_revision": revision,
        "body": {
            "content": [
                paragraph(heading, "HEADING_1"),
                paragraph(body_line),
            ]
        },
    }


def make_sheet_export(parent_id, file_id, gid, revision, rate_text, value_text):
    return {
        "parent_id": parent_id,
        "file_id": file_id,
        "gid": gid,
        "title": f"Sheet {gid}",
        "observed_revision": revision,
        "values": [
            ["Date", "Rate", "Value"],
            ["2025-03-09", rate_text, value_text],
        ],
    }


def write_doc_source(batch_dir, index_num, revision="r1", cutoff_ns="1704067200000000000", body_note="Synthetic prose."):
    file_id = f"doc-file-{index_num:03d}"
    entry_name = f"doc-{index_num:03d}"
    filename = f"{entry_name}.json"
    export_obj = make_doc_export("batch-folder", file_id, "t.0", revision, f"Doc {index_num}", body_note)
    sha = save(batch_dir / filename, export_obj)
    spec = {
        "parent_id": "batch-folder",
        "file_id": file_id,
        "tab": "t.0",
        "revision": revision,
        "cutoff_ns": cutoff_ns,
        "kind": "strategy",
        "input": filename,
        "sha256": sha,
        "views": [{"id": entry_name, "title": f"Doc {index_num}", "role": "body"}],
    }
    rule = {"parent_id": "batch-folder", "file_id": file_id, "tab": "t.0", "display": True, "derive": False}
    return spec, rule, entry_name


def write_sheet_source(batch_dir, index_num, revision="r1", cutoff_ns="1704067200000000001",
                       value_text="10.25", role="data", derive=True):
    file_id = f"sheet-file-{index_num:03d}"
    gid = 1000 + index_num
    entry_name = f"tbl-{index_num:03d}"
    filename = f"{entry_name}.json"
    export_obj = make_sheet_export("batch-folder", file_id, gid, revision, "2.50%", value_text)
    sha = save(batch_dir / filename, export_obj)
    view = {
        "id": entry_name,
        "title": f"Table {index_num}",
        "description": "Synthetic table view.",
        "role": role,
        "first_column": 1,
        "header_row": 1,
        "first_row": 2,
        "last_row": 2,
        "columns": [
            column("Date", "date", "day"),
            column("Rate", "percent", "%"),
            column("Value", "decimal", "points"),
        ],
    }
    if role == "data":
        view["date_column"] = "Date"
    spec = {
        "parent_id": "batch-folder",
        "file_id": file_id,
        "gid": gid,
        "revision": revision,
        "cutoff_ns": cutoff_ns,
        "kind": "kol",
        "input": filename,
        "sha256": sha,
        "views": [view],
    }
    rule = {"parent_id": "batch-folder", "file_id": file_id, "gid": gid, "display": True, "derive": derive}
    return spec, rule, entry_name


def make_card(research_id, docs, tables, *, version=1, with_scope=False, status="historical",
              data_gaps=None, hypothesis="Does synthetic revision hold?", cost_bps="1.2500"):
    card = {
        "research_id": research_id,
        "version": version,
        "template": "prediction-audit-v1",
        "documents": list(docs),
        "tables": list(tables),
        "as_of_ns": "1704067200000000100",
        "hypothesis": hypothesis,
        "counterexamples": ["Delayed synthetic observation"],
        "formula": "hits / total",
        "baseline": "equal-width-v1" if with_scope else "previous direction",
        "cost_bps": cost_bps,
        "data_gaps": [] if data_gaps is None else list(data_gaps),
        "status": status,
        "calendar": "XNYS",
        "cutoffs": "freeze before out-of-sample split",
        "freeze_rule": "lock parameters prior to holdout",
    }
    if with_scope:
        card["study_scope"] = mapping("prediction")
    return card


class MultiBatchLibraryTest(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        for sub in ("authorized", "batch1", "batch2", "published", "analysis"):
            (self.root / sub).mkdir(mode=0o700)
        self.policy = self.root / "authorized" / "access.json"
        self.batch1 = self.root / "batch1"
        self.batch2 = self.root / "batch2"
        self.dest = self.root / "published" / "library.json"

    def write_policy(self, rules):
        dedup = {}
        for rule in rules:
            key = (rule["file_id"], rule.get("gid"), rule.get("tab"))
            dedup[key] = rule
        save(self.policy, {
            "schema": "library-access.v1",
            "valid_until": "2099-03-04T00:00:00Z",
            "sources": list(dedup.values()),
        })

    def test_two_batch_73_plus_6_sources_and_4_plus_3_cards_union_and_rollback(self):
        rules = []
        b1_sources = []
        # Base batch: 30 documents + 43 tables = 73 sources, 4 cards.
        for idx in range(1, 31):
            spec, rule, _ = write_doc_source(self.batch1, idx)
            b1_sources.append(spec)
            rules.append(rule)
        for idx in range(1, 44):
            spec, rule, _ = write_sheet_source(self.batch1, idx)
            b1_sources.append(spec)
            rules.append(rule)
        b1_cards = [
            make_card("base-card-1", ["doc-001"], ["tbl-001"], with_scope=True),
            make_card("base-card-2", ["doc-002"], ["tbl-002"], with_scope=True),
            make_card("base-card-3", ["doc-003"], ["tbl-003"], with_scope=False),
            make_card("base-card-4", ["doc-004"], ["tbl-004"], with_scope=False,
                      status="awaiting_data", data_gaps=["awaiting follow-up window"]),
        ]
        b1_manifest = self.batch1 / "manifest.json"
        save(b1_manifest, {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-11",
            "sources": b1_sources,
            "cards": b1_cards,
        })

        # Follow-up delta batch: 2 documents + 4 tables = 6 sources, 3 cards
        # (including cross-batch reference to doc-001 from batch 1).
        b2_sources = []
        for idx in range(31, 33):
            spec, rule, _ = write_doc_source(self.batch2, idx, cutoff_ns="1704153600000000000")
            b2_sources.append(spec)
            rules.append(rule)
        for idx in range(44, 48):
            spec, rule, _ = write_sheet_source(self.batch2, idx, cutoff_ns="1704153600000000001")
            b2_sources.append(spec)
            rules.append(rule)
        b2_cards = [
            make_card("delta-card-1", ["doc-031"], ["tbl-044"], with_scope=True),
            make_card("delta-card-2", ["doc-032"], ["tbl-045"], with_scope=False),
            make_card("delta-card-3", ["doc-001", "doc-031"], ["tbl-001", "tbl-046"], with_scope=True),
        ]
        b2_cards[0]["as_of_ns"] = "1704153600000000100"
        b2_cards[1]["as_of_ns"] = "1704153600000000100"
        b2_cards[2]["as_of_ns"] = "1704153600000000100"
        save(self.batch2 / "manifest.json", {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-12",
            "sources": b2_sources,
            "cards": b2_cards,
        })
        self.write_policy(rules)

        # Publish base batch alone first (single-batch compatibility).
        first_pub = lib.run(["--publish", str(b1_manifest), str(self.dest), "--policy", str(self.policy)])
        self.assertEqual(first_pub, {
            "state": "published", "documents": 30, "tables": 43, "rows": 43, "cards": 4,
        })
        v1_version = lib.catalog(self.dest)["current"]
        v1_bytes = self.dest.read_bytes()

        # Inspect union of base + delta batch directories against DEST.
        inspected = lib.run([
            "--inspect-batches", str(self.batch1), "--merge-batch", str(self.batch2),
            str(self.dest), "--policy", str(self.policy),
        ])
        self.assertEqual(inspected["state"], "inspected")
        self.assertEqual(inspected["batches"], 2)
        self.assertEqual(inspected["sources"], 79)
        self.assertEqual(inspected["documents"], 32)
        self.assertEqual(inspected["tables"], 47)
        self.assertEqual(inspected["cards"], 7)
        self.assertEqual(inspected["added"], 6)
        self.assertEqual(inspected["removed"], 0)
        self.assertEqual(inspected["changed"], 0)
        self.assertEqual(inspected["conflicts"], [])
        self.assertEqual(inspected["readiness"]["study_ready_count"], 4)
        self.assertEqual(inspected["readiness"]["missing_study_scope_count"], 3)

        # Publish union of batch 1 + batch 2 and verify all 79 sources and 7 cards are retained.
        merged_pub = lib.run([
            "--publish", str(self.batch1), "--merge-batch", str(self.batch2),
            str(self.dest), "--policy", str(self.policy),
        ])
        self.assertEqual(merged_pub, {
            "state": "published", "documents": 32, "tables": 47, "rows": 47, "cards": 7,
        })
        snapshot = load(self.dest)
        self.assertEqual(snapshot["as_of"], "2025-03-12")
        self.assertEqual(len(snapshot["sources"]), 79)
        self.assertEqual(len(snapshot["cards"]), 7)
        # ADR-0005 invariant: study_ready is never persisted into library.json.
        self.assertTrue(all("study_ready" not in card for card in snapshot["cards"]))
        self.assertEqual(
            lib.run(["--publish", "--merge-batch", str(self.batch1), "--merge-batch", str(self.batch2),
                     str(self.dest), "--policy", str(self.policy)])["state"],
            "unchanged",
        )
        self.assertEqual(lib.run(["--verify", str(self.dest), "--policy", str(self.policy)])["state"], "verified")
        self.assertEqual(len(lib.catalog(self.dest)["versions"]), 2)

        # Atomic rollback restores the exact 73-source, 4-card base version.
        rolled = lib.run(["--rollback", v1_version, str(self.dest), "--policy", str(self.policy)])
        self.assertEqual(rolled, {
            "state": "published", "documents": 30, "tables": 43, "rows": 43, "cards": 4,
        })
        self.assertEqual(self.dest.read_bytes(), v1_bytes)
        self.assertEqual(lib.run(["--verify", str(self.dest), "--policy", str(self.policy)])["state"], "verified")

    def test_idempotent_deduplication_and_newer_version_upgrade_preserve_lineage(self):
        d1_spec, d1_rule, _ = write_doc_source(self.batch1, 1, revision="r1")
        t1_spec, t1_rule, _ = write_sheet_source(self.batch1, 1, revision="r1", value_text="10.00")
        t2_spec, t2_rule, _ = write_sheet_source(self.batch1, 2, revision="r1", value_text="20.00")
        c_alpha_v1 = make_card("card-alpha", ["doc-001"], ["tbl-001"], version=1, with_scope=False)
        c_beta_v1 = make_card("card-beta", ["doc-001"], ["tbl-002"], version=1, with_scope=True)
        save(self.batch1 / "manifest.json", {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-11",
            "sources": [d1_spec, t1_spec, t2_spec],
            "cards": [c_alpha_v1, c_beta_v1],
        })

        # Batch 2: identical doc-001@r1 and card-beta@v1, upgraded tbl-001@r2 and card-alpha@v2 (now with study_scope),
        # plus new tbl-003@r1 and card-gamma@v1.
        d1_dup, _, _ = write_doc_source(self.batch2, 1, revision="r1")
        t1_v2, _, _ = write_sheet_source(
            self.batch2, 1, revision="r2", cutoff_ns="1704067200000000050", value_text="15.50",
        )
        t3_spec, t3_rule, _ = write_sheet_source(self.batch2, 3, revision="r1", value_text="30.00")
        c_alpha_v2 = make_card(
            "card-alpha", ["doc-001"], ["tbl-001"], version=2, with_scope=True,
            hypothesis="Upgraded hypothesis with explicit study_scope",
        )
        c_gamma_v1 = make_card("card-gamma", ["doc-001"], ["tbl-003"], version=1, with_scope=True)
        save(self.batch2 / "manifest.json", {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-12",
            "sources": [d1_dup, t1_v2, t3_spec],
            "cards": [c_alpha_v2, copy.deepcopy(c_beta_v1), c_gamma_v1],
        })
        self.write_policy([d1_rule, t1_rule, t2_rule, t3_rule])

        dry = lib.run([
            "--dry-run", str(self.batch1), "--merge-batch", str(self.batch2),
            str(self.dest), "--policy", str(self.policy),
        ])
        self.assertEqual(dry["state"], "checked")
        self.assertEqual(dry["sources"], 4)
        self.assertEqual(dry["cards"], 3)
        dup_ids = {(item["kind"], item["id"], item["version"]) for item in dry["duplicates"]}
        self.assertEqual(dup_ids, {("source", "doc-001", "r1"), ("card", "card-beta", 1)})
        up_map = {(item["kind"], item["id"]): item for item in dry["upgraded"]}
        self.assertEqual(up_map[("source", "tbl-001")]["from_version"], "r1")
        self.assertEqual(up_map[("source", "tbl-001")]["to_version"], "r2")
        self.assertEqual(len(up_map[("source", "tbl-001")]["lineage"]), 2)
        self.assertEqual(up_map[("card", "card-alpha")]["from_version"], 1)
        self.assertEqual(up_map[("card", "card-alpha")]["to_version"], 2)
        self.assertEqual([x["version"] for x in up_map[("card", "card-alpha")]["lineage"]], [1, 2])
        self.assertEqual(dry["missing_study_scope"], [])

        lib.run([
            "--publish", str(self.batch1), "--merge-batch", str(self.batch2),
            str(self.dest), "--policy", str(self.policy),
        ])
        cat = lib.catalog(self.dest)
        self.assertEqual(set(cat["cards"]["card-alpha"].keys()), {"1", "2"})
        published = load(self.dest)
        tbl1 = next(t for t in published["tables"] if t["id"] == "tbl-001")
        self.assertEqual(tbl1["rows"][0][2], "15.50")

        typed_out = self.root / "analysis" / "merged-values.json"
        exported = lib.run([
            "--typed", str(self.batch1), "--merge-batch", str(self.batch2),
            str(typed_out), "--policy", str(self.policy),
        ])
        self.assertEqual(exported, {"state": "exported", "tables": 3})

    def test_same_version_different_digest_fails_closed_for_cards_and_sources(self):
        d1_spec, d1_rule, _ = write_doc_source(self.batch1, 1, revision="r1")
        t1_spec, t1_rule, _ = write_sheet_source(self.batch1, 1, revision="r1", value_text="10.00")
        c1 = make_card("card-conflict", ["doc-001"], ["tbl-001"], version=1, with_scope=True)
        save(self.batch1 / "manifest.json", {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-11",
            "sources": [d1_spec, t1_spec],
            "cards": [c1],
        })
        self.write_policy([d1_rule, t1_rule])

        # Publish batch 1 so we can also confirm failed multi-batch publish leaves DEST intact.
        lib.run(["--publish", str(self.batch1 / "manifest.json"), str(self.dest), "--policy", str(self.policy)])
        original_bytes = self.dest.read_bytes()

        # Case A: Same card (id, version=1) with altered cost_bps -> digest_mismatch.
        d1_dup, _, _ = write_doc_source(self.batch2, 1, revision="r1")
        t1_dup, _, _ = write_sheet_source(self.batch2, 1, revision="r1", value_text="10.00")
        c1_tampered = make_card("card-conflict", ["doc-001"], ["tbl-001"], version=1,
                                with_scope=True, cost_bps="9.5000")
        save(self.batch2 / "manifest.json", {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-12",
            "sources": [d1_dup, t1_dup],
            "cards": [c1_tampered],
        })
        with self.assertRaises(lib.BatchConflict) as ctx:
            lib.run(["--inspect-batches", str(self.batch1), "--merge-batch", str(self.batch2),
                     "--policy", str(self.policy)])
        self.assertEqual(ctx.exception.reason, "revision_conflict")
        self.assertEqual(len(ctx.exception.conflicts), 1)
        self.assertEqual(ctx.exception.conflicts[0]["kind"], "card")
        self.assertEqual(ctx.exception.conflicts[0]["id"], "card-conflict")
        self.assertEqual(ctx.exception.conflicts[0]["reason"], "digest_mismatch")

        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(ROOT / "scripts/research_library.py"),
             "--publish", str(self.batch1), "--merge-batch", str(self.batch2),
             str(self.dest), "--policy", str(self.policy)],
            text=True, capture_output=True,
        )
        self.assertEqual(proc.returncode, 1)
        self.assertFalse(proc.stdout)
        err_payload = json.loads(proc.stderr)
        self.assertEqual(err_payload["state"], "blocked")
        self.assertEqual(err_payload["reason"], "revision_conflict")
        self.assertEqual(err_payload["conflicts"][0]["reason"], "digest_mismatch")
        self.assertNotIn(str(self.root), proc.stderr)
        self.assertEqual(self.dest.read_bytes(), original_bytes)

        # Case B: Same source (id, revision="r1") with altered cell value -> digest_mismatch.
        t1_altered, _, _ = write_sheet_source(self.batch2, 1, revision="r1", value_text="99.99")
        save(self.batch2 / "manifest.json", {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-12",
            "sources": [d1_dup, t1_altered],
            "cards": [make_card("card-conflict", ["doc-001"], ["tbl-001"], version=2, with_scope=True)],
        })
        with self.assertRaises(lib.BatchConflict) as src_ctx:
            lib.run(["--dry-run", str(self.batch1), "--merge-batch", str(self.batch2),
                     str(self.dest), "--policy", str(self.policy)])
        reasons = {(c["kind"], c["id"], c["reason"]) for c in src_ctx.exception.conflicts}
        self.assertIn(("source", "tbl-001", "digest_mismatch"), reasons)

    def test_separate_publications_preserve_source_and_card_history(self):
        def manifest(folder, revision="r2", value="10.25", version=2, stamp="1704067200000000100"):
            doc, doc_rule, _ = write_doc_source(folder, 1)
            table, table_rule, _ = write_sheet_source(folder, 1, revision=revision, value_text=value)
            card = make_card("card-history", ["doc-001"], ["tbl-001"], version=version, with_scope=True)
            card["as_of_ns"] = stamp
            save(folder / "manifest.json", dict(schema="library-sources.v2", target_version=2,
                                                as_of="2025-03-11", sources=[doc, table], cards=[card]))
            return [doc_rule, table_rule]

        self.write_policy(manifest(self.batch1, version=1))
        common = [str(self.dest), "--policy", str(self.policy)]
        publish = ["--publish", str(self.batch1 / "manifest.json"), *common]
        lib.run(publish)
        original = self.dest.read_bytes()
        lib.run(publish)
        for change in [dict(value="99.99"), dict(revision="r1"), dict(stamp="1704067200000000010")]:
            manifest(self.batch2, **change)
            for action in ("--inspect-batches", "--dry-run", "--publish"):
                with self.subTest(change=change, action=action), self.assertRaises(lib.BatchConflict):
                    lib.run([action, str(self.batch2 / "manifest.json"), *common])
                self.assertEqual(self.dest.read_bytes(), original)
            with self.assertRaises(lib.BatchConflict):
                lib.run(["--dry-run", str(self.batch1), "--merge-batch", str(self.batch2), *common])
        manifest(self.batch2, revision="r3", value="99.99")
        lib.run(["--publish", str(self.batch2 / "manifest.json"), *common])
        self.assertNotEqual(self.dest.read_bytes(), original)

    def test_version_downgrade_and_unbumped_dependency_are_rejected(self):
        d1_spec, d1_rule, _ = write_doc_source(self.batch1, 1, revision="r2", cutoff_ns="1704067200000000050")
        t1_spec, t1_rule, _ = write_sheet_source(self.batch1, 1, revision="r2", cutoff_ns="1704067200000000060")
        c_v2 = make_card("card-monotonic", ["doc-001"], ["tbl-001"], version=2, with_scope=True)
        save(self.batch1 / "manifest.json", {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-11",
            "sources": [d1_spec, t1_spec],
            "cards": [c_v2],
        })
        self.write_policy([d1_rule, t1_rule])

        # Card downgrade v2 -> v1 and source downgrade r2 -> r1 in batch 2.
        d1_old, _, _ = write_doc_source(self.batch2, 1, revision="r1", cutoff_ns="1704067200000000010")
        t1_same, _, _ = write_sheet_source(self.batch2, 1, revision="r2", cutoff_ns="1704067200000000060")
        c_v1 = make_card("card-monotonic", ["doc-001"], ["tbl-001"], version=1, with_scope=True)
        save(self.batch2 / "manifest.json", {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-12",
            "sources": [d1_old, t1_same],
            "cards": [c_v1],
        })
        with self.assertRaises(lib.BatchConflict) as down_ctx:
            lib.run(["--inspect-batches", str(self.batch1), "--merge-batch", str(self.batch2),
                     "--policy", str(self.policy)])
        kinds = {(c["kind"], c["id"], c["reason"]) for c in down_ctx.exception.conflicts}
        self.assertIn(("source", "doc-001", "version_downgrade"), kinds)
        self.assertIn(("card", "card-monotonic", "version_downgrade"), kinds)

        # Source upgraded r2 -> r3 in batch 2 while card-monotonic@v2 in batch 1 is NOT bumped -> fail closed.
        t1_r3, _, _ = write_sheet_source(
            self.batch2, 1, revision="r3", cutoff_ns="1704067200000000090", value_text="42.00",
        )
        c_other = make_card("card-other", ["doc-001"], ["tbl-001"], version=1, with_scope=True)
        save(self.batch2 / "manifest.json", {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-12",
            "sources": [t1_r3],
            "cards": [c_other],
        })
        with self.assertRaises(lib.BatchConflict) as dep_ctx:
            lib.run(["--inspect-batches", str(self.batch1), "--merge-batch", str(self.batch2),
                     "--policy", str(self.policy)])
        dep_reasons = {(c["kind"], c["id"], c["reason"]) for c in dep_ctx.exception.conflicts}
        self.assertIn(("card", "card-monotonic", "unbumped_card_dependency"), dep_reasons)

    def test_study_scope_readiness_diagnostics_explain_none_vs_false_vs_true(self):
        d1_spec, d1_rule, _ = write_doc_source(self.batch1, 1)
        t_derivable, t_derivable_rule, _ = write_sheet_source(self.batch1, 1, derive=True, role="data")
        t_display_only, t_display_rule, _ = write_sheet_source(self.batch1, 2, derive=False, role="data")
        t_guide, t_guide_rule, _ = write_sheet_source(self.batch1, 3, derive=False, role="guide")

        cards = [
            make_card("ready-study", ["doc-001"], ["tbl-001"], with_scope=True),
            make_card("legacy-no-scope", ["doc-001"], ["tbl-001"], with_scope=False),
            make_card("blocked-no-derive", ["doc-001"], ["tbl-002"], with_scope=True),
            make_card("blocked-guide-only", ["doc-001"], ["tbl-003"], with_scope=True),
            make_card("blocked-awaiting", ["doc-001"], ["tbl-001"], with_scope=True,
                      status="awaiting_data", data_gaps=["pending validation window"]),
        ]
        save(self.batch1 / "manifest.json", {
            "schema": "library-sources.v2",
            "target_version": 2,
            "as_of": "2025-03-11",
            "sources": [d1_spec, t_derivable, t_display_only, t_guide],
            "cards": cards,
        })
        self.write_policy([d1_rule, t_derivable_rule, t_display_rule, t_guide_rule])

        report = lib.run(["--inspect-batches", str(self.batch1), "--policy", str(self.policy)])
        readiness = report["readiness"]
        self.assertEqual(readiness["study_ready_count"], 1)
        self.assertEqual(readiness["study_not_ready_count"], 3)
        self.assertEqual(readiness["missing_study_scope_count"], 1)
        self.assertEqual(len(report["missing_study_scope"]), 1)
        missing = report["missing_study_scope"][0]
        self.assertEqual(missing["research_id"], "legacy-no-scope")
        self.assertIsNone(missing["study_ready"])
        self.assertEqual(missing["reason"], "missing_study_scope")
        self.assertIn("ADR-0005", missing["explanation"])

        by_id = {c["research_id"]: c for c in readiness["cards"]}
        self.assertIs(by_id["ready-study"]["study_ready"], True)
        self.assertEqual(by_id["ready-study"]["blocking_reasons"], [])
        self.assertIsNone(by_id["legacy-no-scope"]["study_ready"])
        self.assertEqual(by_id["legacy-no-scope"]["blocking_reasons"], ["missing_study_scope"])
        self.assertIs(by_id["blocked-no-derive"]["study_ready"], False)
        self.assertEqual(by_id["blocked-no-derive"]["blocking_reasons"], ["derive_permission_denied"])
        self.assertIs(by_id["blocked-guide-only"]["study_ready"], False)
        self.assertEqual(by_id["blocked-guide-only"]["blocking_reasons"], ["no_data_table"])
        self.assertIs(by_id["blocked-awaiting"]["study_ready"], False)
        self.assertEqual(by_id["blocked-awaiting"]["blocking_reasons"],
                         ["status_awaiting_data", "has_data_gaps"])


if __name__ == "__main__":
    unittest.main()
