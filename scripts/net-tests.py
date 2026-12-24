#!/usr/bin/env python3
"""TC-NET-001 to TC-NET-008 (docs/TEST.md): the daemon, the terminal
commands and the tools of a session on a bad line, against the local server.
Alice's computer reaches the server through bad_net.py (docs
test-runs/run-997/scripts), which is told how bad to be.

    . crates/scripts/local-env.sh
    BAD_NET=…/bad_net.py python3 crates/scripts/net-tests.py send|take|slow|hold|dead|down|update|files|asks

Each part starts its own server and seed on IMBO_TEST_PORT, and takes the
two ports after it. Prints PASS or FAIL for every step; exits 1 when any
failed. One to six minutes each; `down` lasts DOWN_MIN minutes (3).
"""

import contextlib
import glob
import hashlib
import http.server
import importlib.util
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tarfile
import threading
import time
import urllib.request
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_") + "_net", f"{HERE}/{name}.py")
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


D = load("deliver-tests")
P = D.P
L, PORT, VIA, wait = P.L, P.PORT, P.PORT + 1, D.wait
KIDS = []
N = {}
TC = "NET"
REPEATED = "had arrived after all"


def ok(what, good, detail=""):
    N[TC] = N.get(TC, 0) + 1
    P.check(TC, N[TC], what, good, " / ".join(str(detail).split("\n"))[:300])


def line(to, port, mode="good"):
    """A bad line from `port` to `to`, on this computer."""
    p = subprocess.Popen([sys.executable, os.environ["BAD_NET"], "--to", f"127.0.0.1:{to}", "--port", str(port),
                          "--mode", mode], stdout=subprocess.DEVNULL)
    KIDS.append(p)
    wait(lambda: subprocess.run(["nc", "-z", "127.0.0.1", str(port)], capture_output=True).returncode == 0, 10, 0.1)
    return p


def net(query):
    direct = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    return json.loads(direct.open(f"http://127.0.0.1:{VIA}/_net?{query}", timeout=5).read())


def mode(m):
    net(f"mode={m}&reset=1")


def through(port):
    for f in ("credentials", "config.toml"):
        at = f"{L}/alice/{f}"
        text = re.sub(r"127\.0\.0\.1:\d+", f"127.0.0.1:{port}", open(at).read())
        open(at, "w").write(text)


def begin():
    P.up("alice:bob,alice:carol", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_PUSH_LOG_ONLY="1")
    line(PORT, VIA)
    through(VIA)
    D.stop_daemon("alice")
    D.start_daemon("alice")


def log(start=0, pattern=""):
    text = P.ANSI.sub("", open(f"{L}/alice/daemon.log", errors="replace").read())
    return len(text) if not pattern else [x for x in text[start:].splitlines() if re.search(pattern, x)]


def run(*args, limit=100):
    """`imbo …` on alice's computer: seconds, exit code, what it printed."""
    t = time.time()
    try:
        r = subprocess.run([P.IMBO, *args], capture_output=True, text=True, timeout=limit, stdin=subprocess.DEVNULL,
                           env={**os.environ, "IMBO_HOME": f"{L}/alice"})
        return time.time() - t, r.returncode, P.ANSI.sub("", r.stdout + r.stderr).strip()
    except subprocess.TimeoutExpired:
        return limit, None, ""


class Tool:
    """`imbo mcp` of one session of alice's."""

    def __init__(self, sid):
        env = {k: v for k, v in os.environ.items() if not k.startswith("CLAUDE_CODE")}
        env |= {"IMBO_HOME": f"{L}/alice", "CLAUDE_CODE_SESSION_ID": sid}
        self.p = subprocess.Popen([P.IMBO, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env, text=True)
        KIDS.append(self.p)
        self.id = 1
        self.say(id=1, method="initialize", params={"protocolVersion": "2025-06-18", "capabilities": {},
                                                    "clientInfo": {"name": "claude-code", "version": "0"}})
        self.p.stdout.readline()
        self.say(method="notifications/initialized")
        time.sleep(0.5)

    def say(self, **msg):
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", **msg}) + "\n")
        self.p.stdin.flush()

    def ask(self, name, **args):
        self.id += 1
        self.say(id=self.id, method="tools/call", params={"name": name, "arguments": args})

    def call(self, name, **args):
        """Seconds, whether it worked, what it says."""
        t = time.time()
        self.ask(name, **args)
        while True:
            r = json.loads(self.p.stdout.readline())
            if r.get("id") == self.id:
                r = r["result"]
                return time.time() - t, not r.get("isError"), r["content"][0]["text"]

    def cancel(self):
        self.say(method="notifications/cancelled", params={"requestId": self.id, "reason": "timed out"})


def together(**jobs):
    out = {}
    threads = [threading.Thread(target=lambda k=k, f=f: out.update({k: f()})) for k, f in jobs.items()]
    [t.start() for t in threads]
    [t.join() for t in threads]
    return out


def got(who, body):
    """How many messages with this text `who` was sent."""
    token, n = P.computer_token(f"{L}/{who}"), 0
    for c in P.call("GET", "/v1/conversations", bearer=token)[1]["conversations"]:
        there = P.call("GET", f"/v1/conversations/{c['id']}/messages", bearer=token)[1]["messages"]
        n += sum(m["body"] == body for m in there)
    return n


def session(n):
    """A session of alice's, its number for the App, and her App's sign-in."""
    s = D.Session("alice", f"9000{n:02d}", f"net{n}")
    app = P.app_token("alice@imbo.test")
    a = wait(lambda: (lambda x: x.get("online") and x["id"])(D.agent({"bearer": app}, f"net{n}")), 20)
    return s, f"{D.SID}9000{n:02d}", a, app


def put(app, agent, body, **more):
    return P.call("POST", f"/v1/agents/{agent}/messages", {"body": body, "client_msg_id": str(uuid.uuid4()), **more}, bearer=app)[0]


def part_send():
    """Sent once, however the answers get lost."""
    global TC
    TC = "NET-001"
    begin()
    s, sid, _, _ = session(1)
    t = Tool(sid)
    mode("e502")
    for i in (1, 2, 3):
        secs, code, out = run("send", "bob", f"cli {i}")
        ok(f"terminal, a 502 on the way, {i}", code == 0 and REPEATED not in out and secs < 5, f"{secs:.1f}s {out}")
        secs, good, out = t.call("send", to="bob", body=f"tool {i}")
        ok(f"session, a 502 on the way, {i}", good and REPEATED not in out and secs < 5, f"{secs:.1f}s {out}")
    secs, code, out = run("group", "create", "g1")
    ok("what can't go out twice isn't, and says to look first", code == 1 and "look before you do it again" in out, out)
    mode("good")
    n = [got("bob", f"{who} {i}") for who in ("cli", "tool") for i in (1, 2, 3)]
    ok("bob has each of them once", n == [1] * 6, n)
    # The file is up already, so only the message is on the slow line.
    open(f"{L}/a.bin", "wb").write(os.urandom(100_000))
    run("send", "nobody-there", "x", "--file", f"{L}/a.bin")
    mode("slow-40")
    r = together(cli=lambda: run("send", "bob", "late"), file=lambda: run("send", "carol", "late", "--file", f"{L}/a.bin"),
                 tool=lambda: t.call("send", to="bob", body="late tool"))
    for k, (secs, good, out) in r.items():
        good = good if k == "tool" else good == 0
        ok(f"{k}: no answer for 30 s, and it says what to do", not good and 29 < secs < 35 and "exactly the same again" in out, f"{secs:.1f}s {out}")
    mode("good")
    r = {"cli": run("send", "bob", "late"), "file": run("send", "carol", "late", "--file", f"{L}/a.bin"),
         "tool": t.call("send", to="bob", body="late tool")}
    for k, (secs, good, out) in r.items():
        ok(f"{k}: the same again says that it had arrived", (good if k == "tool" else good == 0) and REPEATED in out, out)
    n = [got("bob", "late"), got("carol", "late"), got("bob", "late tool")]
    ok("each arrived once", n == [1, 1, 1], n)
    run("send", "bob", "late")
    t.call("send", to="bob", body="late tool")
    n = [got("bob", "late"), got("bob", "late tool")]
    ok("known to have arrived, the same words are a new message", n == [2, 2], n)
    mode("slow-10")
    t.ask("send", to="bob", body="stopped")
    time.sleep(3)
    t.cancel()
    mode("good")
    secs, good, out = t.call("send", to="bob", body="stopped")
    ok("one that was cancelled and sent again arrives once", good and got("bob", "stopped") == 1, out)
    s.close()


def part_take():
    """Unread until whoever asked has it."""
    global TC
    TC = "NET-002"
    begin()
    s, sid, a, app = session(2)
    # Nothing gets into the session: it has to come for it. Closed while a
    # thread waits on it, a socket takes one more connection on Linux.
    with contextlib.suppress(OSError):
        s.srv.shutdown(socket.SHUT_RDWR)
    s.srv.close()
    t = Tool(sid)

    def left(what, body, then=lambda: None):
        """`body` waits; the way it is asked for loses the answer."""
        put(app, a, body)
        time.sleep(2)
        then()
        mode("good")
        time.sleep(1)
        out = t.call("inbox")[2]
        ok(f"{what}: it is there the next time", body in out, out)
        ok(f"{what}: and once", body not in t.call("inbox")[2], "")

    def cancelled():
        mode("slow-10")
        t.ask("inbox")
        time.sleep(3)
        t.cancel()
        time.sleep(9)

    def killed():
        mode("slow-10")
        other = Tool(sid)
        other.ask("inbox")
        time.sleep(3)
        other.p.kill()
        time.sleep(9)

    def restarted():
        mode("slow-10")
        t.ask("inbox")
        time.sleep(3)
        t.cancel()
        subprocess.run(["sh", P.ENV, "server"], check=True, capture_output=True)

    def late():
        mode("slow-60")
        secs, good, out = t.call("inbox")
        ok("a line too slow for it: said before the tool gives up", not good and secs < 50 and "slow" in out, f"{secs:.1f}s {out}")

    left("the tool stopped waiting", "one", cancelled)
    left("the tool was killed", "two", killed)
    left("the server restarted meanwhile", "three", restarted)
    left("60 s for an answer", "four", late)
    put(app, a, "five")
    time.sleep(2)
    mode("e502")
    secs, good, out = t.call("inbox")
    ok("a 502 on the way: asked again at once", good and "five" in out and secs < 4, f"{secs:.1f}s {out}")
    mode("good")
    # 900 KB at 30 KB/s: the text is here long before the file.
    open(f"{L}/b.bin", "wb").write(os.urandom(900_000))
    code, out = P.imbo("bob", "send", f"alice/{sid[-6:]}", "six", "--file", f"{L}/b.bin")
    if code:
        short = D.agent({"bearer": app}, "net2")["short_id"]
        code, out = P.imbo("bob", "send", f"alice/{short}", "six", "--file", f"{L}/b.bin")
    time.sleep(2)
    mode("narrow")
    t.ask("inbox")
    time.sleep(8)
    t.cancel()
    time.sleep(1)
    mode("good")
    secs, good, out = t.call("inbox")
    ok("stopped while its attachment came: there the next time, with the file", "six" in out and "/files/" in out, out)
    ok("and once", "six" not in t.call("inbox")[2])
    P.imbo("bob", "send", "alice", "box")
    mode("slow-10")
    p = subprocess.Popen([P.IMBO, "inbox"], stdout=subprocess.DEVNULL, env={**os.environ, "IMBO_HOME": f"{L}/alice"})
    time.sleep(3)
    p.kill()
    p.wait()
    time.sleep(9)
    mode("good")
    out = run("inbox")[2]
    ok("a terminal closed while it waited: there the next time", "box" in out and "new" in out, out)
    out = run("inbox")[2]
    ok("and once", "box" not in out, out)


def part_slow():
    """Every command and tool on a line that takes 10, 25 or 40 s to answer."""
    global TC
    TC = "NET-003"
    begin()
    s, sid, _, _ = session(3)
    tools = [Tool(sid) for _ in range(3)]
    for secs in (10, 25, 40):
        mode(f"slow-{secs}")
        r = together(
            **{c: lambda c=c: run(*c.split()) for c in ("status", "whoami", "inbox", "contact list", "group list", "session list", "hook prompt")},
            send=lambda: run("send", "bob", f"slow {secs}"),
            **{"tool send": lambda: tools[0].call("send", to="bob", body=f"tool {secs}"),
               "tool inbox": lambda: tools[1].call("inbox"), "tool contacts": lambda: tools[2].call("contacts")})
        for k, (took, code, out) in r.items():
            good = code if k.startswith("tool") else code == 0
            if k == "status":
                want = good and took < 5
            elif k == "hook prompt":
                want = good and took < 8.5
            elif secs == 40:
                want = not good and took < 40 and "slow" in out
            else:
                want = good and took < min(50, secs * 2 + 5)
            ok(f"{secs} s for an answer: {k}", want, f"{took:.1f}s {out}")
        mode("good")
        n = [got("bob", f"slow {secs}"), got("bob", f"tool {secs}")]
        ok(f"{secs} s for an answer: bob has both once", n == [1, 1], n)
    KIDS[0].kill()
    for args in (["whoami"], ["send", "bob", "none"]):
        took, code, out = run(*args)
        ok(f"no line at all: {args[0]} says so in seconds", code == 1 and took < 5 and "Cannot reach" in out, f"{took:.1f}s {out}")
    open(f"{L}/c.bin", "wb").write(b"c")
    took, code, out = run("send", "bob", "none", "--file", f"{L}/c.bin")
    ok("no line at all: so does a send with a file", code == 1 and took < 5, f"{took:.1f}s {out}")
    s.close()


def part_hold():
    """A connection on a slow line comes up and stays."""
    global TC
    TC = "NET-004"
    begin()
    s, sid, a, app = session(4)
    for secs, minutes in ((10, 1), (25, 5)):
        mode(f"slow-{secs}")
        at = log()
        D.stop_daemon("alice")
        subprocess.run(["sh", P.ENV, "daemon", "alice"], check=True)
        t = time.time()
        up = wait(lambda: log(at, "connected sessions="), 100)
        ok(f"{secs} s for an answer: connected", up and time.time() - t < secs + 10, f"{time.time() - t:.1f}s")
        put(app, a, f"in {secs}")
        t = time.time()
        there = wait(lambda: any(f"in {secs}" in i for i in s.inserts), secs * 2 + 20)
        ok(f"{secs} s for an answer: a message gets in", there, f"{time.time() - t:.1f}s")
        time.sleep(minutes * 60)
        put(app, a, f"still {secs}")
        there = wait(lambda: any(f"still {secs}" in i for i in s.inserts), secs * 2 + 20)
        once = [sum(f"{w} {secs}" in i for i in s.inserts) for w in ("in", "still")]
        ok(f"{secs} s for an answer: after {minutes} min the next one too, each once", there and once == [1, 1], once)
        drops = log(at, "lost|nothing from|connect failed")
        ok(f"{secs} s for an answer: never dropped", not drops and len(log(at, "connected sessions=")) == 1, drops)
        mode("good")
        wait(lambda: net("")["mode"] == "good", 5)
    s.close()


def part_dead():
    """A connection that died, told or not: noticed, and nothing is missed."""
    global TC
    TC = "NET-005"
    begin()
    s, sid, a, app = session(5)
    came = []

    def watch():
        while True:
            while len(came) < len(s.inserts):
                came.append(time.time())
            time.sleep(0.05)
    threading.Thread(target=watch, daemon=True).start()
    for which, latest in (("deaf", 40), ("hang", 15), ("flap", 18)):
        mode("good")
        wait(lambda: D.agent({"bearer": app}, "net5").get("online"), 60)
        mode(which)
        at, sent = log(), {}
        for i in range(24):
            put(app, a, f"{which}-{i:02d}")
            sent[f"{which}-{i:02d}"] = time.time()
            time.sleep(4)
        wait(lambda: all(any(b in x for x in s.inserts) for b in sent), 60)
        when = {b: [came[k] - t for k, x in enumerate(s.inserts) if b in x] for b, t in sent.items()}
        ok(f"{which}: all 24, each once", all(len(v) == 1 for v in when.values()), {b: len(v) for b, v in when.items() if len(v) != 1})
        most = max((v[0] for v in when.values() if v), default=999)
        ok(f"{which}: the latest within {latest} s", most < latest, f"{most:.1f}s; {len(log(at, 'connected sessions='))} connections")
    s.close()


def part_down():
    """The server away for a long time."""
    global TC
    TC = "NET-006"
    minutes = float(os.environ.get("DOWN_MIN", "3"))
    begin()
    s, sid, a, app = session(6)
    t = Tool(sid)
    at = log()
    mode("flap")
    wait(lambda: log(at, "connect failed"), 40, 0.05)
    mode("down")
    since = time.time()
    k = 0
    while time.time() - since < minutes * 60:
        k += 1
        put(app, a, f"down-{k:02d}")
        r = together(tool=lambda: t.call("send", to="bob", body=f"d{k}"), hook=lambda: run("hook", "prompt"), status=lambda: run("status"))
        ok(f"after {(time.time() - since) / 60:.0f} min a session isn't held up", all(v[0] < 5 for v in r.values()), {x: f"{v[0]:.1f}s" for x, v in r.items()})
        time.sleep(max(1, min(300, minutes * 20)))
    each = net("")["each"]
    ws = sum(n for x, n in each.items() if "/v1/ws" in x)
    ok("few tries", ws <= 8 + minutes, each)
    mode("good")
    since = time.time()
    up = wait(lambda: s.inserts and all(any(f"down-{i:02d}" in x for x in s.inserts) for i in range(1, k + 1)), 90)
    n = [sum(f"down-{i:02d}" in x for x in s.inserts) for i in range(1, k + 1)]
    ok("back within about a minute, with all that came, each once", up and time.time() - since < 70 and n == [1] * k, f"{time.time() - since:.0f}s {n}")
    waits = re.findall(r"retry_in=(\d+)", " ".join(log(at, "connect failed")))
    ok("further apart each time, up to a minute", waits[:7] == ["1", "2", "4", "8", "16", "32", "60"][:len(waits)], waits)
    s.close()


class Shelf(http.server.BaseHTTPRequestHandler):
    """Releases, at 100 KB/s."""
    asked = []
    ranges = True

    def do_GET(self):
        at = f"{L}/rel{self.path}"
        if not os.path.exists(at):
            return self.send_error(404)
        data = open(at, "rb").read()
        r = re.match(r"bytes=(\d+)-", self.headers.get("range") or "")
        start = int(r[1]) if r and self.ranges else 0
        Shelf.asked.append((self.path, start))
        self.send_response(206 if start else 200)
        self.send_header("content-length", str(len(data) - start))
        if start:
            self.send_header("content-range", f"bytes {start}-{len(data) - 1}/{len(data)}")
        self.end_headers()
        for i in range(start, len(data), 20_000):
            self.wfile.write(data[i:i + 20_000])
            time.sleep(0.2)

    def log_message(self, *a):
        pass


def part_update():
    """`imbo update` and install.sh, with a package that takes 30 s."""
    global TC
    TC = "NET-007"
    system = "macos" if sys.platform == "darwin" else "linux"
    chip = "aarch64" if os.uname().machine in ("arm64", "aarch64") else "x86_64"
    pkg = f"imbo-{system}-{chip}.tar.gz"
    for d in ("rel", "pk", "inst/home", "bin"):
        os.makedirs(f"{L}/{d}", exist_ok=True)

    def release(version):
        open(f"{L}/pk/imbo", "w").write(f"#!/bin/sh\necho 'imbo {version}'\n")
        os.chmod(f"{L}/pk/imbo", 0o755)
        open(f"{L}/pk/pad", "wb").write(os.urandom(3_000_000))
        with tarfile.open(f"{L}/new.tar.gz", "w:gz") as t:
            t.add(f"{L}/pk/imbo", "imbo")
            t.add(f"{L}/pk/pad", "pad")
        os.rename(f"{L}/new.tar.gz", f"{L}/rel/{pkg}")
        sha = hashlib.sha256(open(f"{L}/rel/{pkg}", "rb").read()).hexdigest()
        open(f"{L}/rel/checksums.txt", "w").write(f"{sha}  {pkg}\n")
        open(f"{L}/rel/version", "w").write(f"{version}\n")

    release("9.9.9")
    shelf = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Shelf)
    shelf.handle_error = lambda *a: None
    threading.Thread(target=shelf.serve_forever, daemon=True).start()
    prog = f"{L}/inst/imbo"
    env = {**os.environ, "IMBO_DOWNLOAD_BASE": f"http://127.0.0.1:{VIA}", "IMBO_HOME": f"{L}/inst/home", "HOME": f"{L}/inst/home"}

    def update(what, how, good, meanwhile=lambda: None, limit=150):
        shutil.copy2(P.IMBO, prog)
        Shelf.asked.clear()
        far = line(shelf.server_port, VIA, how)
        t = time.time()
        p = subprocess.Popen([prog, "update"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env, stdin=subprocess.DEVNULL)
        meanwhile()
        out = P.ANSI.sub("", p.communicate(timeout=limit)[0]).strip()
        far.kill()
        far.wait()
        starts = [n for path, n in Shelf.asked if path == f"/{pkg}"]
        new = open(prog, "rb").read(2) == b"#!"
        ok(f"{what}: {'the new program' if good else 'nothing changes'}", new == good, f"{time.time() - t:.0f}s {out}")
        ok(f"{what}: nothing left over", sorted(os.listdir(f"{L}/inst")) == ["home", "imbo"], os.listdir(f"{L}/inst"))
        return starts

    starts = update("up 20 s, gone 10 s", "flap", True)
    ok("it goes on from where it broke off", len(starts) > 1 and starts == sorted(starts) and starts[1] > 0, starts)
    starts = update("a new version comes out halfway", "flap", True, lambda: (time.sleep(12), release("9.9.10")))
    ok("it is downloaded again, whole", starts.count(0) == 2, starts)
    Shelf.ranges = False
    starts = update("one that can only start over, never up for long enough", "flap", False)
    Shelf.ranges = True
    # Two tries fall into the 10 s without a line; the third asks to go on, then for all of it.
    ok("the last try is a whole one", len(starts) >= 3, starts)
    open(f"{L}/rel/checksums.txt", "w").write(f"{'0' * 64}  {pkg}\n")
    starts = update("a checksum that is wrong", "good", False)
    ok("downloaded twice, then refused", starts == [0, 0], starts)
    release("9.9.9")
    for sh in ("sh", "bash", "dash"):
        if not shutil.which(sh):
            continue
        shutil.rmtree(f"{L}/bin")
        Shelf.asked.clear()
        far = line(shelf.server_port, VIA, "flap")
        r = subprocess.run([sh, f"{HERE}/../install.sh"], capture_output=True, text=True, stdin=subprocess.DEVNULL, start_new_session=True,
                           env={**env, "IMBO_BIN_DIR": f"{L}/bin"}, timeout=150)
        far.kill()
        far.wait()
        starts = [n for path, n in Shelf.asked if path == f"/{pkg}"]
        ok(f"install.sh with {sh}: goes on from there as well", "installed" in r.stdout + r.stderr and starts[1:] and starts[1] > 0,
           f"{starts} {P.ANSI.sub('', r.stdout + r.stderr)}")


def part_files():
    """Attachments at 30 KB/s on a line that is up 20 s and gone 10 s."""
    global TC
    TC = "NET-008"
    begin()
    line(VIA, PORT + 2)
    direct = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def flap(on):
        direct.open(f"http://127.0.0.1:{PORT + 2}/_net?mode={'flap' if on else 'good'}&reset=1", timeout=5).read()
        mode("narrow" if on else "good")

    through(PORT + 2)
    D.stop_daemon("alice")
    D.start_daemon("alice")
    for name, size in (("d", 450_000), ("e", 450_000), ("f", 1_200_000)):
        open(f"{L}/{name}.bin", "wb").write(os.urandom(size))
    flap(True)
    time.sleep(10)
    took, code, out = run("send", "bob", "up", "--file", f"{L}/d.bin")
    ok("15 s to send, 10 s before the line goes: it arrives, once", code == 0 and took > 15 and got("bob", "up") == 1, f"{took:.0f}s {out}")
    flap(False)
    for body, name in (("down", "e"), ("long", "f")):
        P.imbo("bob", "send", "alice", body, "--file", f"{L}/{name}.bin")
    n = {body: re.search(rf"#(\d+)", x)[1] for x in [run("inbox")[2]] for body, x in zip(("down", "long"), re.split(r"(?=#\d)", x)[1:])}
    flap(True)
    time.sleep(10)
    took, code, out = run("get", n["down"])
    ok("15 s to fetch, 10 s before the line goes: it comes", code == 0 and took > 15, f"{took:.0f}s {out}")
    took, code, out = run("get", n["long"])
    ok("too long for any 20 s: given up after three", code == 1 and took < 120, f"{took:.0f}s {out}")
    took, code, out = run("send", "bob", "long up", "--file", f"{L}/f.bin")
    ok("the same for one that is sent", code == 1 and took < 120 and not got("bob", "long up"), f"{took:.0f}s {out}")
    flap(False)
    left = glob.glob(f"{L}/alice/files/*/.*.part") + glob.glob(f"{L}/alice/outbox/*/*")
    ok("nothing half done is left on the computer", not left, left)
    took, code, out = run("get", n["long"])
    ok("on a good line it comes", code == 0, f"{took:.0f}s {out}")


def part_asks():
    """Approvals and new sessions while the line is dead."""
    global TC
    TC = "NET-009"
    A, S = load("ask-tests"), load("spawn-tests")
    app = S.begin()
    line(PORT, VIA)
    through(VIA)
    S.restart()
    try:
        for m, how, most in (("deaf", ("failed", "lost"), 45), ("hang", ("started", None), 15), ("flap", ("started", None), 20),
                             ("e502", ("started", None), 5), ("slow-10", ("started", None), 40)):
            mode(m)
            if m in ("hang", "flap"):
                time.sleep(20.5)
            elif m == "deaf":
                time.sleep(16)
            t = time.time()
            # Cut 0.5 seconds ago for 10, `flap` lets the computer back on its
            # try 15.5 seconds after the cut.
            s, r = S.opens(app, f"{m} hi", S.computer(app, 25)["id"], folder=f"{S.H}/code/shop")
            v = S.done(app, r["id"], 120) if s < 300 else r
            took = time.time() - t
            ok(f"{m}: a session opened from the phone: {how[0]}", s < 300 and S.how(v) == how and took < most, f"{took:.1f}s {s} {S.how(v) if s < 300 else r}")
            mode("good")
            opened = how[0] == "started"
            wait(lambda: any(f"{m} hi" in x for x in S.lines("heard")), 90 if opened else 20)
            n = sum(f"{m} hi" in x for x in S.lines("heard"))
            ok(f"{m}: " + ("it has the first words once" if opened else "and none opens behind it"), n == opened, n)
            wait(lambda: S.status()["connected"], 60)
        mode("slow-10")
        device = S.computer(app)["id"]
        for what, do in (("a tool connected", lambda: A.local(op="tools_changed")), ("opening from the phone off", lambda: S.switch(False)),
                         ("and on again", lambda: S.switch(True))):
            do()
            t, off, said = time.time(), 0, None
            while time.time() - t < 14:
                c = next(d for d in S.call("GET", "/v1/devices", bearer=app)[1]["devices"] if d["id"] == device)
                off += not c["online"]
                if said is None and bool(c.get("spawn")) == (what != "opening from the phone off"):
                    said = time.time() - t
                time.sleep(0.1)
            ok(f"{what} on a slow line: the computer stays online", not off, f"away {off / 10:.1f}s")
            ok(f"{what} on a slow line: known at once", said is not None and said < 2, said)
    finally:
        for p in A.KIDS:
            p.kill()


def main():
    try:
        globals()[f"part_{sys.argv[1]}"]()
    finally:
        for p in KIDS:
            p.kill()
        subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    main()
