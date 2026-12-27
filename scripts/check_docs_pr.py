"""Check Web PR metadata and the changed files in documentation initializations."""

from pathlib import PurePosixPath
import re
import subprocess


def check_pr(pr: dict) -> None:
    head_ref = pr.get("head", {}).get("ref")
    if not head_ref:
        raise ValueError("缺少 PR 来源分支")
    body = pr.get("body") or ""
    if not re.search(r"\bCloses\s+#[1-9][0-9]*\b", body, re.IGNORECASE):
        raise ValueError("PR 描述缺少 Closes #<号>")
    if "测试结果" not in body:
        raise ValueError("PR 描述缺少测试结果")
    if not re.fullmatch(r"issue-[1-9][0-9]*-init", head_ref):
        return

    base = pr.get("base", {}).get("sha") or ""
    if not re.fullmatch(r"[0-9a-f]{40}", base):
        raise ValueError("缺少完整的 PR 基准提交")
    parent = subprocess.check_output(["git", "rev-parse", "HEAD^1"], text=True).strip()
    if parent != base:
        raise ValueError("PR 基准与检出提交不符")

    # Read the merge tree against its first parent. Check both ends of renames.
    changed = subprocess.check_output([
        "git", "diff-tree", "--no-commit-id", "--raw", "-z", "-r",
        "--no-renames", "--ignore-submodules=none", base, "HEAD", "--",
    ])
    fields = changed.split(b"\0")[:-1]
    for entry, name in zip(fields[::2], fields[1::2], strict=True):
        old_mode, new_mode = entry[1:].split()[:2]
        path = PurePosixPath(name.decode())
        if (path.suffix not in {".md", ".yaml", ".yml"}
                or not {old_mode, new_mode} <= {b"000000", b"100644"}):
            raise ValueError(f"初始化范围外文件: {path}")
