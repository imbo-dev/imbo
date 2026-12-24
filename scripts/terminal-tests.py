#!/usr/bin/env python3
"""A server that takes a terminal for the person (IMBO_TRUST_TERMINAL), for
people who have no app: what `imbo` in a terminal can do on it and not
elsewhere, and what a session still can't.

    . crates/scripts/local-env.sh
    python3 crates/scripts/terminal-tests.py <RUN-ID>

alice runs real commands on one computer; her other one is played by this
script (job-tests.py), so no tool is needed. Writes its lines to
docs/test-runs/<run>-terminal.txt; exits 1 when any step failed. About a
quarter of a minute.
"""

import importlib.util
import os
import pty
import subprocess
import sys
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("owner", os.path.join(HERE, "owner-tests.py"))
O = importlib.util.module_from_spec(spec)
spec.loader.exec_module(O)
J, P, L, ok, until, req = O.J, O.P, O.L, O.ok, O.until, O.req
IN_THE_APP = "do it in Imbo on your phone, in the web app or in the desktop app"


class World:
    """alice, her second computer with a session and a program whose job is
    waiting for her, and two groups of hers with bob in them."""

    def __init__(self, **env):
        os.environ.pop("IMBO_TRUST_TERMINAL", None)
        P.up("alice:bob", **env)
        self.bob = P.ids()["bob"]
        self.token, self.app = P.computer_token(f"{L}/alice"), P.app_token("alice@imbo.test")
        s, b, _ = P.sign_in("alice@imbo.test", "/v1/app/session", {"platform": "macos", "device": O.MAC}, False)
        assert s == 200, (s, b)
        self.there, self.token2 = b["device"]["id"], b["device"]["token"]
        os.makedirs(f"{L}/extra/two", exist_ok=True)
        open(f"{L}/extra/two/credentials", "w").write(f'token = "{self.token2}"\n')
        self.pc = J.Computer("extra/two", api=2)
        self.prog, self.key, _ = J.add(self.pc, per_day=5)
        self.sid = str(uuid.uuid4())
        self.pc.sessions[self.sid] = "那台的"
        self.pc.send({"type": "presence", "sessions": self.pc.presence()})
        self.session = until(lambda: next((a for a in req("GET", "/v1/agents", self.app)[1]["agents"] if a["session_id"] == self.sid), None))
        assert req("POST", "/v1/programs", self.token, {"name": "Here", "tool": "claude-code", "folder": "~/work"})[0] == 201
        self.job, actor = J.begin(self.pc, self.key)
        self.pc.report(self.job, actor, "ask", "delete", question="Delete /tmp/x?")
        assert req("PUT", f"/v1/contacts/{self.bob}/share", self.app, {"share": "none"})[0] == 200
        self.gave, self.gone = (P.make_group(n, [("bob", self.bob)]) for n in ("give", "end"))

    def share(self):
        return req("GET", f"/v1/contacts/{self.bob}/share", self.app)[1]["share"]

    def groups(self, token=None):
        return {g["name"]: g["owner"]["name"] for g in req("GET", "/v1/groups", token or self.app)[1]["groups"]}

    def computers(self):
        return [d["id"] for d in req("GET", "/v1/devices", self.app)[1]["devices"]]

    def programs(self):
        """Whether Monitor is on, its jobs a day, whether its key works, and
        how many jobs this computer works on at a time."""
        p = {p["name"]: p for p in req("GET", "/v1/programs", self.app)[1]["programs"]}
        there = p.get("Monitor", {})
        return there.get("on"), there.get("per_day"), req("GET", f"/v1/jobs/{self.job}", self.key)[0] == 200, p["Here"]["computer"]["at_once"]


# What lets a program do more, and the end of one on another computer.
MORE = (("给程序加每天件数", ("per-day", "Monitor", "9")), ("重新打开关掉的程序", ("on", "Monitor")),
        ("加这台电脑同时干几件", ("at-once", "5")), ("作废另一台电脑上的程序的钥匙", ("remove", "Monitor", "--yes")))


def typed(*args, answer):
    """The command in a terminal of its own, with `answer` typed when asked."""
    pid, fd = pty.fork()
    if pid == 0:
        os.execve(P.IMBO, [P.IMBO, *args], {**os.environ, "IMBO_HOME": f"{L}/alice", "TERM": "xterm-256color"})
    seen, sent = b"", False
    while True:
        try:
            if not (data := os.read(fd, 65536)):
                break
        except OSError:
            break
        seen += data
        if not sent and b"to go on" in seen:
            time.sleep(0.3)
            os.write(fd, answer.encode() + b"\r")
            sent = True
    return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]), P.ANSI.sub("", seen.decode(errors="replace"))


def off():
    print("-- the usual server")
    w = World()
    s, me, _ = req("GET", "/v1/me", w.token)
    ok("账号接口不带 trusted", s == 200 and "trusted" not in me, me)
    for what, args in (("把群交给别人", ("group", "transfer", "give", str(w.bob), "--yes")), ("解散群", ("group", "dissolve", "end", "--yes")),
                       ("让程序不用问", ("program", "access", "Monitor", "full")), ("答活的问题", ("program", "answer", w.job, "yes"))):
        rc, out = P.imbo("alice", *args)
        ok(f"{what}：说去 App 里做", rc == 1 and IN_THE_APP in out, out)
    for what, args in (("让联系人看见会话", ("contact", "share", str(w.bob), "all")), ("让别处退出", ("device", "revoke", w.there[-8:], "--yes"))):
        rc, out = P.imbo("alice", *args)
        ok(f"{what}：服务器拒绝，说只有本人能做", rc == 1 and "Only you can do this" in out, out)
    ok("什么都没变", w.share() == "none" and w.groups() == {"give": "alice", "end": "alice"} and w.there in w.computers(), [w.share(), w.groups()])
    assert P.imbo("alice", "program", "off", "Monitor")[0] == 0
    for what, args in MORE:
        rc, out = P.imbo("alice", "program", *args)
        ok(f"{what}：服务器拒绝，说只有本人能做", rc == 1 and "Only you can do this" in out and w.programs() == (False, 5, True, 3), [out, w.programs()])


def on():
    print("-- a server that takes a terminal for the person")
    w = World(IMBO_TRUST_TERMINAL="1")
    r = [req("GET", "/v1/me", t)[1].get("trusted") for t in (w.token, w.app)]
    ok("账号接口对电脑带 trusted，对手机不带", r == [True, None], r)

    inside = {"CLAUDECODE": "1", "CLAUDE_CODE_SESSION_ID": w.sid}
    rc, out = P.imbo("alice", "group", "dissolve", "end", "--yes", env=inside)
    ok("会话里运行：不做，说要本人在终端里打", rc == 1 and "type it yourself, in a terminal outside any agent session" in out, out)
    actor = f"claude-code:{w.sid}"
    r = [req(*a, actor=actor) for a in (("DELETE", f"/v1/groups/{w.gone}", w.token2), ("PUT", f"/v1/groups/{w.gave}/owner", w.token2, {"account_id": w.bob}),
                                       ("PUT", f"/v1/contacts/{w.bob}/share", w.token2, {"share": "all"}))]
    ok("带着会话的身份直接调接口，也不行", [s for s, _, _ in r] == [403] * 3 and w.share() == "none" and w.groups() == {"give": "alice", "end": "alice"}, [(s, P.typ(b)) for s, b, _ in r])

    mail = lambda: sum("mail-log-only" in l for l in open(P.LOG, errors="replace"))
    was = mail()
    qr = ("POST", "/v1/qr"), {"for": "phone", "device": O.MAC}
    most = {"换邮箱要码": (("POST", "/v1/me/email/code"), {"email": "new@imbo.test"}), "换邮箱": (("POST", "/v1/me/email"), {"email": "new@imbo.test", "code": "123456"}),
            "删号": (("DELETE", "/v1/account"), None), "点头": (("POST", f"/v1/asks/{uuid.uuid4()}/answer"), {"allow": True}), "批手机登录": qr}
    tried = lambda token, what: {k: (lambda r: (r[0], P.typ(r[1])))(req(*a, token, b)) for k, (a, b) in what.items()}
    s, b, _ = req("POST", "/v1/app/session/computer", w.token)
    app = b["token"]
    r = tried(app, most | {"让别处退出": (("DELETE", f"/v1/devices/{w.there}"), None), "解散群": (("DELETE", f"/v1/groups/{w.gone}"), None)})
    ok("终端换出来的 App 登录不算本人：换邮箱、删号、点头、批手机登录、让别处退出都被拒", s == 200 and set(r.values()) == {(403, "/errors/owner-unconfirmed")}, r)
    s, b, _ = req("POST", "/v1/app/session/computer", app)
    ok("拿它再换一个也换不到", s in (401, 403) and "token" not in (b or {}), [s, P.typ(b)])
    r = tried(w.token, most)
    ok("终端自己的登录，这几样也做不了", {v[0] for v in r.values()} <= {401, 403}, r)
    ok("账号还是原来的：没有发出过码，手机的登录还在，那台电脑没掉", mail() == was and req("GET", "/v1/me", w.app)[1]["account"]["email"] == "alice@imbo.test" and w.there in w.computers() and "end" in w.groups(), mail() - was)

    rc, out = P.imbo("alice", "send", f"{P.ids()['alice']}/{w.session['short_id']}", "终端里说的")
    m = (w.pc.got("deliver") or {}).get("message") or {}
    ok("终端发给另一台电脑上的会话：是本人的话", rc == 0 and m.get("body") == "终端里说的" and m.get("from_me") and "unconfirmed" not in m["from"], [out, m.get("from")])

    rc, out = P.imbo("alice", "program", "jobs")
    ok("活在等人答：列表里写着怎么在终端答", rc == 0 and "imbo program answer " in out and "yes|no" in out, out)
    rc, out = P.imbo("alice", "program", "answer", w.job, "yes", "只删", "这一个")
    f = w.pc.got("job_answer", w.job)
    ok("在终端答：那台电脑收到，连同补的话", rc == 0 and f and f["allow"] is True and f["content"] == {"answer": "只删 这一个"}, [out, f])
    rc, out = P.imbo("alice", "program", "access", "Monitor", "full")
    ok("让程序不用问：不是人在打字时不做", rc == 1 and "type it yourself" in out, out)
    rc, out = typed("program", "access", "Monitor", "full", answer="Monitor")
    a = req("GET", f"/v1/programs/{w.prog}", w.app)[1]["program"]["access"]
    ok("让程序不用问：列出四样，照打一遍名字才改", rc == 0 and "spend your money" in out and a == "full", [rc, a, out[-300:]])

    rc, out = P.imbo("alice", "contact", "share", str(w.bob), "all")
    ok("让联系人看见会话", rc == 0 and w.share() == "all", out)
    rc, out = P.imbo("alice", "group", "transfer", "give", str(w.bob), "--yes")
    ok("把群交给别人", rc == 0 and "bob" in out and "now owns" in out and w.groups()["give"] == "bob", out)
    rc, out = P.imbo("alice", "group", "dissolve", "end", "--yes")
    ok("解散群", rc == 0 and "end" not in w.groups(), out)
    assert P.imbo("alice", "program", "off", "Monitor")[0] == 0
    r = [P.imbo("alice", "program", *args, env=inside) for _, args in MORE]
    ok("会话里加件数、打开程序、作废钥匙：都不做", all(rc == 1 for rc, _ in r) and w.programs() == (False, 5, True, 3), [r, w.programs()])
    for (what, args), now in zip(MORE, ((False, 9, True, 3), (True, 9, True, 3), (True, 9, True, 5), (None, None, False, 5))):
        rc, out = P.imbo("alice", "program", *args)
        ok(what, rc == 0 and w.programs() == now, [out, w.programs()])
    rc, out = P.imbo("alice", "device", "revoke", w.there[-8:], "--yes")
    ok("让别处退出：那台掉线，这台还在", rc == 0 and [req("GET", "/v1/me", t)[0] for t in (w.token2, w.token)] == [401, 200], out)


def both():
    print("-- together with a web app")
    env = {**os.environ, "IMBO_TRUST_TERMINAL": "1", "IMBO_WEB_ORIGIN": P.ORIGIN, "IMBO_MAIL_LOG_ONLY": "1", "IMBO_DATA_DIR": f"{L}/never", "IMBO_LISTEN": f"127.0.0.1:{P.PORT}"}
    r = subprocess.run([os.environ["S"]], env=env, capture_output=True, text=True, timeout=30)
    ok("有网页端的服务器打开它：不启动，说明为什么", r.returncode != 0 and "IMBO_TRUST_TERMINAL" in r.stderr + r.stdout and not os.path.exists(f"{L}/never"), P.ANSI.sub("", r.stderr + r.stdout)[-300:])


def apart():
    """Go on as a process of no other's: `imbo program` refuses whatever an
    agent session started, and this script may be. The one it was waits for
    the exit code on the pipe this returns."""
    r, w = os.pipe()
    if (child := os.fork()) == 0:
        os.setsid()
        if os.fork():
            os._exit(0)
        os.close(r)
        return w
    os.close(w)
    os.waitpid(child, 0)
    sys.exit((os.read(r, 1) or b"\1")[0])


def main():
    run = sys.argv[1]
    done = apart()
    try:
        off()
        on()
    finally:
        subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    both()
    where = os.path.join(HERE, "..", "docs", "test-runs")
    if os.path.isdir(where):
        head = os.environ.get("RUN_HEADER")
        open(os.path.join(where, f"{run}-terminal.txt"), "w").write("\n".join(([head] if head else []) + P.OUT) + "\n")
    sys.stdout.flush()
    os.write(done, bytes([P.FAILS > 0]))


if __name__ == "__main__":
    main()
