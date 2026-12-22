#!/usr/bin/env bash
#
# Joins the two thin macOS binaries of a release into one universal binary,
# on Linux, with llvm-lipo.
#
#   bash scripts/ci/join-macos-slices.sh <arm64> <intel> <output>
#
# The inputs are the slices as build.yml made them: signed, verified and run
# there. A signature lives inside its slice and notarization is recorded per
# slice, so a universal file that holds both slices unchanged is signed and
# notarized too. There is no codesign on Linux, so this script proves the
# "unchanged" part instead: it takes each slice out of the joined file again
# and compares it byte for byte with its input. That also catches two inputs
# given in the wrong order. It does not judge what is inside a slice.
#
# <output> is written only when every check passed.
#
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: join-macos-slices.sh <arm64> <intel> <output>" >&2
  exit 2
fi
arm="$1"
intel="$2"
out="$3"

fail() {
  echo "::error::$1" >&2
  exit 1
}

for f in "$arm" "$intel"; do
  [ -f "$f" ] && [ -s "$f" ] || fail "the slice '$f' is missing or empty"
done

lipo=llvm-lipo-18
if ! command -v "$lipo" >/dev/null; then
  retry="$(cd "$(dirname "$0")" && pwd)/retry.sh"
  sudo=''
  [ "$(id -u)" -eq 0 ] || sudo=sudo
  "$retry" 5 ${sudo:+"$sudo"} apt-get update -qq
  "$retry" 5 ${sudo:+"$sudo"} apt-get install -y -qq --no-install-recommends llvm-18
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

"$lipo" -create "$arm" "$intel" -output "$tmp/universal" \
  || fail "llvm-lipo could not join '$arm' and '$intel'"
"$lipo" "$tmp/universal" -verify_arch arm64 x86_64 \
  || fail "the joined file does not hold both arm64 and x86_64"

# unchanged <arch> <input>
unchanged() {
  "$lipo" "$tmp/universal" -thin "$1" -output "$tmp/$1" \
    || fail "could not take the $1 slice out of the joined file"
  cmp "$tmp/$1" "$2" \
    || fail "the $1 slice of the joined file is not the file '$2'"
}
unchanged arm64 "$arm"
unchanged x86_64 "$intel"

mkdir -p "$(dirname "$out")"
mv "$tmp/universal" "$out"
chmod 755 "$out"
echo "joined $arm and $intel into $out"
