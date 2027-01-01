#!/usr/bin/env python3
"""FLOW-BYPASS, FLOW-COMPACT and what FLOW-ACTIVITY says of a turn that was
cut short, against the local server.

    . crates/scripts/local-env.sh
    python3 crates/scripts/controls-tests.py <RUN-ID> [case ...]

The daemon and `imbo hook ask` are the real ones. Claude Code is played as in
ask-tests.py, and Imbo's plugin in its window by a connection that answers the
way the plugin's helper does. Each case starts its own server and seed and
writes its lines to docs/test-runs/<run>-controls-<case>.txt; exits 1 when any
step failed. About a minute in all.
"""

import http.client
import json
import os
import socket
import subprocess
import sys
import threading
import time
import uuid

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
M = __import__("importlib.util").util


def load(name):
    spec = M.spec_from_file_location(name.replace("-", "_"), os.path.join(HERE, f"{name}-tests.py"))
    m = M.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


T, A = load("activity"), load("ask")
T.A, P = A, A.P
T.P = P
CASE, STEP = "", 0
YES = {"behavior": "allow"}


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"controls-{CASE}", STEP, what, bool(good), detail if isinstance(detail, str) else json.dumps(detail, ensure_ascii=False, default=str)[:500])


def agent(token, s):
    return T.agent(token, s.id)


def has(token, s, want, wait=9, **none):
    """Whether the session comes to have all of `want`, as the clients see it."""
    def good():
        a = agent(token, s)
        return all(a.get(k) == v for k, v in want.items())
    A.until(good, wait)
    a = agent(token, s)
    return good(), {k: a.get(k) for k in want}


def post(token, s, what, body=None, id=None, actor=None):
    began = time.time()
    h = {"content-type": "application/json", "authorization": f"Bearer {token}", **({"imbo-actor-session": actor} if actor else {})}
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
    c.request("POST", f"/v1/agents/{id or agent(token, s)['id']}/{what}", json.dumps(body or {}), h)
    r = c.getresponse()
    st, raw = r.status, r.read()
    c.close()
    return st, json.loads(raw) if raw else None, round(time.time() - began, 2)


class Plugin:
    """Imbo's plugin in the session's window, and its helper."""

    def __init__(self, s, compacts=True):
        self.got, self.compacts = [], compacts
        self.takes, self.says = 0, {}
        self.of = s
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(f"{A.HOME}/daemon.sock")
        self.send({"op": "attend", "tool": "claude-code", "pid": s.tool.pid})
        threading.Thread(target=self.serve, daemon=True).start()

    def send(self, v):
        self.s.sendall(json.dumps(v).encode() + b"\n")

    def serve(self):
        try:
            for line in self.s.makefile():
                threading.Thread(target=self.does, args=(json.loads(line),), daemon=True).start()
        except (OSError, ValueError):
            pass

    def does(self, e):
        self.got.append(e)
        if e["op"] == "leave":
            return
        says = {"id": e.get("id"), "model": "claude-opus-5-6", "effort": "high", **({"compacts": True} if self.compacts else {})}
        if e["op"] == "compact":
            time.sleep(self.takes)
            says |= self.says
            if not self.says:
                self.of.wrote(type="user", isCompactSummary=True, message={"role": "user", "content": "This session is being continued."})
        self.send(says)

    def compacted(self):
        return [e for e in self.got if e["op"] == "compact"]


# ---- cases ----


def case_bypass():
    A.up()
    app, bob, pc, made = P.app_token("alice@imbo.test"), P.app_token("bob@imbo.test"), P.computer_token(A.HOME), A.made_here()
    x, y = A.Session(), A.Session(title="另一个", folder="other")
    good, d = has(app, x, {"bypass": False})
    ok("会话开着，写着还没全部允许", good, d)
    h = x.ask()
    c = A.card(app)
    long = x.ask("Bash", command="echo " + "x" * 9000)
    cut = A.until(lambda: next((a for a in A.asks(app) if a.get("partial") and A.is_open(a)), None))
    ok("打开之前，照样出卡片，太长的只送来开头", c and cut, [c, cut])
    h2 = y.ask()
    A.until(lambda: any(a["agent_id"] == agent(app, y)["id"] for a in A.asks(app) if A.is_open(a)))
    me = T.Live(app)
    for who, token, more in (("这台电脑的登录", pc, {}), ("拿它换来的 App 登录", made, {}), ("会话自己", pc, {"actor": f"claude-code:{x.id}"})):
        st, b, _ = post(token, x, "bypass", {"on": True}, id=agent(app, x)["id"], **more)
        ok(f"{who}打不开它", st == 403 and P.typ(b) in ("/errors/owner-unconfirmed", "/errors/forbidden"), [st, b])
    st, b, _ = post(bob, x, "bypass", {"on": True}, id=agent(app, x)["id"])
    ok("别人也不行", st == 404, b)
    ok("这几下都没改动", agent(app, x)["bypass"] is False, "")
    st, b, took = post(app, x, "bypass", {"on": True})
    ok("本人在手机上打开", st == 200 and b == {"done": True}, [b, took])
    ok("已经在等的那张也同意了，只送来开头的也算", A.said(long) == YES, "")
    done = A.settled(app, cut["id"])
    ok("那张卡片跟着收掉，写着同意", done.get("allow") is True, done)
    got = [f for f in me.frames() if f["type"] == "controls"]
    ok("别处的画面立刻收到", got[-1:] == [{"type": "controls", "agent_id": agent(app, x)["id"], "bypass": True}], got)
    x.state("busy")
    before = len(A.asks(app))
    for what, given in (("Bash", {"command": "rm -rf /tmp/x"}), ("Edit", {"file_path": "/etc/hosts", "old_string": "a", "new_string": "b"}), ("mcp__shop__refund", {"order": 7})):
        h = x.ask(what, shown=False, **given)
        ok(f"之后{what}不再问，也不出卡片", A.said(h) == YES and len(A.asks(app)) == before, "")
    h = x.ask(shown=False, helper="h1")
    ok("它的子代理也不问", A.said(h) == YES, "")
    h = x.ask("ExitPlanMode", plan="先看再改", shown=False)
    ok("要本人看的计划照样停下", A.said(h, 2) in ("waits", None), "")
    ok("另一个会话不受影响", A.said(h2, 1) == "waits" and agent(app, y)["bypass"] is False, "")
    A.daemon()
    for s in (x, y):
        s.registers()
    good, d = has(app, x, {"bypass": True}, 15)
    h = x.ask(shown=False)
    ok("后台重启以后还是开着", good and A.said(h) == YES, d)
    st, b, _ = post(app, x, "bypass", {"on": False})
    good, d = has(app, x, {"bypass": False}, 3)
    h = x.ask()
    ok("关掉以后又会问", b == {"done": True} and good and A.card(app) and A.said(h, 1) == "waits", [b, d])
    x.tool.kill()
    x.tool.wait()
    A.until(lambda: not agent(app, x)["online"], 10)
    st, b, _ = post(app, x, "bypass", {"on": True})
    ok("会话关了，说它关着，也不再显示这一项", b == {"done": False, "reason": "closed"} and "bypass" not in agent(app, x), b)
    here = agent(app, x)["device_id"]
    st, b, _ = P.call("POST", f"/v1/devices/{here}/sessions", {"tool": "claude-code", "body": "hi", "client_msg_id": str(uuid.uuid4()), "bypass": True}, bearer=made)
    ok("它也开不出全部允许的新会话", st == 403 and P.typ(b) == "/errors/owner-unconfirmed", [st, b])


def case_stopped():
    A.up()
    app = P.app_token("alice@imbo.test")
    x = A.Session()

    def ends(error, text, **more):
        x.state("busy")
        x.wrote(type="user", message={"content": "接着做"})
        x.wrote(type="assistant", isApiErrorMessage=True, error=error, message={"id": uuid.uuid4().hex, "content": [{"type": "text", "text": text}]}, **more)
        time.sleep(0.01)
        x.state("idle")

    limit = "You've hit your session limit · resets 2am (Asia/Shanghai)"
    at = int(time.time()) + 3600
    me = T.Live(app)
    ends("rate_limit", limit, apiErrorParams={"rate_limit_info": {"resetsAt": at}})
    want = {"about": "quota", "text": limit, "until": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(at))}
    good, d = has(app, x, {"stopped": want, "state": None})
    ok("额度用完停下的，写着原话和什么时候恢复", good, d)
    got = [f.get("stopped") for f in me.frames() if f["type"] == "activity"]
    ok("实时连接也带着", want in got, got)
    for error, text, about in (("invalid_request", "Prompt is too long", "context"), ("server_error", "API Error: 529 Overloaded", "error")):
        ends(error, text)
        good, d = has(app, x, {"stopped": {"about": about, "text": text}})
        ok(f"{text}，算作 {about}", good, d)
    x.state("busy")
    good, d = has(app, x, {"stopped": None, "state": "busy"})
    ok("又开工就不写了", good, d)
    ends("authentication_failed", "Please run /login")
    good, d = has(app, x, {"state": "stuck", "stuck_on": "login", "stopped": None})
    ok("没登录照旧写成等人登录", good, d)


def case_compact():
    A.up()
    app, bob, pc = P.app_token("alice@imbo.test"), P.app_token("bob@imbo.test"), P.computer_token(A.HOME)
    x = A.Session()
    x.state("idle")
    old = Plugin(x, compacts=False)
    A.until(lambda: agent(app, x).get("model"))
    st, b, _ = post(app, x, "compact")
    ok("窗口里是老插件，不能压，也不去问它", b == {"done": False, "reason": "by_hand"} and not old.compacted() and "compacts" not in agent(app, x), b)
    w = Plugin(x)
    good, d = has(app, x, {"compacts": True})
    ok("插件会压，别处看得到能压", good, d)
    id = agent(app, x)["id"]
    got = [post(bob, x, "compact", id=id)[0], post(pc, x, "compact", id=id, actor=f"claude-code:{x.id}")[0]]
    ok("别人和电脑上的会话都不能", got == [404, 403], got)
    w.takes = 1
    st, b, took = post(app, x, "compact")
    ok("压成了", b == {"done": True} and len(w.compacted()) == 1 and took < 3, [b, took])
    good, d = has(app, x, {"stopped": None, "state": None, "doing": None})
    ok("压完回到闲着", good, d)
    x.wrote(type="assistant", isApiErrorMessage=True, error="invalid_request",
            message={"id": "full", "content": [{"type": "text", "text": "Prompt is too long"}]})
    good, d = has(app, x, {"stopped": {"about": "context", "text": "Prompt is too long"}})
    ok("上下文满了，会话上写着", good, d)
    st, b, _ = post(app, x, "compact")
    good, d = has(app, x, {"stopped": None, "state": None})
    ok("压过以后不再写满了", b == {"done": True} and good, [b, d])
    w.takes, before = 11, len(w.compacted())
    st, b, took = post(app, x, "compact")
    ok("要压很久的，先说已经在压", b == {"done": True} and 7 < took < 10, [b, took])
    good, d = has(app, x, {"state": "busy", "doing": {"about": "compact"}}, 4)
    ok("这时看得到它在压缩", good, d)
    st, b, _ = post(app, x, "compact")
    ok("压着的时候再点，说它忙着", b == {"done": False, "reason": "busy"} and len(w.compacted()) == before + 1, b)
    good, d = has(app, x, {"state": None, "doing": None})
    ok("压完了不再写", good, d)
    w.takes, w.says = 0, {"error": "No messages to compact"}
    st, b, _ = post(app, x, "compact")
    ok("压不成，把它的原话带回来", b == {"done": False, "reason": "refused", "detail": "No messages to compact"}, b)
    good, d = has(app, x, {"stopped": {"about": "compact", "text": "No messages to compact"}})
    ok("会话上也写着没压成", good, d)
    w.says = {"later": True}
    st, b, _ = post(app, x, "compact")
    ok("窗口里正有别的事，说它忙着", b == {"done": False, "reason": "busy"}, b)
    x.state("busy")
    has(app, x, {"state": "busy"})
    before = len(w.compacted())
    st, b, _ = post(app, x, "compact")
    ok("正做着一轮，不去打断", b == {"done": False, "reason": "busy"} and len(w.compacted()) == before, b)
    x.state("idle")
    good, d = has(app, x, {"stopped": None, "state": None})
    ok("做过一轮以后，没压成那句不再写", good, d)


def main():
    global CASE, STEP
    run, want = sys.argv[1], sys.argv[2:]
    cases = {k[5:]: v for k, v in globals().items() if k.startswith("case_")}
    if not set(want) <= set(cases):
        sys.exit(__doc__)
    where = os.path.join(os.path.dirname(os.path.dirname(HERE)), "docs/test-runs")
    for name in want or cases:
        CASE, STEP = name, 0
        P.OUT.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            line = e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {line}")
        for p in A.KIDS:
            if p.poll() is None:
                p.kill()
        A.KIDS.clear()
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-controls-{name}.txt"), "w").write("\n".join(([head] if head else []) + P.OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
