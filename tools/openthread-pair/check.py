# SPDX-License-Identifier: MIT
"""OpenThread simulation on two isolated loopback ports with a Core radio pipe."""
import os
import select
import socket
import subprocess
import sys
import threading
import time
from contextlib import ExitStack

import pexpect

GROUP = "224.0.0.116"
LOCAL = "127.0.0.1"
BASE = (17000, 17100)


def sockets(stack, port, peer_port):
    rx = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
    rx.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    rx.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
    rx.bind((GROUP, port))
    membership = socket.inet_aton(GROUP) + socket.inet_aton(LOCAL)
    rx.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, membership)
    tx = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
    tx.bind((LOCAL, peer_port))
    tx.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(LOCAL))
    return rx, tx


def command(node, text):
    try:
        node.sendline(text)
        node.expect_exact(text + "\r\n")
        node.expect_exact("Done")
    except (pexpect.EOF, pexpect.TIMEOUT):
        # Never dump CLI buffers containing the generated network dataset.
        raise RuntimeError(f"OpenThread command failed: {text.split()[0]}") from None
    return node.before.strip()


def wait_for(node, role):
    for _ in range(30):
        if command(node, "state") == role:
            print(role, flush=True)
            return
        time.sleep(0.5)
    raise RuntimeError(f"did not reach {role}")


def check(cli, binary, offset):
    # OpenThread's default simulation port stride is 33 nodes + 1.
    ports = [base + 34 * offset for base in BASE]
    with ExitStack() as stack:
        pairs = [sockets(stack, ports[i], ports[1 - i] + i + 1) for i in range(2)]
        inputs = [rx for rx, _ in pairs]
        pipe = stack.enter_context(subprocess.Popen(
            [binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE))
        corrupt = threading.Event()
        stop = threading.Event()
        counts = [0, 0, 0]

        def route():
            while not stop.is_set():
                for rx in select.select(inputs, [], [], 0.1)[0]:
                    data, src = rx.recvfrom(1024)
                    i = inputs.index(rx)
                    if src != (LOCAL, ports[i] + i + 1):
                        continue  # Ignore frames reinjected by this bridge.
                    bad = corrupt.is_set()
                    if bad:
                        data = data[:-1] + bytes([data[-1] ^ 1])
                    pipe.stdin.write(bytes([i, data[0], len(data) - 1]) + data[1:])
                    pipe.stdin.flush()
                    size = pipe.stdout.read(1)[0]
                    if bad:
                        assert size == 0
                        counts[2] += 1
                    else:
                        frame = pipe.stdout.read(size)
                        assert frame == data[1:]
                        pairs[i][1].sendto(data[:1] + frame, (GROUP, ports[1 - i]))
                        counts[i] += 1

        worker = threading.Thread(target=route, daemon=True)
        worker.start()
        stack.callback(worker.join, timeout=2)
        stack.callback(stop.set)
        nodes = []
        for i, base in enumerate(BASE):
            env = dict(os.environ, PORT_BASE=str(base), PORT_OFFSET=str(offset))
            node = pexpect.spawn(cli, [str(i + 1)], env=env, encoding="utf8",
                                 echo=False, timeout=6)
            stack.callback(node.close, force=True)
            node.expect_exact("> ")
            nodes.append(node)
            if i == 0:
                command(node, "dataset init new")
                command(node, "dataset channel 15")
                command(node, "dataset commit active")
                dataset = command(node, "dataset active -x")
            else:
                command(node, "dataset set active " + dataset)
                command(node, "mode rn")
            command(node, "ifconfig up")
            command(node, "thread start")
            wait_for(node, ("leader", "child")[i])

        leader, child = nodes
        ping = "ping " + command(leader, "ipaddr mleid") + " 8 1 1 3 1"
        assert "1 packets received" in command(child, ping)
        corrupt.set()
        assert "0 packets received" in command(child, ping)
        corrupt.clear()
        command(child, "thread stop")
        wait_for(child, "disabled")
        command(child, "thread start")
        wait_for(child, "child")
        assert "1 packets received" in command(child, ping)
        assert worker.is_alive() and all(counts)
        print("PASS leader TX, child TX, rejected", counts)


if __name__ == "__main__":
    if not __debug__ or len(sys.argv) != 4 or not 1 <= int(sys.argv[3]) <= 1000:
        sys.exit("python3 check.py OT_CLI_FTD RADIO_PIPE UNUSED_OFFSET_1_TO_1000")
    check(sys.argv[1], sys.argv[2], int(sys.argv[3]))
