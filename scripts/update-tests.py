#!/usr/bin/env python3
"""`imbo update` where it can't go well: a slow line gets there (TC-UPDATE-001);
a line that stalls, one that breaks off half-way, another checksum, a full
disk and a folder that isn't ours to write in are given up, and the program
there still runs; a full folder for temporary files is no matter
(TC-UPDATE-001 and TC-UPDATE-005).

    python3 crates/scripts/update-tests.py <RUN-ID> [slow stalled cut wrong …]

The release page is played by this script on free ports, and the program
updated is a copy in a home folder of its own that nobody has signed in on, so
no server is needed; IMBO names another program than the one built here. The
new version is a script padded to the size of a real package. The full disks
are small ones of their own: in a namespace on Linux, a disk image on macOS.
Writes its lines to docs/test-runs/<run>-update.txt; exits 1 when any step
failed. All at once, about two and a half minutes: a stalled download is tried
four times.
"""

import concurrent.futures
import contextlib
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
IMBO = os.environ.get("IMBO") or os.path.realpath(os.path.join(HERE, "..", "target", "debug", "imbo"))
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


def page(files, pkg, stalls=False, cut=False, speed=None):
    """Serves the package, at `speed` if given; half of it and then nothing
    when it `stalls`, half of it and hangs up when it is `cut`. It
    always gives it from the start; when it was asked for that."""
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
            if "Range" not in self.headers:  # or curl finds out it can't go on from there
                asked.append(time.time())
            try:
                if stalls or cut:
                    self.wfile.write(body[:len(body) // 2])
                    self.wfile.flush()
                    if stalls:
                        self.connection.recv(1)  # returns once the other side hangs up
                    self.close_connection = True
                    return
                step = speed // 10 if speed else len(body)
                for at in range(0, len(body), step):
                    self.wfile.write(body[at:at + step])
                    if speed:
                        time.sleep(0.1)
            except OSError:
                pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{server.server_port}", asked


@contextlib.contextmanager
def small(at, size):
    """A disk of `size` bytes at `at`, on Linux one nothing runs from unless
    the program goes there; what a command goes behind to see it."""
    if sys.platform != "darwin":
        yield ["unshare", "-rm", "sh", "-c", f'mount -t tmpfs -o size={size}{"" if at.endswith("bin") else ",noexec"} none {at} && exec "$@"', "sh"]
        return
    image = f"{at}.dmg"
    subprocess.run(["hdiutil", "create", "-size", f"{size // 512}b", "-fs", "HFS+", "-volname", "small", image], check=True, capture_output=True)
    subprocess.run(["hdiutil", "attach", image, "-nobrowse", "-mountpoint", at], check=True, capture_output=True)
    try:
        yield []
    finally:
        subprocess.run(["hdiutil", "detach", at, "-force"], capture_output=True)
        os.remove(image)


# Puts the program in place, updates it, and tells what is there after.
STEPS = """cp "$0" "$BIN/imbo"; cd "$HOME"
: > "$BIN/.imbo-update-1"  # as an update before this one left it
[ -z "$SHUT" ] || { rm "$BIN/.imbo-update-1"; chmod 555 "$BIN"; }
"$BIN/imbo" update </dev/null 2>&1; echo "exit $?"
chmod 755 "$BIN"; "$BIN/imbo" --version; ls -A "$BIN" "$TMP" | grep -i update"""


def update(base, full=None, shut=False):
    """Runs `imbo update` in a new home; what it said and what is there after.
    `full` is the folder on a small disk, "bin" or "tmp", and `shut` takes away
    the right to write where the program is."""
    home = tempfile.mkdtemp(prefix="iu", dir="/tmp")
    try:
        env = {"HOME": home, "BIN": f"{home}/bin", "TMP": f"{home}/tmp", "TMPDIR": f"{home}/tmp", "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "IMBO_DOWNLOAD_BASE": base, "SHUT": "yes" if shut else ""}
        for d in ("bin", "tmp"):
            os.makedirs(f"{home}/{d}")
        # Room for the program there is and half of another.
        size = (os.path.getsize(IMBO) + SIZE // 2 if full == "bin" else SIZE // 2) // 4096 * 4096
        t = time.time()
        with small(f"{home}/{full}", size) if full else contextlib.nullcontext([]) as behind:
            r = subprocess.run([*behind, "sh", "-c", STEPS, IMBO], env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True)
        took = time.time() - t
        said, after = r.stdout.split("exit ", 1)
        code, now, *left = after.split("\n")
        return int(code), said.strip(), took, now, [x for x in left if x]
    finally:
        shutil.rmtree(home, ignore_errors=True)


def slow(files, pkg):
    base, asked = page(files, pkg, speed=SPEED)
    code, said, took, now, left = update(base)
    ok("slow: updated, though it took more than 30 seconds", code == 0 and took > 30 and "Updated imbo" in said and now == "imbo 99.0.0",
       f"{took:.0f}s, {now}" if code == 0 else said)
    ok("slow: in one go", len(asked) == 1, len(asked))
    ok("slow: nothing left behind", not left, left or "")


def stalled(files, pkg):
    base, asked = page(files, pkg, stalls=True)
    was = subprocess.run([IMBO, "--version"], capture_output=True, text=True).stdout.strip()
    code, said, took, now, left = update(base)
    apart = [round(b - a) for a, b in zip(asked, asked[1:])]
    ok("stalled: given up and tried again, four times in all", len(apart) == 3 and all(29 < x < 55 for x in apart), f"{took:.0f}s, {apart} apart")
    ok("stalled: says so, and nothing was changed", code == 1 and "Couldn't update" in said and "Nothing was changed" in said and now == was, said.strip().splitlines()[-1])
    ok("stalled: nothing left behind", not left, left or "")


def stays(name, words, base, asked, tries, **how):
    """Given up after `tries` downloads: says `words`, and nothing was changed."""
    was = subprocess.run([IMBO, "--version"], capture_output=True, text=True).stdout.strip()
    code, said, took, now, left = update(base, **how)
    last = said.splitlines()[-1] if said else ""
    ok(f"{name}: says why, and that nothing was changed", code == 1 and last.startswith("✗ Couldn't update: ") and last.endswith("Nothing was changed.") and all(w in last for w in words), said)
    ok(f"{name}: the program there still runs", now == was, now)
    ok(f"{name}: downloaded {tries} times", len(asked) == tries, len(asked))
    ok(f"{name}: nothing left behind", not left, left or "")


def cut(files, pkg):
    stays("cut", [pkg], *page(files, pkg, cut=True), 4)


def wrong(files, pkg):
    sums = files["/checksums.txt"]
    stays("wrong", ["checksum mismatch", pkg], *page(files | {"/checksums.txt": sums[::-1][-64:] + sums[64:]}, pkg), 2)


def full_tmp(files, pkg):
    base, asked = page(files, pkg)
    code, said, took, now, left = update(base, full="tmp")
    ok("full_tmp: updated, though the folder for temporary files is full", code == 0 and "Updated imbo" in said and now == "imbo 99.0.0", said)
    ok("full_tmp: in one go", len(asked) == 1, len(asked))
    ok("full_tmp: nothing left behind", not left, left or "")


def full_bin(files, pkg):
    stays("full_bin", ["No space left on device", "~/bin"], *page(files, pkg), 1, full="bin")


def shut(files, pkg):
    stays("shut", ["Permission denied", "~/bin"], *page(files, pkg), 0, shut=True)


CASES = {f.__name__: f for f in (slow, stalled, cut, wrong, full_tmp, full_bin, shut)}


def main():
    pkg, files = release()
    with concurrent.futures.ThreadPoolExecutor() as at_once:
        for case in [at_once.submit(CASES[c], files, pkg) for c in sys.argv[2:] or CASES]:
            case.result()
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w") as f:
        f.write("\n".join(LINES) + "\n")
    sys.exit(any(line.startswith("FAIL") for line in LINES))


main()
