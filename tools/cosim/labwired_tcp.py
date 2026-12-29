#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Relay bounded external-process JSONL to a model on a local forwarded port."""
import argparse
import select
import socket
import sys

LIMIT = 65536


def exchange(peer, request):
    if not request.endswith(b"\n") or len(request) > LIMIT:
        raise ValueError("invalid co-sim request frame")
    if select.select([peer], [], [], 0)[0]:
        raise ValueError("closed or unsolicited co-sim stream")
    peer.sendall(request)
    reply = bytearray()
    while len(reply) < LIMIT:
        chunk = peer.recv(min(4096, LIMIT - len(reply)))
        if not chunk:
            raise EOFError("truncated co-sim response")
        reply.extend(chunk)
        if b"\n" in chunk:
            if chunk.index(b"\n") != len(chunk) - 1:
                raise ValueError("unexpected data after co-sim response")
            return reply
    raise ValueError("oversized co-sim response")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port", type=int)
    port = parser.parse_args().port
    if not 1 <= port <= 65535:
        parser.error("port must be in 1..65535")
    with socket.create_connection(("127.0.0.1", port), timeout=2) as peer:
        peer.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        while request := sys.stdin.buffer.readline(LIMIT + 1):
            sys.stdout.buffer.write(exchange(peer, request))
            sys.stdout.buffer.flush()


if __name__ == "__main__":
    try:
        main()
    except (OSError, EOFError, ValueError) as error:
        sys.exit(str(error))
