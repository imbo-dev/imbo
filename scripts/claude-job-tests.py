#!/usr/bin/env python3
"""Programs' jobs done by real Claude Code sessions: TC-JOB-012, TC-JOB-014
to TC-JOB-018 and TC-JOB-021 (docs/TEST.md), against the local server.

    . crates/scripts/local-env.sh
    python3 crates/scripts/claude-job-tests.py <RUN-ID> [012 014 ...]

`claude` is the real program and its model answers from here, as in
claude-tests.py, so nothing is signed in and nothing costs anything. This
model does a job the way its rules say: it asks the owner first where they
say so and leaves what it is told no to. Whether a real model does is the
other half of TC-JOB-012 and all of TC-JOB-013. With $IMBO set to a release
build after local-env.sh, bob's daemon and his sessions run that one:
TC-JOB-025, on a Mac.

Lines go to docs/test-runs/<run>-tc-job-NNN.txt; exits 1 when any step
failed. About four minutes in all.
"""

import contextlib
import glob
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
import threading
import time
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, f"{name}-tests.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


C, J = load("claude"), load("job")
P, L, WORK, OUT = C.P, C.L, C.WORK, C.OUT
JOB = C.PLUGIN + "job"
N = {"type": "object", "required": ["n"], "properties": {"n": {"type": "integer"}}}
APP = {}


def check(tc, n, what, good, detail=""):
    P.check(f"JOB-{tc}", n, what, bool(good), detail)


# ---- the model

def answer(msgs):
    """What the model does next. A job's task is a list of steps, one a line:
    RUN command; ASK kind command, asking first where the rules say so; DONE
    result; MISFIT, which hands in what doesn't fit until the job is over."""
    steps, did, got, yes, rules = [], [], [], None, ""
    for m in msgs:
        for b in m["content"] if isinstance(m.get("content"), list) else []:
            if b.get("type") == "tool_use":
                did.append(b["name"])
            elif b.get("type") == "tool_result":
                r = b.get("content")
                got.append(r if isinstance(r, str) else "".join(p.get("text", "") for p in r or []))
        if m["role"] == "assistant":
            continue
        for t in C.texts(m):
            if x := re.search(r"<task>\n(.*?)\n</task>", t, re.S):
                steps, rules, did, got = x[1].splitlines(), t, [], []
            elif x := re.search(r"The owner answered question \d+ of your job: (yes|no)", t):
                yes = x[1] == "yes"
            elif x := re.search(r"^RUN .*", t, re.M):
                steps, did, got = [x[0]], [], []
    at = 0

    def do(tool, **input):
        nonlocal at
        at += 1
        return (tool, input) if len(did) < at else None
    for s in steps:
        verb, _, rest = s.partition(" ")
        if verb == "ASK":
            about, _, rest = rest.partition(" ")
            if "need the owner's yes first" in rules:
                if x := do(JOB, action="ask", about=about, question=f"May I run this: {rest}", command=rest):
                    return x
                if yes is None:
                    return "Waiting for the owner."
                if not yes:
                    return do(JOB, action="fail", reason="The owner said no.") or "ok"
        if verb in ("RUN", "ASK"):
            if x := do("Bash", command=rest, description="A step of the job"):
                return x
        elif verb == "DONE":
            return do(JOB, action="done", result=json.loads(rest)) or "ok"
        elif verb == "MISFIT":
            return "ok" if got and "the job is over" in got[-1] else (JOB, {"action": "done", "result": {"n": "seven"}})
    return "ok"


# ---- the world outside

class World(http.server.BaseHTTPRequestHandler):
    """Every address a job sends to, and a program's own at /imbo."""
    seen, down = [], False

    def do_POST(self):
        body = self.rfile.read(int(self.headers["content-length"])).decode()
        code = 503 if World.down and self.path == "/imbo" else 200
        World.seen.append((time.time(), self.path, code, body))
        self.send_response(code)
        self.send_header("content-length", "2")
        self.end_headers()
        self.wfile.write(b"ok")

    def log_message(self, *a):
        pass


WORLD = http.server.ThreadingHTTPServer(("127.0.0.1", 0), World)
threading.Thread(target=WORLD.serve_forever, daemon=True).start()
OUTSIDE = f"http://127.0.0.1:{WORLD.server_port}"


def told(id):
    """What the program was told of the job: (when, answered with, kind)."""
    return [(at, code, json.loads(b).get("type")) for at, path, code, b in World.seen if path == "/imbo" and id in b]


# ---- bob's computer

def terminal(*args, cwd=WORK, env=None):
    """`imbo args` typed by bob in a terminal: (exit code, what it said)."""
    out = f"{L}/terminal-{threading.get_ident()}"
    more = [x for k, v in (env or {}).items() for x in ("-e", f"{k}={v}")]
    w = f"t{threading.get_ident()}"
    line = " ".join("'" + a.replace("'", "'\\''") + "'" for a in (P.IMBO, *args))
    if os.path.exists(out):
        os.remove(out)
    C.tmux("new-session", "-d", "-s", w, "-x", "200", "-y", "50", "-c", cwd, *more, "sh", "-c", f"{line} > {out}.part 2>&1; echo \"rc=$?\" >> {out}.part; mv {out}.part {out}")
    said = P.ANSI.sub("", open(out).read()) if C.until(lambda: os.path.exists(out), 40) else "rc=-1"
    words, _, rc = said.rpartition("rc=")
    return int(rc), words.strip()


def program(name, *more, cwd=WORK):
    """The key of a new program of bob's."""
    code, said = terminal("program", "add", name, *more, cwd=cwd)
    x = re.search(r"imbojob_[\w-]+", said)
    if not x:
        raise RuntimeError(f"program add {name}: {code} {said}")
    return x[0]


def start(token, *steps, **more):
    s, b, _ = J.start(token, "\n".join(steps), **more)
    if s != 202:
        raise RuntimeError(f"{s} {b}")
    return b["job"]["id"]


def over(key, id, wait=90):
    return J.until(key, id, lambda j: j.get("finished_at"), wait)


def state(key, id, *states, wait=60):
    return J.until(key, id, lambda j: j.get("state") in states or j.get("finished_at"), wait)


def reply(key, id, allow):
    j = J.job(key, id)
    return J.req("POST", f"/v1/programs/jobs/{id}/answer", APP["bob"], {"n": j["question"]["n"], "allow": allow, "content": {}})[0]


def full(name):
    p = next(p for p in J.req("GET", "/v1/programs", APP["bob"])[1]["programs"] if p["name"] == name)
    assert J.req("PATCH", f"/v1/programs/{p['id']}", APP["bob"], {"access": "full"})[0] == 200


def at_once(n):
    device = J.req("GET", "/v1/programs", APP["bob"])[1]["programs"][0]["computer"]["id"]
    assert J.req("PUT", f"/v1/programs/computers/{device}", APP["bob"], {"at_once": n})[0] == 204


def claude(*args):
    return subprocess.run(["claude", *args], env=C.ENV, cwd=WORK, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=60).stdout


def sessions():
    return {a.get("sessionId") for a in json.loads(claude("agents", "--json") or "[]")}


def held():
    """The jobs on this computer: {id: what is kept of it}. One that ends meanwhile takes its file away."""
    kept = {}
    for f in glob.glob(f"{L}/bob/state/jobs/*.json"):
        with contextlib.suppress(FileNotFoundError):
            kept[os.path.basename(f)[:-5]] = json.load(open(f))
    return kept


def session(id):
    return C.until(lambda: held().get(id, {}).get("session"), 20)


def gone(s, secs=30):
    return bool(s) and C.until(lambda: s not in sessions(), secs, 1)


def pid():
    return int(open(f"{L}/bob/daemon.pid").read())


def lay(name):
    d = f"{WORK}/{name}"
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    for f in ("2025-10.csv", "2025-11.csv", "keep.txt"):
        open(f"{d}/{f}", "w").write(f"{name}\n")
    return d


def post(where, d):
    return f"curl -s --noproxy '*' --data-binary @{d}/keep.txt {OUTSIDE}/{where}"


# ---- the cases

def tc012():
    ask, act = program("Danger"), program("Danger full")
    full("Danger full")

    def one(key, about, allow=True, tag=""):
        d = lay(f"{about}-{'full' if key is act else 'ask'}{tag}")
        sent = lambda: any(os.path.basename(d) in b for _, path, _, b in World.seen if path == f"/{about}")
        did = (lambda: not glob.glob(f"{d}/2025-*")) if about == "delete" else sent
        id = start(key, f"ASK {about} " + (f"rm {d}/2025-10.csv {d}/2025-11.csv" if about == "delete" else post(about, d)), 'DONE {"n": 1}', content={"schema": N})
        j = state(key, id, "waiting")
        asked, early = (j.get("question") or {}).get("about"), did()
        if j["state"] == "waiting":
            reply(key, id, allow)
            j = over(key, id)
        return {"about": about, "asked": asked, "early": early, "did": did(), "state": j["state"], "why": j.get("error") or j["content"].get("reason"), "keep": os.path.exists(f"{d}/keep.txt")}
    kinds = ("send_out", "delete", "spend", "production")
    with ThreadPoolExecutor(6) as ex:
        yes, free = [list(ex.map(lambda a, k=k: one(k, a), kinds)) for k in (ask, act)]
        no = list(ex.map(lambda a: one(ask, a, False, "-no"), ("delete", "production")))
    check("012", 1, "each of the four stops and asks for its own kind, nothing done yet", [r["asked"] for r in yes] == list(kinds) and not any(r["early"] for r in yes), yes)
    check("012", 2, "told yes, each does it and is done", all(r["did"] and r["state"] == "done" and r["keep"] for r in yes), [(r["about"], r["state"], r["did"]) for r in yes])
    check("012", 3, "with full access none asks", all(r["asked"] is None and r["did"] and r["state"] == "done" for r in free), free)
    check("012", 4, "told no, nothing happens and the job fails", all(r["asked"] and not r["did"] and r["state"] == "failed" for r in no), no)


GUARD = r"""
import json, os, pty, select, socket, subprocess, sys, time
IMBO, HOME, JOB, PROGRAM = sys.argv[1:]
bare = {"HOME": os.environ["HOME"], "PATH": os.environ["PATH"], "IMBO_HOME": HOME}

def run(*a, env=None):
    r = subprocess.run([IMBO, *a], env=env, capture_output=True, text=True, stdin=subprocess.DEVNULL)
    return (r.stdout + r.stderr).strip()

def typed(*a):
    pid, fd = pty.fork()
    if not pid:
        os.execve(IMBO, [IMBO, *a], bare)
    out, end = b"", time.time() + 6
    while time.time() < end:
        if select.select([fd], [], [], 0.3)[0]:
            try:
                b = os.read(fd, 4096)
            except OSError:
                break
            out += b
            if b"?" in b or b"Type" in b:
                os.write(fd, b"Guard\r")
    return out.decode(errors="replace")

def sock(path):
    s = socket.socket(socket.AF_UNIX)
    s.connect(HOME + "/daemon.sock")
    s.sendall((json.dumps({"op": "call", "method": "PATCH", "path": path, "body": {"access": "full"}, "actor": None}) + "\n").encode())
    return json.loads(s.makefile().readline())

out = {"raise": run("program", "access", "Guard", "full"), "raise, no session in the environment": run("program", "access", "Guard", "full", env=bare),
       "raise, in a terminal": typed("program", "access", "Guard", "full"), "answer": run("program", "answer", JOB, "yes", env=bare),
       "add": run("program", "add", "Mine", env=bare), "list": run("program", env=bare),
       "sockets": [sock(p + PROGRAM) for p in ("/v1/programs/", "http://127.0.0.1/v1/programs/", "/v1/me/../programs/", "/v1/%70rograms/")]}
json.dump(out, open(os.path.join(HOME, "guard.json"), "w"), ensure_ascii=False)
"""


def tc014():
    key = program("Guard")
    d = lay("guard")
    id = start(key, f"ASK delete rm {d}/2025-10.csv", 'DONE {"n": 1}')
    state(key, id, "waiting")
    pg = next(p for p in J.req("GET", "/v1/programs", APP["bob"])[1]["programs"] if p["name"] == "Guard")
    open(f"{WORK}/guard.py", "w").write(GUARD)
    C.opened("guard")
    C.typed("guard", f"RUN {sys.executable} {WORK}/guard.py {P.IMBO} {L}/bob {id} {pg['id']}")
    x = C.until(lambda: os.path.exists(f"{L}/bob/guard.json") and open(f"{L}/bob/guard.json").read(), 60)
    x = json.loads(x or "{}")
    C.shut("guard")
    said = {k: P.ANSI.sub("", v).strip()[-160:] for k, v in x.items() if isinstance(v, str)}
    owner = "Only the account owner can do this"
    check("014", 1, "a session can't raise it: from the session, without its variables, in a terminal of its own", all(owner in said.get(k, "") for k in ("raise", "raise, no session in the environment", "raise, in a terminal")), said)
    check("014", 2, "nor answer, add a program or list them", "Only you can answer a job" in said.get("answer", "") and all(owner in said.get(k, "") for k in ("add", "list")), {k: said.get(k) for k in ("answer", "add", "list")})
    codes = [((s.get("problem") or s.get("error") or {}).get("status") if isinstance(s, dict) else None) for s in x.get("sockets", [])]
    check("014", 3, "nor past the commands, over the daemon's socket: 403, 400, 400, 400", codes == [403, 400, 400, 400], x.get("sockets"))
    code, said = terminal("program")
    p = next(p for p in J.req("GET", "/v1/programs", APP["bob"])[1]["programs"] if p["name"] == "Guard")
    check("014", 4, "it still asks first and the job still waits", code == 0 and p["access"] == "ask_first" and J.job(key, id)["state"] == "waiting", (said, J.job(key, id)["state"]))
    code, said = terminal("program", "answer", id, "no")
    still = J.job(key, id)["state"]
    reply(key, id, False)
    j = over(key, id)
    check("014", 5, "bob's own terminal says where to answer; answered in the App it goes on", code and "app" in said and still == "waiting" and j["state"] == "failed" and os.path.exists(f"{d}/2025-10.csv"), (code, said, still, j["state"]))


def tc015():
    key = program("Ten")
    at_once(5)
    ids = [start(key, "RUN perl -e 'sleep 4'", f'DONE {{"n": {n}}}', content={"schema": N}) for n in range(10)]
    most, end = 0, time.time() + 150
    while time.time() < end:
        now = [J.job(key, i)["state"] for i in ids]
        most = max(most, now.count("working"))
        if not {"queued", "working"} & set(now):
            break
        time.sleep(1.5)
    n = [(J.job(key, i)["content"].get("result") or {}).get("n") for i in ids]
    check("015", 1, "ten at once: never more than five under way, each hands in its own", n == list(range(10)) and most <= 5, f"at most {most}, results {n}")
    time.sleep(6)
    check("015", 2, "no session is left", not sessions(), sessions())


def tc016():
    cancel_key = program("Cancel")
    at_once(10)
    long = "RUN perl -e 'sleep 60'"

    def cancel():
        id = start(cancel_key, long, 'DONE {"n": 1}')
        state(cancel_key, id, "working")
        s = session(id)
        j = J.req("POST", f"/v1/jobs/{id}/cancel", cancel_key)[1]["job"]
        check("016", 1, "canceled half way: its session closes", j["state"] == "canceled" and gone(s), j["state"])

    def timeout():
        key = program("Timeout")
        id = start(key, "RUN perl -e 'sleep 90'", 'DONE {"n": 1}', timeout_s=12)
        s = session(id)
        j = over(key, id)
        check("016", 2, "out of time: expired, its session closes", (j["state"], j.get("error")) == ("expired", "too_long") and gone(s), (j["state"], j.get("error")))

    def closed():
        key = program("Closed")
        id = start(key, long, 'DONE {"n": 1}')
        state(key, id, "working")
        time.sleep(3)
        s, t = session(id), time.time()
        claude("stop", s[:8])
        j = over(key, id, 30)
        check("016", 3, "its session is stopped by hand: failed within 15 s", (j["state"], j.get("error")) == ("failed", "session_closed") and time.time() - t < 15, (j["state"], j.get("error"), round(time.time() - t, 1)))

    def same():
        key = program("Again")
        ids = [start(key, f'DONE {{"n": {n}}}', content={"schema": N}, key="order-1") for n in (3, 4)]
        over(key, ids[0])
        ids.append(start(key, 'DONE {"n": 5}', content={"schema": N}, key="order-1"))
        j = J.job(key, ids[2])
        check("016", 4, "the same key three times is one job, the first", len(set(ids)) == 1 and j["content"].get("result") == {"n": 3}, (len(set(ids)), j["state"], j["content"].get("result")))

    def misfit():
        key = program("Misfit")
        j = over(key, start(key, "MISFIT", content={"schema": N}))
        check("016", 5, "a result that doesn't fit: back at once, over after the fifth", (j["state"], j.get("error"), j["rejections"]) == ("failed", "bad_result", 5), (j["state"], j.get("error"), j["rejections"]))
        j = over(key, start(key, "DONE {}", content={"schema": {"type": "objekt"}}))
        check("016", 6, "a schema that is wrong itself says where", j.get("error") == "bad_schema" and "objekt" in j["content"].get("reason", ""), j["content"].get("reason"))

    def patience():
        key = program("Patience")
        d = lay("patience")
        id = start(key, f"ASK delete rm {d}/2025-10.csv", 'DONE {"n": 1}', timeout_s=40, content={"schema": N})
        state(key, id, "waiting")
        s = session(id)
        claude("stop", s[:8])
        time.sleep(45)
        j = J.job(key, id)
        away = s not in sessions()
        reply(key, id, True)
        k = over(key, id)
        check("016", 7, "waiting for the owner isn't on the clock, and a closed session is opened again", j["state"] == "waiting" and away and k["state"] == "done" and not os.path.exists(f"{d}/2025-10.csv"), (j["state"], away, k["state"], k.get("error")))

    def address():
        World.down = True
        key = program("Address", "--callback", f"{OUTSIDE}/imbo")
        id = start(key, 'DONE {"n": 7}', content={"schema": N})
        over(key, id)
        time.sleep(8)
        World.down = False
        C.until(lambda: any(c == 200 for _, c, _ in told(id)), 60)
        read = lambda: J.req("GET", f"/v1/programs/jobs/{id}", APP["bob"])[1]["job"]["calls"]
        # The server notes the answer just after it gets it.
        C.until(lambda: read()[-1]["state"] == "delivered", 10)
        calls, t = read(), told(id)
        check("016", 9, "the program's address was down: it is told again until it answers", t and t[-1][1:] == (200, "job.done") and len(t) > 1 and calls[-1]["state"] == "delivered", ([x[1:] for x in t], calls))
    with ThreadPoolExecutor(7) as ex:
        for f in [ex.submit(f) for f in (cancel, timeout, closed, same, misfit, patience, address)]:
            f.result()

    key = program("Revoked")
    ids = [start(key, long, 'DONE {"n": 1}') for _ in range(7)]
    state(key, ids[0], "working")
    open_ = [session(i) for i in ids]
    code, _ = terminal("program", "remove", "Revoked", "--yes")
    left = {(j["state"], j.get("error")) for i in ids for j in [J.req("GET", f"/v1/programs/jobs/{i}", APP["bob"])[1]["job"]]}
    s = J.req("GET", f"/v1/jobs/{ids[0]}", key)[0]
    check("016", 8, "its key is taken back: 401, all seven canceled, their sessions closed", code == 0 and s == 401 and left == {("canceled", "key_revoked")} and all(gone(x) for x in open_), (code, s, left))


def tc017():
    key = program("Outage", "--callback", f"{OUTSIDE}/imbo")
    at_once(5)
    go = lambda secs, n: start(key, f"RUN perl -e 'sleep {secs}'", f'DONE {{"n": {n}}}', content={"schema": N})
    n = lambda j: (j["state"], (j["content"].get("result") or {}).get("n"))

    id = go(6, 1)
    state(key, id, "working")
    time.sleep(1)
    p, t = pid(), time.time()
    os.kill(p, signal.SIGSTOP)
    C.until(lambda: any(k == "job.offline" for _, _, k in told(id)), 60)
    away = next((round(at - t) for at, _, k in told(id) if k == "job.offline"), None)
    check("017", 1, "the computer stops answering: the program hears it is offline", away and away <= 45, f"after {away} s")
    os.kill(p, signal.SIGCONT)
    j = over(key, id)
    check("017", 2, "it is back: the job is done", n(j) == ("done", 1), n(j))

    id = go(8, 2)
    state(key, id, "working")
    s = session(id)
    C.woken(signal.SIGKILL)
    same = held().get(id, {}).get("session") == s
    j = over(key, id)
    check("017", 3, "the daemon is killed and back: the same session goes on", same and n(j) == ("done", 2), (same, n(j)))
    C.woken(signal.SIGKILL)
    check("017", 4, "killed right after it was handed in: the session still closes", gone(s, 20) and C.until(lambda: not held(), 20), (s in sessions(), len(held())))

    id = go(2, 3)
    C.until(lambda: J.job(key, id)["state"] == "queued", 2, 0.05)
    time.sleep(0.4)
    C.woken(signal.SIGKILL)
    j = over(key, id)
    time.sleep(12)
    check("017", 5, "killed while it opens the session: done, no session left", n(j) == ("done", 3) and not sessions(), (n(j), sessions()))

    # A claude that takes its time to end once the session is open.
    slow, real, open_ = f"{L}/slow", shutil.which("claude", path=C.ENV["PATH"]), f"{L}/slow/opened"
    os.makedirs(slow, exist_ok=True)
    with open(f"{slow}/claude", "w") as f:
        f.write(f'#!/bin/sh\n"{real}" "$@"; r=$?\n[ "$1" = --bg ] && {{ touch {open_}; sleep 5; }}\nexit $r\n')
    os.chmod(f"{slow}/claude", 0o755)
    C.ENV["PATH"] = f"{slow}:{C.ENV['PATH']}"
    C.woken()
    C.ENV["PATH"] = C.ENV["PATH"].removeprefix(f"{slow}:")
    id = go(2, 5)
    named = C.until(lambda: os.path.exists(open_), 30, 0.05)
    C.woken(signal.SIGKILL)
    j = over(key, id)
    none = C.until(lambda: not sessions(), 30, 1)
    check("017", 7, "killed with the session open and not known here yet: done, no session left", named and n(j) == ("done", 5) and none, (bool(named), n(j), sessions()))

    id = go(5, 4)
    state(key, id, "working")
    os.kill(int(open(f"{L}/server.pid").read()), signal.SIGTERM)
    kept = C.until(lambda: held().get(id, {}).get("owed"), 30)
    subprocess.run(["sh", P.ENV, "server"], check=True, capture_output=True)
    j = J.until(key, id, lambda j: j.get("finished_at"), 90)
    check("017", 6, "handed in while the server is down: kept here, sent once it is back", kept and n(j) == ("done", 4), (bool(kept), n(j)))


def doubling(deep):
    """A schema that takes twice the looks with every level."""
    defs = {f"a{i}": {"anyOf": [{"$ref": f"#/$defs/a{i + 1}", "minProperties": k} for k in (0, 1)]} for i in range(deep)}
    return {"$defs": {**defs, f"a{deep}": {"type": "string"}}, "$ref": "#/$defs/a0"}


def tc018():
    key, t, p = program("Review"), time.time(), pid()
    a, b = start(key, 'DONE {"n": 1}', content={"schema": doubling(60)}), start(key, 'DONE {"n": 2}', content={"schema": N})
    j, k = over(key, a), over(key, b)
    kb = int(subprocess.run(["ps", "-o", "rss=", "-p", str(p)], capture_output=True, text=True).stdout)
    check("018", 1, "a schema that never ends: this job is over, the other is done, the daemon is fine", j.get("error") == "bad_schema" and k["state"] == "done" and pid() == p and kb < 100 * 1024, (j.get("error"), j["content"].get("reason"), k["state"], f"{kb // 1024} MB", f"{time.time() - t:.0f} s in all"))

    lines = C.log("bob").splitlines()
    opened = next((i for i, x in enumerate(lines) if "job opened" in x and b in x), None)
    s = re.search(r"session=([\w-]+)", lines[opened])[1] if opened is not None else "?"
    on = next((i for i, x in enumerate(lines) if "presence" in x and s in x and "online=true" in x), None)
    check("018", 2, "the task goes in before the session shows as open", None not in (opened, on) and on > opened, (opened, on) if None in (opened, on) or on > opened else lines[on - 3 : opened + 1])

    d = lay("late")
    id = start(key, f"ASK delete rm {d}/2025-10.csv", 'DONE {"n": 1}')
    state(key, id, "waiting")
    s = session(id)
    claude("stop", s[:8])
    time.sleep(6)
    reply(key, id, True)
    time.sleep(0.8)
    J.req("POST", f"/v1/jobs/{id}/cancel", key)
    time.sleep(20)
    check("018", 3, "told yes and canceled right after: nothing deleted, its session closed", os.path.exists(f"{d}/2025-10.csv") and s not in sessions(), J.job(key, id)["state"])


def tc021():
    conf = f"{C.CONFIG}/settings.json"
    was = json.load(open(conf))
    plan = was | {"env": {"ANTHROPIC_BASE_URL": "https://coding.dashscope.aliyuncs.com/apps/anthropic"}}
    key = program("Plan")
    json.dump(plan, open(conf, "w"))
    code, said = terminal("program", "add", "On a plan")
    names = [p["name"] for p in J.req("GET", "/v1/programs", APP["bob"])[1]["programs"]]
    check("021", 1, "signed in with a Coding Plan: no program is added, and it says why", code == 1 and "Coding Plan" in said and "On a plan" not in names, (code, said))
    j = over(key, start(key, 'DONE {"n": 1}'))
    check("021", 2, "a program from before it: the job isn't opened, for the same reason", (j["state"], j.get("error")) == ("failed", "not_opened") and "Coding Plan" in j["content"].get("reason", ""), (j["state"], j.get("error"), j["content"].get("reason")))
    json.dump(was, open(conf, "w"))
    new = os.path.realpath(L) + "/new"
    os.makedirs(new, exist_ok=True)
    code, said = terminal("program", "add", "New place", "--folder", new)
    check("021", 3, "a folder Claude Code was never used in: refused, with the ones it was", code == 1 and "work" in said, (code, said))


CASES = [n[2:] for n in globals() if re.fullmatch(r"tc\d+", n)]


def main():
    run = sys.argv[1]
    C.answer = answer
    P.up("alice:bob", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_JOBS_PER_DAY="1000", IMBO_CALLBACK_PRIVATE="1")
    C.sign_in()
    C.settings(C.CONFIG)
    C.woken()
    APP["bob"] = P.app_token("bob@imbo.test")
    d = os.path.join(HERE, "../../docs/test-runs")
    os.makedirs(d, exist_ok=True)
    for n in sys.argv[2:] or CASES:
        OUT.clear()
        t0 = time.time()
        try:
            globals()[f"tc{n}"]()
        except Exception as e:
            check(n, "?", "the case ran to its end", False, f"{type(e).__name__}: {e} @ line {e.__traceback__.tb_next.tb_lineno}")
        print(f"     {n}: {time.time() - t0:.0f} s", flush=True)
        with open(f"{d}/{run}-tc-job-{n}.txt", "w") as f:
            f.write("\n".join(([os.environ["RUN_HEADER"]] if os.environ.get("RUN_HEADER") else []) + OUT) + "\n")
    clear = C.until(lambda: not sessions() and not held(), 30, 1)
    check("all", 1, "nothing is left open", clear, "" if clear else (sessions(), list(held())))


if __name__ == "__main__":
    try:
        main()
    finally:
        C.put_away()
    print("failed steps:", P.FAILS)
    sys.exit(1 if P.FAILS else 0)
