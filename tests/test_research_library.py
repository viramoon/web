"""Exercise the private, offline packer with synthetic exports only."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from scripts.research_library import publish


def paragraph(text, style="NORMAL_TEXT"):
    return {"paragraph": {
        "paragraphStyle": {"namedStyleType": style},
        "elements": [{"textRun": {"content": text + "\n"}}],
    }}


class ResearchLibraryTest(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        self.output = root / "private" / "snapshot.json"
        self.output.parent.mkdir(mode=0o700)
        self.manifest = root / "manifest.json"
        self.manifest.write_text(json.dumps({
            "as_of": "2025-01-02",
            "documents": [{"id": "research", "kind": "strategy", "input": "article.json",
                           "title": "Synthetic", "file_id": "doc"}],
            "tables": [{"id": "stat", "kind": "kol", "input": "stats.csv", "file_id": "sheet",
                        "title": "Statistics", "description": "Example", "date_column": "Day",
                        "gid": 123}]
        }), encoding="utf-8")
        self.table = root / "stats.csv"
        self.table.write_text('Day,Rate,Sample\n2025-01-02,50.0%,"1,004.1000"\n', encoding="utf-8-sig")
        self.doc = root / "article.json"
        self.doc.write_text(json.dumps({"tabs": [{"documentTab": {"body": {"content": [
            paragraph("Synthetic", "TITLE"), paragraph("Notes", "HEADING_1"),
            paragraph("First"), paragraph("Second"),
            {"table": {"tableRows": [
                {"tableCells": [{"content": [paragraph(text)]}]} for text in ("Metric", "Coverage")
            ]}}, paragraph("After")
        ]}}}]}), encoding="utf-8")

    def test_convert_in_order(self):
        publish(self.manifest, self.output)
        result = json.loads(self.output.read_text(encoding="utf-8"))
        self.assertEqual(self.output.stat().st_mode & 0o777, 0o600)
        self.assertEqual(result["documents"][0]["sections"][0], {
            "heading": "Notes", "body": "First\nSecond", "table": [["Metric"], ["Coverage"]]
        })
        self.assertEqual(result["documents"][0]["sections"][1]["body"], "After")
        self.assertEqual(result["tables"][0]["rows"], [["2025-01-02", "50.0%", "1,004.1000"]])
        self.assertTrue(result["tables"][0]["source_url"].endswith("edit#gid=123"))

    def test_failed_refresh_keeps_old_content(self):
        publish(self.manifest, self.output)
        original = self.output.read_bytes()
        for text in ("Day,Day\n", "Day,Value\nbroken\n", "Other,Value\n"):
            self.table.write_text(text, encoding="utf-8")
            with self.assertRaises(ValueError):
                publish(self.manifest, self.output)
            self.assertEqual(self.output.read_bytes(), original)

    def test_reject_additional_private_tab_and_symlink(self):
        self.doc.write_text('{"tabs":[{},{}]}', encoding="utf-8")
        with self.assertRaises(ValueError):
            publish(self.manifest, self.output)
        self.doc.unlink()
        self.doc.symlink_to(self.table)
        with self.assertRaises(ValueError):
            publish(self.manifest, self.output)
        self.assertFalse(self.output.exists())
