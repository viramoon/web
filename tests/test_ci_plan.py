"""Exercise real tree changes and the required Web CI results without network access."""

from contextlib import chdir
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import yaml

from scripts.ci_plan import classify, event_scope, path_scope, verify


ROOT = Path(__file__).resolve().parents[1]


class PlanTest(unittest.TestCase):
    def git(self, *args):
        return subprocess.check_output(["git", *args], text=True).strip()

    def setUp(self):
        self.enterContext(chdir(self.enterContext(tempfile.TemporaryDirectory())))
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Synthetic")
        self.git("config", "user.email", "synthetic@example.invalid")
        for path in ("AGENTS.md", "src/auth.rs", "migrations/1.sql", "scripts/research_library.py"):
            Path(path).parent.mkdir(exist_ok=True)
            Path(path).write_text("base")
        self.git("add", ".")
        self.git("commit", "-qm", "base")
        self.base = self.git("rev-parse", "HEAD")

    def merge(self):
        self.git("add", "-A")
        tree = self.git("write-tree")
        tip = self.git("commit-tree", tree, "-p", self.base, "-m", "task")
        head = self.git("commit-tree", tree, "-p", self.base, "-p", tip, "-m", "merge")
        self.git("update-ref", "HEAD", head)
        pr = {"base": {"sha": self.base}, "head": {"sha": tip}}
        return {"pull_request": pr, "action": "synchronize"}, head

    def test_documents_and_skill_text_only(self):
        Path("AGENTS.md").unlink()
        Path(".agents/skills/web").mkdir(parents=True)
        Path(".agents/skills/web/SKILL.md").write_text("description")
        event, head = self.merge()
        self.assertEqual(event_scope(event, head), "docs")
        self.assertEqual(event_scope({"before": self.base, "after": head}, head), "docs")

    def test_deleted_or_renamed_code_is_not_documentation(self):
        Path("src/auth.rs").rename("README.md")
        event, head = self.merge()
        self.assertEqual(event_scope(event, head), "full")
        event.update(action="edited", changes={"body": {"from": ""}})
        self.assertEqual(event_scope(event, head), "docs")
        event["changes"]["base"] = {"ref": {"from": "old"}}
        self.assertEqual(event_scope(event, head), "full")

    def test_mixed_changes_use_the_union(self):
        Path("AGENTS.md").write_text("new docs")
        Path("scripts/research_library.py").write_text("pass")
        self.assertEqual(event_scope(*self.merge()), "offline")
        Path("migrations/1.sql").unlink()
        self.assertEqual(event_scope(*self.merge()), "service")
        Path("openapi").mkdir()
        Path("openapi/finance.commit").write_text(self.base)
        self.assertEqual(event_scope(*self.merge()), "full")

    def test_executable_or_symlink_cannot_hide_under_a_doc_path(self):
        Path("AGENTS.md").chmod(0o755)
        self.assertEqual(event_scope(*self.merge()), "full")
        Path("AGENTS.md").unlink()
        Path("AGENTS.md").symlink_to("src/auth.rs")
        self.assertEqual(event_scope(*self.merge()), "full")

    def test_missing_or_mismatched_comparison_is_not_green(self):
        Path("AGENTS.md").unlink()
        event, head = self.merge()
        self.assertEqual(classify("", head), "incomplete")
        self.assertEqual(classify(self.base, head, self.base), "incomplete")
        self.assertEqual(event_scope(event, self.base), "incomplete")
        self.assertEqual(event_scope({"before": self.base, "after": self.base}, head), "incomplete")
        self.assertEqual(event_scope({"before": "0" * 40, "after": head}, head), "full")
        self.assertEqual(classify(head, head), "full")

    def test_service_paths_and_conservative_defaults(self):
        for path in ("docs/api.md", "src/auth/README.md", "RUNBOOK.md"):
            self.assertEqual(path_scope(path), "docs")
        for path in ("ops/site-watchdog/watchdog_notify.py", "tests/test_research_library.py"):
            self.assertEqual(path_scope(path), "offline")
        for path in ("migrations/2.sql", ".sqlx/query-abcd.json", "src/telemetry.rs"):
            self.assertEqual(path_scope(path), "service")
        for path in ("openapi/web.openapi.json", "openapi/finance.market-ws.schema.json",
                     "crates/finance-client/src/lib.rs", "scripts/gen-finance-client.sh",
                     "src/market_stream.rs", "src/subaccounts.rs", "src/auth.rs", "src/lib.rs",
                     ".github/workflows/service.yml", "scripts/ci_plan.py", "new/file.md",
                     ".agents/skills/new/scripts/probe.py"):
            with self.subTest(path=path):
                self.assertEqual(path_scope(path), "full")

    def test_only_main_history_can_supply_the_finance_exporter(self):
        Path("openapi").mkdir()
        Path("scripts/gen-finance-client.sh").write_text(
            '#!/bin/sh\nset -eu\ntest "$1" = --check-from-finance\n'
            'git -C "$2" rev-parse refs/remotes/origin/main > generated\n'
        )
        Path("scripts/gen-finance-client.sh").chmod(0o755)
        # Redirect just the expected upstream into this temporary repository.
        env = dict(os.environ, GIT_CONFIG_COUNT="1",
                   GIT_CONFIG_KEY_0=f"url.{Path.cwd().as_uri()}.insteadOf",
                   GIT_CONFIG_VALUE_0="https://github.com/viramoon/finance.git",
                   GIT_ALLOW_PROTOCOL="file")
        tip = self.git("commit-tree", self.git("write-tree"), "-p", self.base, "-m", "pr")
        self.git("update-ref", "refs/heads/review", tip)
        for sha in (tip, self.base[:7], self.base):
            with self.subTest(sha=sha):
                Path("openapi/finance.commit").write_text(sha + "\n")
                result = subprocess.run(["bash", ROOT / "scripts/ci-finance-source.sh"],
                                        env=env, capture_output=True)
                self.assertEqual(result.returncode == 0, sha == self.base, result.stderr)
                self.assertEqual(Path("generated").exists(), sha == self.base)
        self.assertEqual(Path("generated").read_text().strip(), self.base)


class SummaryTest(unittest.TestCase):
    def test_missing_failed_cancelled_or_skipped_required_check_is_rejected(self):
        for scope, required in (("docs", {"docs"}), ("offline", {"docs", "offline"}),
                                ("service", {"docs", "offline", "core"}),
                                ("full", {"docs", "offline", "core", "client"})):
            needs = {name: {"result": "success" if name in required else "skipped"}
                     for name in ("docs", "offline", "core", "client")}
            needs["data-guard"] = {"result": "success", "outputs": {"scope": scope}}
            verify(needs)
            for name in needs:
                missing = needs.copy()
                del missing[name]
                with self.assertRaises(ValueError):
                    verify(missing)
                for status in ("failure", "cancelled", "skipped", "success", ""):
                    if status != needs[name]["result"]:
                        with self.subTest(scope=scope, name=name, status=status), self.assertRaises(ValueError):
                            verify({**needs, name: {**needs[name], "result": status}})
        for invalid in ("incomplete", "", "unknown"):
            needs["data-guard"]["outputs"]["scope"] = invalid
            with self.assertRaises(ValueError):
                verify(needs)

    def test_trigger_scope_and_summary_wiring(self):
        workflow = yaml.load((ROOT / ".github/workflows/service.yml").read_text(), Loader=yaml.BaseLoader)
        self.assertEqual(set(workflow["on"]["pull_request"]), {"types"})
        self.assertIn("edited", workflow["on"]["pull_request"]["types"])
        self.assertEqual(set(workflow["on"]["push"]["branches"]), {"main", "ha-runthrough"})
        group = workflow["concurrency"]["group"]
        for key in ("github.repository", "github.workflow", "github.event.pull_request.number",
                    "github.run_id", "github.run_attempt == 1", "metadata"):
            self.assertIn(key, group)
        self.assertEqual(workflow["concurrency"]["cancel-in-progress"],
                         "${{ github.run_attempt == 1 && github.event_name == 'pull_request' && github.event.action == 'synchronize' }}")
        jobs = workflow["jobs"]
        self.assertEqual(jobs["summary"]["if"], "always()")
        self.assertEqual(set(jobs["summary"]["needs"]), set(jobs) - {"summary"})
        self.assertIn("Web PR metadata", jobs["summary"]["name"])
        self.assertIn("Web CI", jobs["summary"]["name"])
        self.assertEqual(jobs["summary"]["steps"][-1]["env"]["NEEDS"], "${{ toJSON(needs) }}")
        self.assertIn("ci_plan.py verify", jobs["summary"]["steps"][-1]["run"])
        self.assertIn("ci_plan.py plan", jobs["data-guard"]["steps"][-1]["run"])
        self.assertNotIn("if", jobs["docs"])
        self.assertNotIn("services", jobs["offline"])
        for name in ("offline", "core", "client"):
            self.assertEqual(jobs[name]["needs"], "data-guard")
            self.assertIn("needs.data-guard.outputs.scope", jobs[name]["if"])
