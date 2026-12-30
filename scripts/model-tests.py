#!/usr/bin/env python3
"""FLOW-MODEL against the local server: what the owner's other places see of
the model a session runs on, and having it go on with another one.

    . crates/scripts/local-env.sh
    python3 crates/scripts/model-tests.py <RUN-ID> [case ...]

The daemon is the real one. pi is played by a process that sleeps and a
socket that answers the way Imbo's extension in it does. Each case starts its
own server and seed and writes its lines to
docs/test-runs/<run>-model-<case>.txt; exits 1 when any step failed. About a
minute in all.
"""

import importlib.util
import json
import os
import re
import socket
import subprocess
import sys
import threading
import time
import uuid

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), os.path.join(HERE, f"{name}-tests.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


T = load("activity")
CASE, STEP = "", 0


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"model-{CASE}", STEP, what, bool(good), detail if isinstance(detail, str) else json.dumps(detail, ensure_ascii=False, default=str)[:500])


def offer(id, name="", efforts=(), effort=None, **more):
    return {"id": id, "name": name, "efforts": list(efforts), **({"effort": effort} if effort else {}), **more}


BIG = offer("lab/big", "Big", ["high", "low", "max", "medium"], "medium", group="Lab")
MID = offer("lab/mid", "Mid", ["low", "medium", "high"], group="Lab")
OPUS = offer("anthropic/claude-opus-5-6", "", ["low", "high"], group="Anthropic")
PLAIN = offer("lab/plain", "Plain", group="Lab")


class Pi:
    """A pi window with Imbo's extension in it."""

    def __init__(self, models=(BIG, MID, OPUS, PLAIN), model="lab/big", effort="high", knows=True):
        self.id, self.token = str(uuid.uuid4()), uuid.uuid4().hex
        self.models, self.knows = list(models), knows
        self.now = {"id": model, "name": "Big", "effort": effort}
        self.asked, self.says, self.later, self.waits = [], None, False, 0
        self.lists = None  # what it says instead of a list
        self.busy = self.most = 0  # requests at once
        self.folder = f"{P.L}/work/pay"
        os.makedirs(self.folder, exist_ok=True)
        self.tool = subprocess.Popen(["sleep", "600"], cwd=self.folder)
        A.KIDS.append(self.tool)
        self.path = f"{P.L}/{self.id[:8]}.sock"
        self.server = socket.socket(socket.AF_UNIX)
        self.server.bind(self.path)
        self.server.listen()
        threading.Thread(target=self.serve, daemon=True).start()
        self.registers()

    def registers(self):
        r = A.local(op="register", tool="pi", session_id=self.id, pid=self.tool.pid, config_dir=None, messaging_socket=self.path, messaging_token=self.token)
        assert r["ok"], r

    def serve(self):
        while True:
            c = self.server.accept()[0]
            threading.Thread(target=self.talk, args=(c,), daemon=True).start()

    def talk(self, c):
        q = json.loads(c.makefile().readline())
        assert q.pop("token") == self.token
        try:
            c.sendall(json.dumps(self.answer(q)).encode() + b"\n")
        except OSError:
            pass
        c.close()

    def answer(self, q):
        if q["op"] == "info":
            return {"ok": True, "title": "支付重构", **({"model": self.now} if self.knows else {})}
        if not self.knows or q["op"] not in ("models", "set_model"):
            return {"ok": False, "error": "unknown request"}
        self.asked.append(q)
        self.busy += 1
        self.most = max(self.most, self.busy)
        time.sleep(self.waits)
        self.busy -= 1
        if q["op"] == "models":
            return {"ok": True, "models": self.models, "now": self.now} if self.lists is None else {"ok": False, "error": self.lists}
        if self.says:
            return {"ok": False, "error": self.says}
        self.now = {"id": q["model"], "name": next(m["name"] for m in self.models if m["id"] == q["model"]), **({"effort": q["effort"]} if q["effort"] else {})}
        return {"ok": True, "later": self.later, "now": self.now}


def agent(token, s):
    return T.agent(token, s.id)


def runs_on(token, s, want, wait=9):
    """Whether the owner comes to see the session run on `want`."""
    A.until(lambda: agent(token, s).get("model") == want, wait)
    got = agent(token, s).get("model")
    return got == want, got


def models(token, s, id=None):
    st, b, _ = P.call("GET", f"/v1/agents/{id or agent(token, s)['id']}/models", bearer=token)
    return st, b


def pick(token, s, id=None, **what):
    began = time.time()
    st, b, _ = P.call("POST", f"/v1/agents/{id or agent(token, s)['id']}/model", what, bearer=token)
    return st, b, round(time.time() - began, 2)


# ---- cases ----


def case_told():
    A.up()
    app, bob = P.app_token("alice@imbo.test"), P.app_token("bob@imbo.test")
    x = Pi()
    good, d = runs_on(app, x, {"id": "lab/big", "name": "Big", "effort": "high"})
    ok("会话开着，看得到它用的模型和思考强度", good, d)
    ok("电脑名单上说这台服务端收得下新会话选的模型", P.call("GET", "/v1/devices", bearer=app)[1].get("takes_models") is True, "")
    me, other = T.Live(app), T.Live(bob)
    x.now = {"id": "lab/mid", "name": "Mid", "effort": "low"}
    good, d = runs_on(app, x, x.now)
    ok("在电脑上改了，这边跟着变", good, d)
    got = [f for f in me.frames() if f["type"] == "model"]
    ok("实时连接收到一条，带会话编号和整份新值", got == [{"type": "model", "agent_id": agent(app, x)["id"], "model": x.now}], got)
    ok("别的账号收不到", not [f for f in other.frames() if f["type"] == "model"], "")
    x.now = {"id": "lab/plain", "name": "Plain"}
    good, d = runs_on(app, x, x.now)
    ok("只有一种想法的模型，没有思考强度", good, d)
    x.now = None
    good, d = runs_on(app, x, None)
    ok("说不出来的时候什么都不显示", good, d)
    got = [f.get("model", "?") for f in me.frames() if f["type"] == "model"]
    ok("实时连接也说没有了", got == [{"id": "lab/plain", "name": "Plain"}, None], got)

    x.now = {"id": "lab/big", "name": "Big", "effort": "high"}
    good, _ = runs_on(app, x, x.now)
    subprocess.run(["sh", P.ENV, "server"], check=True)
    again, d = runs_on(app, x, x.now, 20)
    ok("服务器重启，电脑重连后又说一遍", good and again, d)
    old = Pi(knows=False)
    good, d = runs_on(app, old, {"fixed": "reopen"})
    ok("窗口里还是老扩展，说重开以后才能改", good, d)
    st, b, _ = pick(app, old, model="lab/mid")
    ok("去改也是这一句，不去问窗口", st == 200 and (b["done"], b.get("reason")) == (False, "reopen") and not old.asked, b)
    x.tool.kill()
    x.tool.wait()
    A.until(lambda: not agent(app, x)["online"], 10)
    ok("会话关了，不再显示", "model" not in agent(app, x), agent(app, x))

    port = open(f"{P.L}/server/pg/pgdata/postmaster.pid").read().splitlines()[3].strip()
    dump = subprocess.run(["pg_dump", "--data-only", f"postgres://postgres@127.0.0.1:{port}/postgres"], capture_output=True, text=True)
    kept = dump.stdout + open(P.LOG, errors="replace").read()
    ok("服务端的数据库和日志里没有模型的名字", dump.returncode == 0 and "支付重构" in dump.stdout and not re.search("lab/|Big|Plain", kept), dump.stderr)


def case_set():
    A.up()
    app, bob = P.app_token("alice@imbo.test"), P.app_token("bob@imbo.test")
    x = Pi()
    runs_on(app, x, x.now)
    st, b = models(app, x)
    ok("清单：轻的档位在前，没有名字的换成人话，现在用的在里面",
       st == 200 and [(m["id"], m["name"], m.get("efforts", []), m.get("effort"), m["group"]) for m in b["models"]] == [
           ("lab/big", "Big", ["low", "medium", "high", "max"], "medium", "Lab"), ("lab/mid", "Mid", ["low", "medium", "high"], None, "Lab"),
           ("anthropic/claude-opus-5-6", "Opus 5.6", ["low", "high"], None, "Anthropic"), ("lab/plain", "Plain", [], None, "Lab")] and b["now"] == x.now, b)
    was, x.now = x.now, {"id": "lab/old", "name": "Old", "effort": "high"}
    runs_on(app, x, x.now)
    st, b = models(app, x)
    ok("用着的不在清单里，补在头一个，不分档", b["models"][0] == {"id": "lab/old", "name": "Old"} and len(b["models"]) == 5, b)
    x.now = was
    runs_on(app, x, x.now)
    me = T.Live(app)
    x.asked.clear()
    st, b, took = pick(app, x, model="lab/mid")
    ok("换模型，思考强度照旧", st == 200 and b["done"] and b["now"] == {"id": "lab/mid", "name": "Mid", "effort": "high"} and x.asked[-1] == {"op": "set_model", "model": "lab/mid", "effort": "high"}, [b, took])
    got = [f["model"] for f in me.frames() if f["type"] == "model"]
    ok("别处的画面立刻收到，不等下一轮", got == [b["now"]] and took < 1, [got, took])
    st, b, _ = pick(app, x, effort="low")
    ok("只改思考强度，模型不动", b["done"] and b["now"] == {"id": "lab/mid", "name": "Mid", "effort": "low"}, b)
    pick(app, x, model="lab/big", effort="max")
    st, b, _ = pick(app, x, model="lab/mid")
    ok("新模型没有那么高的档，取它最高的", b["done"] and b["now"]["effort"] == "high", b)
    st, b, _ = pick(app, x, model="lab/plain")
    ok("换到只有一种想法的模型，不带思考强度", b["done"] and "effort" not in b["now"] and x.asked[-1]["effort"] is None, b)
    n = len(x.asked)
    st, b, _ = pick(app, x, model="lab/plain")
    ok("跟现在一样，不去动它", b["done"] and [q["op"] for q in x.asked[n:]] == ["models"], x.asked[n:])
    for what, want in (("清单里没有的模型", {"model": "lab/none"}), ("那个模型没有的档位", {"model": "lab/mid", "effort": "max"})):
        n = len(x.asked)
        st, b, _ = pick(app, x, **want)
        ok(f"{what}，在这里就挡住", (b["done"], b.get("reason")) == (False, "gone") and [q["op"] for q in x.asked[n:]] == ["models"], b)
    x.later = True
    st, b, _ = pick(app, x, model="lab/big")
    ok("忙着的时候，说做完手上这轮才换", b["done"] and b["later"] and b["now"]["id"] == "lab/big", b)
    x.says = "No API key for lab"
    st, b, _ = pick(app, x, model="lab/mid")
    ok("工具不肯换，把它的原话带回来，现在用的没变", (b["done"], b.get("reason"), b.get("detail")) == (False, "refused", x.says) and b["now"]["id"] == "lab/big", b)
    x.says = " HTTP 500 " + "<p>oops</p>" * 5000
    st, b, _ = pick(app, x, model="lab/mid")
    ok("原话有一整页，只带开头 300 个字", (b["done"], b.get("reason"), b.get("detail")) == (False, "refused", x.says.strip()[:300]), b)
    x.says, x.lists = None, "No API key for lab"
    st, b = models(app, x)
    ok("清单也不给，一样带回它的原话", (st, b.get("reason"), b["detail"]) == (503, "refused", x.lists), b)
    x.lists = ""
    st, b = models(app, x)
    ok("它什么都没说，就不写成它的原话", (st, b.get("reason"), b["detail"]) == (503, "other", "The model can't be changed from here."), b)
    x.lists = None

    many = [threading.Thread(target=pick, args=(app, x), kwargs={"id": agent(app, x)["id"], "model": m}) for m in ("lab/mid", "lab/big", "lab/plain")]
    x.waits, x.most, n = 0.3, 0, len(x.asked)
    for t in many:
        t.start()
    for t in many:
        t.join()
    x.waits = 0
    ops = [q["op"] for q in x.asked[n:]]
    ok("几处同时改，一个一个来", x.most == 1 and ops.count("models") == 3 and ops.count("set_model") >= 2, [x.most, ops])
    was, x.waits = x.now, 17
    st, b, took = pick(app, x, model="lab/mid" if was["id"] != "lab/mid" else "lab/big")
    ok("工具一直不回话，说它没有应答，现在用的没变", (b["done"], b.get("reason")) == (False, "silent") and b.get("now") == was and took < 20, [b, took])
    x.waits = 0

    for what in ({}, {"model": ""}, {"model": "--yolo"}, {"effort": "a\nb"}, {"model": "x" * 201}):
        st, b, _ = pick(app, x, **what)
        ok(f"不成样子的不收：{str(what)[:30]}", st == 400, b)
    id = agent(app, x)["id"]
    ok("别人的会话，看和改都是没有", (models(bob, x, id)[0], pick(bob, x, id, model="lab/mid")[0]) == (404, 404), "")
    pc = P.computer_token(A.HOME)
    ok("电脑上的程序和会话不能改，只有本人能", (models(pc, x, id)[0], pick(pc, x, id, model="lab/mid")[0]) == (403, 403), "")
    x.tool.kill()
    x.tool.wait()
    A.until(lambda: not agent(app, x)["online"], 10)
    st, b, _ = pick(app, x, model="lab/mid")
    ok("会话关了，说它关着", (b["done"], b["reason"]) == (False, "closed"), b)
    s, b = models(app, x)
    ok("去要清单也这样说", (s, b["reason"]) == (503, "closed"), b)
    os.kill(int(open(f"{A.HOME}/daemon.pid").read()), 15)
    A.until(lambda: pick(app, x, id, model="lab/mid")[1]["reason"] == "offline", 10)
    st, b, _ = pick(app, x, model="lab/mid")
    ok("电脑不在线，说不在线", (b["done"], b["reason"]) == (False, "offline"), b)
    s, b = models(app, x)
    ok("去要清单也这样说", (s, b["reason"]) == (503, "offline"), b)
    d = P.call("GET", "/v1/devices", bearer=app)[1]["devices"][0]["id"]
    s, b, _ = P.call("POST", f"/v1/devices/{d}/models", {"tool": "claude-code"}, bearer=app)
    ok("要新开会话的清单也这样说", (s, b["reason"]) == (503, "offline"), b)


def case_old():
    """A computer from before this never says what its sessions run on."""
    A.up()
    app = P.app_token("bob@imbo.test")
    J = load("job")
    os.kill(int(open(f"{P.L}/bob/daemon.pid").read()), 15)
    pc = J.Computer("bob", api=2)
    pc.sessions = {"s1": "老电脑上的"}
    pc.send({"type": "presence", "sessions": pc.presence()})
    A.until(lambda: T.agent(app, "s1").get("online"))
    a = T.agent(app, "s1")
    ok("老电脑的会话在线，没有模型这一项", a["online"] and "model" not in a, a)
    s, b, _ = P.call("GET", f"/v1/agents/{a['id']}/models", bearer=app)
    ok("去要清单，20 秒后说没有应答", (s, b["reason"]) == (503, "silent"), b)
    pc.send({"type": "models", "sessions": [{"tool": "claude-code", "session_id": "s1", "model": {"id": "m" * 300, "effort": "high", "fixed": "whatever"}}]})
    A.until(lambda: T.agent(app, "s1").get("model"))
    d = T.agent(app, "s1").get("model")
    ok("报上来的太长、不认识的都收拾过", d == {"effort": "high", "fixed": "by_hand"}, d)
    pc.leave()


def main():
    global CASE, STEP, A, P
    run, want = sys.argv[1], sys.argv[2:]
    cases = {k[5:]: v for k, v in globals().items() if k.startswith("case_")}
    if not set(want) <= set(cases):
        sys.exit(__doc__)
    where = os.path.join(os.path.dirname(os.path.dirname(HERE)), "docs/test-runs")
    A = T.A = load("ask")
    P = T.P = A.P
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
            open(os.path.join(where, f"{run}-model-{name}.txt"), "w").write("\n".join(([head] if head else []) + P.OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


A = P = None

if __name__ == "__main__":
    main()
