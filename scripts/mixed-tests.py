#!/usr/bin/env python3
"""A computer on 0.2.36 with this server, and one on this build with the
server of 0.2.36, as in the hours around the launch: each stays connected
through what it doesn't know of the other, and messages keep going.

    . crates/scripts/local-env.sh
    OLD_SERVER=<imbo-server 0.2.36> OLD_IMBO=<imbo 0.2.36> python3 crates/scripts/mixed-tests.py <RUN-ID>

carol's computer is on 0.2.36 and alice's on this build. Prints PASS or FAIL
for every step and writes them to docs/test-runs/<run>-mixed.txt; exits 1
when any step failed. About a minute.
"""

import importlib.util
import json
import os
import re
import signal
import socket
import subprocess
import sys
import threading
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("spawned", os.path.join(HERE, "spawn-tests.py"))
S = importlib.util.module_from_spec(spec)
spec.loader.exec_module(S)
A, J, P, L, until = S.A, S.J, S.P, S.L, S.until
OLD_SERVER, OLD_IMBO = os.environ["OLD_SERVER"], os.environ["OLD_IMBO"]
N = 0


def ok(what, good, detail=""):
    global N
    N += 1
    P.check("MIXED", N, what, bool(good), str(detail)[:600])


class Between:
    """What carol's computer connects through; `says` puts a frame of the
    server's in between."""

    def __init__(self):
        self.door, self.lock, self.ws = socket.create_server(("127.0.0.1", 0)), threading.Lock(), None
        self.port = self.door.getsockname()[1]
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        while True:
            here, _ = self.door.accept()
            try:
                there = socket.create_connection(("127.0.0.1", P.PORT))
            except OSError:  # no server right now
                here.close()
                continue
            threading.Thread(target=self.pass_on, args=(here, there, None), daemon=True).start()
            threading.Thread(target=self.pass_on, args=(there, here, here), daemon=True).start()

    def pass_on(self, a, b, client):
        try:
            while data := a.recv(65536):
                if client and data.startswith(b"HTTP/1.1 101"):
                    self.ws = client
                with self.lock:
                    b.sendall(data)
        except OSError:
            pass
        for s in (a, b):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def says(self, frame):
        text = json.dumps(frame).encode()
        assert len(text) < 126, len(text)
        with self.lock:
            self.ws.sendall(bytes([0x81, len(text)]) + text)


def env(who):
    return {**os.environ, "IMBO_HOME": f"{L}/{who}", "CODEX_HOME": f"{L}/{who}/codex-none", "ANTIGRAVITY_APP_DATA_DIR": f"{L}/{who}/agy-none"}


def run(who, *args):
    r = subprocess.run([OLD_IMBO if who == "carol" else P.IMBO, *args], capture_output=True, text=True, env=env(who))
    return P.ANSI.sub("", r.stdout + r.stderr).strip()


def log(path, pattern, since=0):
    return [P.ANSI.sub("", x) for x in open(path, errors="replace").read()[since:].splitlines() if re.search(pattern, x)]


def old_computer(between):
    """carol's, from now on 0.2.36, with one session."""
    os.kill(int(open(f"{L}/carol/daemon.pid").read()), signal.SIGTERM)
    until(lambda: not os.path.exists(f"{L}/carol/daemon.sock"))
    c = open(f"{L}/carol/credentials").read()
    open(f"{L}/carol/credentials", "w").write(re.sub(r'(?m)^server = .*', f'server = "http://127.0.0.1:{between.port}"', c))
    open(f"{L}/carol/daemon.log", "w").close()
    p = subprocess.Popen([OLD_IMBO, "daemon"], env=env("carol"), stdout=open(f"{L}/carol/daemon.log", "a"), stderr=subprocess.STDOUT)
    A.KIDS.append(p)
    until(lambda: log(f"{L}/carol/daemon.log", "INFO welcome"), 15)
    run("carol", "dev", "fake-session", "77777777-aaaa-bbbb-cccc-00000007c0001", "--title", "carol-s")


def stops(pid):
    os.kill(pid, signal.SIGTERM)
    until(lambda: subprocess.run(["kill", "-0", str(pid)], capture_output=True).returncode, 20)


def old_server():
    """0.2.36 takes this server's place, on the same data."""
    stops(int(open(f"{L}/server.pid").read()))
    e = {**os.environ, "IMBO_DATA_DIR": f"{L}/server", "IMBO_LISTEN": f"127.0.0.1:{P.PORT}", "IMBO_MAIL_LOG_ONLY": "1", "IMBO_DEV": "1", "IMBO_SKIP_CODE_WAIT": "1"}
    subprocess.run(["sh", "-c", 'nohup "$0" >> server-old.log 2>&1 & echo $! > server.pid', OLD_SERVER], cwd=L, env=e, check=True)


def connected():
    return S.status()["connected"]


def goes(who, to, words):
    """A message that arrives at the session it is for."""
    out = run(who, "send", to, words)
    other = "carol" if who == "alice" else "alice"
    got = until(lambda: words in run(other, "inbox", "--all"), 10)
    return got, "" if got else out


def main():
    run_id = sys.argv[1] if len(sys.argv) > 1 else sys.exit(__doc__)
    app = S.begin()
    between = Between()
    old_computer(between)
    clog, alog, slog = f"{L}/carol/daemon.log", f"{L}/alice/daemon.log", f"{L}/server.log"

    # This server.
    ok("这一版的服务端，0.2.36 的电脑连得上，会话列得出来", until(lambda: any(a["title"] == "carol-s" and a["online"] for a in P.call("GET", "/v1/agents", bearer=P.app_token("carol@imbo.test"))[1]["agents"])), log(clog, ".")[-2:])
    x = A.Session()
    h = x.ask("Edit", file_path=f"{x.folder}/{'长' * 24000}.txt", old_string="a", new_string="b")
    out = A.said(h)
    ok("alice 的电脑交了一张太大的卡片：服务端说没收，电脑放手", out is None and log(slog, "ask left at the computer") and log(alog, "ask left here"), (out, log(alog, "ask")[-2:]))
    x.state("busy")
    between.says({"type": "ask_left", "ask_id": str(uuid.uuid4())})
    between.says({"type": "never_heard_of", "x": 1})
    time.sleep(1)
    unknown = log(clog, "unknown frame")
    ok("0.2.36 的后台程序真收到这一帧（平常不会发给它）：记一行日志，不断线", len(unknown) == 2 and len(log(clog, "INFO welcome")) == 1
       and not log(clog, "connection lost|closed the connection|panic"), unknown)
    a, b = goes("carol", "alice", "from the old computer"), goes("alice", "carol/7c0001", "to the old computer")
    ok("两边互相发，都送到", a[0] and b[0], (a, b))

    # A session of a job, then the server of 0.2.36.
    code, text = S.cli("add", "Watch", "--tool", "claude-code", command="program", cwd=f"{S.H}/code/shop")
    key = re.search(r"imbojob_[\w-]+", text)[0]
    id = J.start(key)[1]["job"]["id"]
    j = J.until(key, id, lambda j: j["state"] == "working", 20)
    ok("alice 的电脑开着一个派活的会话", j["state"] == "working", j)
    since = os.path.getsize(alog)
    old_server()
    until(lambda: log(alog, "connected sessions=", since), 40)
    since = os.path.getsize(alog)
    ok("服务端换回 0.2.36，这一版的电脑带着派活的会话自己连上", connected(), log(alog, ".")[-2:])
    run("alice", "group", "create", "旧服务端的群")
    out = run("alice", "group", "list")
    ok("这一版的命令行在 0.2.36 的服务端上照常列群", re.search(r"旧服务端的群", out) and "went wrong" not in out.lower() and "error" not in out.lower(), out)
    until(lambda: len(log(clog, "INFO welcome")) == 2, 40)
    olog = f"{L}/server-old.log"
    h = x.ask(command="make")
    until(lambda: log(olog, "unknown variant `ask`"), 10)
    bad = log(olog, "bad frame")
    ok("它交的卡片，0.2.36 的服务端不认识：记一行日志，不断线", any("`ask`" in b for b in bad) and all("unknown variant" in b for b in bad)
       and not log(olog, "device disconnected"), bad[-1:])
    ok("工具不受影响，终端里照常问", A.said(h, 2) == "waits", h.poll())
    x.state("busy")
    ok("在终端里同意，钩子自己走", A.said(h) is None, h.poll())
    a, b = goes("carol", "alice", "through the old server"), goes("alice", "carol/7c0001", "back through the old server")
    ok("两边互相发，都送到", a[0] and b[0], (a, b))
    time.sleep(20)
    ok("再过 20 秒，还是那一条连接，没有报错", connected() and not log(alog, "connection lost|closed the connection|ERROR|panic", since)
       and not log(olog, "device disconnected|ERROR|panic|frame handling failed"), (log(alog, "WARN|ERROR|lost", since)[:3], log(olog, "WARN|ERROR|disconnected")[-3:]))

    where = os.path.join(HERE, "..", "docs", "test-runs")
    if os.path.isdir(where):
        open(os.path.join(where, f"{run_id}-mixed.txt"), "w").write("\n".join(P.OUT) + "\n")


if __name__ == "__main__":
    try:
        main()
    finally:
        for p in A.KIDS:
            if p.poll() is None:
                p.kill()
        # `down` knows this build's server only.
        if os.path.exists(f"{L}/server-old.log"):
            stops(int(open(f"{L}/server.pid").read()))
        subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)
