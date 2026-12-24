#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""The program inside the desktop App: it takes over from a released command
line, is opened again and again, outlives a move of the App, stops once the
App is deleted, and leaves alone a command line that was there first.

    . crates/scripts/local-env.sh
    OLD_IMBO=<imbo 0.2.36> crates/scripts/bundle-tests.py <RUN-ID> [case ...]

macOS only. Every case has a computer of its own: a home folder, an account
and a launchd agent named after its folder, all gone at the end; the checkout
can't be in Documents, Desktop or Downloads, where launchd isn't let start the
daemon from. The App is a folder with $IMBO in it. Cases run at the same time.
Prints PASS or FAIL for every step and writes them to
docs/test-runs/<run>-bundle.txt; exits 1 when any step failed. Under a minute.
"""

import concurrent.futures
import hashlib
import http.client
import importlib.util
import json
import os
import plistlib
import shutil
import socket
import subprocess
import sys
import threading
import time
import uuid

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("parity", os.path.join(HERE, "parity-tests.py"))
P = importlib.util.module_from_spec(spec)
spec.loader.exec_module(P)
L, IMBO, OLD = os.path.realpath(P.L), os.environ["IMBO"], os.environ["OLD_IMBO"]
VERSION = subprocess.run([IMBO, "--version"], capture_output=True, text=True).stdout.split()[1]
NEXT = VERSION[:-1] + "9"
ENV = os.path.join(HERE, "local-env.sh")
A = {}


def until(what, wait=20):
    """The first true answer of `what`, or its last one."""
    end = time.time() + wait
    while True:
        try:
            got = what()
        except (OSError, KeyError, ValueError):
            got = None
        if got or time.time() > end:
            return got
        time.sleep(0.1)


class Mac:
    """A computer with the App on it."""

    def __init__(self, name, fault=None):
        self.name, self.steps = name, []
        self.imbo, self.user, self.apps = f"{L}/pc/{name}", f"{L}/{name}-user", f"{L}/{name}-apps"
        self.usual, self.app = f"{self.user}/.local/bin/imbo", f"{self.apps}/Imbo.app"
        self.label = "dev.imbo.daemon." + hashlib.sha256(self.imbo.encode()).hexdigest()[:8]
        self.plist = f"{self.user}/Library/LaunchAgents/{self.label}.plist"
        self.service = f"gui/{os.getuid()}/{self.label}"
        for d in (f"{self.user}/bin", f"{self.user}/.local/bin", self.apps, f"{self.imbo}/state"):
            os.makedirs(d, exist_ok=True)
        base = {"HOME": self.user, "IMBO_HOME": self.imbo, "SHELL": "/bin/zsh", "IMBO_BIN_DIR": f"{self.user}/.local/bin"}
        base |= {"IMBO_FAULT_INJECT": fault} if fault else {}
        # What this person's terminal has, and all an App opened in the Finder gets.
        self.terminal = base | {"PATH": f"{self.user}/bin:{self.user}/.local/bin:/usr/bin:/bin", "CLAUDE_CONFIG_DIR": f"{self.user}/cc"}
        self.finder = base | {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin"}
        open(f"{self.user}/.zshrc", "w").write(f"export PATH={self.user}/bin:$PATH CLAUDE_CONFIG_DIR={self.user}/cc\necho hello\n")
        open(f"{self.user}/bin/cursor-agent", "w").write("#!/bin/sh\necho 2026.12.01\n")
        os.chmod(f"{self.user}/bin/cursor-agent", 0o755)
        open(f"{self.imbo}/state/tools", "w").write("cursor\n")
        self.phone = P.app_token(f"{name}@imbo.test")
        P.call("PUT", f"/v1/contacts/{A['bob']}/share", {"share": "all"}, bearer=self.phone)
        self.tools = []

    def ok(self, what, good, detail=""):
        self.steps.append((what, bool(good), str(detail)[:600]))

    def put_app(self, program=IMBO, at=None, id="dev.imbo.desktop.test"):
        at = at or self.app
        os.makedirs(f"{at}/Contents/MacOS", exist_ok=True)
        put(program, f"{at}/Contents/MacOS/imbo")
        plistlib.dump({"CFBundleIdentifier": id}, open(f"{at}/Contents/Info.plist", "wb"))

    def run(self, env, *cmd):
        t = time.time()
        r = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=60)
        return r.returncode, r.stdout, P.ANSI.sub("", r.stderr).strip(), round(time.time() - t, 1)

    def open_app(self, at=None):
        """What the App runs each time it opens."""
        r = self.run(self.finder, f"{at or self.app}/Contents/MacOS/imbo", "start")
        return (json.loads(r[1]) if r[0] == 0 else None), r

    def ask(self, **op):
        with socket.socket(socket.AF_UNIX) as c:
            c.settimeout(5)
            c.connect(f"{self.imbo}/daemon.sock")
            c.sendall(json.dumps(op).encode() + b"\n")
            return json.loads(c.makefile().readline())["body"]

    def status(self, wait=10):
        return until(lambda: (lambda s: s["connected"] and s)(self.ask(op="status")), wait)

    def daemons(self):
        out = subprocess.run(["ps", "-axwwE", "-o", "pid=,command="], capture_output=True, text=True, errors="replace").stdout
        return [int(l.split()[0]) for l in out.splitlines() if "imbo daemon " in l and f"IMBO_HOME={self.imbo}" in l.split()]

    def loaded(self):
        return subprocess.run(["launchctl", "print", self.service], capture_output=True).returncode == 0

    def registered(self):
        p = plistlib.load(open(self.plist, "rb"))
        return p["ProgramArguments"][0], p["EnvironmentVariables"]

    def note(self):
        try:
            return json.load(open(f"{self.imbo}/state/app.json"))
        except FileNotFoundError:
            return None

    def cursor(self):
        """The program Cursor's config runs for Imbo."""
        try:
            return json.load(open(f"{self.user}/.cursor/mcp.json"))["mcpServers"]["imbo"]["command"]
        except (OSError, KeyError):
            return None

    def online(self):
        """This computer, as the phone lists it."""
        c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
        c.request("GET", "/v1/devices", headers={"authorization": f"Bearer {self.phone}", "imbo-api": "2"})
        r = json.load(c.getresponse())
        c.close()
        return [d["online"] for d in r["devices"]]

    def session(self, program):
        s = Session(self, program)
        self.tools.append(s)
        return s

    def restart(self):
        subprocess.run(["launchctl", "kickstart", "-k", self.service], capture_output=True, timeout=30)

    def away(self):
        for s in self.tools:
            s.p.kill()
            if os.path.exists(s.at):
                os.remove(s.at)
        subprocess.run(["launchctl", "bootout", self.service], capture_output=True)


class Session:
    """An open Claude Code session: the tool process it starts, and the
    socket messages are put in through."""

    def __init__(self, mac, program):
        self.mac, self.id, self.n, self.got = mac, str(uuid.uuid4()), 0, []
        at = f"/tmp/ib-{self.id[:8]}"
        s = socket.socket(socket.AF_UNIX)
        s.bind(at)
        s.listen()
        self.at = at
        threading.Thread(target=self.listen, args=(s,), daemon=True).start()
        env = mac.terminal | {"CLAUDE_CODE_SESSION_ID": self.id, "CLAUDE_CODE_MESSAGING_SOCKET": at, "CLAUDE_CODE_MESSAGING_TOKEN": "t"}
        self.env = env
        self.p = subprocess.Popen([program, "mcp"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "claude-code", "version": "2"}})
        self.say({"method": "notifications/initialized"})

    def listen(self, s):
        while True:
            c, _ = s.accept()
            self.got += [m["message"]["content"] for m in map(json.loads, c.makefile()) if m.get("type") == "user"]

    def say(self, m):
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0"} | m) + "\n")
        self.p.stdin.flush()

    def rpc(self, method, params):
        self.n += 1
        self.say({"id": self.n, "method": method, "params": params})
        while True:
            r = json.loads(self.p.stdout.readline())
            if r.get("id") == self.n:
                return r["result"]

    def contacts(self):
        """Its agent calls one of Imbo's tools: did it work, what came, seconds."""
        t = time.time()
        r = self.rpc("tools/call", {"name": "contacts", "arguments": {}})
        return not r.get("isError"), r["content"][0]["text"], round(time.time() - t, 1)

    def here(self):
        return any(s["session_id"] == self.id and s["online"] for s in self.mac.ask(op="status")["sessions"])

    def write(self, text):
        return P.imbo("bob", "send", f"{self.mac.name}/{self.id[-6:]}", text)

    def times(self, text):
        return sum(text in m for m in self.got)


def put(program, at):
    """As an update does: the file is new, not written over."""
    shutil.copyfile(program, at + ".new")
    os.chmod(at + ".new", 0o755)
    os.rename(at + ".new", at)


def takeover(m):
    """A computer on 0.2.36, signed in, with a session open."""
    put(OLD, m.usual)
    m.run(m.terminal, m.usual, "setup", "--refresh")
    old, was, signed = m.status(), m.registered(), open(f"{m.imbo}/credentials").read()
    s = m.session(m.usual)
    until(s.here)
    sent = s.write("one before")
    m.ok("0.2.36 runs, with a session open", old["version"] == "0.2.36" and until(lambda: s.times("one before")) and m.cursor() == m.usual, (old["version"], sent, m.cursor()))
    os.remove(f"{m.user}/.cursor/mcp.json")

    m.put_app()
    subprocess.run(["xattr", "-w", "dev.imbo.test", "x", f"{m.app}/Contents/MacOS/imbo"], check=True)
    opening = subprocess.Popen([f"{m.app}/Contents/MacOS/imbo", "start"], env=m.finder, stdout=subprocess.PIPE, text=True)
    s.write("two meanwhile")
    said = json.loads(opening.communicate(timeout=30)[0])
    now = m.status()
    m.ok("opening the App puts its version in place, and says what was there", said == {"version": VERSION, "replaced": "0.2.36"} and now["version"] == VERSION, (said, now["version"]))
    m.ok("one daemon, run from the same path with the same environment", len(m.daemons()) == 1 and m.registered() == was and was[0] == m.usual, (m.daemons(), was, m.registered()))
    m.ok("still signed in", now["logged_in"] and now["account"]["name"] == m.name and open(f"{m.imbo}/credentials").read() == signed)
    m.ok("only the content of the program came along", not subprocess.run(["xattr", m.usual], capture_output=True, text=True).stdout.count("dev.imbo.test"))
    m.ok("the tools are connected again", until(lambda: m.cursor() == m.usual), m.cursor())
    m.ok("the open session is back", until(s.here), m.ask(op="status")["sessions"])
    s.write("three after")
    until(lambda: s.times("three after") and s.times("two meanwhile"))
    time.sleep(1)
    m.ok("every message arrived once", [s.times(w) for w in ("one before", "two meanwhile", "three after")] == [1, 1, 1], s.got)
    m.ok("its agent can use Imbo's tools", s.contacts()[0], s.contacts())
    pid = m.daemons()
    m.ok("opened again, nothing changes and nothing is said", m.open_app()[0] == {"version": VERSION, "replaced": None} and m.daemons() == pid, (pid, m.daemons()))
    m.ok("the command line was there first", m.note() is None, m.note())


def again(m):
    """A computer that never had Imbo; the App is opened, updated, opened."""
    m.put_app()
    said, r = m.open_app()
    now, (program, env) = m.status(), m.registered()
    m.ok("the App brings the program", said == {"version": VERSION, "replaced": None} and now["version"] == VERSION and program == m.usual, r)
    m.ok("the daemon finds what the person's terminal finds", f"{m.user}/bin" in env["PATH"].split(":") and env.get("CLAUDE_CONFIG_DIR") == f"{m.user}/cc", env)
    m.ok("where the App is, is noted", m.note() == {"app": m.app, "id": "dev.imbo.desktop.test"}, m.note())
    pid = m.daemons()
    with concurrent.futures.ThreadPoolExecutor() as pool:
        rs = [f.result() for f in [pool.submit(m.open_app) for _ in range(3)]]
    m.ok("opened three times at once: the same daemon goes on", all(x[0] for x in rs) and m.daemons() == pid and len(pid) == 1, (pid, m.daemons(), rs))
    took = m.open_app()[1][3]
    m.ok("which takes under half a second", took < 0.5, took)

    newer = f"{L}/{m.name}-next"
    data = open(IMBO, "rb").read()
    open(newer, "wb").write(data.replace(VERSION.encode(), NEXT.encode()))
    os.chmod(newer, 0o755)
    subprocess.run(["codesign", "-f", "-s", "-", newer], check=True, capture_output=True)
    m.put_app(newer)
    said, r = m.open_app()
    m.ok("a newer App brings its own version, without a word", said == {"version": NEXT, "replaced": None} and m.status()["version"] == NEXT and m.registered() == (program, env), r)
    pid = m.daemons()
    m.put_app()
    said, r = m.open_app()
    m.ok("an older App, or a command line updated meanwhile: the newer one stays", said and m.status()["version"] == NEXT and m.daemons() == pid, r)


def slow(m):
    """The person's shell takes six seconds to start."""
    rc = f"{m.user}/.zshrc"
    was = open(rc).read()
    open(rc, "w").write("sleep 6\n" + was)
    m.put_app()
    said, r = m.open_app()
    env = m.registered()[1]
    m.ok("the App waits for it, and the daemon finds what the terminal finds", said and f"{m.user}/bin" in env["PATH"].split(":") and env.get("CLAUDE_CONFIG_DIR") == f"{m.user}/cc", (r, env))


def moved(m):
    """The App goes somewhere else, and the computer starts anew."""
    m.put_app()
    m.open_app()
    m.status()
    s = m.session(m.usual)
    until(s.here)
    os.rename(m.app, f"{m.apps}/Imbo 2.app")
    pid = m.daemons()
    m.restart()
    m.ok("the daemon starts without the App", m.status() and until(lambda: m.daemons() != pid and len(m.daemons()) == 1), (pid, m.daemons()))
    s.write("after the move")
    m.ok("the open session gets its messages", until(lambda: s.times("after the move")), s.got)
    m.ok("its agent can use Imbo's tools", s.contacts()[0], s.contacts())
    m.open_app(f"{m.apps}/Imbo 2.app")
    m.ok("opened there, the new place is noted", m.note()["app"] == f"{m.apps}/Imbo 2.app", m.note())

    os.rename(m.usual, m.usual + ".away")
    m.restart()
    until(lambda: not m.daemons())
    r = s.contacts()
    m.ok("without the program, a tool says so instead of waiting for ever", not r[0] and r[2] < 12, r)
    os.rename(m.usual + ".away", m.usual)
    m.open_app(f"{m.apps}/Imbo 2.app")
    m.ok("and works again once it is back", m.status() and until(lambda: s.contacts()[0]), s.contacts())


def deleted(m):
    """The App that brought Imbo is deleted, and put back."""
    m.put_app()
    m.open_app()
    m.status()
    m.run(m.terminal, m.usual, "setup", "--reconnect")
    s = m.session(m.usual)
    until(s.here)
    signed, pid = open(f"{m.imbo}/credentials").read(), m.daemons()
    m.ok("before: running, a tool connected", pid and m.cursor() == m.usual and m.online() == [True], (pid, m.cursor(), m.online()))
    shutil.rmtree(m.app)
    gone = until(lambda: not m.daemons() and not m.loaded())
    m.ok("deleted: the daemon stops and nothing would start it", gone and not os.path.exists(m.plist), (m.daemons(), m.loaded()))
    m.ok("the tool no longer runs Imbo", m.cursor() is None and "imbo" not in open(f"{m.user}/.cursor/hooks.json").read(), m.cursor())
    m.ok("the phone shows the computer offline", until(lambda: m.online() == [False]), m.online())
    r = s.contacts()
    m.ok("a session still open is told why, at once", not r[0] and "App was deleted" in r[1] and r[2] < 2, r)
    r = subprocess.run([m.usual, "hook", "prompt"], env=s.env, input=json.dumps({"session_id": s.id, "prompt": "x"}), capture_output=True, text=True, timeout=20)
    m.ok("and its hooks stay quiet", (r.returncode, r.stdout, r.stderr) == (0, "", ""), (r.returncode, r.stdout, r.stderr))
    time.sleep(1)
    m.ok("neither brings the daemon back", not m.daemons(), m.daemons())
    m.ok("the sign-in and the program are still there", open(f"{m.imbo}/credentials").read() == signed and os.path.exists(m.usual))
    m.put_app()
    said, r = m.open_app()
    m.ok("the App is back: running and signed in", said and m.status()["account"]["name"] == m.name and m.online() == [True], r)
    m.ok("the tool is connected again", until(lambda: m.cursor() == m.usual), m.cursor())
    m.ok("the open session too", until(s.here) and s.contacts()[0])

    shutil.rmtree(m.app)
    until(lambda: not m.daemons() and not m.loaded())
    r = m.run(m.terminal, m.usual, "setup")
    m.ok("deleted again, setup in a terminal brings it back too", r[0] == 0 and m.status() and m.cursor() == m.usual, r)
    pid = m.daemons()
    time.sleep(4)
    m.ok("and from then on it is the person's own: it goes on without the App", m.note() is None and pid and m.daemons() == pid, (m.note(), pid, m.daemons()))


def first(m):
    """The command line was there before the App, which is then deleted."""
    put(IMBO, m.usual)
    m.run(m.terminal, m.usual, "setup", "--refresh")
    m.status()
    pid, was = m.daemons(), m.registered()
    m.put_app()
    said, r = m.open_app()
    m.ok("opening the App changes nothing", said == {"version": VERSION, "replaced": None} and m.daemons() == pid, r)
    shutil.rmtree(m.app)
    time.sleep(6)
    m.ok("nor does deleting it", m.daemons() == pid and m.registered() == was and m.cursor() == m.usual and m.online() == [True], (pid, m.daemons(), m.cursor()))


def places(m):
    """An App opened from a disk image, moved where only its identifier
    leads to it, and a command line it can't write to."""
    image = f"{m.apps}/AppTranslocation/1/d/Imbo.app"
    m.put_app(at=image, id="com.apple.TextEdit")
    m.open_app(image)
    m.status()
    pid = m.daemons()
    m.ok("not installed yet: its place isn't noted", m.note() == {"app": None, "id": "com.apple.TextEdit"}, m.note())
    shutil.rmtree(image)
    time.sleep(3)
    m.ok("so its going away doesn't count", m.daemons() == pid, m.daemons())
    m.put_app(id="com.apple.TextEdit")
    m.open_app()
    m.ok("installed: noted", m.note()["app"] == m.app, m.note())
    shutil.rmtree(m.app)
    found = until(lambda: m.note()["app"] != m.app and m.note()["app"], 5)
    m.ok("moved: found by its identifier", found and "TextEdit" in found and m.daemons() == pid, m.note())

    m.away()
    until(lambda: not m.daemons())
    shut = f"{m.user}/shut"
    os.makedirs(shut)
    os.rename(m.usual, f"{shut}/imbo")
    put(OLD, f"{shut}/imbo")
    os.chmod(shut, 0o555)
    m.run(m.terminal, f"{shut}/imbo", "setup", "--refresh")
    was = m.registered()[0]
    m.put_app()
    said, r = m.open_app()
    now = m.status()
    m.ok("a command line it can't write to: the usual place takes over", was == f"{shut}/imbo" and said and now["version"] == VERSION and m.registered()[0] == m.usual and len(m.daemons()) == 1, (was, r, m.registered()[0]))
    m.ok("and the tools run that one", until(lambda: m.cursor() == m.usual), m.cursor())
    os.chmod(shut, 0o755)


CASES = {takeover: None, again: None, slow: None, moved: None, deleted: "app-gone", first: "app-gone", places: "app-gone"}


def play(case, fault):
    m = Mac(case.__name__, fault)
    try:
        case(m)
    except Exception as e:  # the others have a computer of their own
        import traceback
        m.ok("cut short", False, f"{type(e).__name__}: {e} at line {traceback.extract_tb(e.__traceback__)[1].lineno}")
    finally:
        m.away()
    return m


def main():
    run = sys.argv[1] if len(sys.argv) > 1 else "local"
    cases = {c: f for c, f in CASES.items() if not sys.argv[2:] or c.__name__ in sys.argv[2:]}
    P.up("alice:bob")
    names = [c.__name__ for c in cases]
    seeded = subprocess.run([os.environ["S"], "dev", "seed", "--homes", f"{L}/pc", "--names", ",".join(["bob", *names]), "--contacts", ",".join(f"{n}:bob" for n in names)],
                            check=True, capture_output=True, text=True, env={**os.environ, "IMBO_DATA_DIR": f"{P.L}/server"})
    A.update({l.split("\t")[0]: int(l.split("\t")[1]) for l in seeded.stdout.splitlines() if "\t" in l})
    try:
        with concurrent.futures.ThreadPoolExecutor() as pool:
            for m in pool.map(lambda c: play(*c), cases.items()):
                for n, (what, good, detail) in enumerate(m.steps, 1):
                    P.check(f"BUNDLE-{m.name}", n, what, good, "" if good else detail)
    finally:
        subprocess.run(["sh", ENV, "down"], capture_output=True)
    root = os.path.dirname(HERE)
    out = next((d for d in (f"{root}/docs/test-runs", f"{root}/../docs/test-runs") if os.path.isdir(d)), None)
    if out:
        open(f"{out}/{run.lower()}-bundle.txt", "w").write("\n".join(P.OUT) + "\n")
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
