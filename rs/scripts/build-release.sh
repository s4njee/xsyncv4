#!/usr/bin/env bash
# Build one release slice against the same pinned C libraries used by the C++ xs.
set -euo pipefail

target=${1:?Rust target triple required}
output=${2:?output path required}
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/xs-rs-native.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/lib"
cd "$repo"

cflags=(-O2)
cmake_platform=()
archiver=ar
cargo_build=(cargo build)
case "$target" in
  x86_64-unknown-linux-musl)
    c_compiler=musl-gcc
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$c_compiler"
    ;;
  aarch64-unknown-linux-musl)
    c_compiler=musl-gcc
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$c_compiler"
    ;;
  x86_64-apple-darwin|aarch64-apple-darwin)
    c_compiler=clang
    arch=x86_64
    if [[ "$target" == aarch64-* ]]; then arch=arm64; fi
    export MACOSX_DEPLOYMENT_TARGET=11.0
    cflags+=(-arch "$arch" "-mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET")
    cmake_platform+=("-DCMAKE_OSX_ARCHITECTURES=$arch" "-DCMAKE_OSX_DEPLOYMENT_TARGET=$MACOSX_DEPLOYMENT_TARGET")
    ;;
  x86_64-pc-windows-gnu)
    # Cross-built with zig, from Linux or Windows: wrappers give cmake one-word tools.
    printf '#!/bin/sh\nexec zig cc -target x86_64-windows-gnu "$@"\n' > "$work/zig-cc"
    printf '#!/bin/sh\nexec zig c++ -target x86_64-windows-gnu "$@"\n' > "$work/zig-cxx"
    printf '#!/bin/sh\nexec zig ar "$@"\n' > "$work/zig-ar"
    chmod +x "$work/zig-cc" "$work/zig-cxx" "$work/zig-ar"
    c_compiler="$work/zig-cc"
    archiver="$work/zig-ar"
    cmake_platform+=(-DCMAKE_SYSTEM_NAME=Windows "-DCMAKE_CXX_COMPILER=$work/zig-cxx" "-DCMAKE_AR=$archiver")
    cargo_build=(cargo zigbuild)
    ;;
  *)
    echo "Unsupported release target: $target" >&2
    exit 2
    ;;
esac

archives=(zstd-1.5.7.tar.gz xxhash-0.8.3.tar.gz)
python3 - "${archives[@]}" <<'PY'
import hashlib
import json
from pathlib import Path
import sys

vendor = Path("third_party")
manifest = json.loads((vendor / "manifest.json").read_text())
for name in sys.argv[1:]:
    if hashlib.sha256((vendor / name).read_bytes()).hexdigest() != manifest[name]["sha256"]:
        sys.exit(f"Checksum mismatch: {name}")
PY

for archive in "${archives[@]}"; do tar -xzf "third_party/$archive" -C "$work"; done
cmake -S "$work/zstd-1.5.7/build/cmake" -B "$work/zstd-build" \
  "-DCMAKE_C_COMPILER=$c_compiler" -DCMAKE_BUILD_TYPE=Release \
  -DZSTD_BUILD_STATIC=ON -DZSTD_BUILD_SHARED=OFF -DZSTD_BUILD_PROGRAMS=OFF \
  -DZSTD_BUILD_TESTS=OFF -DZSTD_LEGACY_SUPPORT=OFF -DZSTD_DISABLE_ASM=ON \
  -DZSTD_MULTITHREAD_SUPPORT=OFF ${cmake_platform[@]+"${cmake_platform[@]}"}
cmake --build "$work/zstd-build" --target libzstd_static --parallel 4
cp "$work/zstd-build/lib/libzstd.a" "$work/lib/"

"$c_compiler" "${cflags[@]}" -c "$work/xxHash-0.8.3/xxhash.c" -o "$work/xxhash.o"
"$archiver" rcs "$work/lib/libxxhash.a" "$work/xxhash.o"

export XS_RS_STATIC_LIB_DIR="$work/lib"
export CARGO_TARGET_DIR="$repo/rs/target"
"${cargo_build[@]}" --release --locked --manifest-path rs/Cargo.toml -p xs-rs --target "$target"
binary="$CARGO_TARGET_DIR/$target/release/xs-rs"
if [[ "$target" == *-windows-* ]]; then binary+=.exe; fi
install -m 755 "$binary" "$output"
