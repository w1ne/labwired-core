# SPDX-License-Identifier: MIT
"""Drive the firmware over localhost USB/IP without a kernel attachment."""
import socket
import struct
import sys

address = ("127.0.0.1", int(sys.argv[1]) if len(sys.argv) > 1 else 3240)
bus = b"1-1".ljust(32, b"\0")
with socket.create_connection(address, timeout=10) as sock:
    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    stream = sock.makefile("rb")
    sock.sendall(struct.pack("!HHI", 0x111, 0x8003, 0) + bus)
    assert struct.unpack("!HHI", stream.read(8)) == (0x111, 3, 0)
    device = stream.read(312)
    assert device[256:288] == bus and device[300:304] == bytes.fromhex("1201 0476")

    def submit(seq, ep, length, setup="", out=b"", status=0):
        incoming = int(length > 0 and not out)
        packet = struct.pack("!10I8s", 1, seq, 0x10001, incoming, ep,
                             0, length, 0, 0xFFFFFFFF, 0, bytes.fromhex(setup))
        sock.sendall(packet + out)
        reply = struct.unpack("!5Ii6I", stream.read(48))
        assert reply[:6] == (3, seq, 0, 0, 0, status), reply
        assert reply[6] <= length and (incoming or reply[6] == len(out)), reply
        return stream.read(reply[6]) if incoming else b""

    submit(1, 0, 8, "80 06 00 03 00 00 08 00", status=-32)  # STALL
    assert len(submit(2, 0, 100, "80 06 00 02 00 00 64 00")) == 100
    assert submit(3, 0, 64, "81 06 00 22 02 00 40 00").endswith(b"\xc0")
    submit(4, 0, 7, "21 20 00 00 00 00 07 00", bytes.fromhex("00 c2 01 00 00 00 08"))
    submit(5, 0, 0, "21 22 03 00 00 00 00 00")
    payload = b"\x00\xfeUSB"
    submit(6, 1, len(payload), out=payload)
    assert submit(7, 1, 64) == payload
    assert submit(8, 3, 4) == bytes([1, 2, 3, 4])
    print("USB/IP control, STALL recovery, CDC echo and HID passed")
