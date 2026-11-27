#!/usr/bin/env bash
set -euo pipefail

if [[ ${1-} == --help || ${1-} == -h ]]; then
    printf 'Usage: %s [OUTPUT_DIRECTORY]\nDefault: target/dist/ in the source repository\n' "$0"
    exit 0
fi
if (( $# > 1 )); then
    printf 'Usage: %s [OUTPUT_DIRECTORY]\n' "$0" >&2
    exit 2
fi

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
target=$(rustc --print host-tuple)
if [[ $target != *-linux-* ]]; then
    printf 'Vimdir release packaging requires a Linux Rust host (found %s).\n' "$target" >&2
    exit 1
fi

output=${1:-"$repo/target/dist"}
mkdir -p -- "$output"
output=$(cd -- "$output" && pwd -P)
cd -- "$repo"
cargo build --release --locked --bin vimdir --target "$target" --target-dir "$repo/target"

staging=$(mktemp -d -- "$output/.vimdir-release.XXXXXXXX")
trap 'rm -rf -- "$staging"' EXIT
trap 'exit 1' HUP INT TERM
install -Dm755 -- "$repo/target/$target/release/vimdir" "$staging/vimdir/bin/vimdir"
install -Dm644 -t "$staging/vimdir/share/vimdir" -- \
    "$repo/shell/vimdir.sh" "$repo/README.md" "$repo/README.ko.md" \
    "$repo/INSTALL.md" "$repo/INSTALL.ko.md" "$repo/config.example.yaml" "$repo/LICENSE"
install -Dm644 -t "$staging/vimdir/share/vimdir/imgs" -- "$repo/imgs/vimdir.png"
archive=$staging/vimdir.tar.gz

day=$(date +%Y.%m.%d)
revision=1
while :; do
    version=$day
    if (( revision > 1 )); then
        version=$day-rev$revision
    fi
    release=vimdir-$version-$target
    destination=$output/$release.tar.gz
    # Publish the complete archive atomically. ln never overwrites another release.
    if [[ ! -e $destination && ! -L $destination ]]; then
        tar -czf "$archive" -C "$staging" --transform "s|^vimdir|$release|" vimdir
        chmod 644 -- "$archive"
        if ln -T -- "$archive" "$destination" 2>/dev/null; then
            printf 'Created %s\n' "$destination"
            exit 0
        fi
        if [[ ! -e $destination && ! -L $destination ]]; then
            printf 'Could not publish release archive to %s\n' "$destination" >&2
            exit 1
        fi
    fi
    (( revision += 1 ))
done
