#!/usr/bin/env bash
# Only build a recorded commit present in upstream main's history.
set -euo pipefail
finance=$(mktemp -d)
trap 'rm -rf -- "$finance"' EXIT
sha=$(cat openapi/finance.commit)
[[ $sha =~ ^[0-9a-f]{40}$ ]]
git clone --quiet --no-checkout --single-branch --branch main --no-tags --filter=blob:none \
    https://github.com/viramoon/finance.git "$finance"
git -C "$finance" merge-base --is-ancestor "$sha" refs/remotes/origin/main
case ${GITHUB_EVENT_NAME:-} in
    pull_request|push) scripts/gen-finance-client.sh --check ;;
    *) scripts/gen-finance-client.sh --check-from-finance "$finance" ;;
esac
