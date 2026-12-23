#!/usr/bin/env python3
"""`imbo update` on a slow line and on one that stalls: slow gets there,
stalled is given up and changes nothing.

    python3 crates/scripts/update-tests.py <RUN-ID>

The release page is played by this script on two free ports, and the program
updated is a copy in a home folder of its own that nobody has signed in on, so
no server is needed. The new version is a script padded to the size of a real
package. Writes its lines to docs/test-runs/<run>-update.txt; exits 1 when any
step failed. Both at once, about two and a half minutes: a stalled download is
tried four times.
"""

import concurrent.futures
import hashlib
import http.server
import io
import os
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
IMBO = os.path.realpath(os.path.join(HERE, "..", "target", "debug", "imbo"))
RUN = sys.argv[1] if len(sys.argv) > 1 else "update"
OUT = os.path.join(HERE, "..", "..", "docs", "test-runs", f"{RUN}-update.txt")
SIZE, SPEED = 8_700_000, 200_000
LINES = []


def ok(what, good, detail=""):
    LINES.append(f"{'PASS' if good else 'FAIL'} {what} {detail}".rstrip())
    print(LINES[-1], flush=True)


def release():
    """What the release page holds: the package, its checksum and the version."""
    chip = {"arm64": "aarch64", "aarch64": "aarch64", "x86_64": "x86_64"}[platform.machine()]
    pkg = f"imbo-{'macos' if sys.platform == 'darwin' else 'linux'}-{chip}.tar.gz"
    new = b"#!/bin/sh\necho imbo 99.0.0\nexit 0\n" + os.urandom(SIZE)
    packed = io.BytesIO()
    with tarfile.open(fileobj=packed, mode="w:gz") as tar:
        info = tarfile.TarInfo("imbo")
        info.size, info.mode = len(new), 0o755
        tar.addfile(info, io.BytesIO(new))
    packed = packed.getvalue()
    sums = f"{hashlib.sha256(packed).hexdigest()}  {pkg}\n".encode()
    return pkg, {f"/{pkg}": packed, "/checksums.txt": sums, "/version": b"99.0.0\n"}


def page(files, pkg, stalls):
    """Serves the package at SPEED, or half of it and then nothing."""
    asked = []

    class Page(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            body = files[self.path]
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            if self.path != f"/{pkg}":
                return self.wfile.write(body)
            asked.append(time.time())
            try:
                if stalls:
                    self.wfile.write(body[:len(body) // 2])
                    self.wfile.flush()
                    self.connection.recv(1)  # returns once the other side hangs up
                    return
                for at in range(0, len(body), SPEED // 10):
                    self.wfile.write(body[at:at + SPEED // 10])
                    time.sleep(0.1)
            except OSError:
                pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{server.server_port}", asked


def update(base):
    """Runs `imbo update` in a new home; what it said and what is there after."""
    home = tempfile.mkdtemp(prefix="iu", dir="/tmp")
    try:
        me = os.path.join(home, "imbo")
        shutil.copy(IMBO, me)
        env = {"HOME": home, "TMPDIR": home, "PATH": "/usr/bin:/bin", "IMBO_DOWNLOAD_BASE": base}
        t = time.time()
        r = subprocess.run([me, "update"], env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True)
        took = time.time() - t
        now = subprocess.run([me, "--version"], env=env, capture_output=True, text=True).stdout.strip()
        left = [f for f in os.listdir(home) if "update" in f]
        return r.returncode, r.stdout + r.stderr, took, now, left
    finally:
        shutil.rmtree(home, ignore_errors=True)


def slow(files, pkg):
    base, asked = page(files, pkg, stalls=False)
    code, said, took, now, left = update(base)
    ok("slow: updated, though it took more than 30 seconds", code == 0 and took > 30 and "Updated imbo" in said and now == "imbo 99.0.0",
       f"{took:.0f}s, {now}" if code == 0 else said)
    ok("slow: in one go", len(asked) == 1, len(asked))
    ok("slow: nothing left behind", not left, left or "")


def stalled(files, pkg):
    base, asked = page(files, pkg, stalls=True)
    was = subprocess.run([IMBO, "--version"], capture_output=True, text=True).stdout.strip()
    code, said, took, now, left = update(base)
    ok("stalled: given up and tried again, four times in all", len(asked) == 4 and all(29 < b - a < 40 for a, b in zip(asked, asked[1:])),
       f"{took:.0f}s")
    ok("stalled: says so, and nothing was changed", code == 1 and "Couldn't update" in said and "Nothing was changed" in said and now == was, said.strip().splitlines()[-1])
    ok("stalled: nothing left behind", not left, left or "")


def main():
    pkg, files = release()
    with concurrent.futures.ThreadPoolExecutor() as at_once:
        for case in [at_once.submit(f, files, pkg) for f in (slow, stalled)]:
            case.result()
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w") as f:
        f.write("\n".join(LINES) + "\n")
    sys.exit(any(line.startswith("FAIL") for line in LINES))


main()
