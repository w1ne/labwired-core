#!/usr/bin/env python3
"""Require red then off WS2812 frames on the DevKitM-1-N4X GPIO8 LED."""

import json
import sys
from pathlib import Path


def artifacts(result):
    for device in result.get("inspect", {}).get("devices", []):
        for artifact in device.get("artifacts", []):
            if "device_type" not in artifact and device.get("device_type"):
                artifact = {**artifact, "device_type": device["device_type"]}
            yield artifact


def red_then_off(meta):
    # The summary lit_pixels is a snapshot. Check each transmission in order.
    frames = [
        (frame.get("bytes"), frame.get("lit_pixels"))
        for frame in meta.get("frames_seen", [])
    ]
    return frames == [([0, 255, 0], 1), ([0, 0, 0], 0)]


if len(sys.argv) != 2:
    raise SystemExit(f"usage: {sys.argv[0]} RESULT.json")

result_path = Path(sys.argv[1])
result = json.loads(result_path.read_text(encoding="utf-8"))
for artifact in artifacts(result):
    meta = artifact.get("meta", {})
    if (
        artifact.get("kind") == "framebuffer"
        and artifact.get("device_type") == "neopixel"
        and meta.get("data_pin") == 8
        and meta.get("format") == "ws2812_grb"
        and meta.get("pixels_decoded") == 1
        and red_then_off(meta)
    ):
        print("decoded WS2812 red then off on DevKitM-1-N4X GPIO8")
        raise SystemExit(0)

raise SystemExit(f"expected one WS2812 pixel, red then off, on GPIO8 in {result_path}")
