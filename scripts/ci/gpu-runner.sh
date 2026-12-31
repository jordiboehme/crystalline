#!/usr/bin/env bash
# Prepares one of GitHub's Windows machines for the tests of the GPU add-on.
#
#   bash scripts/ci/gpu-runner.sh developer-mode-off
#   bash scripts/ci/gpu-runner.sh add-on <zip>
#   bash scripts/ci/gpu-runner.sh collector
#
# developer-mode-off  GitHub's image has Developer Mode on, and people do not.
# add-on              What `crystalline gpu install` does, without a release:
#                     the files of the zip, without its manifest, in a new
#                     state folder. The tests check every file and find the
#                     folder in CRYSTALLINE_TEST_GPU_ADDON.
# collector           Points the name of Microsoft's telemetry collector to
#                     this machine, so nothing leaves it.
#
# All of it changes the machine, so it refuses to run on any that GitHub did
# not make for one job.
set -euo pipefail

die() {
    echo "::error::gpu-runner: $*" >&2
    exit 1
}

if [ "${GITHUB_ACTIONS:-}" != true ] || [ "${RUNNER_ENVIRONMENT:-}" != github-hosted ] \
    || [ "${RUNNER_OS:-}" != Windows ]; then
    die "this changes the machine and runs only on a Windows machine of GitHub's"
fi

root="$(cd "$(dirname "$0")/../.." && pwd)"
collector=mobile.events.data.microsoft.com

case "${1:-}" in
    developer-mode-off)
        reg add 'HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock' \
            //v AllowDevelopmentWithoutDevLicense //t REG_DWORD //d 0 //f
        ;;
    add-on)
        zip="${2:?the zip of the add-on}"
        version="$(awk '$1 == "version" { print $2 }' "$root/crates/core/src/addon/pins.txt")"
        folder="$(cygpath -u "$RUNNER_TEMP")/gpu-state/addons/gpu/$version"
        mkdir -p "$folder"
        "$(cygpath -u "$SYSTEMROOT")/System32/tar.exe" -xf "$(cygpath -w "$zip")" -C "$(cygpath -w "$folder")"
        rm "$folder/manifest.json"
        printf '%s\n' "CRYSTALLINE_TEST_GPU_ADDON=$RUNNER_TEMP\\gpu-state" >> "$GITHUB_ENV"
        ;;
    collector)
        printf '\r\n127.0.0.1 %s\r\n' "$collector" >> "$(cygpath -u "$SYSTEMROOT")/System32/drivers/etc/hosts"
        ipconfig //flushdns > /dev/null
        ;;
    *) die "unknown step '${1:-}'" ;;
esac
