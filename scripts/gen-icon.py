#!/usr/bin/env python3
"""アプリのアイコン（水色のカメラ）を描いて、assets/screen-capture.ico を作る。Pillow が要る。
   python3 scripts/gen-icon.py
縮めるのではなく、大きさごとにピクセルの境目に合わせて描く。ふつうのビルドでは要らない（.ico をコミットしてある）。
"""
import io
import pathlib
import struct

from PIL import Image, ImageDraw

SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
CYAN = (0, 204, 255, 255)  # 撮る範囲の枠と同じ色
SS = 16  # この倍率で描いてから、平均で縮める


def camera(n):
    im = Image.new("RGBA", (n * SS, n * SS))
    d = ImageDraw.Draw(im)
    k = n / 16

    def box(x0, y0, x1, y1):
        return [round(x0 * SS), round(y0 * SS), round(x1 * SS) - 1, round(y1 * SS) - 1]

    a = round(k)
    b = n - a
    w = b - a
    top, bottom, half = a + round(w * 0.2), b - round(w * 0.08), round(w * 0.2)
    d.rounded_rectangle(box(n / 2 - half, a + round(w * 0.06), n / 2 + half, top + 2 * k), radius=round(k * SS), fill=CYAN)
    d.rounded_rectangle(box(a, top, b, bottom), radius=round(1.6 * k * SS), fill=CYAN)
    # レンズ: 透明な輪の中に丸
    cy, r = (top + bottom) / 2, w * 0.25
    d.ellipse(box(n / 2 - r, cy - r, n / 2 + r, cy + r), fill=(0, 0, 0, 0))
    r -= max(1, k * 1.1)
    d.ellipse(box(n / 2 - r, cy - r, n / 2 + r, cy + r), fill=CYAN)
    # 透明なところの色がにじまないよう、アルファを掛けてから縮める
    return im.convert("RGBa").resize((n, n), Image.BOX).convert("RGBA")


def ico_image(im):
    n = im.width
    if n >= 256:
        f = io.BytesIO()
        im.save(f, "PNG", optimize=True)
        return f.getvalue()
    # 32 ビットの BMP（下の行から）と、マスク（アルファを使うので全部 0）
    px = im.transpose(Image.FLIP_TOP_BOTTOM).tobytes("raw", "BGRA")
    mask = bytes((n + 31) // 32 * 4 * n)
    return struct.pack("<IiiHHIIiiII", 40, n, n * 2, 1, 32, 0, len(px) + len(mask), 0, 0, 0, 0) + px + mask


images = [ico_image(camera(n)) for n in SIZES]
out = struct.pack("<HHH", 0, 1, len(SIZES))
offset = 6 + 16 * len(SIZES)
for n, data in zip(SIZES, images):
    out += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
path = pathlib.Path(__file__).resolve().parent.parent / "assets" / "screen-capture.ico"
path.parent.mkdir(exist_ok=True)
path.write_bytes(out + b"".join(images))
print(path.name, path.stat().st_size, "バイト")
