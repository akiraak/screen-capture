#!/usr/bin/env bash
# 配布用の exe を、Arm64 と x64 の両方作って dist/ に置く（dist/ はコミットしない）。上げるのは手で行う。
#   scripts/release.sh
# いつも、この PC で組む（速い PC に頼む設定があっても、頼まない）。
# ふつうのビルドとの違い:
#   - C のランタイムを exe に入れる（VCRUNTIME140.dll が無い PC でも動くように）
#   - ビルドした PC のパス（ユーザー名が入る）を exe に残さない。残っていたら止まる
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$repo/Cargo.toml" | head -n1)"
target_dir="$(wslpath -u "$("$repo/scripts/cargo.sh" --target-dir)")"
winenv() { (cd /mnt/c && cmd.exe /d /c "echo %$1%" | tr -d '\r'); }
profile="$(winenv USERPROFILE)"
user="$(winenv USERNAME)"

# 値に空白があってもよいように、区切りが 0x1f の変数で渡す
sep=$'\x1f'
export CARGO_ENCODED_RUSTFLAGS="-Ctarget-feature=+crt-static${sep}--remap-path-prefix=${profile}=~${sep}--remap-path-prefix=$(wslpath -w "$repo")=screen-capture"
export WSLENV="${WSLENV:+$WSLENV:}CARGO_ENCODED_RUSTFLAGS"

rm -rf "$repo/dist"
mkdir -p "$repo/dist"
for pair in arm64:aarch64-pc-windows-msvc x64:x86_64-pc-windows-msvc; do
  name="${pair%%:*}"
  triple="${pair#*:}"
  "$repo/scripts/cargo.sh" -Local build --release --locked --target "$triple"
  out="$repo/dist/screen-capture-$version-$name.exe"
  cp "$target_dir/$triple/release/screen-capture.exe" "$out"
  python3 -I "$repo/scripts/check-exe.py" "$out" "$name" "$user" "$(id -un)"
done
(cd "$repo/dist" && sha256sum ./*.exe | sed 's# \./# #' | tee SHA256SUMS.txt)
