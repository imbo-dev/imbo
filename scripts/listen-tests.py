#!/usr/bin/env python3
"""TC-071 to TC-074 (docs/TEST.md): `imbo wait`, for tools whose sessions
listen for messages instead of having them put in (REQ-036): what a notice
says, when messages wait, two listeners, and which session a listener is for.
Against the local server; the tools are played by local-op.py.

    . crates/scripts/local-env.sh
    python3 crates/scripts/listen-tests.py <RUN-ID> [071 072 073 074]

The cases share one `local-env.sh up alice:bob`, with sessions of their own.
Each writes its lines to docs/test-runs/<run>-tc-NNN.txt; exits 1 when any
step failed. Under a minute.
"""

import importlib.util
import json
import os
import re
import signal
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("parity", os.path.join(HERE, "parity-tests.py"))
P = importlib.util.module_from_spec(spec)
spec.loader.exec_module(P)
L, OUT, check, imbo = P.L, P.OUT, P.check, P.imbo
LOCAL = [sys.executable, os.path.join(HERE, "local-op.py"), f"{L}/bob"]
NOTICE = "Imbo: 1 new message(s) from alice"


def until(f, limit, every=0.2):
    end = time.time() + limit
    while True:
        v = f()
        if v or time.time() > end:
            return v
        time.sleep(every)


def op(*args):
    """The daemon's reply to one request, or what local-op.py printed."""
    out = subprocess.run([*LOCAL, *args], capture_output=True, text=True).stdout.strip()
    return json.loads(out) if out.startswith("{") else out


class Window:
    """A command that runs in a window of its own."""

    def __init__(self, cmd, **kw):
        self.p = subprocess.Popen(cmd, text=True, stdin=subprocess.DEVNULL, start_new_session=True, **{"stdout": subprocess.PIPE, "stderr": subprocess.DEVNULL, **kw})
        self.began = time.time()

    def waits(self, secs=1):
        """Whether it is still there after `secs`, with nothing printed."""
        time.sleep(secs)
        return self.p.poll() is None

    def ends(self, limit):
        """(what it printed, its exit code) if it ends within `limit` seconds."""
        try:
            out, _ = self.p.communicate(timeout=limit)
        except subprocess.TimeoutExpired:
            return None, None
        return (out or "").strip(), self.p.returncode

    def close(self):
        if self.p.poll() is None:
            self.p.kill()
        self.p.wait()


def listens(z):
    """(listening, stalled) of the ZCode or Cursor session `z`."""
    b = op("listening", "cursor" if "-" in z else "zcode", z)["body"]
    return b["listening"], b["stalled"]


def wait(*args):
    return Window([*LOCAL, "wait", *args])


def session(short, who="bob"):
    """The line of bob's session `short` in `imbo status` (bob) or `imbo contact list` (alice)."""
    out = imbo(who, *(["status"] if who == "bob" else ["contact", "list"]))[1]
    return next((l.strip() for l in out.splitlines() if short in l), "")


def waiting(short):
    """What bob's inbox lists under the session `short`."""
    found, on = [], False
    for l in imbo("bob", "inbox")[1].splitlines():
        if l and not l.startswith(" "):
            on = short in l
        elif on:
            found.append(l.strip())
    return found


def tool(name, args, who):
    r = subprocess.run([sys.executable, os.environ["M"], f"{L}/bob", name, json.dumps(args), "--session", who], capture_output=True, text=True)
    return r.stdout.strip()


def tc071():
    z = "sess_tc071a071001"
    a = wait("zcode", z, "--timeout", "120")
    check("071", 1, "it prints nothing and waits", a.waits(), "waiting")
    r = listens(z)
    seen = until(lambda: (lambda l: l if "●" in l else "")(session("071001", "alice")), 7)
    mine = session("071001")
    check("071", 2, "it counts as listening, and alice sees it online", r == (True, False) and "ZCode" in seen and "listening" in mine, f"{r} | {seen} | {mine}")
    c, out = imbo("alice", "send", "bob/071001", "收到请回复 T71")
    check("071", 3, "alice sends to it", c == 0 and "1 session" in out, out)
    said, code = a.ends(5)
    text = json.loads(said or "{}").get("text", "")
    check("071", 4, "within 5 s one notice, without the words, and it ends", said and len(said.splitlines()) == 1 and NOTICE in text and "inbox" in text and "T71" not in said and code == 0, (code, said))
    q = waiting("071001")
    check("071", 5, "the message still waits", any("收到请回复 T71" in l for l in q), q)
    got = tool("inbox", {}, f"zcode:{z}")
    check("071", 6, "the agent's inbox has it", "收到请回复 T71" in got and "alice" in got, got)
    check("071", 7, "nothing waits any more", not waiting("071001"), imbo("bob", "inbox")[1])


def tc072():
    z = "sess_tc072a072001"
    r = op("register", "zcode", z, open(f"{L}/bob/daemon.pid").read().strip())
    seen = until(lambda: (lambda l: l if "●" in l else "")(session("072001", "alice")), 7)
    check("072", 1, "registered, online for alice", r.get("ok") is True and seen, f"{r} | {seen}")
    c, out = imbo("alice", "send", "bob/072001", "T72")
    time.sleep(3)
    mine, q = session("072001"), waiting("072001")
    check("072", 2, "it waits for the session's next prompt", c == 0 and "on next prompt" in mine and "T72" in q, f"{out} | {mine} | {q}")
    for n in (3, 4):
        w = wait("zcode", z, "--timeout", "10")
        said, code = w.ends(9)
        check("072", n, "a listener is told at once", code == 0 and NOTICE in (said or "") and time.time() - w.began < 3, (f"{time.time() - w.began:.1f} s", said))
    said, code = wait("zcode", z, "--timeout", "10").ends(15)
    check("072", 5, "the third one is told nothing in 10 s", said == "timeout", (code, said))
    r = op("hook-prompt", "zcode", z)
    text = (r.get("body") or {}).get("context") or ""
    check("072", 6, "the next prompt brings it", text.startswith("Imbo: 1 new message(s) from other sessions") and "T72" in text, text)
    check("072", 7, "nothing waits any more", until(lambda: not waiting("072001"), 3), imbo("bob", "inbox")[1])


def tc073():
    c1, c2 = "73737373-aaaa-bbbb-cccc-000000073011", "73737373-aaaa-bbbb-cccc-000000073012"
    z, z2 = "sess_tc073a073021", "sess_tc073b073022"
    cursor = subprocess.Popen(["sleep", "900"])
    pid = str(cursor.pid)
    r = [op("register", "cursor", s, pid) for s in (c1, c2)]
    check("073", 1, "two Cursor sessions of one process", all(x.get("ok") is True for x in r), r)
    args = ("--pid", pid, "--timeout", "120")
    a = wait("cursor", c1, *args)
    check("073", 2, "A waits", a.waits(), "waiting")
    b = wait("cursor", c1, *args)
    said = a.ends(3)
    check("073", 3, "B takes A's place", said == ('{"already":false}', 0) and b.waits(), said)
    c = wait("cursor", c2, *args)
    said = b.ends(3)
    check("073", 4, "another session of the process takes B's", said == ('{"already":false}', 0) and c.waits(), said)
    op("unlisten", "cursor", c2)
    said, r = c.ends(3), listens(c2)
    check("073", 5, "unlisten ends C", said == ('{"already":false}', 0) and not r[0], (said, r))
    d = wait("zcode", z, "--timeout", "120")
    d.waits()
    e = wait("zcode", z, "--timeout", "120")
    said = e.ends(3)
    check("073", 6, "in ZCode the first listener stays", said == ('{"already":true}', 0) and d.waits(), said)
    d.p.send_signal(signal.SIGINT)
    d.p.wait()
    check("073", 7, "Ctrl-C ends it", until(lambda: not listens(z)[0], 3), listens(z))
    said = [wait("zcode", z2, "--timeout", "2").ends(6)[0] for _ in range(3)]
    r = listens(z2)
    check("073", 8, "three that ended early: stalled", said == ["timeout"] * 3 and r == (False, True), (said, r))
    cursor.kill()
    cursor.wait()


def tc074():
    sub, main_ = (f"{L}/zb/zcode-bash-Ab12/{s}" for s in ("sess_subagent_agent_1", "sess_tc074a074001"))
    os.makedirs(sub)
    os.makedirs(main_)
    env = {**os.environ, "IMBO_HOME": f"{L}/bob"}

    def runs(log):
        return Window([P.IMBO, "wait"], env=env, stdout=open(log, "w"), stderr=subprocess.STDOUT)

    code = runs(f"{sub}/call_1-stdout.log").ends(10)[1]
    said = open(f"{sub}/call_1-stdout.log").read()
    check("074", 1, "in a subagent it says it isn't needed", code == 1 and "Imbo can't tell which session this imbo wait belongs to" in said and "not in subagents" in said, (code, said.strip()))
    w = runs(f"{main_}/call_2-stdout.log")
    mine = until(lambda: (lambda l: l if "listening" in l else "")(session("074001")), 5)
    check("074", 2, "in the main session it listens for that one", "ZCode" in mine and w.p.poll() is None, mine)
    imbo("alice", "send", "bob/074001", "T74")
    code = w.ends(5)[1]
    said = open(f"{main_}/call_2-stdout.log").read()
    check("074", 3, "a message ends it with a notice", code == 0 and NOTICE in said, (code, said.strip()))
    r = subprocess.run([P.IMBO, "hook", "zcode", "UserPromptSubmit"], text=True, capture_output=True,
                       input=json.dumps({"sessionId": "sess_tc074c074002", "hook_event_name": "UserPromptSubmit", "prompt": "hi"}),
                       env=env | {"CLAUDE_CODE_SESSION_ID": "74747474-aaaa-bbbb-cccc-000000074003", "ZCODE_SESSION_ID": "sess_tc074c074002"})
    mine = until(lambda: session("074002"), 5)
    check("074", 4, "a ZCode hook inside Claude Code is ZCode's", r.returncode == 0 and "ZCode" in mine and not session("074003"), (r.returncode, mine, session("074003")))


CASES = [n[2:] for n in globals() if re.fullmatch(r"tc\d+", n)]


def main():
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    d = os.path.join(HERE, "../../docs/test-runs")
    os.makedirs(d, exist_ok=True)
    P.up("alice:bob")
    for n in want or CASES:
        OUT.clear()
        try:
            globals()[f"tc{n}"]()
        except Exception as e:  # noqa: BLE001 - the other cases still run
            check(n, 0, "it broke", False, f"{type(e).__name__}: {e}")
        open(f"{d}/{run}-tc-{n}.txt", "w").write("\n".join(OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
