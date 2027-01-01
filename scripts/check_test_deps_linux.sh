#!/usr/bin/env bash
set -euo pipefail

if [[ -n ${GV_RUSTC_LOG:-} ]]; then
    if [[ -n ${CARGO_PKG_NAME:-} && " $* " == *" --crate-name "* ]]; then
        if [[ $CARGO_PKG_NAME == gv && $CARGO_MANIFEST_DIR != "$GV_RUSTC_ROOT" ]]; then
            exec "$@"
        fi
        printf '%s\n' "$CARGO_PKG_NAME" >> "$GV_RUSTC_LOG"
    fi
    exec "$@"
fi

if [[ -d target/x86_64-pc-windows-msvc/debug ]]; then
    echo '検査前の新しい作業ツリーで実行してください。' >&2
    exit 2
fi
mkdir -p target
log=$(mktemp target/.rustc.XXXXXXXX)
log=$(realpath "$log")
trap 'rm -f -- "$log"' EXIT
GV_RUSTC_ROOT="$PWD" GV_RUSTC_LOG="$log" RUSTC_WRAPPER="$(realpath "$0")" mise run test
if grep -vFx gv "$log" >&2 || ! grep -qFx gv "$log"; then
    echo '依存の再コンパイルか、gvのコンパイルの欠落があります。作業ツリー間のRustの設定差を確認してください。' >&2
    exit 1
fi
