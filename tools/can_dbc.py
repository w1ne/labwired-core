#!/usr/bin/env python3
"""Stream LabWired CAN recordings through a DBC. Requires cantools."""
# SPDX-License-Identifier: MIT
import argparse
import json
import re
import sys

import cantools


CANDUMP = re.compile(r"\((\d+(?:\.\d+)?)\)\s+(\S+)\s+([0-9a-fA-F]{3,8})#(.*)")


def frame_from_log(line):
    match = CANDUMP.fullmatch(line)
    if not match:
        raise ValueError("invalid candump record")
    stamp, iface, ident, data = match.groups()
    fd = data.startswith("#")
    flags = int(data[1:2], 16) if fd else 0
    return dict(timestamp=stamp, interface=iface, id=int(ident, 16),
                ext=len(ident) > 3, fd=fd, brs=bool(flags & 1),
                rtr=data.startswith("R"), data=data[2:] if fd else data)


class Decoder:
    def __init__(self, path):
        db = cantools.database.load_file(path, database_format="dbc")
        self.messages = {}
        for msg in db.messages:
            key = (msg.frame_id, msg.is_extended_frame)
            if key in self.messages:
                raise ValueError(f"duplicate DBC identifier {key}")
            self.messages[key] = (msg, {s.name: s.unit for s in msg.signals})

    def decode(self, frame):
        if frame.get("rtr"):
            raise ValueError("remote request has no signal payload")
        ident, extended = frame["id"], frame.get("ext", False)
        if type(ident) is not int or type(extended) is not bool:
            raise ValueError("expected integer id and boolean ext")
        entry = self.messages.get((ident, extended))
        if entry is None:
            raise ValueError(f"unknown DBC id {ident:#x} ext={extended}")
        msg, units = entry
        data = bytes.fromhex(frame["data"])
        if len(data) != msg.length:
            raise ValueError(f"expected {msg.length} bytes, got {len(data)}")
        values = msg.decode(data, decode_choices=False, allow_truncated=False)
        return dict(message=msg.name, signals=values,
                    units={name: units[name] for name in values if units[name]})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dbc")
    parser.add_argument("source", nargs="?", type=argparse.FileType("r"), default=sys.stdin)
    parser.add_argument("--format", choices=["jsonl", "candump", "uart"], default="jsonl")
    args = parser.parse_intermixed_args()
    decoder = Decoder(args.dbc)
    failed = False
    count = 0
    for n, line in enumerate(args.source, 1):
        line = line.strip()
        if not line:
            continue
        try:
            if args.format == "uart":
                if not line.startswith("CAN_TX "):
                    continue
                ident, data = line[7:].split(":", 1)
                frame = dict(id=int(ident, 16), ext=False, dir="tx", data=data.strip())
            elif args.format == "candump":
                frame = frame_from_log(line)
            else:
                frame = json.loads(line)
                if not isinstance(frame, dict):
                    raise ValueError("expected a JSON object")
                if "labwired_can_recording" in frame:
                    if frame["labwired_can_recording"] != 1:
                        raise ValueError("unsupported recording version")
                    print(line)
                    continue
            result = decoder.decode(frame)
            print(json.dumps({"frame": frame, **result}, allow_nan=False))
            count += 1
        except (ValueError, KeyError, TypeError, cantools.database.errors.DecodeError) as exc:
            print(json.dumps(dict(line=n, raw=line, error=str(exc))))
            failed = True
    if not count:
        print("No frames decoded", file=sys.stderr)
    return int(failed or not count)


if __name__ == "__main__":
    sys.exit(main())
