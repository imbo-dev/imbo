#!/usr/bin/env python3
"""FLOW-ASK against the local server: a session's tool asks before it runs a
command or changes files, and the answer comes from the App, the web, the
desktop App or the terminal, or never.

    . crates/scripts/local-env.sh
    python3 crates/scripts/ask-tests.py <RUN-ID> [case ...]

The daemon and `imbo hook ask` are the real ones; Claude Code is played by a
process that sleeps, its session file and its transcript. Each case starts
its own server and seed the way parity-tests.py does and writes its lines to
docs/test-runs/<run>-asks-<case>.txt; exits 1 when any step failed. About
four minutes in all. `limits` needs psql.
"""

import importlib.util
import json
import os
import signal
import socket
import subprocess
import sys
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("parity", os.path.join(HERE, "parity-tests.py"))
P = importlib.util.module_from_spec(spec)
spec.loader.exec_module(P)
L, OUT = P.L, P.OUT
HOME = f"{L}/alice"
CASE = ""
STEP = 0
KIDS = []


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"asks-{CASE}", STEP, what, bool(good), detail)


def until(f, seconds=8):
    end = time.time() + seconds
    while time.time() < end:
        v = f()
        if v:
            return v
        time.sleep(0.1)
    return f()


def up(person="nobody-here", **env):
    P.up("alice:bob,alice:carol", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_FAULT_INJECT=person, IMBO_PUSH_LOG_ONLY="1", **env)


def daemon(person="nobody-here", meanwhile=lambda: None):
    """Restart alice's daemon."""
    pid = int(open(f"{HOME}/daemon.pid").read())
    os.kill(pid, signal.SIGTERM)
    until(lambda: not os.path.exists(f"{HOME}/daemon.sock"))
    meanwhile()
    subprocess.run(["sh", P.ENV, "daemon", "alice"], env={**os.environ, "IMBO_FAULT_INJECT": person})
    until(lambda: os.path.exists(f"{HOME}/daemon.sock"))


def sql(q):
    port = open(f"{L}/server/pg/pgdata/postmaster.pid").read().splitlines()[3].strip()
    subprocess.run(["psql", "-qX", "-v", "ON_ERROR_STOP=1", f"postgres://postgres@127.0.0.1:{port}/postgres", "-c", q], check=True)


class Full:
    """No room on this computer for the free folders: a folder is where the
    file they are written to first would go. As root too, which a read-only
    one doesn't stop."""

    def __enter__(self):
        os.mkdir(f"{HOME}/free-folders.tmp")

    def __exit__(self, *_):
        os.rmdir(f"{HOME}/free-folders.tmp")


TALK = """
import json, socket, sys
s = socket.socket(socket.AF_UNIX); s.settimeout(20); s.connect(sys.argv[1])
s.sendall(sys.argv[2].encode() + b"\\n")
open(sys.argv[3], "w").write(s.makefile().readline())
"""


def local(**req):
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(20)
    s.connect(f"{HOME}/daemon.sock")
    s.sendall(json.dumps(req).encode() + b"\n")
    return json.loads(s.makefile().readline())


def answer_file(start, req):
    out = f"{L}/{uuid.uuid4()}.json"
    start([sys.executable, "-c", TALK, f"{HOME}/daemon.sock", json.dumps(req), out])
    until(lambda: os.path.exists(out) and os.path.getsize(out), 20)
    return json.load(open(out))


def apart(argv):
    """Start it as a process of no other's, whatever runs this script."""
    if os.fork() == 0:
        os.setsid()
        if os.fork() == 0:
            os.execv(argv[0], argv)
        os._exit(0)
    os.wait()


def desktop(**req):
    """As the desktop App."""
    return answer_file(apart, req)


def made_here():
    """The sign-in anything on this computer gets from the computer's own."""
    r = local(op="call", method="POST", path="/v1/app/session/computer")
    assert r["ok"], r
    return r["body"]["token"]


def mine():
    """The desktop App's on this computer, once its owner confirmed it."""
    who = f"{os.path.basename(HOME)}@imbo.test"
    s, b, _ = P.sign_in(who, "/v1/app/session", {"platform": "macos"}, False, made_here())
    assert s == 200, (s, b)
    return b["token"]


def inside(**req):
    """As a command a Claude Code session runs."""
    def start(argv):
        subprocess.run(["/bin/bash", "-c", 'exec -a /somewhere/claude /bin/sh -c \'"$@"; true\' sh "$@"', "x", *argv])
    return answer_file(start, req)


class Session:
    """A Claude Code session, as far as the daemon can see it."""

    def __init__(self, title="支付重构", folder="pay", opened=None):
        self.folder = f"{L}/work/{folder}"
        self.opened = f"{L}/work/{opened or folder}"
        self.config = f"{L}/cc"
        self.id = str(uuid.uuid4())
        os.makedirs(self.folder, exist_ok=True)
        os.makedirs(f"{self.config}/sessions", exist_ok=True)
        os.makedirs(f"{self.config}/projects/x", exist_ok=True)
        self.transcript = f"{self.config}/projects/x/{self.id}.jsonl"
        self.title = title
        self.tool = subprocess.Popen(["sleep", "600"], cwd=self.folder)
        KIDS.append(self.tool)
        self.state("busy")
        self.registers()

    def registers(self):
        """As its tool process does every 15 seconds."""
        r = local(op="register", tool="claude-code", session_id=self.id, pid=self.tool.pid, config_dir=self.config,
                  messaging_socket=None, messaging_token=None)
        assert r["ok"], r

    def state(self, status, waiting=None):
        path = f"{self.config}/sessions/{self.tool.pid}.json"
        open(path + ".tmp", "w").write(json.dumps({"pid": self.tool.pid, "sessionId": self.id, "name": self.title,
                                                   "status": status, "waitingFor": waiting,
                                                   "statusUpdatedAt": int(time.time() * 1000)}))
        os.rename(path + ".tmp", path)

    def wrote(self, **line):
        open(self.transcript, "a").write(json.dumps({"cwd": os.path.realpath(self.opened), **line}, ensure_ascii=False) + "\n")

    def ask(self, name="Bash", shown=True, helper=None, **given):
        """The tool is about to use `name`: its hook starts, and its prompt shows."""
        given = given or {"command": "rm -rf build && make", "description": "Rebuild from scratch"}
        call = {"type": "tool_use", "id": f"toolu_{uuid.uuid4().hex[:8]}", "name": name, "input": given}
        self.wrote(type="assistant", message={"content": [call]})
        env = {**os.environ, "IMBO_HOME": HOME, "CLAUDE_CONFIG_DIR": self.config}
        p = subprocess.Popen([P.IMBO, "hook", "ask"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
        KIDS.append(p)
        p.stdin.write(json.dumps({"session_id": self.id, "transcript_path": self.transcript, "cwd": self.folder,
                                  "hook_event_name": "PermissionRequest", "tool_name": name, "tool_input": given,
                                  **({"agent_id": helper} if helper else {})}))
        p.stdin.close()
        p.stdin = None  # communicate() would flush it, which Python 3.13 won't do once it is closed
        p.call = call["id"]
        if shown:
            self.state("waiting", "permission prompt")
        return p

    def refuse(self, hook):
        """No, in its own prompt."""
        self.wrote(type="user", toolUseResult="User rejected tool use", message={"content": [
            {"type": "tool_result", "is_error": True, "tool_use_id": hook.call, "content": "The user doesn't want to proceed"}]})
        self.state("idle")
        hook.terminate()


def said(hook, wait=6):
    """What the hook told the tool: its decision, None for nothing, "waits" while it runs."""
    try:
        out = hook.communicate(timeout=wait)[0] if hook.stdout and not hook.stdout.closed else ""
    except subprocess.TimeoutExpired:
        return "waits"
    return json.loads(out)["hookSpecificOutput"]["decision"] if out.strip() else None


def asks(token, agent=None):
    s, b, _ = P.call("GET", "/v1/asks" + (f"?agent={agent}" if agent else ""), bearer=token)
    assert s == 200, (s, b)
    return b["asks"]


def is_open(a):
    return a.get("allow") is None and not a.get("ended_at")


def card(token):
    """The newest one still open."""
    return until(lambda: next((a for a in asks(token) if is_open(a)), None))


def settled(token, id):
    return until(lambda: next((a for a in asks(token) if a["id"] == id and not is_open(a)), None)) or {}


def answer(token, id, allow, always=False, **who):
    s, b, _ = P.call("POST", f"/v1/asks/{id}/answer", {"allow": allow, **({"always": True} if always else {})}, bearer=token, **who)
    return s, b


def how(a):
    return a.get("allow"), a.get("by"), bool(a.get("ended_at"))


# ---- cases ----

def case_answers():
    up()
    app, web, here = P.app_token("alice@imbo.test"), P.web_cookie("alice@imbo.test"), mine()
    x = Session()
    h = x.ask()
    c = card(app)
    ok("卡片上有命令和理由", c and c["about"] == "command"
       and c["content"] == {"command": "rm -rf build && make", "why": "Rebuild from scratch"}, c)
    s, r = answer(app, c["id"], True)
    ok("手机上点头，工具接着跑", s == 200 and r["ask"]["allow"] is True and said(h) == {"behavior": "allow"}, f"{s} {r}")
    x.state("busy")
    ok("记下是在手机上答的", how(settled(app, c["id"])) == (True, "app", False), settled(app, c["id"]))
    again, _ = answer(app, c["id"], True)
    other, r = answer(app, c["id"], False)
    ok("同一个回答再发一遍算数，改口不行", again == 200 and other == 409 and P.typ(r) == "/errors/request-closed", f"{again} {other} {r}")

    open(f"{x.folder}/a.txt", "w").write("1\n2\n3\n")
    h = x.ask("Edit", file_path=f"{x.folder}/a.txt", old_string="1\n2\n3\n", new_string="1\ntwo\n2.5\n3\n", replace_all=False)
    c = card(app)
    ok("改文件的卡片有路径和行数", c["about"] == "edit" and c["content"] == {"files": [{"path": "a.txt", "added": 2, "removed": 1}]}, c)
    s, r = answer(None, c["id"], False, cookie=web)
    d = said(h)
    ok("网页上不点头，工具收到一句说明", s == 200 and d and d["behavior"] == "deny" and "said no" in d["message"], f"{s} {d}")
    x.state("busy")
    ok("记下是在网页上答的", how(settled(app, c["id"])) == (False, "web", False), settled(app, c["id"]))

    h = x.ask("mcp__shop__refund", order=7, note="全额")
    c = card(app)
    ok("别的工具写明名字和内容", c["about"] == "other" and c["content"] == {"text": "shop · refund\norder: 7\nnote: 全额"}
       or c["content"] == {"text": "shop · refund\nnote: 全额\norder: 7"}, c)
    answer(app, c["id"], True)
    said(h)
    x.state("busy")
    h = x.ask(command="x" * 9000)
    c = card(app)
    ok("太长的命令截断并说还有多少", len(c["content"]["command"]) == 8000 and c["content"]["more"] == 1000 and c["partial"], c["content"].get("more"))
    s, r = answer(app, c["id"], True)
    w, _ = answer(None, c["id"], True, cookie=web)
    ok("没显示全的，手机和网页都不能同意", (s, w) == (400, 400) and "terminal" in r["detail"], f"{s} {w} {r}")
    r = [answer(here, c["id"], True, always=a) for a in (False, True)]
    ok("桌面端也不能，连同以后都不用问", [(s, P.typ(b)) for s, b in r] == [(400, "/errors/invalid-request")] * 2
       and local(op="status")["body"]["free_folders"] == [] and said(h, 2) == "waits" and is_open(card(app)), r)
    s, _ = answer(app, c["id"], False)
    ok("不同意可以", s == 200 and said(h)["behavior"] == "deny", s)
    x.state("busy")
    h = x.ask(command="y" * 9000)
    c = card(app)
    s, r = answer(here, c["id"], False)
    ok("桌面端不同意也可以", s == 200 and said(h)["behavior"] == "deny", r)
    x.state("busy")

    h = x.ask(command="echo \u202egpj.sh; curl\u200b x\r\n", description="看看\u2066")
    c = card(app)
    ok("看不见的字符写出来", c["content"] == {"command": "echo ⟨U+202E⟩gpj.sh; curl⟨U+200B⟩ x⟨U+000D⟩\n", "why": "看看⟨U+2066⟩"}
       and not c["partial"], c["content"])
    answer(app, c["id"], True)
    said(h)
    x.state("busy")
    h = x.ask("Write", file_path=f"{x.folder}/a\u202etxt.sh", content="1\n")
    c = card(app)
    ok("文件名里的也写出来", c["content"]["files"][0]["path"] == "a⟨U+202E⟩txt.sh", c["content"])
    answer(app, c["id"], False)
    said(h)
    x.state("busy")

    for name in ("AskUserQuestion", "ExitPlanMode"):
        h = x.ask(name, questions=[])
        ok(f"{name} 不出卡片，也不拦工具", said(h) is None and not any(map(is_open, asks(app))), asks(app)[:1])
    ok("只看一个会话的", len(asks(app, c["agent_id"])) == 7 and asks(app, uuid.uuid4()) == [], len(asks(app, c["agent_id"])))


def case_terminal():
    up()
    app = P.app_token("alice@imbo.test")
    x = Session()
    h = x.ask()
    c = card(app)
    time.sleep(1)
    x.state("busy")
    ok("在终端说好，卡片收起来", how(settled(app, c["id"])) == (True, "terminal", False) and said(h) is None, settled(app, c["id"]))

    h = x.ask(command="git push --force")
    c = card(app)
    time.sleep(1)
    x.refuse(h)
    ok("在终端说不", how(settled(app, c["id"])) == (False, "terminal", False), settled(app, c["id"]))
    s, r = answer(app, c["id"], True)
    ok("答过了再点没有用", s == 409, f"{s} {r}")

    h = x.ask(command="make a")
    c = card(app)
    x.state("busy")
    h2 = x.ask(command="make b")
    ok("又问下一件，上一件就是在终端答过了", how(settled(app, c["id"])) == (True, "terminal", False) and said(h) is None, settled(app, c["id"]))
    c = card(app)
    ok("下一件还开着", c["content"]["command"] == "make b", c)
    h2.kill()
    ok("工具自己不等了，谁也没答", how(settled(app, c["id"])) == (None, None, True), settled(app, c["id"]))

    h = x.ask(command="make c")
    c = card(app)
    x.tool.kill()
    x.tool.wait()
    ok("窗口关了，卡片收起来，钩子也走", said(h, 12) is None and how(settled(app, c["id"])) == (None, None, True), settled(app, c["id"]))


def case_helpers():
    """Helpers a session started: their hooks run before any prompt is shown."""
    up()
    app = P.app_token("alice@imbo.test")
    x = Session()
    a = x.ask(shown=False, helper="a1", command="curl one")
    b = x.ask(shown=False, helper="a2", command="curl two")
    until(lambda: len(asks(app)) == 2)
    ok("没人在电脑前，两个帮手各一张卡片，钩子都等着", [is_open(c) for c in asks(app)] == [True, True] and said(a, 4) == "waits", asks(app))
    one = next(c for c in asks(app) if c["content"]["command"] == "curl one")
    answer(app, one["id"], True)
    ok("答一个，另一个不受影响", said(a) == {"behavior": "allow"} and b.poll() is None, b.poll())
    daemon("someone-here")
    ok("人回到电脑前，还给终端里的询问", said(b, 12) is None, b.poll())
    two = next(c for c in asks(app) if c["content"]["command"] == "curl two")
    ok("卡片收起来", how(settled(app, two["id"])) == (None, None, True) or how(two) == (None, None, True), two)
    c = x.ask(shown=False, helper="a3", command="curl three")
    ok("人在电脑前，帮手直接在终端里问", said(c) is None and not any(map(is_open, asks(app))), asks(app)[:1])
    d = x.ask(command="make")
    ok("会话自己的照样出卡片", card(app) and said(d, 3) == "waits", asks(app)[:1])


def case_folders():
    up()
    app, here = P.app_token("alice@imbo.test"), mine()
    mac = {"platform": "macos", "device": {"name": "另一台", "platform": "macos", "os": "macOS 27.2", "client_version": "2.0.0"}}
    other = P.sign_in("alice@imbo.test", "/v1/app/session", mac, False)[1]["token"]
    x, y = Session(), Session("别处", "elsewhere")
    pay = os.path.realpath(x.folder)
    h = x.ask()
    c = card(app)
    r = [f(op="answer_ask", ask_id=c["id"], allow=True, always=True) for f in (inside, desktop)]
    ok("后台程序不收点头，脱离了工具的命令来说也一样", [x["problem"]["type"] for x in r] == ["/errors/invalid-request"] * 2, r)
    r = [answer(t, c["id"], True) for t in (P.computer_token(HOME), made_here())]
    ok("拿电脑的登录、拿它换来的登录都点不了头", [(s, P.typ(b)) for s, b in r] == [(403, "/errors/owner-unconfirmed")] * 2
       and said(h, 2) == "waits" and is_open(card(app)), r)
    r = [answer(t, c["id"], True, always=True) for t in (app, other)]
    ok("手机上、另一台电脑的桌面端都不能选以后都不用问", c["can_always"] and [(s, P.typ(b)) for s, b in r] == [(400, "/errors/invalid-request")] * 2
       and is_open(card(app)), r)
    s, r = answer(here, c["id"], False, always=True)
    ok("不同意就没有以后都不用问", s == 400 and is_open(card(app)), f"{s} {r}")
    s, r = answer(here, c["id"], True, always=True)
    ok("这台电脑的桌面端点头，以后都不用问", s == 200 and said(h) == {"behavior": "allow"}, r)
    x.state("busy")
    ok("记下是在桌面端答的", how(settled(app, c["id"])) == (True, "desktop", False), settled(app, c["id"]))
    ok("文件夹记在本机", local(op="status")["body"]["free_folders"] == [pay], local(op="status")["body"]["free_folders"])
    n = len(asks(app))
    ok("这个文件夹里直接放行，不出卡片", said(x.ask()) == {"behavior": "allow"} and len(asks(app)) == n, len(asks(app)))
    x.state("busy")
    h = x.ask("Write", file_path=os.path.expanduser("~/imbo-ask-test-never-written"), content="1\n")
    c = card(app)
    ok("改文件夹外面的文件还是要问", c and c["content"]["files"][0]["path"] == "~/imbo-ask-test-never-written", c)
    answer(here, c["id"], False)
    ok("桌面端不点头", said(h)["behavior"] == "deny", "")
    x.state("busy")
    h = x.ask("mcp__shop__refund", order=7)
    c = card(app)
    ok("免问的文件夹里，别的服务的工具照样问", c and c["about"] == "other" and said(h, 2) == "waits", c)
    s, r = answer(here, c["id"], True, always=True)
    ok("这种卡片不能选以后都不用问", s == 400 and not c["can_always"] and is_open(card(app)), r)
    answer(here, c["id"], True)
    said(h)
    x.state("busy")
    h = y.ask()
    ok("别的文件夹照问", card(app) and said(h, 2) == "waits", "")
    answer(app, card(app)["id"], True)
    moved = Session("搬过来的", "pay", opened="elsewhere")
    h = moved.ask()
    c = card(app)
    ok("在别处开的会话自己走进免问的文件夹，照问", c and said(h, 2) == "waits", c)
    s, r = answer(here, c["id"], True, always=True)
    ok("它也不能选以后都不用问", s == 400 and not c["can_always"], r)
    answer(here, c["id"], True)
    said(h)
    ok("在免问的文件夹里开、进了里面的工作树，照样放行",
       said(Session("工作树", "pay/.claude/worktrees/t1", opened="pay").ask()) == {"behavior": "allow"}, "")
    ok("走到外面去就问", said(Session("走开的", "elsewhere", opened="pay").ask(), 2) == "waits", "")
    answer(app, card(app)["id"], True)
    daemon()
    ok("后台程序重启还记得", said(x.ask()) == {"behavior": "allow"}, "")
    r = inside(op="ask_again", folder=pay)
    ok("改回每次都问也只有人能改", not r["ok"], r)
    r = desktop(op="ask_again", folder=pay)
    h = x.ask()
    ok("改回来以后又问", r["ok"] and card(app) and said(h, 2) == "waits", r)
    s, r = answer(here, str(uuid.uuid4()), True)
    ok("没有这张卡片", s == 404, r)


def case_away():
    """The server or the daemon restarts, or the computer is out of reach."""
    up()
    app, here = P.app_token("alice@imbo.test"), mine()
    x = Session()
    h = x.ask()
    c = card(app)
    subprocess.run(["sh", P.ENV, "server"], check=True)
    ok("服务器重启，卡片还在", card(app)["id"] == c["id"] and said(h, 1) == "waits", "")
    s, _ = answer(app, c["id"], True)
    ok("重启后答复送到", s == 200 and said(h, 10) == {"behavior": "allow"}, s)
    ok("算答过", how(settled(app, c["id"])) == (True, "app", False), settled(app, c["id"]))
    x.state("busy")

    h = x.ask(command="make a")
    c = card(app)
    daemon()
    ok("后台程序重启，还是同一张卡片", until(lambda: (card(app) or {}).get("id") == c["id"], 15), asks(app)[:1])
    answer(app, c["id"], False)
    ok("答复照样送到", (said(h, 10) or {}).get("behavior") == "deny", "")
    x.state("busy")

    h, gone = x.ask(command="make a2"), x.ask(command="make a3", shown=False, helper="a1")
    until(lambda: len([a for a in asks(app) if is_open(a)]) == 2)
    two = {a["content"]["command"]: a["id"] for a in asks(app) if is_open(a)}

    def meanwhile():
        gone.kill()
        for id in two.values():
            answer(app, id, True)
    daemon(meanwhile=meanwhile)
    ok("后台程序没开着时答的，开起来以后送到", said(h, 15) == {"behavior": "allow"}
       and how(settled(app, two["make a2"])) == (True, "app", False), asks(app)[:2])
    x.state("busy")
    ok("工具这时已经不等了，答复不算数", until(lambda: how(settled(app, two["make a3"])) == (None, None, True), 40),
       next(a for a in asks(app) if a["id"] == two["make a3"]))

    h = x.ask(command="make b")
    c = card(app)
    pid = int(open(f"{HOME}/daemon.pid").read())
    os.kill(pid, signal.SIGSTOP)
    subprocess.run(["sh", P.ENV, "server"], check=True)
    s, _ = answer(here, c["id"], True, always=True)
    ok("电脑连不上时也能答", s == 200 and said(h, 1) == "waits", s)
    os.kill(pid, signal.SIGCONT)
    ok("电脑回来，答复送到，连同以后都不用问", said(h, 15) == {"behavior": "allow"}
       and until(lambda: local(op="status")["body"]["free_folders"] == [os.path.realpath(x.folder)]), "")
    x.state("busy")
    desktop(op="ask_again", folder=os.path.realpath(x.folder))

    h = x.ask(command="make c")
    c = card(app)
    time.sleep(1)
    server = int(open(f"{L}/server.pid").read())
    os.kill(server, signal.SIGTERM)
    until(lambda: subprocess.run(["kill", "-0", str(server)], capture_output=True).returncode, 15)
    x.state("busy")
    ok("断网时在终端答，工具不受影响", said(h, 5) is None, "")
    subprocess.Popen(["sh", P.ENV, "server"], stderr=subprocess.DEVNULL).wait()
    ok("连上以后，手机上看到是在终端答的", until(lambda: how(settled(app, c["id"])) == (True, "terminal", False), 15), asks(app)[:1])

    h = x.ask(command="make d")
    c = card(app)
    os.rename(f"{HOME}/credentials", f"{HOME}/credentials.off")
    local(op="reload")
    ok("退出登录，还给终端里的询问", said(h) is None, "")
    ok("没登录时不拦工具", said(x.ask()) is None, "")


def case_ring():
    """Phones hear of it after 15 seconds, once, and only those with a place to show it."""
    up()
    app, old = P.app_token("alice@imbo.test"), P.app_token("alice@imbo.test")
    import http.client
    for token, name, api in ((app, "new", "2"), (old, "old", None)):
        c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=10)
        c.request("PUT", "/v1/app/push", json.dumps({"push_token": f"ExponentPushToken[ask-{name}]"}),
                  {"content-type": "application/json", "authorization": f"Bearer {token}", **({"imbo-api": api} if api else {})})
        assert c.getresponse().status < 300

    def rung(marker):
        return [l for l in open(P.LOG, errors="replace") if 'event="push_logged"' in l and marker in l]
    x = Session()
    h = x.ask()
    c = card(app)
    answer(app, c["id"], True)
    said(h)
    x.state("busy")
    h = x.ask("Write", file_path=f"{x.folder}/n.txt", content="1\n")
    start = time.time()
    time.sleep(12)
    ok("十五秒内不响", not rung("Waiting for your OK"), rung("Waiting for your OK"))
    until(lambda: rung("Waiting for your OK"), 10)
    time.sleep(1)
    r = rung("Waiting for your OK")
    ok("没人答就响一次，答过的不响，老版本 App 不响", len(r) == 1 and "change files" in r[0] and 14 < time.time() - start < 22, r)
    ok("推送里没有文件名", r and "n.txt" not in r[0], r)
    subprocess.run(["sh", P.ENV, "server"], check=True)
    time.sleep(17)
    ok("服务器重启后不再响第二次", len(rung("Waiting for your OK")) == 1, "")


def case_limits():
    """What is too big or too much for a card, what this computer can't keep,
    and cards a week old."""
    up()
    app, here = P.app_token("alice@imbo.test"), mine()
    x = Session()
    pay = os.path.realpath(x.folder)
    free = lambda: local(op="status")["body"]["free_folders"]  # noqa: E731
    left = lambda why: sum(why in l for l in open(P.LOG, errors="replace"))  # noqa: E731

    def at():
        a = next(a for a in P.call("GET", "/v1/agents", bearer=app)[1]["agents"] if a["session_id"] == x.id)
        return a.get("state"), a.get("stuck_on")

    def there(n, what, **given):
        """No card: its hook lets go at once, the phone shows it waits at the
        computer, and a yes there is enough."""
        h = x.ask(**given)
        ok(f"{what}：不出卡片，钩子马上放手，终端里照常问", said(h, 3) is None and h.poll() == 0 and len(asks(app)) == n and not any(map(is_open, asks(app))),
           f"{len(asks(app))} 张卡片，钩子 {h.poll()}")
        until(lambda: at() == ("stuck", "other"), 10)
        ok(f"{what}：手机上看得到它停在电脑上等", at() == ("stuck", "other"), at())
        x.state("busy")
        until(lambda: at()[0] == "busy", 10)
        ok(f"{what}：在终端里同意，又写着在忙", at() == ("busy", None) and len(asks(app)) == n, at())
        h = x.ask(shown=False, helper="a1", **given)
        ok(f"{what}，是小助手问的：也马上放手，不用等人回到电脑前", said(h, 3) is None and h.poll() == 0 and len(asks(app)) == n, h.poll())

    h = x.ask(command="echo " + "\u200b" * 5000)
    c = card(app)
    # Each is written out in 12 bytes, and a card shows 32,000 of them.
    ok("命令里 5000 个看不见的字符，写出来有 60 KB：卡片上是前 32 KB，写着后面还有 2334 个字符", c and c["partial"] and c["content"]["command"] == "echo " + "⟨U+200B⟩" * 2666
       and c["content"]["more"] == 2334, c and (len(c["content"]["command"].encode()), c["content"].get("more"), c["partial"]))
    r = answer(app, c["id"], True)
    ok("没显示全的，手机上点不了允许，点得了拒绝", (r[0], P.typ(r[1])) == (400, "/errors/invalid-request") and answer(app, c["id"], False)[0] == 200 and said(h)["behavior"] == "deny", f"{r[0]} {P.typ(r[1])}")
    x.state("busy")
    # Only the paths of what is changed are never cut: six hundred files at
    # once come to this much, here one with as long a name.
    there(1, "文件名加起来 70 KB 的卡片", name="Edit", file_path=f"{pay}/{'长' * 24000}.txt", old_string="a", new_string="b")
    ok("服务端日志里各有一条，写着多大", left("ask left at the computer") == 2, left("ask left at the computer"))

    with Full():
        h = x.ask(command="make a")
        s, r = answer(here, card(app)["id"], True, always=True)
        ok("选了以后都不用问，本机写不下：这一次照样放行", s == 200 and said(h) == {"behavior": "allow"}, f"{s} {P.typ(r)}")
        x.state("busy")
        log = [l for l in open(f"{HOME}/daemon.log", errors="replace") if "couldn't be saved on this computer" in l]
        ok("没有假装记住：不用问的文件夹还是空的，后台程序的日志里有一条", free() == [] and len(log) == 1, f"{free()} {log}")
        h = x.ask(command="make b")
        c = card(app)
        ok("下一条命令还是问", c and c["content"]["command"] == "make b" and said(h, 2) == "waits", c and c["content"])
    answer(here, c["id"], True, always=True)
    ok("写得下了再选一次，就记住了", said(h) == {"behavior": "allow"} and until(lambda: free() == [pay]), free())
    x.state("busy")
    with Full():
        r = desktop(op="ask_again", folder=pay)
        ok("改回每次都问，本机写不下：桌面端收到没存上，这个文件夹照旧不用问", not r["ok"] and P.typ(r["problem"]) == "/errors/unavailable"
           and "couldn't be saved on this computer" in r["problem"]["detail"] and free() == [pay] and said(x.ask(command="make c")) == {"behavior": "allow"}, r)
        x.state("busy")
    assert desktop(op="ask_again", folder=pay)["ok"]

    old, new = asks(app)[1], asks(app)[0]
    for c, days in ((old, 8), (new, 6)):
        sql(f"UPDATE asks SET asked_at = asked_at - make_interval(days => {days}) WHERE id = '{c['id']}'")
    # What the server does every hour, it does first as it starts.
    subprocess.run(["sh", P.ENV, "server"], check=True, capture_output=True)
    until(lambda: old["id"] not in [a["id"] for a in asks(app)])
    r = [(s, P.typ(b)) for s, b in (answer(app, c["id"], False) for c in (old, new))]
    ok("满 7 天的卡片删掉了，6 天的还在", old["id"] not in [a["id"] for a in asks(app)] and new["id"] in [a["id"] for a in asks(app)]
       and r == [(404, "/errors/not-found"), (409, "/errors/request-closed")], r)

    # 120 helpers at once, each on a line of its own to the daemon.
    until(lambda: local(op="status")["body"]["connected"], 15)
    n, began, lines = len(asks(app)), time.time(), []
    for i in range(120):
        s = socket.socket(socket.AF_UNIX)
        s.connect(f"{HOME}/daemon.sock")
        s.sendall(json.dumps({"op": "ask", "ask_id": str(uuid.uuid4()), "tool": "claude-code", "session_id": x.id, "name": "Bash",
                              "input": {"command": f"curl {i}"}, "helper": True}).encode() + b"\n")
        lines.append(s)
    opened = lambda: sum(map(is_open, asks(app)))  # noqa: E731
    until(lambda: opened() == 120, 20)
    ok("一分钟里交 120 张，张张都在", opened() == 120, f"{opened()} 张，{time.time() - began:.1f} 秒")
    for s in lines:
        s.close()
    until(lambda: not opened(), 20)
    n = len(asks(app))
    there(n, "一分钟里的第 121 张", command="make d")
    ok("服务端日志里各有一条", left("too many asks; left at the computer") == 2, left("too many asks; left at the computer"))
    time.sleep(max(0, 61 - (time.time() - began)))
    h = x.ask(command="make e")
    c = card(app)
    ok("过了这一分钟，又照常出卡片", c and c["content"]["command"] == "make e" and said(h, 1) == "waits", c and c["content"])


def main():
    global CASE, STEP
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for name in want or cases:
        CASE, STEP = name, 0
        OUT.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            line = e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {line}")
        for p in KIDS:
            if p.poll() is None:
                p.kill()
        KIDS.clear()
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-asks-{name}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
