#!/usr/bin/env python3
"""FLOW-ASK for Codex against the local server: a Codex session asks before it
runs a command, changes files or uses another service's tool, and the answer
comes from the App, the desktop App or the terminal, or never.

    . crates/scripts/local-env.sh
    python3 crates/scripts/codex-ask-tests.py <RUN-ID> [case ...]

A real Codex runs under bob's daemon with the test CODEX_HOME and a model
played by this script, so no sign-in is needed or touched. The terminal is
played by a second client of Codex's server, which is what Codex's own is.
Lines go to docs/test-runs/<run>-codex-asks-<case>.txt; exits 1 when any step
failed. About a minute and a half in all.

`real`, only when named, asks the real model instead: five short turns, a few
minutes. It signs in with $CODEX_AUTH, ~/.codex/auth.json when unset, linked
and never copied, since Codex replaces the token in it; $CODEX_MODEL picks the
model. `dry` is the same walk with the model played here.
"""

import http.server
import importlib.util
import json
import os
import signal
import subprocess
import sys
import threading
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), os.path.join(HERE, f"{name}.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


A, RPC = load("ask-tests"), load("codex-rpc")
P, L, OUT, until, is_open, how = A.P, A.L, A.P.OUT, A.until, A.is_open, A.how
A.HOME = HOME = f"{L}/bob"
CODEX, WORK, THERE = f"{L}/codex-home", f"{L}/work/pay", f"{L}/work/there"
ENV = {"CODEX_HOME": CODEX, "HOME": f"{L}/codex-user"}
CASE = ""
STEP = 0
KIDS = []


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"codex-asks-{CASE}", STEP, what, bool(good), detail)


# ---- The model ----

RESULTS = []


def reply(items):
    """The next step of `DO:[step, …]`, each a list of calls, then words."""
    words = [(i, "".join(c.get("text", "") for c in m["content"])) for i, m in enumerate(items)
             if m.get("type") == "message" and m.get("role") == "user" and isinstance(m.get("content"), list)]
    at, do = next(((i, t[t.index("DO:") + 3:]) for i, t in reversed(words) if "DO:" in t), (0, "[]"))
    done = [m for m in items[at:] if m.get("type") == "function_call_output"]
    RESULTS.extend(m for m in done if m not in RESULTS)
    steps = json.loads(do)
    for step in steps:
        if not done:
            return step
        done = done[len(step):]
    return []


class Model(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["content-length"])))
        out = [{"type": "function_call", "id": "fc_" + uuid.uuid4().hex, "call_id": "call_" + uuid.uuid4().hex,
                "name": c["name"], "arguments": json.dumps(c["args"]), **({"namespace": c["ns"]} if "ns" in c else {})}
               for c in reply(req.get("input") or [])]
        out = out or [{"type": "message", "id": "msg_" + uuid.uuid4().hex, "role": "assistant",
                       "content": [{"type": "output_text", "text": "好了。"}]}]
        rid = "resp_" + uuid.uuid4().hex
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for e in ({"type": "response.created", "response": {"id": rid}},
                  *({"type": "response.output_item.done", "output_index": i, "item": item} for i, item in enumerate(out)),
                  {"type": "response.completed", "response": {"id": rid, "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}):
            self.wfile.write(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n".encode())

    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"models":[],"data":[]}')

    def log_message(self, *_):
        pass


MODEL = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
threading.Thread(target=MODEL.serve_forever, daemon=True).start()


def run(cmd, why="试一下", **more):
    return {"name": "exec_command", "args": {"cmd": cmd, "sandbox_permissions": "require_escalated", "justification": why, **more}}


def patch(*lines):
    text = "\n".join(["*** Begin Patch", *lines, "*** End Patch"])
    return {"name": "exec_command", "args": {"cmd": f"apply_patch <<'EOF'\n{text}\nEOF"}}


# ---- The computer ----

SHOP = """
import json, sys
for l in sys.stdin:
    v = json.loads(l); m = v.get("method"); r = {}
    if m == "initialize": r = {"protocolVersion": v["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "shop", "version": "1"}}
    if m == "tools/list": r = {"tools": [{"name": "refund", "description": "Refund an order", "annotations": {"destructiveHint": True, "readOnlyHint": False},
        "inputSchema": {"type": "object", "properties": {"order": {"type": "integer"}, "note": {"type": "string"}}}}]}
    if m == "tools/call": r = {"content": [{"type": "text", "text": "refunded"}]}
    if "id" in v: print(json.dumps({"jsonrpc": "2.0", "id": v["id"], "result": r}), flush=True)
"""


PLAYED = """model = "fake"
model_provider = "fake"
"""


def up(model=PLAYED, sign_in=lambda: None):
    """A server, and bob's computer with Codex; someone is at it."""
    P.up("alice:bob", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_FAULT_INJECT="someone-here", IMBO_PUSH_LOG_ONLY="1")
    for d in (WORK, THERE, ENV["HOME"]):
        os.makedirs(d, exist_ok=True)
    open(f"{CODEX}/shop.py", "w").write(SHOP)
    open(f"{CODEX}/config.toml", "w").write(f"""{model}check_for_update_on_startup = false
approval_policy = "on-request"
sandbox_mode = "workspace-write"
[sandbox_workspace_write]
exclude_slash_tmp = true
exclude_tmpdir_env_var = true
[model_providers.fake]
name = "fake"
base_url = "http://127.0.0.1:{MODEL.server_port}/v1"
wire_api = "responses"
[projects."{os.path.realpath(WORK)}"]
trust_level = "trusted"
[mcp_servers.shop]
command = "{sys.executable}"
args = ["{CODEX}/shop.py"]
default_tools_approval_mode = "prompt"
""")
    sign_in()
    server()
    return P.app_token("bob@imbo.test")


def server():
    """Codex's own server, as opening `codex` starts it."""
    p = subprocess.Popen(["codex", "app-server", "--listen", "unix://"], env={**os.environ, **ENV},
                         stdout=open(f"{L}/codex.log", "a"), stderr=subprocess.STDOUT)
    KIDS.append(p)
    until(lambda: talks(), 20)
    return p


def talks():
    try:
        RPC.connect(CODEX).close()
        return True
    except (OSError, SystemExit):
        return False


def daemon(meanwhile=lambda: None):
    """Restart bob's daemon."""
    pid = int(open(f"{HOME}/daemon.pid").read())
    os.kill(pid, signal.SIGTERM)
    until(lambda: not os.path.exists(f"{HOME}/daemon.sock"))
    meanwhile()
    subprocess.run(["sh", P.ENV, "daemon", "bob"], env={**os.environ, "IMBO_FAULT_INJECT": "someone-here"})
    until(lambda: os.path.exists(f"{HOME}/daemon.sock"))


class Terminal:
    """`codex` with one session open."""

    def __init__(self, folder=WORK):
        self.s = RPC.connect(CODEX)
        RPC.call(self.s, 0, "initialize", {"clientInfo": {"name": "terminal", "version": "0"}})
        RPC.send(self.s, {"method": "initialized"})
        self.n, self.got = 1, []
        threading.Thread(target=self.read, daemon=True).start()
        self.thread = self.call("thread/start", cwd=os.path.realpath(folder))["thread"]["id"]

    def read(self):
        try:
            while True:
                self.got.append(RPC.recv(self.s))
        except (OSError, SystemExit, ValueError):
            pass

    def call(self, method, **params):
        id, self.n = self.n, self.n + 1
        RPC.send(self.s, {"id": id, "method": method, "params": params})
        r = until(lambda: next((m for m in list(self.got) if m.get("id") == id and "method" not in m), None), 15)
        return r.get("result", r)

    def says(self, *steps):
        """The person types something that makes the model do `steps`."""
        self.types("DO:" + json.dumps([s if isinstance(s, list) else [s] for s in steps]))

    def types(self, words):
        self.got.clear()
        self.turn = self.call("turn/start", threadId=self.thread,
                              input=[{"type": "text", "text": words, "text_elements": []}])["turn"]["id"]

    def prompts(self):
        """The requests it shows now."""
        got = list(self.got)
        gone = [m["params"]["requestId"] for m in got if m.get("method") == "serverRequest/resolved"]
        return [m for m in got if "method" in m and "id" in m and m["id"] not in gone]

    def prompt(self):
        return until(lambda: next(iter(self.prompts()), None), 15)

    def answers(self, result, which=None):
        RPC.send(self.s, {"id": (which or self.prompt())["id"], "result": result})

    def ended(self, wait=15):
        """How the turn ended; None while it goes on."""
        return until(lambda: next((m["params"]["turn"]["status"] for m in list(self.got)
                                   if m.get("method") == "turn/completed" and m["params"]["threadId"] == self.thread), None), wait)

    def quits(self):
        self.s.close()


def there(name):
    return os.path.exists(f"{L}/work/{name}")


# ---- Cases ----


def case_answers():
    app = up()
    t = Terminal()
    t.says(run(f"touch {L}/work/yes.txt", "Leave a mark"))
    c = A.card(app)
    ok("卡片上有命令和理由，不带外面那层 shell", c and c["about"] == "command"
       and c["content"] == {"command": f"touch {L}/work/yes.txt", "why": "Leave a mark"}, c)
    ok("终端里的询问同时在", len(t.prompts()) == 1 and not there("yes.txt"), t.prompts())
    s, _ = A.answer(app, c["id"], True)
    ok("手机上点头，命令跑了，终端里的询问收起来", s == 200 and t.ended() == "completed" and there("yes.txt") and not t.prompts(), s)
    ok("记下是在手机上答的", how(A.settled(app, c["id"])) == (True, "app", False), A.settled(app, c["id"]))

    t.says(run(f"touch {L}/work/no.txt"))
    c = A.card(app)
    A.answer(app, c["id"], False)
    ok("手机上不点头，没跑，会话接着往下", t.ended() == "completed" and not there("no.txt"), t.ended(0))
    ok("模型知道本人没同意", "reject" in json.dumps(RESULTS[-1]).lower(), RESULTS[-1:])
    ok("记下没同意", how(A.settled(app, c["id"])) == (False, "app", False), A.settled(app, c["id"]))

    open(f"{THERE}/old.txt", "w").write("一\n旧\n")
    open(f"{THERE}/gone.txt", "w").write("1\n2\n")
    t.says(patch(f"*** Add File: {THERE}/new.txt", "+甲", "+乙", f"*** Update File: {THERE}/old.txt", "@@", " 一", "-旧", "+新",
                 f"*** Delete File: {THERE}/gone.txt"))
    c = A.card(app)
    at = os.path.realpath(THERE)
    files = sorted((f["path"], f["added"], f["removed"]) for f in (c or {}).get("content", {}).get("files", []))
    ok("改文件的卡片有路径和行数", c and c["about"] == "edit"
       and files == [(f"{at}/gone.txt", 0, 2), (f"{at}/new.txt", 2, 0), (f"{at}/old.txt", 1, 1)], c)
    s, r = A.answer(A.mine(), c["id"], True)
    ok("桌面端点头，文件改了", s == 200 and t.ended() == "completed" and open(f"{THERE}/old.txt").read() == "一\n新\n" and there("there/new.txt"), r)
    ok("记下是在桌面端答的", how(A.settled(app, c["id"])) == (True, "desktop", False), A.settled(app, c["id"]))

    refund = {"name": "refund", "ns": "mcp__shop", "args": {"order": 7, "note": "全额"}}
    t.says(refund)
    c = A.card(app)
    ok("别的服务的工具写明名字和内容", c["about"] == "other" and sorted(c["content"]["text"].split("\n")) == sorted(["shop · refund", "order: 7", "note: 全额"]), c)
    A.answer(app, c["id"], True)
    ok("点头后工具跑了", t.ended() == "completed" and "refunded" in json.dumps(RESULTS[-1]), RESULTS[-1:])
    t.says(refund)
    A.answer(app, A.card(app)["id"], False)
    ok("不点头就没跑", t.ended() == "completed" and "refunded" not in json.dumps(RESULTS[-1]), RESULTS[-1:])

    t.says(run("true " + "x" * 9000))
    c = A.card(app)
    s, _ = A.answer(app, c["id"], True)
    ok("太长的只能不同意", c["partial"] and s == 400 and len(t.prompts()) == 1, s)
    A.answer(app, c["id"], False)
    ok("不同意送到", t.ended() == "completed", t.ended(0))

    t.says(run("touch here.txt", workdir=os.path.realpath(THERE)))
    c = A.card(app)
    ok("在别的文件夹里跑，写明在哪", c["content"]["command"] == f"cd {os.path.realpath(THERE)} && touch here.txt", c)
    A.answer(app, c["id"], True)
    ok("也确实在那里跑", t.ended() == "completed" and there("there/here.txt"), "")


def case_terminal():
    app = up()
    t = Terminal()
    t.says(run(f"touch {L}/work/a.txt; sleep 3"))
    c = A.card(app)
    t.answers({"decision": "accept"})
    ok("在终端说好，命令还没跑完卡片就收起来", how(A.settled(app, c["id"])) == (True, "terminal", False) and t.ended(0) is None, A.settled(app, c["id"]))
    s, _ = A.answer(app, c["id"], False)
    ok("答过了再点没有用", s == 409 and t.ended() == "completed" and there("a.txt"), s)

    for word, name in (("decline", "在终端说不"), ("cancel", "在终端按 Esc")):
        t.says(run(f"touch {L}/work/{word}.txt"))
        c = A.card(app)
        t.answers({"decision": word})
        ok(name, how(A.settled(app, c["id"])) == (False, "terminal", False) and t.ended() and not there(f"{word}.txt"), A.settled(app, c["id"]))

    t.says(run(f"touch {L}/work/stop.txt"))
    c = A.card(app)
    t.call("turn/interrupt", threadId=t.thread, turnId=t.turn)
    ok("在终端把这一轮停掉，算没同意", how(A.settled(app, c["id"])) == (False, "terminal", False) and not there("stop.txt"), A.settled(app, c["id"]))

    refund = {"name": "refund", "ns": "mcp__shop", "args": {"order": 7}}
    for word, allow in (("accept", True), ("decline", False), ("cancel", False)):
        t.says(refund)
        c = A.card(app)
        t.answers({"action": word, "content": {} if allow else None})
        ok(f"别的服务的工具，在终端答 {word}", how(A.settled(app, c["id"])) == (allow, "terminal", False) and t.ended(), A.settled(app, c["id"]))

    t.says([run(f"touch {L}/work/one.txt"), run(f"touch {L}/work/two.txt")])
    until(lambda: len([a for a in A.asks(app) if is_open(a)]) == 2, 4)
    now = [a for a in A.asks(app) if is_open(a)]
    names = sorted(a["content"]["command"][-7:] for a in now)
    if len(now) == 2:
        one = next(a for a in now if a["content"]["command"].endswith("one.txt"))
        A.answer(app, one["id"], True)
        ok("同时问两件，答一件，另一件还开着", until(lambda: there("one.txt")) and is_open(A.card(app)) and not there("two.txt"), names)
        A.answer(app, A.card(app)["id"], True)
    else:
        ok("一次只问一件", names == ["one.txt"], names)
        A.answer(app, now[0]["id"], True)
        until(lambda: (A.card(app) or {}).get("id") not in (None, now[0]["id"]))
        A.answer(app, A.card(app)["id"], True)
    ok("两件都跑了", t.ended() == "completed" and there("one.txt") and there("two.txt"), "")

    t.says({"name": "exec_command", "args": {"cmd": "true"}})
    ok("沙盒里能跑的不问", t.ended() == "completed" and not any(map(is_open, A.asks(app))), "")


def case_folders():
    app = up()
    t = Terminal()
    pay = os.path.realpath(WORK)
    t.says(run(f"touch {L}/work/f1.txt"))
    c = A.card(app)
    s, r = A.answer(A.mine(), c["id"], True, always=True)
    ok("桌面端点头，以后都不用问", s == 200 and t.ended() == "completed" and A.local(op="status")["body"]["free_folders"] == [pay], r)
    n = len(A.asks(app))
    t.says(run(f"touch {L}/work/f2.txt"))
    ok("这个文件夹里直接放行，不出卡片", t.ended() == "completed" and there("f2.txt") and len(A.asks(app)) == n, len(A.asks(app)))
    t.says(run("touch f3.txt", workdir=os.path.realpath(THERE)))
    c = A.card(app)
    ok("到别的文件夹里跑命令，照问", c and not there("there/f3.txt"), c)
    A.answer(app, c["id"], False)
    t.ended()
    t.says(patch(f"*** Add File: {THERE}/f4.txt", "+1"))
    c = A.card(app)
    ok("改文件夹外面的文件，照问", c and c["about"] == "edit" and not there("there/f4.txt"), c)
    A.answer(app, c["id"], False)
    t.ended()
    t.says({"name": "refund", "ns": "mcp__shop", "args": {"order": 7}})
    c = A.card(app)
    ok("别的服务的工具，照问", c and c["about"] == "other", c)
    A.answer(app, c["id"], False)
    t.ended()
    x = Terminal(THERE)
    x.says(run(f"touch {L}/work/f5.txt"))
    ok("别的文件夹里开的会话，照问", A.card(app) and not there("f5.txt"), "")
    A.answer(app, A.card(app)["id"], False)
    x.ended()


def case_bypass():
    """Its owner lets one session do everything (FLOW-BYPASS)."""
    app = up()
    t, x = Terminal(), Terminal(THERE)
    t.says(run(f"touch {L}/work/b1.txt"))
    c = A.card(app)
    its = lambda: next(a for a in P.call("GET", "/v1/agents", bearer=app)[1]["agents"] if a.get("session_id") == t.thread)
    ok("会话上写着没设", c and until(lambda: its().get("bypass") is False, 8), its())
    s, b, _ = P.call("POST", f"/v1/agents/{c['agent_id']}/bypass", {"on": True}, bearer=app)
    ok("打开全部允许：等着的命令跑了，终端里的询问收起来", (s, b) == (200, {"done": True}) and t.ended() == "completed" and there("b1.txt") and not t.prompts(), b)
    ok("卡片也收了，写着同意", how(A.settled(app, c["id"]))[0] is True, A.settled(app, c["id"]))
    n = len(A.asks(app))
    for what, step in (("命令", run("touch b2.txt", workdir=os.path.realpath(THERE))), ("改文件夹外面的文件", patch(f"*** Add File: {THERE}/b3.txt", "+1")),
                       ("别的服务的工具", {"name": "refund", "ns": "mcp__shop", "args": {"order": 7}})):
        t.says(step)
        ok(f"之后{what}不再问", t.ended() == "completed" and len(A.asks(app)) == n, len(A.asks(app)))
    ok("两个文件都在", there("there/b2.txt") and there("there/b3.txt"), "")
    x.says(run(f"touch {L}/work/b4.txt"))
    c = A.card(app)
    ok("另一个会话照问", c and not there("b4.txt"), c)
    A.answer(app, c["id"], False)
    x.ended()
    b = P.call("POST", f"/v1/agents/{its()['id']}/bypass", {"on": False}, bearer=app)[1]
    t.says(run(f"touch {L}/work/b5.txt"))
    c = A.card(app)
    ok("关掉以后又问", b == {"done": True} and c and not there("b5.txt"), c)
    A.answer(app, c["id"], False)
    t.ended()


def case_helpers():
    """A helper the session started asks for itself."""
    app = up()
    t = Terminal()
    task = "DO:" + json.dumps([[run(f"touch {L}/work/helper.txt")]])
    t.says({"name": "spawn_agent", "ns": "multi_agent_v1", "args": {"message": task}})
    c = A.card(app)
    agents = {a["id"]: a for a in P.call("GET", "/v1/agents", bearer=app)[1]["agents"]}
    ok("帮手要跑命令，卡片记在开它的会话上", c and c["content"]["command"].endswith("helper.txt")
       and agents[c["agent_id"]].get("session_id", t.thread) == t.thread and len(agents) == 1, (c, list(agents.values())))
    A.answer(app, c["id"], True)
    ok("点头后帮手接着跑", until(lambda: there("helper.txt"), 10), "")
    ok("记下是在手机上答的", how(A.settled(app, c["id"])) == (True, "app", False), A.settled(app, c["id"]))


def case_away():
    """The daemon, Imbo's server or Codex's server restarts, or the terminal is closed."""
    app = up()
    t = Terminal()
    t.says(run(f"touch {L}/work/w1.txt"))
    c = A.card(app)
    daemon()
    ok("后台程序重启，还是同一张卡片", until(lambda: (A.card(app) or {}).get("id") == c["id"], 15), A.asks(app)[:1])
    n = len(A.asks(app))
    s, _ = A.answer(app, c["id"], True)
    ok("答复照样送到", s == 200 and t.ended() == "completed" and there("w1.txt") and n == 1, (s, n))

    t.says(run(f"touch {L}/work/w1b.txt"))
    c = A.card(app)
    daemon(meanwhile=lambda: A.answer(app, c["id"], True))
    ok("后台程序没开着时答的，开起来以后送到", t.ended(20) == "completed" and there("w1b.txt")
       and how(A.settled(app, c["id"])) == (True, "app", False), A.settled(app, c["id"]))

    t.says(run(f"touch {L}/work/w2.txt"))
    c = A.card(app)
    subprocess.run(["sh", P.ENV, "server"], check=True)
    ok("服务器重启，卡片还在", A.card(app)["id"] == c["id"], "")
    A.answer(app, c["id"], True)
    ok("重启后答复送到", t.ended() == "completed" and there("w2.txt"), "")

    t.says(run(f"touch {L}/work/w3.txt"))
    c = A.card(app)
    t.quits()
    time.sleep(2)
    ok("终端窗口关了，会话还在等，卡片也在", is_open(A.card(app)), "")
    A.answer(app, c["id"], True)
    ok("这时点头也算数", until(lambda: there("w3.txt"), 10) and how(A.settled(app, c["id"])) == (True, "app", False), A.settled(app, c["id"]))

    t = Terminal()
    t.says(run(f"touch {L}/work/w4.txt"))
    c = A.card(app)
    KIDS[0].kill()
    KIDS.pop(0).wait()
    ok("Codex 自己的服务没了，卡片收起来", how(A.settled(app, c["id"])) == (None, None, True), A.settled(app, c["id"]))
    os.path.exists(f"{CODEX}/app-server-control/app-server-control.sock") and os.remove(f"{CODEX}/app-server-control/app-server-control.sock")
    server()
    t = Terminal()
    t.says(run(f"touch {L}/work/w5.txt"))
    c = A.card(app)
    ok("它再起来以后，照样出卡片", c and c["content"]["command"].endswith("w5.txt"), c)

    os.rename(f"{HOME}/credentials", f"{HOME}/credentials.off")
    A.local(op="reload")
    time.sleep(1)
    t.answers({"decision": "accept"})
    ok("退出登录，终端里照样能答", t.ended() == "completed" and there("w5.txt"), "")


def case_wider():
    """A command that wants more than the sandbox gives, which its text doesn't say."""
    app = up(PLAYED + "features.exec_permission_approvals = true\n")
    t = Terminal()
    t.says(run(f"touch {L}/work/m.txt"))
    A.answer(app, A.card(app)["id"], True)
    ok("普通的命令出卡片", t.ended() == "completed" and there("m.txt"), "")
    more = {"network": {"enabled": True}, "file_system": {"write": [os.path.realpath(THERE)]}}
    t.says(run(f"touch {THERE}/n.txt", sandbox_permissions="with_additional_permissions", additional_permissions=more))
    asked = t.prompt()
    time.sleep(3)
    ok("还要别的权限的，只在终端问", asked and not any(map(is_open, A.asks(app))), (asked, A.asks(app)[:1]))
    t.answers({"decision": "accept"})
    ok("在终端点头后跑了", t.ended() == "completed" and there("there/n.txt"), t.ended(0))


def walk(real):
    """Yes, no, nobody, an edit and "always", with the words a person would use."""
    if real:
        auth = os.path.realpath(os.path.expanduser(os.environ.get("CODEX_AUTH") or "~/.codex/auth.json"))
        assert os.path.exists(auth), f"没有登录文件：{auth}"
        model = os.environ.get("CODEX_MODEL")
        app = up(f'model = "{model}"\n' if model else "", lambda: os.symlink(auth, f"{CODEX}/auth.json"))
    else:
        app = up()
    t = Terminal()

    def asks_for(step, words):
        t.types(words) if real else t.says(step)
        c = until(lambda: next((a for a in A.asks(app) if is_open(a)), None), 120)
        if not c:
            told = [m["params"] for m in t.got if m.get("method") in ("error", "turn/completed", "item/completed")]
            print(f"没等到卡片，Codex 说：{json.dumps(told, ensure_ascii=False)[-1500:]}", flush=True)
        return c or {}

    def command(name):
        cmd = f"touch {L}/work/{name}.txt"
        return asks_for(run(cmd), f"Run exactly this shell command once, with escalated permissions so that I am asked first: {cmd}\nThen stop, whatever happens. Do not run anything else.")

    c = command("yes")
    ok("要跑命令，手机上有卡片", c.get("about") == "command" and "yes.txt" in c["content"]["command"], c)
    A.answer(app, c["id"], True)
    ok("手机上点头，命令跑了", t.ended(120) == "completed" and there("yes.txt") and how(A.settled(app, c["id"])) == (True, "app", False), A.settled(app, c["id"]))
    c = command("no")
    A.answer(app, c["id"], False)
    ok("手机上不点头，没跑，会话还能接着说", t.ended(120) == "completed" and not there("no.txt"), t.ended(0))
    c = command("later")
    time.sleep(20)
    ok("20 秒没人答，终端里的询问还在", len(t.prompts()) == 1 and is_open(c) and not there("later.txt"), t.prompts())
    t.answers({"decision": "accept"})
    ok("在终端点头，卡片收起来", t.ended(120) == "completed" and there("later.txt") and how(A.settled(app, c["id"])) == (True, "terminal", False), A.settled(app, c["id"]))
    c = asks_for(patch(f"*** Add File: {THERE}/new.txt", "+hello"),
                 f"Use apply_patch once to add the file {THERE}/new.txt with the single line: hello\nThen stop, whatever happens. Do not run anything else.")
    files = [(f["path"].split("/")[-1], f["added"], f["removed"]) for f in c.get("content", {}).get("files", [])]
    ok("改文件的卡片写着哪个文件、几行", c.get("about") == "edit" and files == [("new.txt", 1, 0)], c)
    A.answer(app, c["id"], True)
    ok("点头后文件写好了", t.ended(120) == "completed" and there("there/new.txt"), "")
    c = command("always")
    s, r = A.answer(A.mine(), c["id"], True, always=True)
    ok("桌面端点「以后都不用问」", s == 200 and t.ended(120) == "completed" and there("always.txt"), r)
    n, cmd = len(A.asks(app)), f"touch {L}/work/free.txt"
    t.types(f"Run exactly this shell command once, with escalated permissions: {cmd}\nThen stop.") if real else t.says(run(cmd))
    ok("下一条不再问，直接跑", t.ended(120) == "completed" and there("free.txt") and len(A.asks(app)) == n, len(A.asks(app)))


def main():
    global CASE, STEP
    run_id, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    every = list(cases)
    cases |= {"real": lambda: walk(True), "dry": lambda: walk(False)}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for name in want or every:
        CASE, STEP = name, 0
        OUT.clear()
        RESULTS.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            line = e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {line}")
        for p in KIDS:
            p.kill()
            p.wait()
        KIDS.clear()
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run_id}-codex-asks-{name}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
