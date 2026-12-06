#!/usr/bin/env bash
# 配布用の exe を、Arm64 と x64 の両方作って dist/ に置く（dist/ はコミットしない）。上げるのは手で行う。
#   scripts/release.sh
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
  "$repo/scripts/cargo.sh" build --release --locked --target "$triple"
  out="$repo/dist/screen-capture-$version-$name.exe"
  cp "$target_dir/$triple/release/screen-capture.exe" "$out"
  python3 -I - "$out" "$user" "$(id -un)" "$name" <<'PY'
import struct, sys
path, *users, name = sys.argv[1:]
d = open(path, "rb").read()
low = d.lower()
for u in users:
    for prefix in ("users\\", "users/", "home\\", "home/"):
        s = (prefix + u).lower()
        if s.encode() in low or s.encode("utf-16le") in low:
            sys.exit(f"NG: {path} に、ビルドした PC のパスが残っている")
if b"vcruntime140" in low:
    sys.exit(f"NG: {path} に VCRUNTIME140.dll が要る")
machine = struct.unpack_from("<H", d, struct.unpack_from("<I", d, 0x3C)[0] + 4)[0]
if machine != {"arm64": 0xAA64, "x64": 0x8664}[name]:
    sys.exit(f"NG: {path} の CPU が違う（{machine:#x}）")
print(f"OK: {name} {len(d)} バイト")
PY
done
(cd "$repo/dist" && sha256sum ./*.exe | sed 's# \./# #' | tee SHA256SUMS.txt)
