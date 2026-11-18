"""Derive the macOS menu-bar template glyph from the app icon.

The icon is a white list glyph plus a green check on a blue rounded square. A template image is
shape only (black + alpha), so the glyph is lifted out by its colour distance from the blue, the
square's rim highlight is dropped by keeping only dense shapes near the centre, and the result is
fitted to 44x44 (22pt @2x, the menu bar's height).
"""
import math, sys
from collections import deque
from PIL import Image

SRC, DST = sys.argv[1], sys.argv[2]
src = Image.open(SRC).convert('RGBA'); w, h = src.size; px = src.load()
BLUE = (93, 140, 247); TARGETS = [(255, 255, 255), (155, 240, 174)]
alpha = [[0] * w for _ in range(h)]
for y in range(h):
    for x in range(w):
        r, g, b, a = px[x, y]
        if a < 250: continue
        c = (r, g, b); t = min(TARGETS, key=lambda T: math.dist(c, T))
        d = math.dist(c, BLUE) / math.dist(t, BLUE)
        d = 0.0 if d < 0.35 else min(1.0, (d - 0.35) / 0.55)
        alpha[y][x] = int(round(255 * d))
seen = [[False] * w for _ in range(h)]; keep = []
for y in range(h):
    for x in range(w):
        if not alpha[y][x] or seen[y][x]: continue
        q = deque([(x, y)]); seen[y][x] = True; pts = []
        while q:
            cx, cy = q.popleft(); pts.append((cx, cy))
            for dx in (-1, 0, 1):
                for dy in (-1, 0, 1):
                    nx, ny = cx + dx, cy + dy
                    if 0 <= nx < w and 0 <= ny < h and alpha[ny][nx] and not seen[ny][nx]:
                        seen[ny][nx] = True; q.append((nx, ny))
        xs = [p[0] for p in pts]; ys = [p[1] for p in pts]
        bw, bh = max(xs) - min(xs) + 1, max(ys) - min(ys) + 1
        cx, cy = (min(xs) + max(xs)) / 2, (min(ys) + max(ys)) / 2
        dense = len(pts) / (bw * bh) > 0.2          # the rim is a thin arc: ~3% of its box
        central = 0.2 * w < cx < 0.8 * w and 0.2 * h < cy < 0.8 * h
        solid = max(alpha[p[1]][p[0]] for p in pts) >= 200
        if dense and central and solid and len(pts) >= 40: keep.append(pts)
out = Image.new('RGBA', (w, h), (0, 0, 0, 0)); po = out.load()
for pts in keep:
    for x, y in pts: po[x, y] = (0, 0, 0, alpha[y][x])
out = out.crop(out.getbbox()); gw, gh = out.size; side = max(gw, gh); pad = int(side * 0.06)
canvas = Image.new('RGBA', (side + 2 * pad,) * 2, (0, 0, 0, 0))
canvas.paste(out, ((side + 2 * pad - gw) // 2, (side + 2 * pad - gh) // 2), out)
a = canvas.resize((44, 44), Image.LANCZOS).split()[3]; black = Image.new('L', (44, 44), 0)
Image.merge('RGBA', (black, black, black, a)).save(DST, optimize=True)
print(f'{len(keep)} shapes -> {DST}')
