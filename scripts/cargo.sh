#!/usr/bin/env bash
# WSL のリポジトリを、Windows 側の cargo でビルドする。
#   scripts/cargo.sh build --release
#   scripts/cargo.sh build --release --target x86_64-pc-windows-msvc
#   scripts/cargo.sh test
# ビルドの出力は Windows 側の %LOCALAPPDATA%\screen-capture\target に置く。
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
manifest="$(wslpath -w "$repo/Cargo.toml")"

# cmd.exe は UNC のカレント ディレクトリを嫌うので、C: に移ってから呼ぶ
cd /mnt/c
localappdata="$(cmd.exe /d /c 'echo %LOCALAPPDATA%' | tr -d '\r')"
target_dir="$localappdata\\screen-capture\\target"

# 出力の先を教える（scripts/run.sh などが使う）
if [[ "${1:-}" == "--target-dir" ]]; then
  echo "$target_dir"
  exit 0
fi

# cargo.exe を直に呼ぶ（cmd.exe を通すと、引数の引用符がこわれる）
cargo_exe="$(wslpath -u "$(cmd.exe /d /c 'where cargo' | head -n1 | tr -d '\r')")"
"$cargo_exe" "$@" --manifest-path "$manifest" --target-dir "$target_dir" 2>&1 | tr -d '\r'
exit "${PIPESTATUS[0]}"
