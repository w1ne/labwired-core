#!/usr/bin/env python3
"""Check that the attached ST7789 received the three expected RGB565 blocks."""
import collections
import pathlib
import sys


def read_ppm(path):
    with path.open("rb") as stream:
        if stream.readline().strip() != b"P6":
            raise AssertionError("expected binary PPM")
        header = stream.readline()
        while header.startswith(b"#"):
            header = stream.readline()
        width, height = map(int, header.split())
        if stream.readline().strip() != b"255":
            raise AssertionError("expected 8-bit RGB")
        rgb = stream.read()
    if len(rgb) != width * height * 3:
        raise AssertionError("incomplete PPM pixel data")
    return width, height, collections.Counter(zip(rgb[0::3], rgb[1::3], rgb[2::3]))


mode, filename = sys.argv[1:]
width, height, colors = read_ppm(pathlib.Path(filename))
if mode == "positive":
    if (width, height) != (240, 320):
        raise AssertionError(f"controller RAM dimensions changed: {width}x{height}")
    for color in ((255, 0, 0), (0, 255, 0), (0, 0, 255)):
        if colors[color] != 32 * 24:
            raise AssertionError(f"expected 768 pixels of {color}, got {colors[color]}")
    if colors[(0, 0, 0)] != width * height - 3 * 32 * 24:
        raise AssertionError(f"unexpected background or colors: {dict(colors)}")
elif mode == "negative":
    if (width, height) != (240, 320):
        raise AssertionError(f"controller RAM dimensions changed: {width}x{height}")
    if colors != {(0, 0, 0): width * height}:
        raise AssertionError(f"wrong D/C pin still painted pixels: {dict(colors)}")
else:
    raise ValueError(mode)
print(f"PASS {mode}: {width}x{height}, colors={dict(colors)}")
