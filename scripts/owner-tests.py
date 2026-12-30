#!/usr/bin/env python3
"""Who counts as the person: what a computer's own sign-in, and one made of
it, can't do, against the local server.

    . crates/scripts/local-env.sh
    python3 crates/scripts/owner-tests.py <RUN-ID>

Any program and session on a computer can read its sign-in. The two computers
are played by this script (job-tests.py), so no tool is needed. Writes its
lines to docs/test-runs/<run>-owner.txt; exits 1 when any step failed. About
a quarter of a minute.
"""

import importlib.util
import os
import subprocess
import sys
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("jobs", os.path.join(HERE, "job-tests.py"))
J = importlib.util.module_from_spec(spec)
spec.loader.exec_module(J)
P, L, req = J.P, J.L, J.req
STEP = 0
ME = "dave@imbo.test"
MAC = {"name": "另一台", "platform": "macos", "os": "macOS 27.2", "client_version": "2.0.0"}


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check("owner", STEP, what, bool(good), detail)


def until(f, seconds=8):
    end = time.time() + seconds
    while not (v := f()) and time.time() < end:
        time.sleep(0.1)
    return v


def made(pc):
    """The desktop sign-in anything on that computer gets from its own."""
    s, b, _ = req("POST", "/v1/app/session/computer", pc.token)
    assert s == 200, (s, b)
    return b["token"]


class World:
    """Two computers of one account, each with a session and a program; one
    job that asks, one card, a contact who sees nothing and one blocked."""

    def __init__(self):
        P.up("alice:bob", IMBO_WEB_ORIGIN=P.ORIGIN)
        self.pc = J.Computer(J.home())
        subprocess.run([os.environ["S"], "dev", "seed", "--homes", f"{L}/extra", "--names", "dave,erin,finn", "--contacts", "dave:erin"],
                       check=True, capture_output=True, env={**os.environ, "IMBO_DATA_DIR": f"{L}/server"})
        self.app = P.app_token(ME)
        self.erin, self.finn = (req("GET", "/v1/me", P.computer_token(f"{L}/extra/{w}"))[1]["account"]["id"] for w in ("erin", "finn"))
        s, b, _ = P.sign_in(ME, "/v1/app/session", {"platform": "macos", "device": MAC}, False)
        assert s == 200, (s, b)
        self.elsewhere, self.there = b["token"], b["device"]["id"]
        os.makedirs(f"{L}/extra/two")
        open(f"{L}/extra/two/credentials", "w").write(f'token = "{b["device"]["token"]}"\n')
        self.pc2 = J.Computer("extra/two", api=2)
        self.prog, key, _ = J.add(self.pc, per_day=5)
        self.prog2, _, _ = J.add(self.pc2, "Elsewhere", per_day=5)
        self.session, self.session2 = (self.opens(c, t) for c, t in ((self.pc, "这台的"), (self.pc2, "那台的")))
        self.job, actor = J.begin(self.pc, key)
        self.pc.report(self.job, actor, "ask", "delete", question="Delete /tmp/x?")
        self.ask = str(uuid.uuid4())
        self.pc.send({"type": "ask", "ask_id": self.ask, "tool": "claude-code", "session_id": next(iter(self.pc.sessions)),
                      "about": "command", "content": {"command": "make"}, "partial": False, "can_always": True})
        assert until(self.card), "no card"
        self.here = next(d["id"] for d in req("GET", "/v1/devices", self.pc.token)[1]["devices"] if d["current"])
        self.had = self.computers()
        assert req("PUT", f"/v1/contacts/{self.erin}/share", self.app, {"share": "none"})[0] == 200
        assert req("POST", "/v1/blocks", self.app, {"account_id": self.finn})[0] == 201
        self.me = req("GET", "/v1/me", self.app)[1]["account"]["id"]
        self.group, self.group2 = (self.owns(n) for n in ("交给别人", "解散"))

    def opens(self, pc, title):
        s = str(uuid.uuid4())
        pc.sessions[s] = title
        pc.send({"type": "presence", "sessions": pc.presence()})
        return until(lambda: next((a["id"] for a in req("GET", "/v1/agents", self.app)[1]["agents"] if a["session_id"] == s), None))

    def owns(self, name):
        """A group of theirs with the contact in it."""
        g = req("POST", "/v1/groups", self.app, {"name": name})[1]["group"]["id"]
        theirs = P.computer_token(f"{L}/extra/erin")
        assert req("POST", f"/v1/groups/{g}/invites", self.app, {"account_id": self.erin})[0] < 300
        r = next(r["id"] for r in req("GET", "/v1/requests", theirs)[1]["requests"] if r.get("group", {}).get("id") == g)
        assert req("POST", f"/v1/requests/{r}/accept", theirs, {})[0] < 300
        return g

    def writes(self, token, session, body):
        """To one of their sessions, from the apps or from a terminal: the
        answer, what its computer is handed, and what the phone shows."""
        far, id = (self.pc2, self.session2) if session == 2 else (self.pc, self.session)
        more = {"body": body, "client_msg_id": uuid.uuid4().hex}
        if token == self.pc.token:
            short = next(a["short_id"] for a in req("GET", "/v1/agents", self.app)[1]["agents"] if a["id"] == id)
            r = req("POST", "/v1/messages", token, {"to": f"{self.me}/{short}", **more})
        else:
            r = req("POST", f"/v1/agents/{id}/messages", token, more)
        f = far.got("deliver") or {}
        page = req("GET", f"/v1/agents/{id}/messages", self.app)[1]["messages"]
        return r[0], f.get("message") or {}, next((m for m in page if m["body"] == body), {})

    def computers(self):
        return [d["id"] for d in req("GET", "/v1/devices", self.app)[1]["devices"]]

    def card(self):
        return next((a for a in req("GET", "/v1/asks", self.app)[1]["asks"] if a["id"] == self.ask), None)

    def rows(self):
        """What only the person does."""
        prog, prog2, share = f"/v1/programs/{self.prog}", f"/v1/programs/{self.prog2}", f"/v1/contacts/{self.erin}/share"
        return [
            ("答点头卡片", "POST", f"/v1/asks/{self.ask}/answer", {"allow": True}),
            ("答活的问题", "POST", f"/v1/programs/jobs/{self.job}/answer", {"n": 1, "allow": True, "content": {}}),
            ("程序改成不用问", "PATCH", prog, {"access": "full"}),
            ("程序一天多干几件", "PATCH", prog, {"per_day": 9}),
            ("关掉的程序再打开", "PATCH", prog, {"on": True}),
            ("同时多干几件", "PUT", f"/v1/programs/computers/{self.here}", {"at_once": 5}),
            ("给别的电脑上的程序改名", "PATCH", prog2, {"name": "New"}),
            ("删别的电脑上的程序", "DELETE", prog2, None),
            ("看别的电脑上的文件夹", "POST", f"/v1/devices/{self.there}/folders", {}),
            ("在别的电脑上开会话", "POST", f"/v1/devices/{self.there}/sessions",
             {"tool": "claude-code", "body": "hi", "client_msg_id": str(uuid.uuid4())}),
            ("结束别的电脑上的会话", "POST", f"/v1/agents/{self.session2}/end", None),
            ("看别的电脑上的会话能换哪些模型", "GET", f"/v1/agents/{self.session2}/models", None),
            ("给别的电脑上的会话换模型", "POST", f"/v1/agents/{self.session2}/model", {"model": "opus"}),
            ("看别的电脑上新开会话能用哪些模型", "POST", f"/v1/devices/{self.there}/models", {"tool": "claude-code"}),
            ("让联系人多看到一些", "PUT", share, {"share": "all"}),
            ("取消拉黑", "DELETE", f"/v1/blocks/{self.finn}", None),
            ("换邮箱，要验证码", "POST", "/v1/me/email/code", {"email": "new-dave@imbo.test"}),
            ("换邮箱", "POST", "/v1/me/email", {"email": "new-dave@imbo.test", "code": "000000"}),
            ("登录一台手机", "POST", "/v1/qr", {"for": "phone", "device": MAC}),
            ("移除别的电脑", "DELETE", f"/v1/devices/{self.there}", None),
            ("把群交给别人", "PUT", f"/v1/groups/{self.group}/owner", {"account_id": self.erin}),
            ("解散群", "DELETE", f"/v1/groups/{self.group2}", None),
            ("注销账号", "DELETE", "/v1/account", {"confirm": "DELETE"}),
        ]


def refused(w, name, token, raw=False):
    """`raw`: the computer's own, which may not call some of these at all."""
    assert req("PATCH", f"/v1/programs/{w.prog}", w.app, {"on": False})[0] == 200
    for what, method, path, body in w.rows():
        s, b, _ = req(method, path, token, body)
        kind = P.typ(b)
        ok(f"{name}：{what}", (s, kind) == (403, "/errors/owner-unconfirmed") or (raw and (s, kind) in (
            (403, "/errors/forbidden"), (401, "/errors/unauthorized"))), f"{s} {kind}")
    assert req("PATCH", f"/v1/programs/{w.prog}", w.app, {"on": True})[0] == 200


def main():
    run = sys.argv[1]
    w = World()
    mac = made(w.pc)
    # A program that is turned off ends its jobs: ask about the job first.
    path = f"/v1/programs/jobs/{w.job}/answer"
    r = [req("POST", path, t, {"n": 1, "allow": True, "content": {}}) for t in (mac, w.pc.token)]
    j = req("GET", f"/v1/programs/jobs/{w.job}", w.app)[1]["job"]
    ok("换来的、电脑自己的，都答不了还等着的活", [(s, P.typ(b)) for s, b, _ in r] == [(403, "/errors/owner-unconfirmed")] * 2
       and j["state"] == "waiting", f"{[(s, P.typ(b)) for s, b, _ in r]} {j['state']}")
    refused(w, "用电脑的登录换来的", mac)
    refused(w, "电脑自己的登录", w.pc.token, raw=True)
    p = req("GET", f"/v1/programs/{w.prog}", w.app)[1]["program"]
    ok("什么都没变", w.card().get("allow") is None and p["access"] == "ask_first" and p["per_day"] == 5
       and w.computers() == w.had, f"{w.card().get('allow')} {p['access']} {p['per_day']} {w.computers()}")

    print("-- what they still do")
    assert req("PATCH", f"/v1/programs/{w.prog}", w.app, {"access": "full"})[0] == 200
    assert req("PUT", f"/v1/programs/computers/{w.here}", w.app, {"at_once": 5})[0] < 300
    prog = f"/v1/programs/{w.prog}"
    for name, token in (("换来的", mac), ("电脑自己的", w.pc.token)):
        s, b, _ = req("POST", "/v1/messages", token, {"to": str(w.erin), "body": f"hi {name}", "client_msg_id": uuid.uuid4().hex})
        chat = (b.get("conversation") or {}).get("id")
        s2, b2, _ = req("GET", f"/v1/conversations/{chat}/messages", token)
        ok(f"{name}：聊天", s == 201 and s2 == 200 and b2["messages"], f"{s} {s2}")
        s = [req(*a)[0] for a in (("PATCH", prog, token, {"per_day": 4}), ("PATCH", prog, token, {"access": "ask_first"}),
                                  ("PUT", f"/v1/programs/computers/{w.here}", token, {"at_once": 2}),
                                  ("PATCH", f"/v1/programs/{w.prog2}", token, {"on": False}),
                                  ("PUT", f"/v1/contacts/{w.erin}/share", token, {"share": "none"}),
                                  ("PATCH", prog, token, {"on": False}))]
        ok(f"{name}：收紧", all(x < 300 for x in s), s)
        assert req("PATCH", prog, w.app, {"on": True, "access": "full"})[0] == 200
    s, b, _ = req("POST", f"/v1/conversations/{chat}/read", mac, {"up_to": b2["messages"][-1]["id"]})
    ok("换来的：标已读", s in (200, 204), f"{s} {b}")
    assert req("PUT", f"/v1/contacts/{w.erin}/share", w.app, {"share": "all"})[0] == 200
    s, b, _ = req("PUT", f"/v1/contacts/{w.erin}/share", mac, {"share": "chosen"})
    ok("换来的：从全部改成只给一部分看", s == 200, f"{s} {b}")
    s, b, _ = req("POST", f"/v1/agents/{w.session}/end", mac)
    ok("换来的：自己这台电脑上的会话随意", P.typ(b) != "/errors/owner-unconfirmed", f"{s} {b}")

    print("-- words to a session")
    here = next(d["name"] for d in req("GET", "/v1/devices", w.app)[1]["devices"] if d["id"] == w.here)
    for name, token in (("换来的", mac), ("电脑自己的", w.pc.token)):
        s, got, shown = w.writes(token, 2, f"去那台 {name}")
        ok(f"{name}：给别的电脑上的会话发话，送得到，写明从哪台来、没确认，不算本人的话",
           s == 201 and got.get("body") == f"去那台 {name}" and got["from"].get("unconfirmed") == here and not got.get("from_me"),
           f"{s} {got.get('from')} from_me={got.get('from_me')}")
        ok(f"{name}：手机上还是自己发的，旁边标得出来", shown.get("from_me") and shown["from"].get("unconfirmed") == here,
           f"{shown.get('from')} from_me={shown.get('from_me')}")
        s, got, shown = w.writes(token, 1, f"就在这台 {name}")
        ok(f"{name}：给自己这台电脑上的会话发话，和以前一样", s == 201 and got.get("from_me") and "unconfirmed" not in got["from"]
           and "unconfirmed" not in shown["from"], f"{s} {got.get('from')} from_me={got.get('from_me')}")
    for n in (1, 2):
        s, got, shown = w.writes(w.app, n, f"手机上说的 {n}")
        ok(f"手机：给{'这' if n == 1 else '那'}台电脑上的会话发话，是本人的话", s == 201 and got.get("from_me")
           and "unconfirmed" not in got["from"], f"{s} {got.get('from')} from_me={got.get('from_me')}")
    actor = f"claude-code:{next(iter(w.pc2.sessions))}"
    m = w.writes(mac, 2, "再看一遍")[1]

    def again(api):
        """The session reads it again: by number, then out of its inbox."""
        one = req("GET", f"/v1/messages/{m['id']}", w.pc2.token, actor=actor, api=api)[1]["message"]
        box = req("POST", "/v1/inbox/pull", w.pc2.token, {}, actor=actor, api=api)[1]["messages"]
        return [bool(x.get("from_me")) for x in (one, *(b for b in box if b["id"] == m["id"]))]
    r = again(None)
    ok("会话按编号再读、从收件箱取，也是没确认；请求里自称什么版本不算", r == [False, False], r)
    # 1.x takes a contact's word without asking first, its user's not.
    w.pc2.leave()
    w.pc2.api = None
    w.pc2.connect()
    time.sleep(0.5)
    s, m, _ = w.writes(mac, 2, "给 1.x 的那台")
    r = [bool(m.get("from_me")), *again(2)]
    ok("那台是 1.x：推送、按编号、收件箱三条路都还当本人的话，删东西这类照旧先问",
       s == 201 and m.get("body") == "给 1.x 的那台" and r == [True, True, True], f"{s} {r}")

    print("-- once it is confirmed")
    s, b, _ = P.sign_in(ME, "/v1/app/session", {"platform": "macos"}, False, mac)
    ok("输了邮箱验证码，拿到本人的登录，没有多出电脑", s == 200 and "device" not in b
       and w.computers() == w.had, f"{s}")
    mine, again = b["token"], made(w.pc)
    ok("会话再换一次，本人的桌面端不掉线", [req("GET", "/v1/me", t)[0] for t in (mine, again, mac)] == [200, 200, 401], "")
    s, got, _ = w.writes(mine, 2, "本人在桌面端说的")
    ok("给别的电脑上的会话发话，是本人的话", s == 201 and got.get("from_me") and "unconfirmed" not in got["from"],
       f"{s} {got.get('from')} from_me={got.get('from_me')}")
    s, b, _ = req("POST", f"/v1/asks/{w.ask}/answer", mine, {"allow": True, "always": True})
    f = w.pc.got("ask_answer")
    ok("这台电脑的桌面端点头，连同以后都不用问", s == 200 and f and f["allow"] and f["always"], f"{s} {f}")
    assert req("PATCH", prog, w.app, {"on": False})[0] == 200
    bad, did = {}, {}
    for what, method, path, body in w.rows():
        s, b, _ = req(method, path, mine, body)
        did[what] = s
        if P.typ(b) == "/errors/owner-unconfirmed" or s == 401:
            bad[what] = (s, b)
    ok("上面每一样都不再要求确认", not bad, bad)
    ok("群交出去了，另一个解散了", (did["把群交给别人"], did["解散群"]) == (200, 204), did)
    ok("最后一样是注销账号，账号没了", req("GET", "/v1/me", w.app)[0] == 401, "")

    where = os.path.join(HERE, "..", "docs", "test-runs")
    if os.path.isdir(where):
        head = os.environ.get("RUN_HEADER")
        open(os.path.join(where, f"{run}-owner.txt"), "w").write("\n".join(([head] if head else []) + P.OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
