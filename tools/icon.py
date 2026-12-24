"""Draws assets/app.ico: the title screen's emblem, gold above and cyan below.

Run with Python 3 (numpy, Pillow) after changing the design; the build itself
only needs the resulting file.
"""
import io
import struct
from pathlib import Path

import numpy as np
from PIL import Image

SIZES = (256, 128, 64, 48, 32, 24, 16)
OUT = Path(__file__).parent.parent / "assets" / "app.ico"


def smooth(a, b, x):
    t = np.clip((x - a) / (b - a), 0, 1)
    return t * t * (3 - 2 * t)


def draw(size):
    n = size * 4
    y, x = np.mgrid[0:n, 0:n]
    x = (x + 0.5) / n * 2 - 1
    y = (y + 0.5) / n * 2 - 1
    px = 2 / size
    small = size <= 32

    # Rounded tile of night sky.
    q = np.maximum(np.abs(np.stack([x, y])) - 0.70, 0)
    edge = np.hypot(*q) - 0.26
    alpha = 1 - smooth(-px, px * 0.4, edge)
    night = np.stack([0.030 + 0.030 * (1 - y), 0.045 + 0.030 * (1 - y), 0.105 + 0.055 * (1 - y)], -1)
    haze = np.exp(-((x * 1.1) ** 2 + (y + 0.25) ** 2) * 2.4)[..., None]
    colour = night + haze * np.array([0.11, 0.08, 0.25])
    if not small:
        rng = np.random.default_rng(11)
        for sx, sy, s in zip(rng.uniform(-0.85, 0.85, 46), rng.uniform(-0.85, 0.85, 46), rng.uniform(0.25, 1, 46)):
            colour += (np.exp(-((x - sx) ** 2 + (y - sy) ** 2) / (0.009 * s) ** 2) * s * 0.7)[..., None]

    # Distance to each stroke of the emblem.
    ring = np.abs(np.hypot(x, y + 0.16) - 0.36)
    lower = np.where(y > 0.05, np.abs(np.hypot(x, y + 0.22) - 0.90), 9)
    upper = np.where(y < -0.45, np.abs(np.hypot(x, y + 1.46) - 0.78), 9)
    beam = np.hypot(np.abs(x), np.maximum(np.abs(y) - 0.74, 0))
    inner = np.abs(np.hypot(x, y - 0.06) - 0.26)
    strokes = [(ring, 1.0), (lower, 1.0), (upper, 0.9), (beam, 1.15)]
    if not small:
        strokes.append((inner, 0.55))
    fade = 1 - smooth(0.52, 0.80, np.abs(x))
    width = max(0.026, px * (0.62 if small else 0.75))

    gold = np.array([1.0, 0.80, 0.44])
    cyan = np.array([0.42, 0.88, 0.96])
    tint = smooth(-0.25, 0.45, y)[..., None]
    ink = gold * (1 - tint) + cyan * tint
    for distance, weight in strokes:
        core = 1 - smooth(width * 0.55, width * 1.25, distance)
        glow = np.exp(-distance / 0.075) * (0.30 if small else 0.42)
        colour += (np.maximum(core, glow) * weight * fade)[..., None] * ink
    colour += (np.exp(-((x / 0.10) ** 2 + ((y - 0.68) / 0.05) ** 2)) * 0.9)[..., None] * np.array([0.8, 1, 1])

    rim = np.exp(-(((edge + px * 1.2) / (px * 0.9)) ** 2))[..., None]
    colour += rim * ink * 0.30
    rgba = np.concatenate([np.clip(colour, 0, 1), alpha[..., None]], -1)
    rgba[..., :3] *= rgba[..., 3:]
    rgba = rgba.reshape(size, 4, size, 4, 4).mean((1, 3))
    rgba[..., :3] /= np.maximum(rgba[..., 3:], 1e-4)
    return Image.fromarray((np.clip(rgba, 0, 1) * 255 + 0.5).astype("uint8"), "RGBA")


def main():
    blobs = []
    for size in SIZES:
        png = io.BytesIO()
        draw(size).save(png, "PNG", optimize=True)
        blobs.append(png.getvalue())
    offset = 6 + 16 * len(blobs)
    head = struct.pack("<HHH", 0, 1, len(blobs))
    for size, blob in zip(SIZES, blobs):
        head += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
    OUT.write_bytes(head + b"".join(blobs))


if __name__ == "__main__":
    main()
