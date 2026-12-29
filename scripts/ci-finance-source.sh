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
# Older contract pairs predate the public grammar. Once either side carries
# it, require both, including on CI paths which skip the Rust exporter.
projection=src/market-names.json
policy=python/fertile_finance/core/market_policy.json
if [[ -e $projection || -n $(git -C "$finance" ls-tree "$sha" -- "$policy") ]]; then
    git -C "$finance" archive "$sha" scripts/export_market_reference.py "$policy" |
        tar -xm -C "$finance"
    python3 -I -B "$finance/scripts/export_market_reference.py" --check "$projection"
fi
case ${GITHUB_EVENT_NAME:-} in
    pull_request|push) scripts/gen-finance-client.sh --check ;;
    *) scripts/gen-finance-client.sh --check-from-finance "$finance" ;;
esac
