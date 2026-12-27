"""Select Web checks from the tested Git trees and verify every job result."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys


# Only an explicit dispatch may select the release suite.
DAILY = ("docs", "offline", "service", "client")
REQUIRED = {
    "docs": {"docs"},
    "offline": {"docs", "offline"},
    "service": {"docs", "offline", "quick"},
    "client": {"docs", "offline", "quick", "client"},
    "full": {"docs", "offline", "core", "client"},
}
JOBS = set.union(*REQUIRED.values())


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
    if (path.startswith(("openapi/finance.", "crates/finance-client/", "scripts/openapi/"))
            or path in {"scripts/gen-finance-client.sh", "scripts/ci-finance-source.sh",
                        ".github/workflows/finance-client.yml"}):
        return "client"
    return "service"


def classify(base, head, pr_head=None):
    """An incomplete diff cannot pass the summary or authorize a full run."""
    if not all(re.fullmatch("[0-9a-f]{40}", sha) for sha in (base, head)):
        return "incomplete"
    try:
        if pr_head is not None:
            parents = subprocess.check_output(["git", "show", "-s", "--format=%P", head], text=True)
            if parents.split() != [base, pr_head]:
                return "incomplete"
        elif base == "0" * 40:  # New push ref has no comparison tree.
            return "client"
        raw = subprocess.check_output([
            "git", "diff-tree", "--no-commit-id", "--raw", "-z", "-r",
            "--no-renames", "--ignore-submodules=none", base, head, "--",
        ])
    except subprocess.CalledProcessError:
        return "incomplete"
    if not raw:
        return "client"
    *fields, end = raw.split(b"\0")
    if end or len(fields) % 2:
        return "incomplete"
    scope = "docs"
    # --no-renames emits a delete and an add. Never split Git paths on whitespace.
    for entry, name in zip(fields[::2], fields[1::2]):
        old_mode, new_mode = entry[1:].split()[:2]
        if not {old_mode, new_mode} <= {b"000000", b"100644", b"100755"}:
            return "client"
        candidate = path_scope(os.fsdecode(name))
        if candidate == "docs" and b"100755" in (old_mode, new_mode):
            return "client"
        scope = max(scope, candidate, key=DAILY.index)
    return scope


def event_scope(event, head, event_name=None):
    if subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() != head:
        return "incomplete"
    if event_name == "workflow_dispatch":
        return "full"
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


def verify(needs, event_name):
    if set(needs) != {"data-guard", *JOBS} or needs["data-guard"]["result"] != "success":
        raise ValueError("Data guard, classification or dependency list failed")
    scope = needs["data-guard"]["outputs"]["scope"]
    if scope not in REQUIRED or (scope == "full") != (event_name == "workflow_dispatch"):
        raise ValueError("Invalid plan or incomplete diff")
    for name in JOBS:
        expected = "success" if name in REQUIRED[scope] else "skipped"
        if needs[name]["result"] != expected:
            raise ValueError(f"{name} did not report {expected}")
    print(f"{scope}: all required Web checks passed")


if __name__ == "__main__":
    if sys.argv[1:] == ["plan"]:
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())
        scope = event_scope(event, os.environ["GITHUB_SHA"], os.environ["GITHUB_EVENT_NAME"])
        print(f"Web checks: {scope} {os.environ['GITHUB_SHA']}")
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            print(f"scope={scope}", file=output)
    elif sys.argv[1:] == ["verify"]:
        verify(json.loads(os.environ["NEEDS"]), os.environ["GITHUB_EVENT_NAME"])
    else:
        raise SystemExit("usage: ci_plan.py plan|verify")
