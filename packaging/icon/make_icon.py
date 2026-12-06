#!/usr/bin/env python3
"""Draws the LanView icon (a monitor with a cursor) at 1024px. Needs Pillow."""
import sys
from PIL import Image, ImageDraw

S = 1024
img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
# background: rounded square with a vertical gradient
bg = Image.new("RGBA", (S, S))
px = bg.load()
for y in range(S):
    t = y / (S - 1)
    c = (int(30 + 20 * t), int(110 + 40 * t), int(235 - 30 * t), 255)
    for x in range(S):
        px[x, y] = c
mask = Image.new("L", (S, S), 0)
ImageDraw.Draw(mask).rounded_rectangle([40, 40, S - 40, S - 40], radius=210, fill=255)
img.paste(bg, (0, 0), mask)
d = ImageDraw.Draw(img)
# monitor
d.rounded_rectangle([190, 250, 834, 660], radius=46, fill=(255, 255, 255, 255))
d.rounded_rectangle([230, 290, 794, 620], radius=22, fill=(18, 40, 90, 255))
d.rectangle([472, 660, 552, 740], fill=(255, 255, 255, 255))
d.rounded_rectangle([360, 735, 664, 775], radius=20, fill=(255, 255, 255, 255))
# cursor arrow on the screen
arrow = [(430, 360), (430, 540), (478, 498), (516, 585), (552, 568), (514, 482), (578, 478)]
d.polygon(arrow, fill=(255, 255, 255, 255), outline=(30, 110, 235, 255))
img.save(sys.argv[1] if len(sys.argv) > 1 else "lanview-1024.png")
