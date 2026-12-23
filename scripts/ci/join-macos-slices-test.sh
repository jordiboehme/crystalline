#!/usr/bin/env bash
#
# Tests of join-macos-slices.sh. Needs llvm-lipo-18 (or an Ubuntu 24.04 where
# the script may install it), so no CI job runs it; run it by hand:
#
#   docker run --rm -v "$PWD":/w:ro -w /w ubuntu:24.04 bash scripts/ci/join-macos-slices-test.sh
#
# The slices are a bare Mach-O header and a few bytes: enough for llvm-lipo,
# and no compiler is needed.
set -uo pipefail

script="$(cd "$(dirname "$0")" && pwd)/join-macos-slices.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# macho <file> <cputype bytes> <cpusubtype bytes> <text>: a 64-bit executable
# without load commands.
macho() {
  printf '\xcf\xfa\xed\xfe'"$2$3"'\x02\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00%s' "$4" >"$1"
}
macho "$tmp/arm" '\x0c\x00\x00\x01' '\x00\x00\x00\x00' 'the arm64 slice'
macho "$tmp/intel" '\x07\x00\x00\x01' '\x03\x00\x00\x00' 'the intel slice'
head -c 16 "$tmp/arm" >"$tmp/short"
{ printf 'XXXX'; tail -c +5 "$tmp/intel"; } >"$tmp/nomagic"
: >"$tmp/empty"

failed=0
passed=0

# joins <what> <wanted exit: 0 or not> <arm64> <intel>
joins() {
  local out rc=0 wrote=no
  rm -f "$tmp/out/universal"
  out="$(bash "$script" "$3" "$4" "$tmp/out/universal" 2>&1)" || rc=$?
  [ -e "$tmp/out/universal" ] && wrote=yes
  if { [ "$2" = 0 ] && [ "$rc" -eq 0 ] && [ "$wrote" = yes ]; } ||
    { [ "$2" != 0 ] && [ "$rc" -ne 0 ] && [ "$wrote" = no ]; }; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    printf 'FAIL: %s: exit %s, output written: %s\n%s\n' "$1" "$rc" "$wrote" "$out" >&2
  fi
}

joins 'two good slices' 0 "$tmp/arm" "$tmp/intel"
joins 'swapped slices' fail "$tmp/intel" "$tmp/arm"
joins 'the same slice twice' fail "$tmp/arm" "$tmp/arm"
joins 'a cut off slice' fail "$tmp/short" "$tmp/intel"
joins 'a slice with a broken header' fail "$tmp/arm" "$tmp/nomagic"
joins 'an empty slice' fail "$tmp/arm" "$tmp/empty"
joins 'a missing slice' fail "$tmp/nothing" "$tmp/intel"

echo "join-macos-slices: $passed passed, $failed failed"
[ "$failed" -eq 0 ]
