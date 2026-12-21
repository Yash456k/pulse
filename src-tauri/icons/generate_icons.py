#!/usr/bin/env python3
"""Generate the Pulse app icons with the standard library only (zlib + struct).

Design: a dark obsidian rounded square with a faint rim, and a cyan -> indigo ECG
pulse line with a soft glow and an end dot. Every size is rendered natively with
analytic anti-aliasing (signed distances), not scaled down from one bitmap.

Outputs (next to this script):
  32x32.png, 128x128.png, 128x128@2x.png (256 px), icon.png (512 px),
  icon.ico (PNG-in-ICO entries: 16, 24, 32, 48, 64, 256).

Run: python3 generate_icons.py [--verify]
"""

import math
import os
import struct
import sys
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))

BG_TOP = (0x17, 0x1C, 0x2A)
BG_BOTTOM = (0x06, 0x08, 0x0D)
CYAN = (0x22, 0xD3, 0xEE)
INDIGO = (0x63, 0x66, 0xF1)
RIM = (0xFF, 0xFF, 0xFF)

# Pulse polyline in unit coordinates (x right, y down).
PULSE = [(0.14, 0.56), (0.34, 0.56), (0.41, 0.45), (0.48, 0.70), (0.56, 0.26), (0.63, 0.56), (0.80, 0.56)]
DOT = (0.84, 0.56)


def lerp(a, b, t):
    return a + (b - a) * t


def mix(c1, c2, t):
    return tuple(lerp(a, b, t) for a, b in zip(c1, c2))


def clamp01(v):
    return 0.0 if v < 0.0 else 1.0 if v > 1.0 else v


def rounded_rect_sd(px, py, inset, radius):
    """Signed distance to a rounded square spanning [inset, 1-inset]; negative inside."""
    cx = cy = 0.5
    half = 0.5 - inset
    qx = abs(px - cx) - (half - radius)
    qy = abs(py - cy) - (half - radius)
    ox, oy = max(qx, 0.0), max(qy, 0.0)
    return math.hypot(ox, oy) + min(max(qx, qy), 0.0) - radius


def seg_dist(px, py, ax, ay, bx, by):
    dx, dy = bx - ax, by - ay
    t = clamp01(((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy))
    return math.hypot(px - (ax + t * dx), py - (ay + t * dy))


def polyline_dist(px, py):
    return min(seg_dist(px, py, *PULSE[i], *PULSE[i + 1]) for i in range(len(PULSE) - 1))


def over(dst, src_rgb, src_a):
    """Porter-Duff source-over on straight-alpha floats."""
    r, g, b, a = dst
    out_a = src_a + a * (1.0 - src_a)
    if out_a <= 1e-6:
        return (0.0, 0.0, 0.0, 0.0)
    k = a * (1.0 - src_a)
    return (
        (src_rgb[0] * src_a + r * k) / out_a,
        (src_rgb[1] * src_a + g * k) / out_a,
        (src_rgb[2] * src_a + b * k) / out_a,
        out_a,
    )


def render(size):
    px_unit = 1.0 / size  # one pixel in unit space
    small = size <= 48
    stroke = 0.085 if small else 0.056 if size <= 128 else 0.05
    glow_r = 0.0 if size <= 24 else 0.13
    dot_r = 0.0 if small else 0.036
    inset = 0.03 if small else 0.045
    radius = 0.2 if small else 0.22
    rows = []
    for y in range(size):
        py = (y + 0.5) * px_unit
        row = bytearray()
        for x in range(size):
            px = (x + 0.5) * px_unit
            sd = rounded_rect_sd(px, py, inset, radius)
            cover = clamp01(0.5 - sd / px_unit)
            if cover <= 0.0:
                row += b"\x00\x00\x00\x00"
                continue
            col = (*mix(BG_TOP, BG_BOTTOM, clamp01((py - inset) / (1 - 2 * inset))), cover)
            # Rim: a faint highlight just inside the edge, stronger at the top.
            if not small:
                rim_w = max(px_unit * 1.2, 0.008)
                rim = clamp01(1.0 - abs(sd + rim_w) / rim_w) * lerp(0.16, 0.04, py)
                if rim > 0:
                    col = over(col, RIM, rim * cover)
            line_col = mix(CYAN, INDIGO, clamp01((px - PULSE[0][0]) / (DOT[0] - PULSE[0][0])))
            d = polyline_dist(px, py)
            if glow_r > 0 and d < glow_r:
                g = (1.0 - d / glow_r) ** 2 * 0.38
                col = over(col, line_col, g * cover)
            line_a = clamp01(0.5 - (d - stroke / 2) / px_unit)
            if line_a > 0:
                col = over(col, line_col, line_a * cover)
            if dot_r > 0:
                dd = math.hypot(px - DOT[0], py - DOT[1])
                if glow_r > 0 and dd < dot_r * 3:
                    col = over(col, INDIGO, (1.0 - dd / (dot_r * 3)) ** 2 * 0.45 * cover)
                da = clamp01(0.5 - (dd - dot_r) / px_unit)
                if da > 0:
                    col = over(col, mix(INDIGO, (0xE0, 0xE7, 0xFF), 0.55), da * cover)
            r, g_, b, a = col
            row += bytes((round(r), round(g_), round(b), round(a * 255)))
        rows.append(bytes(row))
    return rows


def png_bytes(size, rows):
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    raw = b"".join(b"\x00" + r for r in rows)
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)  # 8-bit RGBA
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def ico_bytes(entries):
    """entries: list of (size, png_data). PNG-compressed ICO entries (Vista+)."""
    header = struct.pack("<HHH", 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    directory = b""
    blobs = b""
    for size, data in entries:
        dim = 0 if size >= 256 else size
        directory += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
        blobs += data
    return header + directory + blobs


def read_png(data):
    """Minimal validating reader: returns (width, height, rgba_rows)."""
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "bad PNG signature"
    pos, idat, width = 8, b"", None
    while pos < len(data):
        (length,) = struct.unpack(">I", data[pos : pos + 4])
        tag = data[pos + 4 : pos + 8]
        body = data[pos + 8 : pos + 8 + length]
        (crc,) = struct.unpack(">I", data[pos + 8 + length : pos + 12 + length])
        assert zlib.crc32(tag + body) & 0xFFFFFFFF == crc, f"bad CRC in {tag!r}"
        if tag == b"IHDR":
            width, height, depth, ctype = struct.unpack(">IIBB", body[:10])
            assert (depth, ctype) == (8, 6), "expected 8-bit RGBA"
        elif tag == b"IDAT":
            idat += body
        elif tag == b"IEND":
            break
        pos += 12 + length
    raw = zlib.decompress(idat)
    stride = width * 4 + 1
    assert len(raw) == stride * height, "bad image data length"
    return width, height, [raw[i * stride + 1 : (i + 1) * stride] for i in range(height)]


def verify():
    ok = True
    for name, size in [("32x32.png", 32), ("128x128.png", 128), ("128x128@2x.png", 256), ("icon.png", 512)]:
        w, h, rows = read_png(open(os.path.join(HERE, name), "rb").read())
        corner_a = rows[0][3]
        center = rows[h // 2][(w // 2) * 4 : (w // 2) * 4 + 4]
        good = (w, h) == (size, size) and corner_a == 0 and center[3] == 255
        ok &= good
        print(f"{name:16s} {w}x{h} corner_alpha={corner_a} center_rgba={tuple(center)} {'OK' if good else 'FAIL'}")
    data = open(os.path.join(HERE, "icon.ico"), "rb").read()
    reserved, kind, count = struct.unpack("<HHH", data[:6])
    sizes = []
    for i in range(count):
        dim, _, _, _, planes, bpp, length, offset = struct.unpack("<BBBBHHII", data[6 + 16 * i : 22 + 16 * i])
        w, h, _ = read_png(data[offset : offset + length])
        expect = 256 if dim == 0 else dim
        good = (w, h) == (expect, expect) and planes == 1 and bpp == 32
        ok &= good
        sizes.append(w)
    good = reserved == 0 and kind == 1 and 32 in sizes and 256 in sizes
    ok &= good
    print(f"icon.ico         type={kind} entries={sizes} {'OK' if good else 'FAIL'}")
    return ok


def main():
    if "--verify" in sys.argv:
        sys.exit(0 if verify() else 1)
    cache = {}

    def png(size):
        if size not in cache:
            cache[size] = png_bytes(size, render(size))
        return cache[size]

    outputs = {"32x32.png": 32, "128x128.png": 128, "128x128@2x.png": 256, "icon.png": 512}
    for name, size in outputs.items():
        with open(os.path.join(HERE, name), "wb") as f:
            f.write(png(size))
    with open(os.path.join(HERE, "icon.ico"), "wb") as f:
        f.write(ico_bytes([(s, png(s)) for s in (16, 24, 32, 48, 64, 256)]))
    sys.exit(0 if verify() else 1)


if __name__ == "__main__":
    main()
