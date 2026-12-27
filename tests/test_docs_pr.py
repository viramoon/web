"""Run the documentation PR checks on synthetic Git merge commits."""

from contextlib import chdir
from pathlib import Path
import subprocess
import tempfile
import unittest

from scripts.check_docs_pr import check_pr


class DocsPrTest(unittest.TestCase):
    def git(self, *args):
        return subprocess.check_output(["git", *args], text=True).strip()

    def setUp(self):
        self.enterContext(chdir(self.enterContext(tempfile.TemporaryDirectory())))
        self.git("init", "-q")
        self.git("config", "user.name", "Synthetic")
        self.git("config", "user.email", "synthetic@example.invalid")
        Path("existing.py").write_text("pass")
        Path("old.md").write_text("example")
        self.git("add", ".")
        self.git("commit", "-qm", "baseline")
        self.base = self.git("rev-parse", "HEAD")

    def merge(self):
        self.git("add", "-A")
        tree = self.git("write-tree")
        tip = self.git("commit-tree", tree, "-p", self.base, "-m", "task")
        head = self.git("commit-tree", tree, "-p", self.base, "-p", tip, "-m", "merge")
        self.git("update-ref", "HEAD", head)

    def check(self, ref="issue-24-init", body="Closes #24\n测试结果", **fields):
        check_pr({"head": {"ref": ref}, "body": body, "base": {"sha": self.base}, **fields})

    def test_init_checks_changes_only_and_requires_the_exact_base(self):
        for name in ("说明.md", "a.yaml", "b.yml"):
            Path(name).write_text("example")
        Path("old.md").unlink()
        self.merge()
        for number in (1, 24):
            self.check(ref=f"issue-{number}-init")
        for sha in ("", self.base[:10], self.git("rev-parse", "HEAD^2")):
            with self.subTest(sha=sha), self.assertRaisesRegex(ValueError, "基准"):
                self.check(base={"sha": sha})

    def test_code_is_rejected_on_all_initializations(self):
        Path("new.py").write_text("pass")
        self.merge()
        for number in (1, 24):
            with self.subTest(number=number), self.assertRaisesRegex(ValueError, "初始化范围"):
                self.check(ref=f"issue-{number}-init")
        self.check(ref="issue-24-update")

    def test_metadata_is_required_on_regular_branches(self):
        with self.assertRaisesRegex(ValueError, "来源分支"):
            self.check(ref="")
        for body in (None, "Refs #24\n测试结果", "Closes #0\n测试结果"):
            with self.subTest(body=body), self.assertRaisesRegex(ValueError, "Closes"):
                self.check(ref="issue-24-update", body=body)
        with self.assertRaisesRegex(ValueError, "测试结果"):
            self.check(ref="issue-24-update", body="Closes #24")

    def test_renaming_code_to_markdown_checks_the_deleted_path(self):
        Path("existing.py").rename("new.md")
        self.merge()
        with self.assertRaisesRegex(ValueError, "初始化范围外文件: existing.py"):
            self.check()

    def test_symlink_named_as_markdown_is_not_a_document(self):
        Path("new.md").symlink_to("existing.py")
        self.merge()
        with self.assertRaisesRegex(ValueError, "初始化范围"):
            self.check()

    def test_executable_mode_change_is_not_a_document_update(self):
        Path("old.md").chmod(0o755)
        self.merge()
        with self.assertRaisesRegex(ValueError, "初始化范围"):
            self.check()

    def test_gitlink_named_as_markdown_is_not_a_document(self):
        self.git("update-index", "--add", "--cacheinfo", f"160000,{self.base},new.md")
        Path("new.md").mkdir()
        self.merge()
        with self.assertRaisesRegex(ValueError, "初始化范围"):
            self.check()
