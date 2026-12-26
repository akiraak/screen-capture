#!/usr/bin/env bash
# 試作を、Windows 側の cargo でビルド・試験する（scripts/cargo.sh と同じやり方）。
#   prototypes/video/build.sh build --release
# 出力は %LOCALAPPDATA%\screen-capture\target-proto
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
manifest="$(wslpath -w "$here/Cargo.toml")"
cd /mnt/c
localappdata="$(cmd.exe /d /c 'echo %LOCALAPPDATA%' | tr -d '\r')"
target_dir="$localappdata\\screen-capture\\target-proto"
if [[ "${1:-}" == "--target-dir" ]]; then
  echo "$target_dir"
  exit 0
fi
cargo_exe="$(wslpath -u "$(cmd.exe /d /c 'where cargo' | head -n1 | tr -d '\r')")"
"$cargo_exe" "$@" --manifest-path "$manifest" --target-dir "$target_dir" 2>&1 | tr -d '\r'
exit "${PIPESTATUS[0]}"
