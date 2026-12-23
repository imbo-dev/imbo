#!/usr/bin/env python3
"""Two test environments side by side from one checkout: taking one down
stops all of its own processes and none of the other's.

    python3 crates/scripts/local-env-tests.py [first port]

Uses three free ports from 18440 on, and /tmp/imbo-e1 and /tmp/imbo-e2. Exits 1
when any step failed. About 20 seconds.
"""

import os
import socket
import subprocess
import sys
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
ENV = os.path.join(HERE, "local-env.sh")
BIN = os.path.join(HERE, "..", "target", "debug")
IMBO, SERVER = (os.path.realpath(os.path.join(BIN, n)) for n in ("imbo", "imbo-server"))
FAILS = 0


def ok(what, good, detail=""):
    global FAILS
    FAILS += not good
    print("PASS" if good else "FAIL", what, detail, flush=True)


def free(port):
    with socket.socket() as s:
        return s.connect_ex(("127.0.0.1", port)) != 0


def alive(pid):
    # One of this script's own children stays a zombie until it is waited for.
    state = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return bool(state) and not state.startswith("Z")


class Env:
    def __init__(self, home, port):
        self.home, self.port, self.pids = home, port, {}
        self.env = {**os.environ, "IMBO_TEST_HOME": home, "IMBO_TEST_PORT": str(port)}
        self.down()

    def run(self, *args):
        subprocess.run(["sh", ENV, *args], env=self.env, check=True, capture_output=True)

    def start(self, name, *cmd, **env):
        p = subprocess.Popen(cmd, env={**self.env, **env}, cwd=self.home, stdin=subprocess.PIPE,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.pids[name] = p.pid

    def up(self):
        self.run("up", "alice:bob")
        self.pids["server"] = int(open(f"{self.home}/server.pid").read())
        for who in ("alice", "bob", "carol"):
            self.pids[f"{who}'s daemon"] = int(open(f"{self.home}/{who}/daemon.pid").read())
        alice = f"{self.home}/alice"
        self.start("mcp", IMBO, "mcp", IMBO_HOME=alice)
        self.start("hook", IMBO, "hook", "prompt", IMBO_HOME=alice)
        self.start("wait", IMBO, "wait", IMBO_HOME=alice, GROK_SESSION_ID="env-tests")
        # One in a home of its own, the way installed ones run.
        os.makedirs(f"{self.home}/own")
        self.start("daemon found by HOME", IMBO, "daemon", HOME=f"{self.home}/own")
        time.sleep(1)

    def second_server(self, port):
        """One a test starts by itself, which writes no server.pid."""
        self.start("a test's own server", SERVER, IMBO_DATA_DIR=f"{self.home}/server2", IMBO_LISTEN=f"127.0.0.1:{port}",
                   IMBO_MAIL_LOG_ONLY="1", IMBO_DEV="1")
        time.sleep(2)

    def down(self):
        self.run("down")

    def left(self):
        return [n for n, p in self.pids.items() if alive(p)]

    def answers(self):
        try:
            return urllib.request.build_opener(urllib.request.ProxyHandler({})).open(f"http://127.0.0.1:{self.port}/v1/health", timeout=3).status == 200
        except OSError:
            return False


def main():
    start = int(sys.argv[1]) if sys.argv[1:] else 18440
    ports = [p for p in range(start, start + 50) if free(p)][:3]
    a, b = Env("/tmp/imbo-e1", ports[0]), Env("/tmp/imbo-e2", ports[1])
    try:
        a.up()
        b.up()
        a.second_server(ports[2])
        ok("both environments run", a.left() == list(a.pids) and b.left() == list(b.pids) and a.answers() and b.answers(), f"{len(a.left())} and {len(b.left())} processes: {', '.join(a.left())}")
        a.down()
        ok("nothing of the one taken down is left", not a.left() and not os.path.exists(a.home) and free(a.port) and free(ports[2]), a.left())
        ok("the other one still runs, whole", b.left() == list(b.pids) and b.answers(), f"stopped: {sorted(set(b.pids) - set(b.left()))}")
    finally:
        a.down()
        b.down()
    ok("nothing is left of the other one either", not b.left() and not os.path.exists(b.home) and free(b.port), b.left())
    sys.exit(FAILS > 0)


if __name__ == "__main__":
    main()
