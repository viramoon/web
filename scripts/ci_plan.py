"""Select Web checks from the tested Git trees and verify every job result."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys


# Each scope includes all checks from the narrower scopes.
SCOPES = ("docs", "offline", "service", "full")
JOBS = ("docs", "offline", "core", "client")


def path_scope(path):
    if (path in {"README.md", "RUNBOOK.md", "AGENTS.md", ".github/pull_request_template.md",
                 "config/README.md", "migrations/README.md", "ops/site-watchdog/README.md"}
            or path.startswith(("docs/", ".agents/skills/", ".github/ISSUE_TEMPLATE/")) and path.endswith(".md")
            or path.startswith(("src/", "tests/")) and path.endswith("/README.md")):
        return "docs"
    if (path in {"scripts/research_library.py", "scripts/check_docs_pr.py", "tests/test_docs_pr.py",
                 "tests/test_runbook_rollback.py"}
            or re.fullmatch(r"tests/test_(research_library|site_watchdog)\w*\.py", path)
            or re.fullmatch(r"ops/site-watchdog/(watchdog\w*\.py|config\.example\.json)", path)):
        return "offline"
    if (path in {"src/database.rs", "tests/api/database.rs", "src/telemetry.rs", "tests/telemetry_cli.rs"}
            or re.fullmatch(r"(migrations/[^/]+\.sql|\.sqlx/query-[\da-f]+\.json|src/(blog|database)/.+\.rs)", path)):
        return "service"
    # Includes APIs, streams, clients, permissions, trading, workflows and this classifier.
    return "full"


def classify(base, head, pr_head=None):
    """An incomplete diff schedules everything and cannot pass the summary."""
    if not all(re.fullmatch("[0-9a-f]{40}", sha) for sha in (base, head)):
        return "incomplete"
    try:
        if pr_head is not None:
            parents = subprocess.check_output(["git", "show", "-s", "--format=%P", head], text=True)
            if parents.split() != [base, pr_head]:
                return "incomplete"
        elif base == "0" * 40:  # New push ref has no comparison tree.
            return "full"
        raw = subprocess.check_output([
            "git", "diff-tree", "--no-commit-id", "--raw", "-z", "-r",
            "--no-renames", "--ignore-submodules=none", base, head, "--",
        ])
    except subprocess.CalledProcessError:
        return "incomplete"
    if not raw:
        return "full"
    *fields, end = raw.split(b"\0")
    if end or len(fields) % 2:
        return "incomplete"
    scope = "docs"
    # --no-renames emits a delete and an add. Never split Git paths on whitespace.
    for entry, name in zip(fields[::2], fields[1::2]):
        old_mode, new_mode = entry[1:].split()[:2]
        if not {old_mode, new_mode} <= {b"000000", b"100644", b"100755"}:
            return "full"
        candidate = path_scope(os.fsdecode(name))
        if candidate == "docs" and b"100755" in (old_mode, new_mode):
            return "full"
        scope = max(scope, candidate, key=SCOPES.index)
    return scope


def event_scope(event, head):
    if subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() != head:
        return "incomplete"
    if "pull_request" in event:
        changes = event.get("changes", {})
        if event["action"] == "ready_for_review" or (
                event["action"] == "edited" and "base" not in changes and changes.keys() & {"body", "title"}):
            return "docs"
        pr = event["pull_request"]
        return classify(pr["base"]["sha"], head, pr["head"]["sha"])
    if event["after"] != head:
        return "incomplete"
    return classify(event["before"], head)


def verify(needs):
    if set(needs) != {"data-guard", *JOBS} or needs["data-guard"]["result"] != "success":
        raise ValueError("Data guard, classification or dependency list failed")
    scope = needs["data-guard"]["outputs"]["scope"]
    if scope not in SCOPES:
        raise ValueError("Invalid plan or incomplete diff")
    for index, name in enumerate(JOBS):
        expected = "success" if index <= SCOPES.index(scope) else "skipped"
        if needs[name]["result"] != expected:
            raise ValueError(f"{name} did not report {expected}")
    print(f"{scope}: all required Web checks passed")


if __name__ == "__main__":
    if sys.argv[1:] == ["plan"]:
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())
        scope = event_scope(event, os.environ["GITHUB_SHA"])
        print(f"Web checks: {scope}")
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            print(f"scope={scope}", file=output)
    elif sys.argv[1:] == ["verify"]:
        verify(json.loads(os.environ["NEEDS"]))
    else:
        raise SystemExit("usage: ci_plan.py plan|verify")
