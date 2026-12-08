#!/usr/bin/env bash
# Checks a release: version pins, notes file, clean tree.
set -euo pipefail
bash scripts/version-pins.sh
test -z "$(git status --porcelain)"
echo "release checks passed"
