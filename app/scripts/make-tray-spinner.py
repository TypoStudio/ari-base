"""Derive the tray's "working" frames: the list glyph with a spinning arc where the check was (IST-14).

Two sets, one per platform, because the idle icons differ:
  icons/tray-busy/template-NN.png  44x44, black + alpha — the macOS template glyph, from
                                   icons/tray-template.png (make-tray-icon.py's output)
  icons/tray-busy/color-NN.png     32x32 — the full-colour app icon for the Windows/Linux tray,
                                   from icons/icon.png

Each frame is the previous one's arc turned by 360/FRAMES degrees; tray.rs cycles through them.
Usage: python3 make-tray-spinner.py <desktop/src-tauri/icons>
"""
import math, os, sys
from PIL import Image, ImageChops, ImageDraw

ICONS = sys.argv[1]
OUT = os.path.join(ICONS, 'tray-busy')
FRAMES = 12          # must match tray.rs
SWEEP = 270          # degrees of the arc that is drawn; the gap is what reads as motion
SS = 8               # supersampling factor for the arc

def arc(size, center, r_outer, width, start, fill):
    """An antialiased arc layer of `size`, drawn at SS x and scaled down."""
    big = Image.new('RGBA', (size * SS, size * SS), (0, 0, 0, 0))
    cx, cy = center[0] * SS, center[1] * SS; r = r_outer * SS
    ImageDraw.Draw(big).arc([cx - r, cy - r, cx + r, cy + r], start, start + SWEEP,
                            fill=fill, width=int(round(width * SS)))
    return big.resize((size, size), Image.LANCZOS)

def template_frames():
    src = Image.open(os.path.join(ICONS, 'tray-template.png')).convert('RGBA')
    a = src.split()[3]
    # Keep the three bars, drop the check. The bars are rows 9-13 (x<=24), 19-24 (x<=30) and
    # 30-34 (x<=21) of the 44px glyph; the check never reaches into those boxes.
    bars = Image.new('L', src.size, 0)
    for y in range(src.height):
        for x in range(src.width):
            if y <= 14 or (19 <= y <= 24 and x <= 30) or (y >= 29 and x <= 21):
                bars.putpixel((x, y), a.getpixel((x, y)))
    for i in range(FRAMES):
        ring = arc(44, (36, 29.5), 7, 3, i * 360 / FRAMES - 90, (0, 0, 0, 255)).split()[3]
        merged = ImageChops.lighter(bars, ring)
        black = Image.new('L', src.size, 0)
        Image.merge('RGBA', (black, black, black, merged)).save(
            os.path.join(OUT, f'template-{i:02d}.png'), optimize=True)

BLUE = (93, 140, 247); GREEN = (155, 240, 174)

def color_frames():
    src = Image.open(os.path.join(ICONS, 'icon.png')).convert('RGBA')
    px = src.load()
    # Paint the check out with the square's blue. Inside the check's box a pixel is a blend of
    # blue with either white (a bar) or green (the check); only the green blends are repainted.
    for y in range(205, 345):
        for x in range(255, 400):
            r, g, b, al = px[x, y]
            if al < 250: continue
            toward_green = 107 - 173 * (r - 93) / 62
            toward_white = 107 * (1 - (r - 93) / 162)
            if abs((b - g) - toward_green) < abs((b - g) - toward_white) and r > 95:
                px[x, y] = BLUE + (255,)
    for i in range(FRAMES):
        ring = arc(512, (362, 284), 50, 26, i * 360 / FRAMES - 90, GREEN + (255,))
        frame = Image.alpha_composite(src, ring).resize((32, 32), Image.LANCZOS)
        frame.save(os.path.join(OUT, f'color-{i:02d}.png'), optimize=True)

os.makedirs(OUT, exist_ok=True)
template_frames(); color_frames()
print(f'{FRAMES} frames x 2 -> {OUT}')
