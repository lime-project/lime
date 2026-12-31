#!/usr/bin/env python3
"""Draw the installer window's background (Midnight look), at 1x and 2x.

    python3 assets/brand/dmg/make-background.py      (needs Pillow, on a Mac)

Writes background.tiff next to this file. Rerun after changing it and commit
the .tiff: the release script only copies it. The arrow lines up with the icon
positions in scripts/macos/dmg.sh.
"""
import subprocess
import tempfile
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont, ImageFilter

W, H = 660, 400            # window content size (points)
S = 2                       # supersample
w, h = W * S, H * S
HERE = Path(__file__).resolve().parent
BRAND = HERE.parent

# --- base vertical gradient, deep charcoal with a faint green tint ---
top = (14, 17, 16)          # #0e1110
bot = (6, 7, 7)             # #060707
bg = Image.new("RGB", (w, h))
px = bg.load()
for y in range(h):
    t = y / (h - 1)
    r = round(top[0] + (bot[0] - top[0]) * t)
    g = round(top[1] + (bot[1] - top[1]) * t)
    b = round(top[2] + (bot[2] - top[2]) * t)
    for x in range(w):
        px[x, y] = (r, g, b)

# --- very faint lime lift behind the wordmark (Midnight = near-black) ---
glow = Image.new("RGB", (w, h), (0, 0, 0))
gd = ImageDraw.Draw(glow)
cx, cy, rad = w // 2, int(h * 0.22), int(w * 0.26)
gd.ellipse([cx - rad, cy - rad, cx + rad, cy + rad], fill=(26, 38, 20))
glow = glow.filter(ImageFilter.GaussianBlur(radius=110 * S // 2))
GLOW = 0.55   # scale the additive contribution down so it stays a whisper

# --- subtle vignette: darken the edges ---
vig = Image.new("L", (w, h), 0)
vd = ImageDraw.Draw(vig)
m = int(min(w, h) * 0.06)
vd.rectangle([m, m, w - m, h - m], fill=255)
vig = vig.filter(ImageFilter.GaussianBlur(radius=90 * S // 2))

bgp = bg.load(); gp = glow.load(); vp = vig.load()
for y in range(h):
    for x in range(w):
        br, bgc, bb = bgp[x, y]
        r2, g2, b2 = gp[x, y]
        br = br + r2 * GLOW; bgc = bgc + g2 * GLOW; bb = bb + b2 * GLOW
        v = 0.78 + 0.22 * (vp[x, y] / 255)   # edges to ~78% brightness
        bgp[x, y] = (int(min(255, br * v)), int(min(255, bgc * v)), int(min(255, bb * v)))

draw = ImageDraw.Draw(bg, "RGBA")

# --- lime icon (no wordmark), horizontally centered near the top ---
icon = Image.open(f"{BRAND}/lime-512.png").convert("RGBA")
iw = int(w * 0.17)
icon = icon.resize((iw, iw), Image.LANCZOS)
bg.paste(icon, ((w - iw) // 2, int(h * 0.12)), icon)

# --- icon slots (Finder draws the real icons here); draw a chevron arrow between ---
icon_y = int(h * 0.60)
left_x = int(W * 0.27) * S
right_x = int(W * 0.73) * S
accent = (175, 222, 92, 255)      # lime accent
# arrow shaft
ay = icon_y
x0 = left_x + int(0.11 * w)
x1 = right_x - int(0.11 * w)
draw.line([(x0, ay), (x1 - 10 * S, ay)], fill=(175, 222, 92, 180), width=3 * S)
# arrow head
hd = 11 * S
draw.polygon([(x1, ay), (x1 - hd, ay - hd), (x1 - hd, ay + hd)], fill=accent)

# --- caption ---
try:
    font = ImageFont.truetype("/System/Library/Fonts/SFNS.ttf", 20 * S)
except Exception:
    font = ImageFont.truetype("/System/Library/Fonts/HelveticaNeue.ttc", 20 * S)
cap = "Drag Lime into Applications"
tb = draw.textbbox((0, 0), cap, font=font)
tw = tb[2] - tb[0]
draw.text(((w - tw) // 2, int(h * 0.845)), cap, font=font, fill=(150, 158, 150, 255))

# --- hairline frame for polish ---
draw.rectangle([1 * S, 1 * S, w - 2 * S, h - 2 * S], outline=(255, 255, 255, 14), width=S)

out2 = bg.resize((W * 2, H * 2), Image.LANCZOS)   # @2x
out1 = bg.resize((W, H), Image.LANCZOS)           # 1x
with tempfile.TemporaryDirectory() as tmp:
    one, two = Path(tmp) / "background.png", Path(tmp) / "background@2x.png"
    out1.save(one)
    out2.save(two)
    subprocess.run(["tiffutil", "-cathidpicheck", one, two, "-out", HERE / "background.tiff"],
                   check=True, capture_output=True)
print("wrote", HERE / "background.tiff")
