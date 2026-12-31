#!/usr/bin/env python3
"""Draw the installer disk's icon: a silver drive with the lime engraved in it.

    python3 assets/brand/dmg/make-volume-icon.py      (needs Pillow and numpy)

Writes VolumeIcon.icns next to this file. Everything is drawn here; no system
artwork is used. Rerun after changing it and commit the .icns: the release
script only copies it.
"""
import math
import subprocess
import tempfile
from pathlib import Path

import numpy as np
from PIL import Image, ImageChops, ImageDraw, ImageFilter

HERE = Path(__file__).resolve().parent
S = 2                      # supersampling
N = 1024 * S
L, R, T, B = 152, 872, 72, 950   # drive outline, in 1024 px units
LIP = 846                  # top of the front edge
CX, CY = 512, 432          # centre of the engraving


def mask(draw_fn):
    im = Image.new("L", (N, N), 0)
    draw_fn(ImageDraw.Draw(im))
    return im


def arr(im):
    return np.asarray(im, dtype=np.float32) / 255


def blur(im, r):
    return im.filter(ImageFilter.GaussianBlur(r * S))


def box(l, t, r, b):
    return [l * S, t * S, r * S - 1, b * S - 1]


yy, xx = np.mgrid[0:N, 0:N].astype(np.float32) / S

# ---- the drive: brushed metal face, rolled sides, darker front edge
outline = mask(lambda d: (d.rounded_rectangle(box(L, T, R, LIP), 66 * S, fill=255),
                          d.rectangle(box(L, LIP - 100, R, LIP + 50), fill=255),
                          d.rounded_rectangle(box(L, LIP, R, B), 52 * S, fill=255)))
lum = np.interp(yy, [T, T + 130, 620, LIP], [206, 200, 171, 156])
side = np.minimum(xx - L, R - xx)          # distance from the nearer side
lum *= np.interp(side, [0, 4, 13, 24, 36, 52, 76], [.98, 1.02, .86, 1.03, 1.17, 1.07, 1])
lum += np.interp(yy, [T, T + 3, T + 7], [40, 30, 0])

edge = mask(lambda d: d.rounded_rectangle(box(L, LIP, R, B), 52 * S, fill=255))
e = arr(edge)
front = np.interp(yy, [LIP, B], [128, 98]) * np.interp(side, [0, 30], [.86, 1])
seam = arr(blur(mask(lambda d: d.rounded_rectangle(box(L, LIP - 4, R, B - 4), 52 * S, fill=255)), 1.2))
lum = lum * (1 - .72 * seam)               # shadow where face meets front edge
lum = lum * (1 - e) + front * e
rim = np.clip(e - arr(mask(lambda d: d.rounded_rectangle(box(L, LIP + 3, R, B + 3), 52 * S, fill=255))), 0, 1)
lum += rim * 95                            # light catching its top lip


# ---- the engraving: ten segments, a rind line and the spindle hole
def circle(d, r, f):
    d.ellipse(box(CX - r, CY - r, CX + r, CY + r), fill=f)


def segment(i, pith=5.5):
    """One wedge, with its corners rounded by blurring and re-thresholding."""
    a = math.radians(36 * i + 18)
    off = pith / math.sin(math.radians(18))          # keeps the pith parallel-sided
    ox, oy = CX + math.sin(a) * off, CY - math.cos(a) * off
    far = [(ox + math.sin(a + t) * 260, oy - math.cos(a + t) * 260)
           for t in (math.radians(-18), math.radians(18))]
    im = mask(lambda d: d.polygon([(x * S, y * S) for x, y in [(ox, oy), *far]], fill=255))
    ring = mask(lambda d: (circle(d, 167, 255), circle(d, 50, 0)))
    im = ImageChops.multiply(im, ring)
    return blur(im, 6).point(lambda v: max(0, min(255, (v - 128) * 9 + 128)))


cut = mask(lambda d: (circle(d, 196, 255), circle(d, 182, 0), circle(d, 22, 255)))
for i in range(10):
    cut = ImageChops.lighter(cut, segment(i))
m = arr(blur(cut, .5))
shift = lambda im, dy: np.roll(arr(im), int(dy * S), axis=0)
soft = blur(cut, 3)
# Sunk floor, shaded under its upper walls; the lower walls catch the light.
floor = .80 - .30 * np.clip(1 - shift(soft, 5), 0, 1)
lip = np.clip(shift(blur(cut, .8), 2.6) - m, 0, 1)
lum = lum * (1 - m) + lum * floor * m
lum += lip * 62

rgb = np.clip(lum, 0, 255)
tint = np.stack([rgb * .995, rgb, rgb * 1.004], -1)
out = np.dstack([np.clip(tint, 0, 255), arr(outline) * 255]).astype(np.uint8)
icon = Image.fromarray(out, "RGBA").resize((1024, 1024), Image.LANCZOS)

with tempfile.TemporaryDirectory() as tmp:
    iconset = Path(tmp) / "Volume.iconset"
    iconset.mkdir()
    for s in (16, 32, 128, 256, 512):
        icon.resize((s, s), Image.LANCZOS).save(iconset / f"icon_{s}x{s}.png")
        icon.resize((s * 2, s * 2), Image.LANCZOS).save(iconset / f"icon_{s}x{s}@2x.png")
    subprocess.run(["iconutil", "-c", "icns", iconset, "-o", HERE / "VolumeIcon.icns"], check=True)
print("wrote", HERE / "VolumeIcon.icns")
