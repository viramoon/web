"""Reproducible v2 card mappings shared by the Python publisher and Web HTTP tests."""
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_research_library_sources import example, lib, load, save  # noqa: E402


TEMPLATES = {
    "prediction-audit-v1": "prediction",
    "drawdown-audit-v1": "drawdown",
    "expiry-pricing-v1": "expiry",
    "intraday-direction-v1": "intraday",
    "event-surprise-v1": "macro",
    "decision-window-v1": "macro",
    "news-window-v1": "news",
}


def mapping(category):
    baseline = {"prediction": "equal-width-v1", "drawdown": "matched-probability-v1"}
    return {
        "category": category, "verification": "verified", "visibility": "recorded",
        "source_id": "anonymous.v1", "instrument": "SYN", "window_ns": "1800000000000",
        "latency_ns": "1", "timezone": "UTC", "train": 60, "validation": 30,
        "baseline": baseline.get(category, "matched-direction-v1"),
    }


def mapped_example(root):
    manifest, destination, policy = example(root)
    data, grant = load(manifest), load(policy)
    grant["sources"][1]["derive"] = True
    # One additional table may be read, but must not be used for calculation.
    other = {**grant["sources"][1], "gid": 902, "derive": False}
    grant["sources"].append(other)
    save(policy, grant)
    sheet = load(manifest.parent / "原表.json")
    digest = save(manifest.parent / "other.json", {**sheet, "gid": 902})
    original = data["sources"][1]
    data["sources"].append({**original, "gid": 902, "sha256": digest, "input": "other.json",
                            "views": [{**original["views"][0], "id": "other"}]})
    card = {**data["cards"][0], "as_of_ns": "1704067200000000001", "status": "historical",
            "data_gaps": [], "baseline": "基准口径由研究者核对", "cost_bps": "5.0000000000000001"}
    data["cards"] = [
        {**card, "research_id": template, "template": template, "study_scope": mapping(category)}
        for template, category in TEMPLATES.items()
    ]
    ready = data["cards"][0]
    data["cards"].extend([
        {**card, "research_id": "legacy", "status": "awaiting_data",
         "data_gaps": ["Missing original partition"], "baseline": "equal-width-v1"},
        {**ready, "research_id": "refuted", "status": "refuted"},
        {**ready, "research_id": "gaps", "data_gaps": ["Missing original partition"]},
        {**ready, "research_id": "guide", "tables": ["notes"]},
        {**ready, "research_id": "partial", "tables": ["records", "other"]},
        {**ready, "research_id": "earnings", "template": "event-surprise-v1",
         "study_scope": mapping("earnings")},
    ])
    save(manifest, data)
    return manifest, destination, policy


class ScopeTest(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.manifest, self.output, self.access = mapped_example(Path(directory.name))

    def publish(self):
        return lib.manage(self.output, self.access, action="publish", manifest=self.manifest)

    def test_existing_card_identity_and_versioned_mapping(self):
        with TemporaryDirectory() as root:
            manifest, _, policy = example(Path(root))
            original, _, _ = lib.compile_sources(manifest, lib.authorize(policy))
            self.assertEqual(original["cards"][0]["card_digest"],
                             "1a5b7a6534cc3d9d653346f8812434b3f48afbb2d66e18ad2f172247f76ba37f")
        self.assertEqual(self.publish()["cards"], 13)
        self.assertEqual(self.publish()["state"], "unchanged")
        data = load(self.manifest)
        card = data["cards"][0]
        card["study_scope"]["latency_ns"] = "2"
        save(self.manifest, data)
        with self.assertRaisesRegex(lib.Problem, "revision_conflict"):
            self.publish()
        card["version"] += 1
        save(self.manifest, data)
        self.assertEqual(self.publish()["state"], "published")
        self.assertEqual(len(lib.catalog(self.output)["versions"]), 2)

    def test_tightening_grant_changes_index_only_and_rollback_never_reinstates_it(self):
        self.publish()
        old = lib.catalog(self.output)
        before = self.output.read_bytes()
        self.assertEqual(len(old["derivable"]), 1)
        policy = load(self.access)
        policy["sources"][1]["derive"] = False
        save(self.access, policy)
        with self.assertRaisesRegex(lib.Problem, "access_unavailable"):
            lib.manage(self.output, self.access, action="verify")
        self.assertEqual(self.publish()["state"], "unchanged")
        self.assertEqual(before, self.output.read_bytes())
        self.assertEqual(lib.catalog(self.output)["derivable"], [])
        lib.manage(self.output, self.access, action="rollback", target=old["current"])
        self.assertEqual(lib.catalog(self.output)["derivable"], [])
        self.assertEqual(lib.manage(self.output, self.access, action="verify")["state"], "verified")

    def test_bad_refresh_after_derivation_withdrawal_cannot_restore_previous_grant(self):
        self.publish()
        old = self.output.read_bytes()
        policy = load(self.access)
        policy["sources"][1]["derive"] = False
        save(self.access, policy)
        (self.manifest.parent / "other.json").write_bytes(b"changed")
        with self.assertRaisesRegex(lib.Problem, "source_changed"):
            self.publish()
        self.assertEqual(self.output.read_bytes(), old)
        self.assertEqual(lib.catalog(self.output)["derivable"], [])
        self.assertEqual(lib.manage(self.output, self.access, action="verify")["state"], "source_changed")

    def test_scope_is_closed_and_uses_integer_time_and_splits(self):
        grant = lib.authorize(self.access)
        for field, value in [
            ("train", True), ("train", 4), ("validation", "3"), ("category", "expiry"),
            ("verification", "historical"), ("visibility", "today"), ("instrument", "abc"),
            ("timezone", "localtime"), ("source_id", "../path"), ("baseline", "matched-probability-v1"),
            ("latency_ns", "86400000000001"), ("latency_ns", "01"), ("window_ns", 1),
            ("window_ns", "0"), ("window_ns", "31622400000000001"), ("command", "unknown"),
        ]:
            with self.subTest(field=field):
                original = load(self.manifest)
                changed = load(self.manifest)
                changed["cards"][0]["study_scope"][field] = value
                save(self.manifest, changed)
                with self.assertRaises((ValueError, TypeError, KeyError)):
                    lib.compile_sources(self.manifest, grant)
                save(self.manifest, original)
        data = load(self.manifest)
        data["cards"][3]["study_scope"]["window_ns"] = "1800000000001"
        save(self.manifest, data)
        with self.assertRaises(ValueError):
            self.publish()


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--sample":
        source, target, access = mapped_example(Path(sys.argv[2]))
        lib.manage(target, access, action="publish", manifest=source)
    else:
        unittest.main()
