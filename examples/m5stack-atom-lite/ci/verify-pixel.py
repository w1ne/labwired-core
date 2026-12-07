#!/usr/bin/env python3
"""Check one decoded WS2812/SK6812 pixel in a smoke result.json.

Used by the M5Stack ATOM Lite (SK6812, G27) and AtomS3U (WS2812, G35) smokes.

positive: exactly one lit pixel with wire bytes GRB = 34 12 56.
negative: no lit pixel (the LED input is not wired to the RMT pad).
"""

import json
import sys
from pathlib import Path

EXPECTED_GRB = [0x34, 0x12, 0x56]


def neopixel_artifacts(result):
    inspection = result.get("inspect", {})
    for group in ("peripherals", "devices"):
        for item in inspection.get(group, []):
            for artifact in item.get("artifacts", []):
                device_type = artifact.get("device_type") or item.get("device_type")
                if artifact.get("kind") == "framebuffer" and device_type == "neopixel":
                    yield artifact


def frames(artifact):
    if artifact.get("bytes") is not None:
        yield artifact["bytes"]
    for frame in artifact.get("meta", {}).get("frames_seen", []):
        yield frame.get("bytes")


if len(sys.argv) != 3 or sys.argv[1] not in ("positive", "negative"):
    raise SystemExit(f"usage: {sys.argv[0]} positive|negative RESULT.json")

mode, path = sys.argv[1], Path(sys.argv[2])
artifacts = list(neopixel_artifacts(json.loads(path.read_text(encoding="utf-8"))))
if not artifacts:
    raise SystemExit(f"no neopixel framebuffer artifact in {path}")
lit = sum(a.get("meta", {}).get("lit_pixels", 0) for a in artifacts)

if mode == "positive":
    for artifact in artifacts:
        meta = artifact.get("meta", {})
        if (
            meta.get("format") == "ws2812_grb"
            and meta.get("pixels_decoded") == 1
            and meta.get("lit_pixels") == 1
            and EXPECTED_GRB in frames(artifact)
        ):
            print("decoded one pixel (wire bytes GRB=34 12 56)")
            raise SystemExit(0)
    raise SystemExit(f"no one-pixel GRB=34 12 56 artifact in {path}")

if lit != 0:
    raise SystemExit(f"negative control lit {lit} pixel(s) in {path}")
print("negative control: moved LED input decoded no lit pixel")
