#!/usr/bin/env python3
# Copyright 2026, RenkuOS Contributors.
# SPDX-License-Identifier: MIT
#
# Generates packaging/RenkuAirPrint.rdef with a crisp native Haiku HVIF vector icon:
# Classic BeOS/Haiku 3D printer with crisp white paper sheet, blue AirPrint wireless
# badge, and green ready LED.

import math
import pathlib
import struct


def enc_coord(v: float) -> bytes:
    iv = int(round(v))
    assert -32 <= iv <= 95, f"coord out of range: {v}"
    return bytes([iv + 32])


def enc_float24(val: float) -> bytes:
    if val == 0.0:
        return b"\x00\x00\x00"
    bits = struct.unpack(">I", struct.pack(">f", float(val)))[0]
    sign = (bits >> 31) & 1
    exp = ((bits >> 23) & 0xFF) - 127 + 32
    mant = (bits >> 6) & 0x1FFFF
    if exp <= 0:
        return b"\x00\x00\x00"
    if exp > 63:
        exp = 63
    v24 = (sign << 23) | (exp << 17) | mant
    return bytes([(v24 >> 16) & 0xFF, (v24 >> 8) & 0xFF, v24 & 0xFF])


def style_rgb(r: int, g: int, b: int) -> bytes:
    return bytes([0x03, r, g, b])


def style_rgba(r: int, g: int, b: int, a: int) -> bytes:
    return bytes([0x01, r, g, b, a])


def style_linear_grad(x1: float, y1: float, x2: float, y2: float, stops) -> bytes:
    dx, dy = x2 - x1, y2 - y1
    sx, sy = dx / 128.0, dy / 128.0
    tx, ty = (x1 + x2) / 2.0, (y1 + y2) / 2.0
    mat = (sx, sy, -sy, sx, tx, ty)
    out = bytearray([0x02, 0x00, 0x06, len(stops)])
    for m in mat:
        out.extend(enc_float24(m))
    for off, (r, g, b) in stops:
        out.extend([off, r, g, b])
    return bytes(out)


def path_poly(pts, closed: bool = True) -> bytes:
    # Haiku FlatIconFormat.h: PATH_FLAG_CLOSED = 1<<1 (0x02), PATH_FLAG_NO_CURVES = 1<<3 (0x08)
    flags = 0x08 | (0x02 if closed else 0x00)
    out = bytearray([flags, len(pts)])
    for x, y in pts:
        out.extend(enc_coord(x))
        out.extend(enc_coord(y))
    return bytes(out)


def shape_fill(style_idx: int, path_indices) -> bytes:
    out = bytearray([0x0A, style_idx, len(path_indices)])
    out.extend(path_indices)
    out.append(0x00)
    return bytes(out)


def arc_band(cx: float, cy: float, r_in: float, r_out: float, a1_deg: float, a2_deg: float, steps: int = 8):
    pts = []
    for i in range(steps + 1):
        a = math.radians(a1_deg + (a2_deg - a1_deg) * i / steps)
        pts.append((cx + r_out * math.cos(a), cy + r_out * math.sin(a)))
    for i in range(steps, -1, -1):
        a = math.radians(a1_deg + (a2_deg - a1_deg) * i / steps)
        pts.append((cx + r_in * math.cos(a), cy + r_in * math.sin(a)))
    return pts


def circle_pts(cx: float, cy: float, r: float, n: int = 12):
    return [
        (cx + r * math.cos(2 * math.pi * i / n), cy + r * math.sin(2 * math.pi * i / n))
        for i in range(n)
    ]


def build_hvif() -> bytes:
    styles = [
        style_rgba(0, 0, 0, 70),  # 0: drop shadow
        style_rgb(38, 46, 58),  # 1: dark slate BeOS outline
        style_linear_grad(
            12, 22, 52, 48, [(0, (218, 226, 236)), (255, (148, 162, 180))]
        ),  # 2: metallic printer chassis
        style_rgb(66, 76, 92),  # 3: dark paper output slot
        style_linear_grad(
            20, 8, 44, 58, [(0, (255, 255, 255)), (255, (232, 240, 248))]
        ),  # 4: crisp white paper sheets
        style_rgb(120, 134, 152),  # 5: printed text lines
        style_linear_grad(
            42, 34, 60, 56, [(0, (72, 168, 255)), (255, (28, 102, 232))]
        ),  # 6: AirPrint blue wireless badge
        style_rgb(255, 255, 255),  # 7: crisp white Wi-Fi arcs
        style_rgb(46, 204, 113),  # 8: ready status LED
    ]

    paths = [
        # 0: base drop shadow
        path_poly([(8, 52), (56, 52), (58, 57), (6, 57)]),
        # 1: top paper feed outline
        path_poly([(16, 7), (48, 7), (48, 26), (16, 26)]),
        # 2: top paper sheet
        path_poly([(18, 9), (46, 9), (46, 25), (18, 25)]),
        # 3: printer chassis outer border
        path_poly([(7, 22), (57, 22), (59, 25), (59, 46), (56, 48), (8, 48), (5, 46), (5, 25)]),
        # 4: printer chassis metallic body
        path_poly([(9, 24), (55, 24), (57, 26), (57, 44), (55, 46), (9, 46), (7, 44), (7, 26)]),
        # 5: dark output slot recess
        path_poly([(13, 39), (51, 39), (51, 45), (13, 45)]),
        # 6: output paper sheet border
        path_poly([(16, 41), (48, 41), (48, 57), (16, 57)]),
        # 7: output paper sheet white
        path_poly([(18, 42), (46, 42), (46, 55), (18, 55)]),
        # 8, 9: printed lines on output paper
        path_poly([(22, 46), (42, 46), (42, 48), (22, 48)]),
        path_poly([(22, 50), (36, 50), (36, 52), (22, 52)]),
        # 10: green status LED
        path_poly(circle_pts(13, 30, 2.3, 10)),
        # 11: AirPrint wireless badge outer circle (bottom-right)
        path_poly(circle_pts(49, 47, 12.0, 16)),
        # 12: AirPrint wireless badge inner blue circle
        path_poly(circle_pts(49, 47, 10.5, 16)),
        # 13, 14, 15: white Wi-Fi wave arcs + dot inside blue badge
        path_poly(arc_band(49, 52, 7.0, 9.2, -138, -42, 8)),
        path_poly(arc_band(49, 52, 3.6, 5.6, -135, -45, 6)),
        path_poly(circle_pts(49, 51.5, 1.8, 8)),
    ]

    shapes = [
        shape_fill(0, [0]),
        shape_fill(1, [1]),
        shape_fill(4, [2]),
        shape_fill(1, [3]),
        shape_fill(2, [4]),
        shape_fill(3, [5]),
        shape_fill(1, [6]),
        shape_fill(4, [7]),
        shape_fill(5, [8, 9]),
        shape_fill(8, [10]),
        shape_fill(1, [11]),
        shape_fill(6, [12]),
        shape_fill(7, [13, 14, 15]),
    ]

    out = bytearray(b"ncif")
    out.append(len(styles))
    for st in styles:
        out.extend(st)
    out.append(len(paths))
    for p in paths:
        out.extend(p)
    out.append(len(shapes))
    for sh in shapes:
        out.extend(sh)
    return bytes(out)


def main() -> None:
    hvif = build_hvif()
    hex_str = hvif.hex().upper()
    chunks = [hex_str[i : i + 64] for i in range(0, len(hex_str), 64)]
    lines = "\n".join(f'\t$"{c}"' for c in chunks)
    rdef = f"""// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

resource app_signature "application/x-vnd.RenkuOS-AirPrint";
resource app_flags B_SINGLE_LAUNCH;
resource app_version {{
\tmajor  = 0,
\tmiddle = 1,
\tminor  = 0,
\tvariety = B_APPV_FINAL,
\tinternal = 0,
\tshort_info = "AirPrint",
\tlong_info = "Driverless AirPrint & IPP Everywhere Manager"
}};

resource vector_icon {{
{lines}
}};
"""
    root = pathlib.Path(__file__).resolve().parent.parent
    out_path = root / "packaging" / "RenkuAirPrint.rdef"
    out_path.write_text(rdef, encoding="utf-8")
    print(f"[OK] Wrote {out_path} ({len(hvif)} HVIF bytes)")


if __name__ == "__main__":
    main()
