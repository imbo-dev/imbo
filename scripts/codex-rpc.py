#!/usr/bin/env python3
"""Call a Codex app-server through its control socket and print each response.

usage: codex-rpc.py [--hold] <CODEX_HOME> <method> '<json params>' [<method> '<json params>']...

Connects to <CODEX_HOME>/app-server-control/app-server-control.sock (WebSocket
over a Unix socket, the way the daemon does), sends initialize, then each call
in order, and prints one JSON response per line. With --hold it then stays
connected until killed, like an open Codex terminal: the app-server unloads a
thread about a minute after its last client leaves. Used by TC-779 to start and
read threads on an app-server that isn't signed in.
"""
import base64
import json
import os
import socket
import struct
import sys


def connect(home):
    s = socket.socket(socket.AF_UNIX)
    s.connect(os.path.join(home, "app-server-control", "app-server-control.sock"))
    key = base64.b64encode(os.urandom(16)).decode()
    s.sendall(
        (
            "GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\n"
            f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        ).encode()
    )
    head = b""
    while b"\r\n\r\n" not in head:
        head += recv_exact(s, 1)
    if b" 101 " not in head.split(b"\r\n")[0]:
        sys.exit("handshake failed: " + head.decode(errors="replace"))
    return s


def recv_exact(s, n):
    buf = b""
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            sys.exit("app-server closed the connection")
        buf += chunk
    return buf


def send(s, obj):
    data = json.dumps(obj).encode()
    n = len(data)
    if n < 126:
        head = bytes([0x81, 0x80 | n])
    elif n < 65536:
        head = bytes([0x81, 0x80 | 126]) + struct.pack(">H", n)
    else:
        head = bytes([0x81, 0x80 | 127]) + struct.pack(">Q", n)
    mask = os.urandom(4)
    s.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))


def recv(s):
    """The next text frame, as JSON."""
    while True:
        b1, b2 = recv_exact(s, 2)
        n = b2 & 0x7F
        if n == 126:
            n = struct.unpack(">H", recv_exact(s, 2))[0]
        elif n == 127:
            n = struct.unpack(">Q", recv_exact(s, 8))[0]
        payload = recv_exact(s, n)
        if b1 & 0x0F == 1:
            return json.loads(payload)


def call(s, id, method, params):
    send(s, {"id": id, "method": method, "params": params})
    while True:
        m = recv(s)
        if m.get("id") == id:
            return m


def main():
    args = sys.argv[1:]
    hold = args[:1] == ["--hold"]
    if hold:
        args = args[1:]
    if len(args) < 3 or len(args) % 2 == 0:
        sys.exit(__doc__)
    home, calls = args[0], args[1:]
    s = connect(home)
    call(s, 0, "initialize", {"clientInfo": {"name": "codex-rpc", "version": "0"}})
    send(s, {"method": "initialized"})
    for i in range(0, len(calls), 2):
        r = call(s, i // 2 + 1, calls[i], json.loads(calls[i + 1]))
        print(json.dumps(r, ensure_ascii=False), flush=True)
    while hold:
        recv(s)


if __name__ == "__main__":
    main()
