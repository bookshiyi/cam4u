#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$root"

tag="${GITHUB_REF_NAME:?GITHUB_REF_NAME is required}"
version="${tag#v}"
url="https://github.com/bookshiyi/cam4u/releases/latest/download/latest.json"

for attempt in 1 2 3 4 5 6 7 8 9 10; do
    if python3 .github/packaging/release/verify_manifest.py "$url" "$version"; then
        exit 0
    fi
    echo "manifest not ready (attempt ${attempt}/10), retrying…"
    sleep 3
done

echo "::error::published update manifest did not become available"
exit 1
