#!/usr/bin/env bash
# Builds the optional GPU add-on for Windows x64 from pinned Microsoft
# packages: crystalline-gpu-v<version>-windows-amd64.zip.
#
#   bash scripts/gpu-addon.sh <out-dir> <crystalline-version>
#   bash scripts/gpu-addon.sh --self-test
#
# crates/core/src/addon/pins.txt is the only source of addresses, hashes and
# file names. The binary compiles the same file in and checks an installed
# add-on against it, so nothing of it is repeated here. Nothing from a
# package is run, only the files the table names are unpacked.
#
# The zip is reproducible: sorted names, one fixed time, no extra fields, no
# trace of the machine. It is written here byte by byte, because neither
# `zip` nor `unzip` is in the runner's Git Bash and the zip writers that are
# there record times. The compressed bytes come from gzip, so one gzip always
# gives one digest; the gzip of macOS and GNU gzip compress differently, so
# a zip built on a Mac has other bytes than the release's (the files inside
# are the same).
#
# Runs on macOS (bash 3.2, BSD tools) and in Git Bash on Windows.
# Reading a zip needs bsdtar, which both systems ship as their tar.
#
# --self-test builds twice, in other folders and at another time, compares the
# digests, reads the zip back with tar, and proves that a damaged package or file, a
# name outside the table, a D3D12 folder and a Visual C++ runtime file are
# refused. It also looks into the DLLs for the switch of Microsoft's telemetry.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
pins="$root/crates/core/src/addon/pins.txt"

die() {
    echo "::error::gpu-addon: $*" >&2
    exit 1
}

usage() {
    echo "usage: gpu-addon.sh <out-dir> <crystalline-version> | --self-test" >&2
    exit 2
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum < "$1" | cut -d' ' -f1
    else
        shasum -a 256 < "$1" | cut -d' ' -f1
    fi
}

# BSD wc pads its number with blanks, the arithmetic drops them.
bytes_of() {
    echo $(($(wc -c < "$1")))
}

# The tar that reads zip files. In Git Bash the plain `tar` is GNU tar, which
# cannot, and Windows keeps its own in System32.
zip_tar() {
    local tar=tar
    if [ -n "${SYSTEMROOT:-}" ]; then
        tar="$SYSTEMROOT/System32/tar.exe"
    fi
    "$tar" "$@"
}

# ---------------------------------------------------------------------------
# The pin table.

addon_version() {
    awk '$1 == "version" { print $2 }' "$pins"
}

# "<number> <url> <sha256>" of every package.
packages() {
    awk '$1 == "package" { print ++n, $2, $3 }' "$pins"
}

# "<package number> <sha256> <bytes> <name> <path>" of every file. A file
# belongs to the package line above it.
files() {
    awk '
        $1 == "package" { n++; next }
        /^#/ || NF == 0 || $1 == "version" { next }
        { print n, $1, $2, $3, $4 }
    ' "$pins"
}

# What may never be in the add-on, whatever the table says: the preview
# Agility SDK in the D3D12 folder and the Visual C++ runtime. Neither may be
# passed on by us. Reads names and paths, one per line.
refuse_forbidden() {
    local path lower
    while IFS= read -r path; do
        # shellcheck disable=SC1003
        lower="$(printf '%s' "$path" | tr '[:upper:]\\' '[:lower:]/')"
        case "/$lower" in
            */d3d12/*) die "$path lies in the D3D12 folder, which may not be shipped" ;;
        esac
        case "${lower##*/}" in
            msvcp*.dll | vcruntime*.dll | concrt*.dll | vccorlib*.dll | ucrtbase*.dll)
                die "$path is a Visual C++ runtime file, which may not be shipped"
                ;;
        esac
    done
}

# The names in "$1", one per line, are exactly the files of the table plus
# manifest.json.
check_names() {
    local names="$1" want name
    refuse_forbidden < "$names"
    want="$( (files | awk '{ print $4 }'; echo manifest.json) | LC_ALL=C sort)"
    while IFS= read -r name; do
        grep -qxF -- "$name" <<< "$want" || die "$name is not in the pin table"
    done < "$names"
    [ "$(LC_ALL=C sort "$names")" = "$want" ] || die "a file of the pin table is missing"
}

# ---------------------------------------------------------------------------
# Packages and files.

# The local file of package number "$2" with the address "$3" in "$1".
package_file() {
    echo "$1/$2/${3##*/}"
}

# Downloads every package into a folder of its own under "$1". A transfer
# under 10 kB/s for 30 seconds counts as stalled and is tried again. No new
# try starts after 10 minutes and none runs longer than that, so one package
# takes 20 minutes at the most.
download() {
    local dir="$1" n url sha file
    while read -r n url sha; do
        file="$(package_file "$dir" "$n" "$url")"
        mkdir -p "${file%/*}"
        echo "gpu-addon: downloading ${url##*/}"
        curl -fsSL --proto '=https' --proto-redir '=https' --connect-timeout 30 \
            --speed-limit 10000 --speed-time 30 --max-time 600 \
            --retry 5 --retry-all-errors --retry-max-time 600 -o "$file" "$url" < /dev/null \
            || die "the download of $url failed"
    done < <(packages)
}

check_packages() {
    local dir="$1" n url sha got
    while read -r n url sha; do
        got="$(sha256_of "$(package_file "$dir" "$n" "$url")")"
        [ "$got" = "$sha" ] || die "${url##*/} has the SHA-256 $got, the pin table says $sha"
    done < <(packages)
}

# Puts every file of the table into "$2" under its name in the add-on, from
# the packages in "$1", with "$3" as the folder to unpack into.
stage_files() {
    local dir="$1" stage="$2" unpack="$3"
    local n sha bytes name path url package from
    while read -r n sha bytes name path; do
        url="$(packages | awk -v n="$n" '$1 == n { print $2 }')"
        package="$(package_file "$dir" "$n" "$url")"
        case "$package" in
            *.zip | *.nupkg)
                mkdir -p "$unpack/$n"
                # Only this one member, into a folder of the package's own.
                (cd "$unpack/$n" && zip_tar -xf "$package" "$path") \
                    || die "${url##*/} has no $path"
                from="$unpack/$n/$path"
                ;;
            *)
                [ "${url##*/}" = "$path" ] || die "$path is not the text at $url"
                from="$package"
                ;;
        esac
        [ -f "$from" ] && [ ! -L "$from" ] || die "$path in ${url##*/} is not a plain file"
        [ "$(bytes_of "$from")" = "$bytes" ] || die "$name does not have $bytes bytes"
        [ "$(sha256_of "$from")" = "$sha" ] || die "$name does not have the pinned SHA-256"
        cp "$from" "$stage/$name"
    done < <(files)
}

# {"version": .., "files": [{"name", "sha256", "bytes"}]}. The version is the
# add-on's, not Crystalline's, so the zip stays the same from one release to
# the next while the pins stay.
write_manifest() {
    local n sha bytes name path separator=''
    printf '{\n  "version": "%s",\n  "files": [' "$(addon_version)"
    while read -r n sha bytes name path; do
        printf '%s\n    {"name": "%s", "sha256": "%s", "bytes": %s}' \
            "$separator" "$name" "$sha" "$bytes"
        separator=','
    done < <(files | LC_ALL=C sort -k4,4)
    printf '\n  ]\n}\n'
}

# ---------------------------------------------------------------------------
# The zip writer: PKWARE's APPNOTE, no zip64, no extra fields.

# Numbers as 2 and 4 bytes, the low byte first.
le16() {
    # shellcheck disable=SC2059
    printf "$(printf '\\%03o\\%03o' $(($1 & 255)) $(($1 >> 8 & 255)))"
}
le32() {
    le16 $(($1 & 65535))
    le16 $(($1 >> 16 & 65535))
}

# Zips the files of the folder "$1" into "$2", with "$3" for scratch files.
write_zip() {
    local stage="$1" zip="$2" scratch="$3"
    local names="$scratch/names" central="$scratch/central" packed="$scratch/packed.gz"
    local name size count=0 offset=0
    (cd "$stage" && find . -type f | sed 's|^\./||' | LC_ALL=C sort) > "$names"
    : > "$zip"
    : > "$central"
    while IFS= read -r name; do
        # A gzip file is a 10 byte header, the deflate data, the CRC-32 and
        # the size, both 4 bytes and the low byte first, as a zip wants them.
        gzip -n -9 < "$stage/$name" > "$packed"
        [ "$(od -An -tx1 -N4 "$packed" | tr -d ' \n')" = 1f8b0800 ] \
            || die "gzip wrote a header this script does not know"
        size=$(($(bytes_of "$packed") - 18))
        {
            le16 20 # needs version 2.0 to unpack
            le16 0  # no flags
            le16 8  # deflate
            le16 0  # 00:00:00
            le16 33 # 1980-01-01, the first day a zip knows
            tail -c 8 "$packed" | head -c 4
            le32 "$size"
            tail -c 4 "$packed"
            le16 "${#name}"
            le16 0 # no extra field
        } > "$scratch/header"
        {
            printf 'PK\003\004'
            cat "$scratch/header"
            printf '%s' "$name"
            head -c $((size + 10)) "$packed" | tail -c +11
        } >> "$zip"
        {
            printf 'PK\001\002'
            le16 20 # made by version 2.0 on FAT: no Unix mode
            cat "$scratch/header"
            le16 0 # no comment
            le16 0 # the first disk
            le16 0 # no internal attributes
            le32 0 # no external attributes
            le32 "$offset"
            printf '%s' "$name"
        } >> "$central"
        offset=$((offset + 30 + ${#name} + size))
        count=$((count + 1))
    done < "$names"
    [ "$(bytes_of "$zip")" = "$offset" ] || die "the zip has another size than its parts"
    cat "$central" >> "$zip"
    {
        printf 'PK\005\006'
        le16 0
        le16 0
        le16 "$count"
        le16 "$count"
        le32 "$(bytes_of "$central")"
        le32 "$offset"
        le16 0
    } >> "$zip"
}

# Reads the zip "$1" back into the empty folder "$2" with tar: the names, every
# file against the table, and the manifest against the one in the folder "$3".
check_zip() {
    local zip="$1" into="$2" stage="$3" n sha bytes name path
    zip_tar -tf "$zip" | tr -d '\r' > "$into.names"
    check_names "$into.names"
    (cd "$into" && zip_tar -xf "$zip") || die "tar cannot unpack the zip"
    while read -r n sha bytes name path; do
        [ "$(bytes_of "$into/$name")" = "$bytes" ] && [ "$(sha256_of "$into/$name")" = "$sha" ] \
            || die "$name came out of the zip changed"
    done < <(files)
    cmp -s "$into/manifest.json" "$stage/manifest.json" \
        || die "manifest.json came out of the zip changed"
}

# ---------------------------------------------------------------------------

asset_name() {
    echo "crystalline-gpu-v${1#v}-windows-amd64.zip"
}

# Builds the zip for version "$3" into the folder "$2" from the packages in
# "$1", with the new folder "$4" for scratch files.
build() {
    local packages="$1" out="$2" version="$3" scratch="$4" zip
    zip="$(asset_name "$version")"
    mkdir -p "$out" "$scratch/unpack" "$scratch/stage" "$scratch/read-back"
    files | awk '{ print $4; print $5 }' > "$scratch/table-names"
    refuse_forbidden < "$scratch/table-names"
    check_packages "$packages"
    stage_files "$packages" "$scratch/stage" "$scratch/unpack"
    write_manifest > "$scratch/stage/manifest.json"
    write_zip "$scratch/stage" "$scratch/$zip" "$scratch"
    check_zip "$scratch/$zip" "$scratch/read-back" "$scratch/stage"
    mv "$scratch/$zip" "$out/$zip"
    echo "gpu-addon: $(sha256_of "$out/$zip")  $(bytes_of "$out/$zip")  $zip"
}

# Runs a command that has to end with an error that says "$1".
refuses() {
    local why="$1" said
    shift
    if said="$( ("$@") 2>&1)"; then
        die "self-test: '$*' was accepted, it had to fail with: $why"
    fi
    case "$said" in
        *"$why"*) echo "gpu-addon: self-test: refused, $why" ;;
        *) die "self-test: '$*' failed for another reason: $said" ;;
    esac
}

# Zips the files of build "$1" with every e made an E in the file "$2", so
# its size stays, and checks that zip in the new folder "$3".
check_changed_zip() {
    local from="$1" name="$2" scratch="$3"
    mkdir -p "$scratch/read-back"
    cp -R "$from/stage" "$scratch/stage"
    tr e E < "$from/stage/$name" > "$scratch/stage/$name"
    write_zip "$scratch/stage" "$scratch/changed.zip" "$scratch"
    check_zip "$scratch/changed.zip" "$scratch/read-back" "$from/stage"
}

# build with the table "$1" instead of the real one.
build_with_table() {
    pins="$1"
    shift
    build "$@"
}

# How often the text "$2" is in the file "$1", as bytes or as UTF-16.
count_text() {
    LC_ALL=C tr -d '\000' < "$1" | LC_ALL=C grep -acF -- "$2" || true
}

# Crystalline turns Microsoft's telemetry off with two variables
# (TELEMETRY_SWITCH and TRACING_SWITCH in crates/index/src/onnx/guard.rs). A
# DLL in the folder "$1" that knows the address of Microsoft's collector must
# know the first, and the graphics plug-in must know both. A DLL that knows
# neither has no uploader. onnxruntime.dll is such a one; it writes its events
# to the tracing of Windows instead, until the second variable stops it. So
# that one must be in both DLLs of ONNX Runtime. What they do with it only a
# real run shows (crates/index/tests/it/onnx_telemetry.rs).
check_telemetry_switch() {
    local folder="$1" file address=mobile.events.data.microsoft.com
    for file in "$folder"/*.dll; do
        if [ "$(count_text "$file" "$address")" -gt 0 ]; then
            [ "$(count_text "$file" ORT_DISABLE_TELEMETRY)" -gt 0 ] \
                || die "${file##*/} reports to $address and does not know the switch"
            echo "gpu-addon: ${file##*/} has an uploader and its switch"
        else
            echo "gpu-addon: ${file##*/} has no uploader"
        fi
    done
    [ "$(count_text "$folder/onnxruntime_providers_webgpu.dll" "$address")" -gt 0 ] \
        || die "the graphics plug-in no longer names $address, look how it reports now"
    for file in onnxruntime.dll onnxruntime_providers_webgpu.dll; do
        [ "$(count_text "$folder/$file" ORT_RUNNING_UNIT_TESTS)" -gt 0 ] \
            || die "$file does not know ORT_RUNNING_UNIT_TESTS, look how to stop its events now"
    done
}

self_test() {
    local name first second table="$pins" planted n url sha file bytes
    name="$(asset_name 0.0.0)"
    download "$work/packages"

    echo "gpu-addon: self-test: the first build"
    build "$work/packages" "$work/one" 0.0.0 "$work/build-one"
    # Another time (a zip counts in steps of two seconds), another folder,
    # another time zone, another file mode.
    sleep 3
    echo "gpu-addon: self-test: the second build"
    mkdir -p "$work/another folder/deeper"
    (
        cd "$work/another folder/deeper"
        umask 077
        export TZ=Asia/Tokyo
        build "$work/packages" two v0.0.0 "$work/another folder/build-two"
    )
    first="$(sha256_of "$work/one/$name")"
    second="$(sha256_of "$work/another folder/deeper/two/$name")"
    [ "$first" = "$second" ] || die "self-test: two builds differ: $first and $second"

    # The switch for the telemetry, and a plug-in that lost it.
    check_telemetry_switch "$work/build-one/stage"
    mkdir "$work/no-switch"
    LC_ALL=C tr -d '\000' < "$work/build-one/stage/onnxruntime_providers_webgpu.dll" \
        | LC_ALL=C sed 's/ORT_DISABLE_TELEMETRY/ORT_ANOTHER_TELEMETRY/g' \
        > "$work/no-switch/onnxruntime_providers_webgpu.dll"
    refuses "does not know the switch" check_telemetry_switch "$work/no-switch"
    printf 'nothing' > "$work/no-switch/onnxruntime_providers_webgpu.dll"
    refuses "no longer names" check_telemetry_switch "$work/no-switch"
    cp "$work/build-one/stage/onnxruntime_providers_webgpu.dll" "$work/no-switch/"
    printf 'nothing' > "$work/no-switch/onnxruntime.dll"
    refuses "onnxruntime.dll does not know" check_telemetry_switch "$work/no-switch"

    # A file too many, in the list of the finished zip.
    cp "$work/build-one/read-back.names" "$work/names"
    check_names "$work/names"
    for planted in "extra.dll" "sub/onnxruntime.dll" "../onnxruntime.dll"; do
        (cat "$work/names"; echo "$planted") > "$work/planted"
        refuses "$planted is not in the pin table" check_names "$work/planted"
    done
    (cat "$work/names"; echo onnxruntime.dll) > "$work/planted"
    refuses "a file of the pin table is missing" check_names "$work/planted"
    grep -v '^dxcompiler' "$work/names" > "$work/planted"
    refuses "a file of the pin table is missing" check_names "$work/planted"
    for planted in "D3D12/D3D12Core.dll" 'd3d12\d3d12SDKLayers.dll'; do
        (cat "$work/names"; echo "$planted") > "$work/planted"
        refuses "lies in the D3D12 folder" check_names "$work/planted"
    done
    for planted in MSVCP140.dll MSVCP140_1.dll MSVCP140_ATOMIC_WAIT.dll \
        VCRUNTIME140.dll VCRUNTIME140_1.dll; do
        (cat "$work/names"; echo "$planted") > "$work/planted"
        refuses "$planted is a Visual C++ runtime file" check_names "$work/planted"
    done

    # The same in the table itself: a pin does not make them allowed.
    sed 's|native/dxcompiler.dll|native/D3D12/D3D12Core.dll|' "$table" > "$work/table"
    refuses "lies in the D3D12 folder" \
        build_with_table "$work/table" "$work/packages" "$work/no" 0.0.0 "$work/build-d3d12"
    sed 's|  dxcompiler.dll |  vcruntime140.dll |' "$table" > "$work/table"
    refuses "is a Visual C++ runtime file" \
        build_with_table "$work/table" "$work/packages" "$work/no" 0.0.0 "$work/build-vc"

    # Another file under a pinned name: one of another size, then one of the
    # right size whose pinned hash differs in its first digit.
    bytes="$(files | awk '$4 == "dxcompiler.dll" { print $3 }')"
    sed 's|win-x64/native/dxcompiler.dll|win-arm64/native/dxcompiler.dll|' "$table" > "$work/table"
    refuses "dxcompiler.dll does not have $bytes bytes" \
        build_with_table "$work/table" "$work/packages" "$work/no" 0.0.0 "$work/build-arm"
    awk '$3 == "dxcompiler.dll" { $1 = (/^0/ ? "1" : "0") substr($1, 2) } { print }' \
        "$table" > "$work/table"
    refuses "dxcompiler.dll does not have the pinned SHA-256" \
        build_with_table "$work/table" "$work/packages" "$work/no" 0.0.0 "$work/build-hash"

    # A good zip whose content is not what was pinned or staged.
    for planted in LICENSE-onnxruntime.txt manifest.json; do
        refuses "$planted came out of the zip changed" \
            check_changed_zip "$work/build-one" "$planted" "$work/changed-$planted"
    done

    # One byte more in each package.
    while read -r n url sha; do
        file="$(package_file "$work/packages" "$n" "$url")"
        printf 'x' >> "$file"
        refuses "${url##*/} has the SHA-256" \
            build "$work/packages" "$work/no" 0.0.0 "$work/build-damaged-$n"
        head -c $(($(bytes_of "$file") - 1)) "$file" > "$work/whole"
        mv "$work/whole" "$file"
    done < <(packages)
    check_packages "$work/packages"
    [ ! -e "$work/no/$name" ] || die "self-test: a refused build left a zip"

    echo "gpu-addon: self-test: OK, both builds are $first"
}

[ "$(zip_tar --version 2>/dev/null | grep -c bsdtar)" = 1 ] \
    || die "this needs bsdtar to read zip files, the tar of macOS and of Windows"
[ -n "$(addon_version)" ] || die "$pins names no version"

work="$(mktemp -d "${TMPDIR:-/tmp}/gpu-addon.XXXXXX")"
trap 'rm -rf "$work"' EXIT

case "$#:${1:-}" in
    1:--self-test)
        self_test
        ;;
    2:-*) usage ;;
    2:*)
        case "${2#v}" in
            [0-9]*) ;;
            *) usage ;;
        esac
        case "$2" in
            *[!A-Za-z0-9.+-]*) usage ;;
        esac
        download "$work/packages"
        build "$work/packages" "$1" "$2" "$work/build"
        ;;
    *) usage ;;
esac
