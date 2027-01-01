#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
triple=x86_64-pc-windows-msvc
if [[ ${CARGO_BUILD_TARGET:-} != "$triple" || -n ${CI:-} || -d target/$triple/debug ]]; then
    exit 0
fi

cache="${XDG_CACHE_HOME:-$HOME/.cache}/gv/test-deps"
mkdir -p "$cache/src"
exec 9>"$cache/lock"
flock 9
if [[ -d target/$triple/debug ]]; then
    exit 0
fi

# 作業ツリーのソースを共有先でビルドすると、別のツリーの検査が素通りしうる。 (pyfltr: allow-comment)
cp Cargo.toml Cargo.lock "$cache/"
printf 'fn main() {}\n' > "$cache/src/main.rs"
cp "$cache/src/main.rs" "$cache/build.rs"
(
    cd "$cache"
    export CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_BUILD_DIR="$PWD/target"
    cargo check --locked --all-targets
    cargo build --locked
    # cargo cleanの既定の対象はホストだけ。 (pyfltr: allow-comment)
    cargo clean --locked -p gv --target "$triple"
)

# コピーの中断や別のCargoの起動で、既存の成果物に一部だけ混ざるのを防ぐ。 (pyfltr: allow-comment)
mkdir -p "target/$triple"
stage=$(mktemp -d target/.test-deps.XXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
mkdir "$stage/$triple"
for profile in debug "$triple/debug"; do
    if [[ ! -e target/$profile ]]; then
        cp -a "$cache/target/$profile" "$stage/$profile"
        mv -nT "$stage/$profile" "target/$profile"
    fi
done
