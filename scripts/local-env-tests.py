#!/usr/bin/env python3
"""Two test environments side by side from one checkout: taking one down
stops all of its own processes, its databases too, and none of the other's.
However it is taken down, no database leaves its shared memory behind: macOS
has room for 32, everyone's together, and then no new one starts.

    python3 crates/scripts/local-env-tests.py [first port]

Uses five free ports from 18440 on, and /tmp/imbo-e1 to /tmp/imbo-e5. Exits 1
when any step failed. About a minute.
"""

import concurrent.futures
import os
import shutil
import signal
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


def segments():
    """Which process made each piece of shared memory."""
    out = subprocess.run(["ipcs", "-m", "-p"], capture_output=True, text=True).stdout
    return {int(f[-2]) for f in map(str.split, out.splitlines()) if len(f) > 3 and f[-1].isdigit() and f[-2].isdigit()}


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

    def database(self, data="server"):
        return int(open(f"{self.home}/{data}/pg/pgdata/postmaster.pid").readline())

    def up(self):
        self.run("up", "alice:bob")
        self.pids["server"] = int(open(f"{self.home}/server.pid").read())
        self.pids["its database"] = self.database()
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
        until(lambda: not free(port), 20)
        self.pids["that server's database"] = self.database("server2")

    def down(self):
        self.run("down")

    def left(self):
        return [n for n, p in self.pids.items() if alive(p)]

    def answers(self):
        try:
            return urllib.request.build_opener(urllib.request.ProxyHandler({})).open(f"http://127.0.0.1:{self.port}/v1/health", timeout=3).status == 200
        except OSError:
            return False


def until(what, wait):
    end = time.time() + wait
    while not what() and time.time() < end:
        time.sleep(0.02)


def left_behind(home, port, what, stop):
    """Bring one up, `stop` it some way, take it down, and look for its database."""
    e = Env(home, port)
    try:
        stop_it(e, what, stop)
    finally:
        e.down()


def stop_it(e, what, stop):
    if stop != "as it starts":
        e.run("up", "alice:bob")
        pid = e.database()
    if stop == "as it starts":
        p = subprocess.Popen(["sh", ENV, "up", "alice:bob"], env=e.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        lock = f"{e.home}/server/pg/pgdata/postmaster.pid"
        until(lambda: os.path.exists(lock) and open(lock).readline().strip(), 30)
        pid = e.database()
        e.down()
        p.kill()
        p.wait()
    elif stop == "killed":
        os.kill(int(open(f"{e.home}/server.pid").read()), 9)
        e.down()
    elif stop == "folder first":
        shutil.rmtree(f"{e.home}/server")
        e.down()
    else:
        rows = [l.split(None, 2) for l in subprocess.run(["ps", "-axo", "pid=,ppid=,command="], capture_output=True, text=True).stdout.splitlines()]
        slow = next(int(r[0]) for r in rows if r[1] == str(pid) and "checkpointer" in r[2])
        os.kill(slow, signal.SIGSTOP)
        e.down()
        # Stopped, it would outlive a down that doesn't end it.
        if alive(slow):
            os.kill(slow, signal.SIGKILL)
    ok(what, not alive(pid) and pid not in segments(), f"database {pid}: {'still runs' if alive(pid) else 'gone'}, its shared memory {'left' if pid in segments() else 'too'}")


def main():
    start = int(sys.argv[1]) if sys.argv[1:] else 18440
    ports = [p for p in range(start, start + 50) if free(p)][:5]
    a, b = Env("/tmp/imbo-e1", ports[0]), Env("/tmp/imbo-e2", ports[1])
    try:
        a.up()
        b.up()
        a.second_server(ports[2])
        ok("both environments run", a.left() == list(a.pids) and b.left() == list(b.pids) and a.answers() and b.answers(), f"{len(a.left())} and {len(b.left())} processes: {', '.join(a.left())}")
        made = {p for n, p in a.pids.items() if "database" in n}
        ok("each database has its shared memory", made <= segments(), made - segments())
        third = {**os.environ, "IMBO_TEST_HOME": "/tmp/imbo-e3"}
        r = subprocess.run(["sh", ENV, "up"], env={**third, "IMBO_TEST_PORT": str(b.port)}, capture_output=True, text=True, timeout=20)
        ok("a third one on a taken port says so and stops", r.returncode == 1 and "is taken" in r.stderr, r.stderr.strip())
        p = subprocess.Popen(["sh", ENV, "up"], env={**third, "IMBO_TEST_PORT": str(ports[3])}, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        time.sleep(1)
        with socket.socket() as s:
            s.bind(("127.0.0.1", ports[3]))
            s.listen()
            said = p.communicate(timeout=40)[1].strip()
        ok("so does one that loses its port while its server starts", p.returncode == 1 and "The server stopped" in said, said)
        a.down()
        ok("nor its databases' shared memory", not made & segments(), made & segments())
        ok("nothing of the one taken down is left", not a.left() and not os.path.exists(a.home) and free(a.port) and free(ports[2]), a.left())
        ok("the other one still runs, whole", b.left() == list(b.pids) and b.answers(), f"stopped: {sorted(set(b.pids) - set(b.left()))}")
    finally:
        a.down()
        b.down()
        Env("/tmp/imbo-e3", b.port)
    ok("nothing is left of the other one either", not b.left() and not os.path.exists(b.home) and free(b.port), b.left())
    ways = [("taken down as its database starts", "as it starts"), ("its server was killed", "killed"),
            ("its data was deleted first", "folder first"), ("its database is slow to stop", "slow")]
    with concurrent.futures.ThreadPoolExecutor() as pool:
        for r in [pool.submit(left_behind, f"/tmp/imbo-e{i + 1}", ports[i], *way) for i, way in enumerate(ways, 1)]:
            r.result()
    sys.exit(FAILS > 0)


if __name__ == "__main__":
    main()
