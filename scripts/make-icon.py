#!/usr/bin/env python3
"""Draws the app icon and writes packaging/AppIcon.icns. Needs only the Python standard library.

    scripts/make-icon.py [output.icns]

The result is in the repository: run this only after changing the shapes. Every size is drawn from
the shapes, not scaled down, so that the small ones stay sharp.
"""

import math
import struct
import sys
import zlib
from pathlib import Path

# Shapes on a 1024 x 1024 canvas. The tile has the size and corners of Apple's icon grid.
TOP, BOTTOM = (0x33, 0x41, 0x55), (0x0F, 0x17, 0x2A)
GREEN = (0x22, 0xC5, 0x5E)
DARK = (0x0F, 0x17, 0x2A)
TILE = (100, 100, 924, 924, 185)
BUBBLE = (232, 270, 792, 670, 120)
TAIL = ((330, 640), (330, 800), (500, 640))
BARS = [(352, 70), (432, 180), (512, 250), (592, 140), (672, 90)]  # centre x, height
BAR_RADIUS = 24

# icns entry -> pixels. All of these hold PNG data.
ENTRIES = [
    (b"ic11", 32), (b"ic12", 64), (b"ic07", 128), (b"ic13", 256),
    (b"ic08", 256), (b"ic14", 512), (b"ic09", 512), (b"ic10", 1024),
]


def rounded_box(x, y, shape):
    """Signed distance to a rounded rectangle, negative inside."""
    x0, y0, x1, y1, r = shape
    dx = abs(x - (x0 + x1) / 2) - (x1 - x0) / 2 + r
    dy = abs(y - (y0 + y1) / 2) - (y1 - y0) / 2 + r
    return math.hypot(max(dx, 0), max(dy, 0)) + min(max(dx, dy), 0) - r


def triangle(x, y, points):
    """Distance to a triangle given counter-clockwise on screen. Exact at the edges."""
    distance = -math.inf
    for (ax, ay), (bx, by) in zip(points, points[1:] + points[:1]):
        ex, ey = bx - ax, by - ay
        distance = max(distance, ((x - ax) * ey - (y - ay) * ex) / -math.hypot(ex, ey))
    return distance


def render(size):
    """RGBA rows with straight alpha."""
    scale = 1024 / size
    bars = [(x - BAR_RADIUS, 470 - h / 2, x + BAR_RADIUS, 470 + h / 2, BAR_RADIUS)
            for x, h in BARS]

    def coverage(distance):
        return min(max(0.5 - distance / scale, 0.0), 1.0)

    def mix(below, above, amount):
        return [b + (a - b) * amount for b, a in zip(below, above)]

    rows = []
    for row in range(size):
        y = (row + 0.5) * scale
        amount = min(max((y - TILE[1]) / (TILE[3] - TILE[1]), 0), 1)
        background = mix(TOP, BOTTOM, amount)
        line = bytearray()
        for column in range(size):
            x = (column + 0.5) * scale
            alpha = coverage(rounded_box(x, y, TILE))
            if alpha == 0:
                line += b"\0\0\0\0"
                continue
            color = background
            bubble = coverage(min(rounded_box(x, y, BUBBLE), triangle(x, y, TAIL)))
            if bubble > 0:
                color = mix(color, GREEN, bubble)
                bar = coverage(min(rounded_box(x, y, bar) for bar in bars))
                color = mix(color, DARK, bar)
            line += bytes([round(c) for c in color] + [round(alpha * 255)])
        rows.append(bytes(line))
    return rows


def png(size):
    data, previous = bytearray(), bytes(size * 4)
    for row in render(size):
        data.append(2)  # filter "up"
        data += bytes((a - b) & 255 for a, b in zip(row, previous))
        previous = row

    def chunk(kind, body):
        return (struct.pack(">I", len(body)) + kind + body
                + struct.pack(">I", zlib.crc32(kind + body)))

    header = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"sRGB", b"\0")
            + chunk(b"IDAT", zlib.compress(bytes(data), 9)) + chunk(b"IEND", b""))


def main():
    default = Path(__file__).resolve().parent.parent / "packaging" / "AppIcon.icns"
    output = Path(sys.argv[1]) if len(sys.argv) > 1 else default
    images = {size: png(size) for size in sorted({size for _, size in ENTRIES})}
    body = b"".join(kind + struct.pack(">I", len(images[size]) + 8) + images[size]
                    for kind, size in ENTRIES)
    output.write_bytes(b"icns" + struct.pack(">I", len(body) + 8) + body)
    print(f"{output}: {len(body) + 8} bytes")


if __name__ == "__main__":
    main()
