#!/usr/bin/env python3
"""配布用の exe を確かめる。だめなら理由を出して止まる。
   check-exe.py <exe> <arm64 か x64> <ビルドした PC のユーザー名>...
scripts/release.sh と GitHub Actions の両方から使う。
"""
import struct
import sys

sys.stdout.reconfigure(encoding="utf-8")
sys.stderr.reconfigure(encoding="utf-8")
path, cpu, *users = sys.argv[1:]
if not users or not all(users):
    sys.exit("NG: ユーザー名が渡されていない")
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
if machine != {"arm64": 0xAA64, "x64": 0x8664}[cpu]:
    sys.exit(f"NG: {path} の CPU が違う（{machine:#x}）")
print(f"OK: {cpu} {len(d)} バイト")
