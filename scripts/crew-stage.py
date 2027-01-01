#!/usr/bin/env python3
"""Sessions that stop for each of the reasons, listen in three ways and keep a
channel's board, and an assistant that talks with one of them a lot, beside a
local server the web's tests/stage.py put up; for looking at a client's
screens.

    export IMBO_TEST_HOME=/tmp/… IMBO_TEST_PORT=… WEB_ORIGIN=http://localhost:5190 IMBO_SCRIPTS=<this folder>
    export IMBO_CALLBACK_PRIVATE=1                 # the Dot lives here
    python3 <imbo-web>/app/tests/stage.py up
    python3 scripts/crew-stage.py play &           # six more sessions of alice's, a board with four versions, one without; a Dot with five of mine and its, and six with a session

It stays there, as the sessions' tools. Then, from another terminal with the same variables:

    … crew-stage.py stop "登录页" quota             # or context, compact, error; none to have it go on and finish
    … crew-stage.py busy "登录页"                   # or idle
    … crew-stage.py compact takes 6                # from now on compacting takes that long (at first 2 seconds)
    … crew-stage.py compact says "No messages to compact"   # fails with that; "later" for busy; "" to work again
    … crew-stage.py card "登录页" "rm -rf build"    # its tool asks before it runs that
    … crew-stage.py board bob "15 分钟" "20 分钟"   # bob changes those words on the board of `payments`
    … crew-stage.py board session "15 分钟" "20 分钟"   # a session does
    … crew-stage.py channel create "Release team" 排查   # `imbo channel …` as the session 登录页
    … crew-stage.py chatter 9                      # the Dot and a session write each other that many more
    … crew-stage.py dot "都发出去了" 31              # the Dot writes to alice, or answers message 31 to her
    … crew-stage.py see                            # what the server says of the sessions and of the channel
"""

import importlib.util
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
if "L" not in os.environ:
    os.execvp("sh", ["sh", "-c", 'f=$0; set -- "$@"; . "$(dirname "$f")/local-env.sh"; exec python3 -u "$f" "$@"', os.path.abspath(__file__), *sys.argv[1:]])

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("controls", os.path.join(HERE, "controls-tests.py"))
C = importlib.util.module_from_spec(spec)
spec.loader.exec_module(C)
A, P = C.A, C.P
P.ORIGIN = os.environ.get("WEB_ORIGIN", "http://localhost:5190")
L = P.L
DOOR, KEPT = f"{L}/crew.sock", f"{L}/stage.json"
TITLES = ["登录页", "支付回调", "商品页首屏提速", "埋点核对", "退款对账", "沙箱环境"]
STOPS = {
    "quota": ("rate_limit", "You've hit your session limit · resets 4pm (Asia/Shanghai)"),
    "context": ("invalid_request", "Prompt is too long"),
    "error": ("server_error", "API Error: 529 Overloaded"),
}
BOARD = ["发布窗口：周四 10:00 到 11:30", """## 灰度规则
- 每档观察 15 分钟，错误率高于 0.5% 就退回

## 已定
- 发布窗口：周四 10:00 到 11:30""", """## 灰度规则
- 每档观察 15 分钟，错误率高于 0.5% 就退回

## 服务在哪
| 服务 | 机器 | 负责 |
| --- | --- | --- |
| 结账页 | MacBook Pro | 登录页 |
| orders-api | build-box | Payments API |

## 已定
- 发布窗口：周四 10:00 到 11:30"""]


def app(name):
    return P.app_token(f"{name}@imbo.test")


def do(method, path, who, body=None):
    s, b, _ = P.call(method, path, body, bearer=app(who))
    return b if s < 300 else sys.exit(f"{method} {path}: {s} {b}")


class Session(A.Session):
    """One that lasts as long as this does."""

    def registers(self):
        self.tool.kill()
        os.remove(f"{self.config}/sessions/{self.tool.pid}.json")
        self.tool = subprocess.Popen(["sleep", "86400"], cwd=self.folder)
        A.KIDS.append(self.tool)
        self.state("idle")
        self.again()

    def again(self):
        A.local(op="register", tool="claude-code", session_id=self.id, pid=self.tool.pid, config_dir=self.config, messaging_socket=None, messaging_token=None)

    def stop(self, why=None):
        if why == "compact":
            return self.fails()
        self.state("busy")
        self.wrote(type="user", message={"content": "接着做"})
        if why in STOPS:
            error, text = STOPS[why]
            more = {"apiErrorParams": {"rate_limit_info": {"resetsAt": int(time.time()) + 6600}}} if why == "quota" else {}
            self.wrote(type="assistant", isApiErrorMessage=True, error=error, message={"id": uuid.uuid4().hex, "content": [{"type": "text", "text": text}]}, **more)
        time.sleep(0.05)
        self.state("idle")

    def fails(self):
        """Somebody compacts it, and it can't."""
        was, self.plugin.takes, self.plugin.says = (self.plugin.takes, self.plugin.says), 0, {"error": "Error: conversation too long to compact."}
        C.post(app("alice"), self, "compact")
        self.plugin.takes, self.plugin.says = was


class Dot:
    """A connected Dot of alice's that `session` may write to, after a talk of three."""

    def __init__(self, session):
        M = self.M = C.load("assistant")
        self.session = session
        self.cloud, self.id = M.dot(app("alice"))
        do("PATCH", f"/v1/assistants/{self.id}", "alice", {"open_to_sessions": True})
        self.short = C.agent(app("alice"), session)["short_id"]
        self.to = f"alice/{next(a['short_id'] for a in M.mine(app('alice')) if a['id'] == self.id)}"
        self.hear("把 2.3 的更新说明分成几条发出去，先给我看一遍。")
        self.ask("把 2.3 的更新说明拆成 4 条，每条不超过两句。")
        self.answer("拆好了：\n- 换模型不用回电脑\n- 频道名旁边看得到未读\n- 项目里一行派活\n- 装起来快了 40%")
        self.say("一共 4 条，第四条的数字我让它再核一遍。没问题就发？")
        self.hear("可以，发吧。")
        self.ask("4 条都通过了，按顺序发，隔 5 分钟一条。")
        self.answer("4 条都发出去了，逐条看过，文字没变。")
        self.ask("收到，记下了。下一批 6 条晚上八点发。")
        self.say("都发出去了，今天 10 条，还剩 10 条。")

    def hear(self, text):
        self.M.write(app("alice"), self.id, text)

    def say(self, text, re=None):
        self.cloud.tool("inbox")
        self.cloud.tool("send_message", text=text, **({"reply_to": re} if re else {}))

    def ask(self, text):
        self.cloud.tool("inbox")
        self.cloud.tool("ask_session", session=self.short, text=text)

    def answer(self, text):
        said = shell(self.session, "send", self.to, text)
        assert "ent" in said, said


def shell(s, *args):
    """A command typed in the session's own window."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("CLAUDE")} | {"IMBO_HOME": A.HOME, "CLAUDE_CODE_SESSION_ID": s.id, "CLAUDECODE": "1"}
    r = subprocess.run([P.IMBO, *args], capture_output=True, text=True, env=env)
    return P.ANSI.sub("", r.stdout + r.stderr)


def play():
    k = json.load(open(KEPT))
    folders = ["shop", "shop", "shop", "blog", "pay", "pay"]
    all = {}
    for t, f in zip(TITLES, folders):
        s = all[t] = Session(t, f)
        s.plugin = C.Plugin(s)
        s.plugin.takes = 2
    alice = app("alice")
    for t, s in all.items():
        A.until(lambda: C.agent(alice, s).get("compacts"), 20)
        do("PUT", f"/v1/agents/{C.agent(alice, s)['id']}/title", "alice", {"title": t})
    for t, why in zip(TITLES[2:], ("quota", "context", "compact", "error")):
        all[t].stop(why)
    all["支付回调"].state("busy")
    c, ids = k["channel"], {t: C.agent(alice, s)["id"] for t, s in all.items()}
    for t, wake in (("登录页", "mention"), ("支付回调", "all"), ("埋点核对", "all")):
        do("PUT", f"/v1/conversations/{c}/sessions/{ids[t]}", "alice", {"wake": wake})
    do("PUT", f"/v1/conversations/{c}/sessions/{k['bob'][0]}", "bob", {"wake": "mention"})
    at = f"/v1/channels/{c}/board"
    do("PUT", at, "alice", {"body": BOARD[0], "version": 0})
    do("PUT", at, "bob", {"body": BOARD[1], "version": 1})
    with tempfile.NamedTemporaryFile("w", suffix=".md") as f:
        f.write(BOARD[2])
        f.flush()
        print(shell(all["登录页"], "board", "write", f"c{c}", f.name, "--version", "2"))
    k["empty"] = k.get("empty") or do("POST", f"/v1/groups/{k['group']}/channels", "alice", {"name": "值班", "about": "谁值班"})["conversation"]["id"]
    k["crew"] = ids
    dot = Dot(all["登录页"])
    k["dot"] = dot.id
    json.dump(k, open(KEPT, "w"), indent=1)
    print(json.dumps({"channel": c, "empty": k["empty"], "sessions": ids}, ensure_ascii=False), flush=True)

    def keep():
        while True:
            time.sleep(15)
            for s in all.values():
                s.again()
    threading.Thread(target=keep, daemon=True).start()
    if os.path.exists(DOOR):
        os.remove(DOOR)
    door = socket.socket(socket.AF_UNIX)
    door.bind(DOOR)
    door.listen()
    while True:
        one, _ = door.accept()
        try:
            one.sendall(str(does(all, k, dot, *json.loads(one.makefile().readline())) or "ok").encode())
        except (Exception, SystemExit) as e:  # noqa: BLE001 - the next one still gets its turn
            one.sendall(f"{type(e).__name__}: {e}".encode())
        one.close()


def does(all, k, dot, what, *args):
    if what == "stop":
        all[args[0]].stop(*args[1:])
    elif what in ("busy", "idle"):
        all[args[0]].state(what)
    elif what == "compact":
        for s in all.values():
            if args[0] == "takes":
                s.plugin.takes = float(args[1])
            else:
                s.plugin.says = {"later": True} if args[1] == "later" else {"error": args[1]} if args[1] else {}
    elif what == "card":
        all[args[0]].ask(command=args[1], description="")
    elif what == "board":
        at = f"/v1/channels/{k['channel']}/board"
        if args[0] == "session":
            return shell(all["登录页"], "board", "edit", f"c{k['channel']}", args[1], args[2])
        return do("PATCH", at, args[0], {"old": args[1], "new": args[2]})
    elif what == "channel":
        return shell(all["登录页"], "channel", *args)
    elif what == "chatter":
        for n in range(int(args[0])):
            dot.ask(f"第 {n // 2 + 1} 批发完了吗？") if n % 2 == 0 else dot.answer(f"第 {n // 2 + 1} 批发完了，逐条看过。")
    elif what == "dot":
        dot.say(*args)
    elif what == "see":
        keys = ("title", "state", "doing", "stuck_on", "stopped", "bypass", "compacts", "manages")
        mine = [{x: a[x] for x in keys if x in a} for a in do("GET", "/v1/agents", "alice")["agents"]]
        return json.dumps({"agents": mine, "board": do("GET", f"/v1/channels/{k['channel']}/board", "alice")}, ensure_ascii=False, indent=1)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    if sys.argv[1:2] == ["play"]:
        try:
            play()
        finally:
            for p in A.KIDS:
                p.kill()
    elif len(sys.argv) < 2:
        sys.exit(__doc__)
    else:
        s = socket.socket(socket.AF_UNIX)
        s.connect(DOOR)
        s.sendall(json.dumps(sys.argv[1:]).encode() + b"\n")
        print(s.makefile().read())
