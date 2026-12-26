#!/usr/bin/env python3
"""FLOW-ACTIVITY against the local server: what the owner's other places see
of a session: busy with what, idle since when, waiting at the computer.

    . crates/scripts/local-env.sh
    python3 crates/scripts/activity-tests.py <RUN-ID> [case ...]

The daemon is the real one. Claude Code is played the way ask-tests.py does,
Codex is real with a played model (codex-ask-tests.py). Writes its lines to
docs/test-runs/<run>-activity-<case>.txt; exits 1 when any step failed.
About three minutes.
"""

import datetime
import importlib.util
import json
import os
import subprocess
import sys
import time
import uuid

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), os.path.join(HERE, f"{name}-tests.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


CASE, STEP = "", 0
KEYS = ("state", "doing", "stuck_on")


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"activity-{CASE}", STEP, what, bool(good), detail if isinstance(detail, str) else json.dumps(detail, ensure_ascii=False, default=str)[:500])


class Live:
    """The live connection of a client that knows channels, or an older one."""

    def __init__(self, token, api="2"):
        import base64
        import socket
        self.sock = socket.create_connection(("127.0.0.1", P.PORT), timeout=5)
        self.sock.sendall((f"GET /v1/events{f'?api={api}' if api else ''} HTTP/1.1\r\nHost: 127.0.0.1:{P.PORT}\r\nUpgrade: websocket\r\n"
                           f"Connection: Upgrade\r\nSec-WebSocket-Key: {base64.b64encode(os.urandom(16)).decode()}\r\n"
                           f"Sec-WebSocket-Version: 13\r\nAuthorization: Bearer {token}\r\n\r\n").encode())
        self.buf = b""
        while b"\r\n\r\n" not in self.buf:
            self.buf += self.sock.recv(65536)
        self.buf = self.buf.partition(b"\r\n\r\n")[2]

    def frames(self, wait=0.3):
        """What came since the last call."""
        import socket
        end = time.time() + wait
        while (left := end - time.time()) > 0:
            self.sock.settimeout(left)
            try:
                self.buf += self.sock.recv(65536)
            except socket.timeout:
                break
        out = []
        while len(self.buf) >= 2:
            n, i = self.buf[1] & 0x7F, 2
            if n == 126:
                n, i = int.from_bytes(self.buf[2:4], "big"), 4
            if len(self.buf) < i + n:
                break
            if self.buf[0] & 0x0F == 1:
                out.append(json.loads(self.buf[i:i + n]))
            self.buf = self.buf[i + n:]
        return out

    def told(self, wait=0.3):
        return [f for f in self.frames(wait) if f["type"] == "activity"]


def agent(token, session):
    s, b, _ = P.call("GET", "/v1/agents", bearer=token)
    assert s == 200, (s, b)
    return next((a for a in b["agents"] if a["session_id"] == session), {})


def at(a):
    return tuple(a.get(k) for k in KEYS)


def sees(token, session, *want, wait=7):
    """Whether the session comes to be at `want`: state, what it does, what it is stuck on."""
    want = (*want, None, None, None)[:3]
    A.until(lambda: at(agent(token, session)) == want, wait)
    a = agent(token, session)
    return at(a) == want, {k: a.get(k) for k in (*KEYS, "state_at", "online")}


def step(about, text=None):
    return {"about": about, **({"text": text} if text else {})}


def ago(a):
    """Seconds since it came to be so."""
    then = a.get("state_at") and datetime.datetime.fromisoformat(a["state_at"])
    return then and (datetime.datetime.now(datetime.timezone.utc) - then).total_seconds()


def now(back=0):
    t = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(seconds=back)
    return t.isoformat(timespec="milliseconds").replace("+00:00", "Z")


def uses(x, name, **given):
    id = f"toolu_{uuid.uuid4().hex[:8]}"
    x.wrote(type="assistant", message={"id": f"msg_{id}", "content": [{"type": "tool_use", "id": id, "name": name, "input": given}]})
    return id


def result(x, id, back=0):
    x.wrote(type="user", timestamp=now(back), message={"content": [{"type": "tool_result", "tool_use_id": id, "content": "ok"}]})


# ---- cases ----


def case_claude():
    A.up()
    app, bob = P.app_token("alice@imbo.test"), P.app_token("bob@imbo.test")
    x = A.Session()
    x.wrote(type="user", message={"content": "把地址表单改一下"})
    good, d = sees(app, x.id, "busy")
    ok("刚开始忙，还没有步骤", good and ago(d) < 15, d)
    me, old, other = Live(app), Live(app, api=None), Live(bob)

    id = uses(x, "Bash", command=f"cd {x.folder} && API_KEY=sk-123 pnpm test --reporter dot", description="Run tests")
    good, d = sees(app, x.id, "busy", step("command", "pnpm test"))
    ok("正在跑的命令，只有程序和头两个词", good, d)
    got = me.told()
    ok("实时连接收到整份新值，有会话的编号", [(at(f), f["agent_id"], bool(f["state_at"])) for f in got]
       == [(("busy", step("command", "pnpm test"), None), agent(app, x.id)["id"], True)], got)
    ok("老版本和别的账号收不到", not old.told() and not other.told(), "")
    result(x, id)
    for cmd in ("pnpm test --token hunter2", "pnpm AUTH hunter2"):
        id = uses(x, "Bash", command=cmd, description="Run tests")
        good, d = sees(app, x.id, "busy", step("command", "pnpm"))
        ok("旁边可能有密码的命令，只有程序名", good, d)
        result(x, id)
    id = uses(x, "Grep", pattern="谁在用 sk-0123456789abcdef0123456789abcdef", path=x.folder)
    good, d = sees(app, x.id, "busy", step("search", "谁在用"))
    ok("找的内容到像钥匙的那一串为止", good, d)
    result(x, id)
    me.told()
    id = uses(x, "Edit", file_path=f"{x.folder}/src/AddressForm.tsx", old_string="a", new_string="b")
    good, d = sees(app, x.id, "busy", step("edit", "AddressForm.tsx"))
    ok("改文件，只有文件名没有路径", good, d)
    result(x, id)
    time.sleep(4)
    good, d = sees(app, x.id, "busy", step("edit", "AddressForm.tsx"), wait=0)
    ok("改完在想下一步，还显示它", good, d)
    result(x, uses(x, "Read", file_path=f"{x.folder}/a.rs"), back=40)
    good, d = sees(app, x.id, "busy")
    ok("上一步过了半分钟，只剩在忙", good, d)

    me.told()
    for n in range(12):
        result(x, uses(x, "Read", file_path=f"{x.folder}/{n}.rs"))
        time.sleep(0.25)
    time.sleep(3)
    got = me.told()
    ok("步骤换得快，三秒最多说一次", 1 <= len(got) <= 3 and got[-1]["doing"] == step("read", "11.rs"), got)

    h = x.ask("Bash", command="git push", description="Push")
    c = A.card(app)
    time.sleep(4)
    d = agent(app, x.id)
    ok("等人点头而卡片在，算在忙", c and at(d)[0] == "busy" and at(d)[2] is None, at(d))
    A.answer(app, c["id"], True)
    A.said(h)
    x.state("waiting", "input needed")
    good, d = sees(app, x.id, "stuck", None, "other")
    ok("等人而没有卡片，是在电脑上等", good and ago(d) < 15, d)

    me.told()
    x.wrote(type="assistant", message={"id": "end", "content": [{"type": "text", "text": "改好了"}]})
    x.state("idle")
    good, d = sees(app, x.id)
    ok("停下来就是闲着，说得出什么时候停的", good and ago(d) < 15, d)
    f = me.told()
    ok("闲下来也有实时通知，没有 state 这一项", [sorted(i) for i in f] == [["agent_id", "state_at", "type"]], f)
    stopped = agent(app, x.id)["state_at"]

    subprocess.run(["sh", P.ENV, "server"], check=True)
    A.until(lambda: agent(app, x.id).get("state_at") == stopped, 15)
    d = agent(app, x.id)
    ok("服务器重启，电脑重连后又说一遍", d["online"] and d.get("state_at") == stopped, d)
    A.daemon()
    x.registers()
    A.until(lambda: agent(app, x.id).get("state_at") == stopped, 15)
    d = agent(app, x.id)
    ok("电脑上的后台重启也一样", d["online"] and d.get("state_at") == stopped, d)

    x.state("busy")
    x.wrote(type="user", message={"content": "再来"})
    x.wrote(type="assistant", isApiErrorMessage=True, error="authentication_failed",
            message={"id": "e", "content": [{"type": "text", "text": "Please run /login"}]})
    x.state("idle")
    good, d = sees(app, x.id, "stuck", None, "login")
    ok("工具登录失效，是等人去电脑上登录", good, d)
    x.state("busy")
    uses(x, "Bash", command="sleep 60")
    sees(app, x.id, "busy", step("command", "sleep 60"))
    x.tool.kill()
    x.tool.wait()
    A.until(lambda: not agent(app, x.id)["online"], 10)
    d = agent(app, x.id)
    ok("会话关了，什么都不剩", not d["online"] and at(d) == (None,) * 3 and "state_at" not in d, d)

    port = open(f"{P.L}/server/pg/pgdata/postmaster.pid").read().splitlines()[3].strip()
    dump = subprocess.run(["pg_dump", "--data-only", f"postgres://postgres@127.0.0.1:{port}/postgres"], capture_output=True, text=True)
    ok("服务端的数据库和日志里没有这些字", dump.returncode == 0 and "支付重构" in dump.stdout and "AddressForm" not in dump.stdout
       and "AddressForm" not in open(P.LOG, errors="replace").read(), dump.stderr)


def case_away():
    """The computer's connection breaks, and comes back by itself."""
    A.up()
    app = P.app_token("alice@imbo.test")
    x, y = A.Session(), A.Session("查日志", folder="logs")
    uses(x, "Edit", file_path=f"{x.folder}/AddressForm.tsx", old_string="a", new_string="b")
    y.state("idle")
    busy, _ = sees(app, x.id, "busy", step("edit", "AddressForm.tsx"))
    A.until(lambda: agent(app, y.id).get("state_at") and not agent(app, y.id).get("state"))
    both = lambda: [agent(app, s.id) for s in (x, y)]  # noqa: E731
    was = both()
    ok("一个会话在改文件，一个闲着", busy and at(was[1]) == (None,) * 3 and was[1].get("state_at"), [at(a) for a in was])
    me = Live(app)
    # Another connection takes its place and goes; the daemon tries again after 30 seconds.
    S = load("spawn")
    before = S.connects()
    S.Silent("alice").leave()
    began = time.time()
    A.until(lambda: not any(a["online"] for a in both()), 10)
    took, d = time.time() - began, both()
    ok("连接一断，两个会话都不在线，在做什么、从什么时候起马上都没了", took < 3 and all(not a["online"] and at(a) == (None,) * 3 and "state_at" not in a for a in d),
       [round(took, 1), [at(a) for a in d]])
    f = me.frames(1)
    ok("开着的手机当时就收到，知道要重取列表", {"type": "changed", "area": "agents"} in f, f)
    A.until(lambda: S.connects() > before, 45)
    A.until(lambda: all(a["online"] and a.get("state_at") for a in both()))
    d = both()
    ok("电脑自己连回来，又都报上来，从什么时候起跟断开前一样", all(a["online"] for a in d) and [(at(a), a.get("state_at")) for a in d] == [(at(a), a["state_at"]) for a in was],
       [(at(a), a.get("state_at")) for a in d])


def case_clock():
    """The computer's clock is off: since when is by the server's."""
    A.up()
    app = P.app_token("bob@imbo.test")
    J = load("job")
    os.kill(int(open(f"{P.L}/bob/daemon.pid").read()), 15)
    # What the clock is off by, whether the computer says what it shows, and
    # how long ago the session really stopped or, below 0, how long until.
    day = 86400
    rows = {"right": (0, True, 20), "slow-0.9": (-0.9, True, 20), "slow-600": (-600, True, 20), "fast-600": (600, True, 20),
            "slow-days": (-3 * day, True, 20), "fast-days": (3 * day, True, 20), "slow-ahead": (-600, True, -60),
            "old-slow": (-600, False, 20), "old-fast": (600, False, 20)}
    pc = J.Computer("bob", api=2)
    pc.sessions = {k: k for k in rows}
    pc.send({"type": "presence", "sessions": pc.presence()})
    A.until(lambda: all(agent(app, k).get("online") for k in rows))
    sent = {}
    for k, (off, says, back) in rows.items():
        sent[k] = time.time()
        pc.send({"type": "activity", "sessions": [{"tool": "claude-code", "session_id": k, "state": "stuck", "state_at": now(back - off), "stuck_on": "other"}],
                 **({"now": now(-off)} if says else {})})
    A.until(lambda: all(agent(app, k).get("state") for k in rows))
    # How long before it was told of the server has it that each stopped.
    got = {k: round(sent[k] - datetime.datetime.fromisoformat(agent(app, k)["state_at"]).timestamp(), 2) for k in rows}

    def right(**want):
        return all(abs(got[k.replace("_", "-")] - v) < 0.4 for k, v in want.items())
    ok("钟准的，停住的时间照它写的", right(right=20), got)
    ok("慢 0.9 秒的，挪准了", abs(got["slow-0.9"] - 20) < 0.4, got)
    ok("慢 10 分钟、快 10 分钟的，挪准了", right(slow_600=20, fast_600=20), got)
    ok("差三天的也挪得准", right(slow_days=20, fast_days=20), got)
    ok("挪完不晚于现在", right(slow_ahead=0), got)
    ok("老后台不说几点，照旧：慢的照它写的，快的算现在", right(old_slow=620, old_fast=0), got)
    pc.leave()


def case_codex():
    app = C.up()
    t = C.Terminal()
    call = lambda cmd: {"name": "exec_command", "args": {"cmd": cmd}}  # noqa: E731
    me = Live(app)
    t.says(call("sleep 6; true"))
    good, d = sees(app, t.thread, "busy", step("command", "sleep 6"))
    ok("正在跑的命令，不带外面那层 shell", good and ago(d) < 10, d)
    ok("跑完", t.ended() == "completed", "")
    good, d = sees(app, t.thread)
    ok("停下来就是闲着", good and ago(d) < 10, d)
    got = me.told()
    ok("实时连接都收到了", [at(f)[0] for f in got][-1] is None and ("busy", step("command", "sleep 6"), None) in map(at, got), got)

    open(f"{C.WORK}/old.txt", "w").write("一\n旧\n")
    THINKS.append(4)
    t.says(C.patch("*** Update File: old.txt", "@@", " 一", "-旧", "+新"), call("cat old.txt"), {"name": "refund", "ns": "mcp__shop", "args": {"order": 7}})
    seen = []
    while t.ended(0.3) is None:
        a = at(agent(app, t.thread))[1]
        if a not in seen:
            seen.append(a)
        if c := next(filter(C.is_open, C.A.asks(app)), None):
            C.A.answer(app, c["id"], True)
    THINKS.clear()
    ok("改文件、读文件、用别的工具分得清，想下一步时还显示着", [s for s in seen if s] == [step("edit", "old.txt"), step("read", "old.txt"), step("other", "shop · refund")], seen)
    ok("文件改了", open(f"{C.WORK}/old.txt").read() == "一\n新\n", "")

    t.says(C.run(f"touch {C.L}/work/yes.txt"))
    c = C.A.card(app)
    time.sleep(4)
    d = agent(app, t.thread)
    ok("等人点头而卡片在，算在忙", c and at(d)[0] == "busy", at(d))
    C.A.answer(app, c["id"], True)
    ok("一直听着的会话，卡片照样能答", t.ended() == "completed" and C.there("yes.txt"), "")

    t.says(call("sleep 7"))
    sees(app, t.thread, "busy", step("command", "sleep 7"))
    t.quits()
    good, d = sees(app, t.thread, wait=12)
    ok("终端关了，那一轮照样做完", good and d["online"], d)
    time.sleep(5)
    d = agent(app, t.thread)
    ok("后台不再听它，会话也没被卸掉", d["online"] and at(d) == (None,) * 3, d)

    t = C.Terminal()
    sees(app, t.thread, wait=12)
    REFUSE.append(1)
    t.says(call("true"))
    t.ended(40)
    good, d = sees(app, t.thread, "stuck", None, "login")
    ok("模型那头说没登录，是等人去电脑上登录", good, [d, [m["params"]["turn"]["error"] for m in t.got if m.get("method") == "turn/completed"]])
    REFUSE.clear()
    t.says(call("true"))
    ok("登录好了再跑一轮", t.ended() == "completed", "")
    good, d = sees(app, t.thread)
    ok("就不再写等登录", good, d)

    C.KIDS[0].kill()
    C.KIDS.pop(0).wait()
    A.until(lambda: not agent(app, t.thread)["online"], 15)
    d = agent(app, t.thread)
    ok("Codex 自己的服务没了，什么都不剩", not d["online"] and "state_at" not in d, d)


def main():
    global CASE, STEP, A, C, P
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for name in want or cases:
        CASE, STEP = name, 0
        if name == "codex":
            C = load("codex-ask")
            A = C.A
            post = C.Model.do_POST

            def do_post(self):
                time.sleep(sum(THINKS))
                if not REFUSE:
                    return post(self)
                self.rfile.read(int(self.headers["content-length"]))
                self.send_response(401)
                self.end_headers()
                self.wfile.write(b'{"error":{"message":"Unauthorized"}}')
            C.Model.do_POST = do_post
        else:
            C, A = None, load("ask")
        P = A.P
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            line = e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {line}")
        FAILS.append(P.FAILS)
        for p in (C or A).KIDS + A.KIDS:
            if p.poll() is None:
                p.kill()
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-activity-{name}.txt"), "w").write("\n".join(([head] if head else []) + P.OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(sum(FAILS) > 0)


A = C = P = None
FAILS, REFUSE, THINKS = [], [], []

if __name__ == "__main__":
    main()
