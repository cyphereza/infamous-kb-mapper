"""Generate the Infamous KB icon with no dependencies.

Draws a dark key cap with a crimson-to-orange rim and a bold "G" using signed distance
fields, then writes:
  assets/icon.ico      multi-size Windows icon (PNG-compressed entries)
  assets/icon64.rgba   raw 64x64 RGBA for the settings window

Run from the repo root:  python tools/make_icon.py
"""

import math
import os
import struct
import zlib

ACCENT_A = (230, 36, 94)    # crimson
ACCENT_B = (255, 138, 0)    # orange
CAP_TOP = (46, 46, 58)
CAP_BOT = (22, 22, 28)
GLYPH = (250, 250, 252)


def lerp(a, b, t):
    return tuple(a[i] + (b[i] - a[i]) * t for i in range(len(a)))


def sd_round_rect(x, y, half, r):
    qx, qy = abs(x) - half + r, abs(y) - half + r
    outside = math.hypot(max(qx, 0), max(qy, 0))
    return outside + min(max(qx, qy), 0) - r


def sd_box(x, y, cx, cy, hw, hh):
    qx, qy = abs(x - cx) - hw, abs(y - cy) - hh
    return math.hypot(max(qx, 0), max(qy, 0)) + min(max(qx, qy), 0)


def sd_glyph_g(x, y, size):
    """A geometric G: ring with an opening at the upper right, plus a crossbar."""
    r, t = 0.215, 0.068  # ring radius and half stroke width
    ring = abs(math.hypot(x, y) - r) - t
    # Cut the opening: a wedge from 0 deg to 48 deg (math coords, y up).
    X, Y = x, -y
    a1 = math.radians(48)
    sd_wedge = max(-Y, Y * math.cos(a1) - X * math.sin(a1))
    ring = max(ring, -sd_wedge)
    # Crossbar from just right of center to the ring's outer edge.
    x0, x1 = 0.02, r + t
    bar = sd_box(x, y, (x0 + x1) / 2, -t * 0.05, (x1 - x0) / 2, t * 0.95)
    return min(ring, bar)


def coverage(d, px):
    # d in unit space; one pixel = 1/px units
    return max(0.0, min(1.0, 0.5 - d * px))


def render(size):
    ss = 4 if size <= 64 else 2
    px = size * ss
    out = bytearray()
    # Thicker rim and glyph at tiny sizes so they stay readable.
    rim = 0.075 if size >= 32 else 0.11
    for py in range(size):
        for pxl in range(size):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sy in range(ss):
                for sx in range(ss):
                    u = (pxl + (sx + 0.5) / ss) / size - 0.5
                    v = (py + (sy + 0.5) / ss) / size - 0.5
                    d_cap = sd_round_rect(u, v, 0.47, 0.13)
                    a_cap = coverage(d_cap, px)
                    if a_cap <= 0:
                        continue
                    t = (u + v + 1) / 2  # diagonal gradient for the rim
                    col = lerp(ACCENT_A, ACCENT_B, t)
                    # inner face
                    d_face = sd_round_rect(u, v + 0.012, 0.47 - rim, 0.13 - rim * 0.6)
                    a_face = coverage(d_face, px)
                    face = lerp(CAP_TOP, CAP_BOT, v + 0.5)
                    col = lerp(col, face, a_face)
                    # glyph
                    g = sd_glyph_g(u, v + 0.005, size)
                    if size < 32:
                        g -= 0.02
                    a_g = coverage(g, px)
                    gcol = lerp(GLYPH, lerp(ACCENT_A, ACCENT_B, 0.6), max(0.0, v) * 0.5)
                    col = lerp(col, gcol, a_g)
                    acc[0] += col[0] * a_cap
                    acc[1] += col[1] * a_cap
                    acc[2] += col[2] * a_cap
                    acc[3] += a_cap
            n = ss * ss
            a = acc[3] / n
            if a > 0:
                out += bytes((round(acc[0] / acc[3]), round(acc[1] / acc[3]), round(acc[2] / acc[3]), round(a * 255)))
            else:
                out += b"\0\0\0\0"
    return bytes(out)


def png(size, rgba):
    raw = b"".join(b"\0" + rgba[y * size * 4:(y + 1) * size * 4] for y in range(size))

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def main():
    os.makedirs("assets", exist_ok=True)
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    images = {s: render(s) for s in sizes}
    pngs = [png(s, images[s]) for s in sizes]
    header = struct.pack("<HHH", 0, 1, len(sizes))
    offset = 6 + 16 * len(sizes)
    entries = b""
    for s, data in zip(sizes, pngs):
        entries += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    with open("assets/icon.ico", "wb") as f:
        f.write(header + entries + b"".join(pngs))
    with open("assets/icon64.rgba", "wb") as f:
        f.write(images[64])
    with open("assets/icon256.png", "wb") as f:
        f.write(pngs[-1])
    print("wrote assets/icon.ico, assets/icon64.rgba, assets/icon256.png")


if __name__ == "__main__":
    main()
