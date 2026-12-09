#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf 'Usage: %s [OUTPUT_DIRECTORY]\nDefault: target/dist/ in the source repository\n' "$0"
}

case ${1-} in
    -h|--help) usage; exit 0 ;;
esac
if (( $# > 1 )); then
    usage >&2
    exit 2
fi

export LC_ALL=C
umask 022
for tool in dpkg-architecture dpkg-deb readelf; do
    if ! command -v "$tool" >/dev/null; then
        printf 'Vimdir Debian packaging requires %s.\n' "$tool" >&2
        exit 1
    fi
done

target=$(rustc --print host-tuple)
if [[ $target != *-linux-gnu* ]]; then
    printf 'Vimdir Debian packaging requires a GNU/Linux Rust host (found %s).\n' "$target" >&2
    exit 1
fi
architecture=$(dpkg-architecture -t "${target/-unknown-/-}" -qDEB_HOST_ARCH)

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
output=${1:-"$repo/target/dist"}
mkdir -p -- "$output"
output=$(cd -- "$output" && pwd -P)
cd -- "$repo"
target_dir=${CARGO_TARGET_DIR:-"$repo/target"}
cargo build --release --locked --bin vimdir --target "$target" --target-dir "$target_dir"
binary=$target_dir/$target/release/vimdir

# Read the ELF directly so packaging also works on non-Debian build hosts.
elf=$(readelf --wide --dynamic --version-info "$binary")
libraries=$(awk '$2 == "(NEEDED)" { gsub(/[][]/, "", $NF); print $NF }' <<< "$elf")
gcc_dependency=
while IFS= read -r library; do
    case $library in
        libc.so.6|libm.so.6|libdl.so.2|libpthread.so.0|librt.so.1|ld-linux*.so.*|ld64.so.*) ;;
        libgcc_s.so.1) gcc_dependency=', libgcc-s1' ;;
        *) printf 'Unsupported shared library in %s: %s\n' "$binary" "$library" >&2; exit 1 ;;
    esac
done <<< "$libraries"

# Weak version references are optional at load time.
glibc_versions=$(awk '$2 == "Name:" && $3 ~ /^GLIBC_/ && $5 != "WEAK" { print $3 }' <<< "$elf")
glibc_version=$(sort -V <<< "$glibc_versions" | tail -n 1)
if [[ ! $glibc_version =~ ^GLIBC_[0-9]+(\.[0-9]+)+$ ]]; then
    printf 'Could not determine the required glibc version for %s (%s).\n' "$binary" "$glibc_version" >&2
    exit 1
fi

staging=$(mktemp -d -- "$output/.vimdir-deb.XXXXXXXX")
trap 'rm -rf -- "$staging"' EXIT
trap 'exit 1' HUP INT TERM
package=$staging/vimdir
share=$package/usr/share/vimdir
docs=$package/usr/share/doc/vimdir
install -Dm755 -- "$binary" "$package/usr/bin/vimdir"
install -Dm644 -t "$share" -- "$repo/shell/vimdir.sh" "$repo/config.example.yaml"
install -Dm644 -t "$docs" -- "$repo/README.md" "$repo/README.ko.md" "$repo/INSTALL.md" "$repo/INSTALL.ko.md"
install -Dm644 -- "$repo/imgs/vimdir.png" "$docs/imgs/vimdir.png"
install -Dm644 -- "$repo/LICENSE" "$docs/copyright"
mkdir -- "$package/DEBIAN"

day=$(date +%Y.%m.%d)
revision=1
archive=$staging/vimdir.deb
while :; do
    version=$day-$revision
    destination=$output/vimdir_${version}_${architecture}.deb
    if [[ ! -e $destination && ! -L $destination ]]; then
        cat > "$package/DEBIAN/control" <<EOF
Package: vimdir
Version: $version
Architecture: $architecture
Maintainer: BoolBada <ssanzing@gmail.com>
Section: utils
Priority: optional
Depends: libc6 (>= ${glibc_version#GLIBC_})$gcc_dependency
Recommends: less, libglib2.0-bin
Suggests: 7zip | p7zip-full, file, gzip, openssh-client, rsync, unzip, zip, zstd
Homepage: https://github.com/forcecore/viMdir
Description: modal terminal file manager with Vim keys
 Vimdir provides keyboard-driven file browsing, local and SFTP file operations,
 and Bash and Zsh integration for changing the calling shell's directory.
EOF
        dpkg-deb --root-owner-group -Zxz --build "$package" "$archive"
        # Publish atomically without replacing a package from a concurrent build.
        if ln -T -- "$archive" "$destination" 2>/dev/null; then
            printf 'Created %s\n' "$destination"
            exit 0
        fi
        if [[ ! -e $destination && ! -L $destination ]]; then
            printf 'Could not publish Debian package to %s\n' "$destination" >&2
            exit 1
        fi
    fi
    (( revision += 1 ))
done
