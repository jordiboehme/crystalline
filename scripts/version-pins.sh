#!/usr/bin/env bash
#
# The version moves six files together, and CI used to check only two of them.
#
# The workspace Cargo.toml is the authority. fluid/package.json is compared
# against it by the `fluid` job (the UI warns a reader about a version skew when
# the two disagree), docs/evolve.md carries three pins nothing read at all:
# the action ref users copy into their workflow, the binary version that
# workflow downloads, and the prose that tells them pinning both is what makes
# the check reproducible, and release-notes/v<version>.md is the file the
# release workflow publishes as the release page's body - a merge of a version
# bump releases it, so a bump that lands without its notes file fails here, in
# the release PR, before the merge rather than on main after it.
#
# reverie/src/reverie/contract.py is the fifth. Reverie ports
# rules of the CLI's loop runner, and CHECKED_AGAINST there says which version
# somebody last read them against (reverie/docs/crystalline-contract.md).
# A new version waits for that read. The oldest server Reverie accepts
# is another constant, CRYSTALLINE_VERSION, and is not compared here. The chart's
# appVersion beside it is the default tag of the image the release publishes, so
# it moves too.
#
# A bump that updates some of the six files goes green and ships, and every
# reader who copies the docs/evolve.md snippet pins the previous release, or
# the release page ends up untagged.
#
# The examples of the Claude Code runner name the version as well, see below.
#
# So this checks all of them, and fails when a pin is missing as loudly as when
# one is wrong: a docs rewrite that drops a pin, or a release PR that forgets
# the notes file, must not read as agreement.
#
#   bash scripts/version-pins.sh
#
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
pinfile="$root/docs/evolve.md"

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -1)"
if [ -z "$version" ]; then
  echo "::error file=Cargo.toml::no workspace version found in Cargo.toml" >&2
  exit 1
fi

# The three pin forms, in the order docs/evolve.md carries them: the action ref,
# the binary version input and the prose that names the ref again.
pins="$(grep -E -o \
  'crystalline/action@v[0-9]+\.[0-9]+\.[0-9]+|version: v[0-9]+\.[0-9]+\.[0-9]+|`@v[0-9]+\.[0-9]+\.[0-9]+`' \
  "$pinfile" || true)"
count="$(printf '%s' "$pins" | grep -c . || true)"

if [ "$count" != "3" ]; then
  echo "::error file=docs/evolve.md::expected 3 version pins in docs/evolve.md (the action ref, the version input and the prose ref), found $count. The snippet users copy is what pins their workflow, so a dropped pin is not agreement." >&2
  printf '%s\n' "$pins" >&2
  exit 1
fi

bad=0
while read -r pin; do
  [ -n "$pin" ] || continue
  pinned="$(printf '%s' "$pin" | sed -E 's/.*@?v([0-9]+\.[0-9]+\.[0-9]+).*/\1/')"
  if [ "$pinned" != "$version" ]; then
    echo "::error file=docs/evolve.md::docs/evolve.md pins $pin while the workspace Cargo.toml says $version. The version moves six files together: Cargo.toml, docs/evolve.md, fluid/package.json, reverie/src/reverie/contract.py, reverie/chart/Chart.yaml and release-notes/v<version>.md." >&2
    bad=1
  fi
done <<< "$pins"

fluid="$(sed -n 's/.*"version": "\(.*\)".*/\1/p' "$root/fluid/package.json" | head -1)"
if [ "$fluid" != "$version" ]; then
  echo "::error file=fluid/package.json::fluid/package.json says $fluid and the workspace Cargo.toml says $version. Fluid compares its own version against the server's and warns the reader when they differ, so the two are bumped together." >&2
  bad=1
fi

contract="reverie/src/reverie/contract.py"
checked="$(sed -n 's/^CHECKED_AGAINST = "\(.*\)"$/\1/p' "$root/$contract")"
if [ "$checked" != "$version" ]; then
  echo "::error file=$contract::CHECKED_AGAINST in $contract says '$checked' and the workspace Cargo.toml says $version. Read reverie/docs/crystalline-contract.md against this version, port what changed, then set CHECKED_AGAINST to $version." >&2
  bad=1
fi

chart="reverie/chart/Chart.yaml"
app="$(sed -n 's/^appVersion: "\(.*\)"$/\1/p' "$root/$chart")"
if [ "$app" != "$version" ]; then
  echo "::error file=$chart::appVersion in $chart says '$app' and the workspace Cargo.toml says $version. The chart pulls the Reverie image under this tag, and the release publishes it under its version." >&2
  bad=1
fi

# The examples name the version too: the image the runner is built from, the
# tag its guide clones and the image tags in the examples. Somebody copies them, so
# they must not stay behind.
examples="$(cd "$root" && grep -E -H -o \
  'ARG CRYSTALLINE_TAG=[0-9]+\.[0-9]+\.[0-9]+|crystalline-runner:[0-9]+\.[0-9]+\.[0-9]+|--branch v[0-9]+\.[0-9]+\.[0-9]+' \
  examples/runner/Dockerfile examples/docker-claude/stack.yaml examples/kubernetes/*.yaml docs/automation.md || true)"
for need in "examples/runner/Dockerfile:ARG CRYSTALLINE_TAG=" "docs/automation.md:--branch v"; do
  if ! grep -qF -- "$need" <<< "$examples"; then
    echo "::error file=${need%%:*}::${need%%:*} no longer has the pin '${need#*:}'. It names the version somebody gets who follows the example." >&2
    bad=1
  fi
done
while IFS= read -r pin; do
  [ -n "$pin" ] || continue
  if [ "$(printf '%s' "$pin" | sed -E 's/.*[^0-9]([0-9]+\.[0-9]+\.[0-9]+)$/\1/')" != "$version" ]; then
    echo "::error file=${pin%%:*}::${pin%%:*} has ${pin#*:} while the workspace Cargo.toml says $version." >&2
    bad=1
  fi
done <<< "$examples"

# release-notes/v<version>.md must exist, be non-empty and open with an H1
# that carries text: the release workflow's own `notes` job checks the
# same three things before any build starts, and this is what catches a
# missing file earlier, in the release PR, while it is still a one-line fix.
notesfile="$root/release-notes/v$version.md"
if [ ! -s "$notesfile" ]; then
  echo "::error file=release-notes/v$version.md::release-notes/v$version.md is missing or empty. The workspace version on main is always the released one or the one about to be released, so this file is the body the release page for v$version shows; add it in this PR, because merging it releases v$version." >&2
  bad=1
elif ! head -1 "$notesfile" | grep -qE '^# .+'; then
  echo "::error file=release-notes/v$version.md::release-notes/v$version.md must open with an H1 (a line starting with '# ' followed by text), the release's motto." >&2
  bad=1
fi

[ "$bad" = "0" ] || exit 1
echo "version pins: $version (Cargo.toml, 3 pins in docs/evolve.md, fluid/package.json, CHECKED_AGAINST and the chart appVersion in reverie, the runner examples, release-notes/v$version.md)"
