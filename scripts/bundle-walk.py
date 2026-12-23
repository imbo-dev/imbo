#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""Real Claude Code sessions stay open while the desktop App takes over from
a released command line, and while the App that brought Imbo is deleted and
put back.

    . crates/scripts/local-env.sh
    OLD_IMBO=<imbo 0.2.36> crates/scripts/bundle-walk.py

Two computers at once, each with a home folder and an account of its own, as
in bundle-tests.py. Claude Code is signed in with $KEEP_ANTHROPIC_BASE_URL and
$KEEP_ANTHROPIC_AUTH_TOKEN (local-env.sh clears the names without KEEP_), on
$CLAUDE_MODEL. Prints a line per check and what was said, deletes everything,
and exits 1 when a check failed. About a minute and a half, 6 short turns.
"""

import concurrent.futures
import fcntl
import glob
import importlib.util
import json
import os
import pty
import re
import shutil
import signal
import struct
import subprocess
import sys
import termios
import threading
import time
import uuid

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("bundle", os.path.join(HERE, "bundle-tests.py"))
B = importlib.util.module_from_spec(spec)
spec.loader.exec_module(B)
P, L, until = B.P, B.L, B.until
CLAUDE = os.path.realpath(shutil.which("claude"))


class Desk(B.Mac):
    """A computer whose person uses Claude Code."""

    def __init__(self, name, fault=None):
        super().__init__(name, fault)
        self.work, self.pid = f"{L}/{name}-work", None
        config = self.terminal["CLAUDE_CONFIG_DIR"]
        for d in (self.work, config):
            os.makedirs(d, exist_ok=True)
        os.symlink(CLAUDE, f"{self.user}/bin/claude")
        # DISABLE_AUTOUPDATER: without it Claude Code installs itself over the one in use.
        extra = {"DISABLE_AUTOUPDATER": "1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "TERM": "xterm-256color",
                 **{f"XDG_{n}_HOME": f"{self.user}/{n.lower()}" for n in ("CONFIG", "CACHE", "DATA", "STATE")}}
        self.terminal |= extra
        self.finder |= extra
        self.signed = {k: os.environ[f"KEEP_{k}"] for k in ("ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN")}
        json.dump({"hasCompletedOnboarding": True, "theme": "dark", "bypassPermissionsModeAccepted": True, "officialMarketplaceAutoInstallAttempted": True,
                   "officialMarketplaceAutoInstalled": True, "projects": {self.work: {"hasTrustDialogAccepted": True, "hasCompletedProjectOnboarding": True}}},
                  open(f"{config}/.claude.json", "w"))
        json.dump({"permissions": {"defaultMode": "bypassPermissions"}, "skipDangerousModePermissionPrompt": True, "disableRemoteControl": True,
                   "remoteControlAtStartup": False} | ({"model": os.environ["CLAUDE_MODEL"]} if os.environ.get("CLAUDE_MODEL") else {}),
                  open(f"{config}/settings.json", "w"))
        open(f"{self.imbo}/state/tools", "w").write("claude-code\n")

    def claude(self):
        """Open a session in a terminal and wait until its phone sees it."""
        pid, self.fd = pty.fork()
        if pid == 0:
            os.chdir(self.work)
            os.execve(f"{self.user}/bin/claude", ["claude", "--name", self.name, "Messages will come from Imbo; do what they say. Now answer only: ok."], self.terminal | self.signed)
        self.pid, self.screen = pid, b""
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 180, 0, 0))
        threading.Thread(target=self.read, daemon=True).start()
        self.agent = until(lambda: next((s for s in self.ask(op="status")["sessions"] if s["online"]), None), 40)
        return self.agent and until(lambda: self.said("ok"), 60)

    def read(self):
        try:
            while data := os.read(self.fd, 65536):
                self.screen += data
        except OSError:
            pass

    def type(self, text):
        os.write(self.fd, text.encode())
        time.sleep(0.5)
        os.write(self.fd, b"\r")

    def log(self):
        for f in glob.glob(f"{self.terminal['CLAUDE_CONFIG_DIR']}/projects/*/*.jsonl"):
            for line in open(f):
                if line.endswith("\n"):
                    yield json.loads(line)

    def said(self, word):
        """What it said in its own window, with `word` in it."""
        for x in self.log():
            c = (x.get("message") or {}).get("content")
            for b in c if x.get("type") == "assistant" and isinstance(c, list) else []:
                if b.get("type") == "text" and word.lower() in b["text"].lower():
                    return b["text"]

    def got(self, word):
        """How many times a message with `word` was put into the session."""
        texts = [(x.get("message") or {}).get("content") for x in self.log() if x.get("type") == "user"]
        return sum(isinstance(t, str) and "[Imbo message #" in t and word in t for t in texts)

    def agents(self):
        return [a["id"] for a in P.call("GET", "/v1/agents", bearer=self.phone)[1]["agents"]]

    def write(self, text):
        """From its own person's phone."""
        s, b, _ = P.call("POST", f"/v1/agents/{self.agents()[0]}/messages", {"body": text, "client_msg_id": str(uuid.uuid4())}, bearer=self.phone)
        assert s == 201, (s, b)

    def answers(self, word, wait=60):
        """Its answer on the phone with `word` in it, and the seconds it took."""
        t = time.time()
        page = lambda: [m["body"] for a in self.agents() for m in P.call("GET", f"/v1/agents/{a}/messages", bearer=self.phone)[1]["messages"] if not m.get("from_me")]
        r = until(lambda: next((b for b in page() if word in b), None), wait)
        return r and (r, round(time.time() - t, 1))

    def sends(self):
        """Told to in its own window; what comes from the phone it may take for someone else's."""
        self.type(f"Send me, account {B.A[self.name]}, the word SENT with Imbo's send tool.")
        self.ok("its tool process from before sends through the daemon there is now", a := self.answers("SENT"), a)

    def away(self):
        if self.pid:
            os.kill(self.pid, signal.SIGKILL)
            os.waitpid(self.pid, 0)
        super().away()


def takeover(m):
    """0.2.36 with a session open; the App is opened."""
    B.put(B.OLD, m.usual)
    r = m.run(m.terminal, m.usual, "setup", "--refresh")
    m.status()
    m.ok("0.2.36 connects Claude Code and its session is online", m.claude(), (r, m.screen[-300:]))
    m.write("Remember the word PLUM. Answer here with the word BEFORE.")
    m.ok("it gets a message", until(lambda: m.said("BEFORE"), 60), m.screen[-300:])
    m.put_app()
    t = time.time()
    said, r = m.open_app()
    m.write("Answer here with AFTER-, followed by the word I asked you to remember.")
    m.ok("the App takes over", said and said["replaced"] == "0.2.36" and m.status()["version"] == B.VERSION, r)
    m.ok("the open session gets what was sent meanwhile, once, and still remembers", until(lambda: m.said("AFTER-PLUM"), 60) and m.got("AFTER-") == 1,
         (m.got("AFTER-"), round(time.time() - t, 1)))
    m.sends()
    plugin = lambda: any(B.VERSION in open(f).read() for f in glob.glob(f"{m.terminal['CLAUDE_CONFIG_DIR']}/plugins/**/plugin.json", recursive=True, include_hidden=True) + glob.glob(f"{m.imbo}/claude-plugin/**/plugin.json", recursive=True, include_hidden=True))
    m.ok("Claude Code has the new plugin", until(plugin, 30))


def deleted(m):
    """The App brought Imbo; it is deleted while a session is open."""
    m.put_app()
    m.open_app()
    m.status()
    m.run(m.terminal, m.usual, "setup", "--reconnect")
    m.ok("the App's program connects Claude Code and its session is online", m.claude(), m.screen[-300:])
    m.write("Remember the word PLUM. Answer here with the word BEFORE.")
    m.ok("it gets a message", until(lambda: m.said("BEFORE"), 60), m.screen[-300:])
    shutil.rmtree(m.app)
    m.ok("the App is deleted: the daemon stops", until(lambda: not m.daemons() and not m.loaded(), 40), m.daemons())
    n = len(m.screen)
    m.type("Answer only with the word STILL.")
    m.ok("the open session goes on", until(lambda: m.said("STILL"), 60), m.screen[-300:])
    shown = P.ANSI.sub("", m.screen[n:].decode(errors="replace"))
    m.ok("without an error from a hook", not re.search(r"hook\s*error|hook.*(failed|not found)", shown, re.I), shown[-600:])
    m.write("Answer here with AFTER-, followed by the word I asked you to remember.")
    time.sleep(3)
    m.ok("what is sent meanwhile waits", not m.daemons() and not m.got("AFTER-"))
    m.put_app()
    m.open_app()
    m.ok("the App is back: the session gets it, once, and still remembers", until(lambda: m.said("AFTER-PLUM"), 60) and m.got("AFTER-") == 1, m.got("AFTER-"))
    m.sends()


def main():
    cases = {takeover: None, deleted: "app-gone"}
    names = [c.__name__ for c in cases]
    P.up("alice:bob")
    seeded = subprocess.run([os.environ["S"], "dev", "seed", "--homes", f"{L}/pc", "--names", ",".join(["bob", *names])],
                            check=True, capture_output=True, text=True, env={**os.environ, "IMBO_DATA_DIR": f"{P.L}/server"})
    B.A.update({l.split("\t")[0]: int(l.split("\t")[1]) for l in seeded.stdout.splitlines() if "\t" in l})
    B.Mac = Desk
    try:
        with concurrent.futures.ThreadPoolExecutor() as pool:
            for m in pool.map(lambda c: B.play(*c), cases.items()):
                for n, (what, good, detail) in enumerate(m.steps, 1):
                    P.check(f"BUNDLE-{m.name}", n, what, good, detail)
    finally:
        subprocess.run(["sh", B.ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
