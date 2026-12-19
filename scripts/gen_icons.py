#!/usr/bin/env python3
"""生成 a11 全套程序图标：蓝色圆 + 白色字母（免 PIL，手工构造 PNG-in-ICO）。

 - pangu：蓝圆 + 大写 A（建库工具，主入口）
 - nvwa / collector / server：蓝圆 + 小写 a（统一品牌标记）

每个 crate 的 icons/icon.png 与 icon.ico 都由本脚本生成：
 - icon.png 供 eframe/tauri 设为窗口图标（编译期 include_bytes!）
 - icon.ico 供 build.rs 嵌入 exe 文件资源（资源管理器/任务栏）
"""
import struct
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SIZE = 64
CX = CY = SIZE / 2.0
R = SIZE * 0.46  # 圆半径
BLUE = (25, 118, 210, 255)   # #1976D2 蓝色
WHITE = (255, 255, 255, 255)

# 5x7 点阵字模：'#'=白字，'.'=透明（透出蓝底）
GLYPHS = {
    "A": [
        ".###.",
        "#...#",
        "#...#",
        "#####",
        "#...#",
        "#...#",
        "#...#",
    ],
    "a": [
        ".....",
        ".###.",
        "....#",
        ".####",
        "#...#",
        "#..##",
        ".##.#",
    ],
}

# 字模渲染缩放：5*6=30 宽，7*5=35 高，居中放在圆内
SCALE_X = 6
SCALE_Y = 5
GW, GH = 5 * SCALE_X, 7 * SCALE_Y


def letter_pixel(gx: int, gy: int, glyph: str) -> bool:
    """给定图标内像素坐标，判断该点是否落在白色字母笔画上。"""
    x0, y0 = (SIZE - GW) // 2, (SIZE - GH) // 2
    lx, ly = gx - x0, gy - y0
    if lx < 0 or ly < 0 or lx >= GW or ly >= GH:
        return False
    row = GLYPHS[glyph][ly // SCALE_Y]
    col = row[lx // SCALE_X]
    return col == "#"


def make_png(glyph: str) -> bytes:
    rows = []
    for y in range(SIZE):
        rows.append(b"\x00")  # PNG 每行 filter byte = 0
        for x in range(SIZE):
            dx, dy = x + 0.5 - CX, y + 0.5 - CY
            in_circle = dx * dx + dy * dy <= R * R
            if in_circle:
                px = WHITE if letter_pixel(x, y, glyph) else BLUE
            else:
                px = (0, 0, 0, 0)
            rows[-1] += bytes(px)
    raw = b"".join(rows)

    def chunk(tag: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def make_ico(png: bytes) -> bytes:
    """把本脚本生成的 PNG 解码成 RGBA，再转成经典 BMP(DIB)-in-ICO。

    windres / embed-resource 只认 BMP 格式的 ICO（PNG-in-ICO 会被当空图标），
    所以文件图标必须用 BMP 容器；窗口/托盘图标仍用 PNG。
    """
    # 解析本脚本自己生成的简单 PNG（filter=0）
    pos, idat = 8, b""
    w = h = 0
    while pos < len(png):
        ln = struct.unpack_from(">I", png, pos)[0]
        tag = png[pos + 4 : pos + 8]
        data = png[pos + 8 : pos + 8 + ln]
        if tag == b"IHDR":
            w, h = struct.unpack_from(">II", data, 0)
        elif tag == b"IDAT":
            idat += data
        pos += 12 + ln
    raw = zlib.decompress(idat)
    rows = [raw[y * (1 + w * 4) + 1 : (y + 1) * (1 + w * 4)] for y in range(h)]

    # BITMAPINFOHEADER（32bpp，biHeight 含 AND mask 加倍）
    dib = struct.pack("<IiiHHIIiiII", 40, w, h * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    px = b""
    for y in reversed(range(h)):  # DIB 自下而上
        row = rows[y]
        for x in range(w):
            r, g, b, a = row[x * 4 : x * 4 + 4]
            px += bytes((b, g, r, a))  # BGR
    mask_row = ((w + 31) // 32) * 4
    bmp = dib + px + b"\x00" * (mask_row * h)
    return (
        struct.pack("<HHH", 0, 1, 1)
        + struct.pack("<BBBBHHII", w % 256, h % 256, 0, 0, 1, 32, len(bmp), 22)
        + bmp
    )


def write(crate: str, glyph: str) -> None:
    d = ROOT / "crates" / crate / "icons"
    d.mkdir(parents=True, exist_ok=True)
    png = make_png(glyph)
    ico = make_ico(png)
    (d / "icon.png").write_bytes(png)
    (d / "icon.ico").write_bytes(ico)
    # build.rs 通过 .rc 引用 ICO（直接把 .ico 传给 windres 会 RC2135）
    (d / "icon.rc").write_text('1 ICON "icons/icon.ico"\n')
    print(f"OK {crate}/{glyph}: png={len(png)} ico={len(ico)}")


if __name__ == "__main__":
    write("pangu", "A")
    for c in ("nvwa", "collector", "a11-server"):
        write(c, "a")
