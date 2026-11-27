#!/usr/bin/env python3
"""生成 nvwa 的 icons/icon.ico：紫色圆点，PNG-in-ICO 格式（免 PIL）。

PNG 手工构造：签名 + IHDR + IDAT(zlib 压缩的 RGBA 扫描线) + IEND。
ICO 容器：ICONDIR + 一条 ICONDIRENTRY + PNG 数据（Windows Vista+ 支持）。
"""
import struct
import zlib
from pathlib import Path

SIZE = 64
CX = CY = SIZE / 2
R = SIZE * 0.4  # 圆半径

# 紫底圆点：126,87,194 = #7E57C2；圆外透明
rows = []
for y in range(SIZE):
    rows.append(b"\x00")  # PNG 每行行首 filter byte = 0
    for x in range(SIZE):
        dx, dy = x + 0.5 - CX, y + 0.5 - CY
        if dx * dx + dy * dy <= R * R:
            rows[-1] += bytes((126, 87, 194, 255))
        else:
            rows[-1] += bytes((0, 0, 0, 0))
raw = b"".join(rows)


def chunk(tag: bytes, data: bytes) -> bytes:
    return (
        struct.pack(">I", len(data))
        + tag
        + data
        + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
    )


png = (
    b"\x89PNG\r\n\x1a\n"
    + chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(raw, 9))
    + chunk(b"IEND", b"")
)

# ICO：目录项 width/height 字节 0 表示 256；64 可直接写 64
ico = (
    struct.pack("<HHH", 0, 1, 1)
    + struct.pack("<BBBBHHII", SIZE % 256, SIZE % 256, 0, 0, 1, 32, len(png), 22)
    + png
)

out = Path(__file__).parent / "icon.ico"
out.write_bytes(ico)
print(f"OK: {out} ({out.stat().st_size} bytes)")
