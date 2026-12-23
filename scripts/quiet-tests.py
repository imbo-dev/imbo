#!/usr/bin/env python3
"""FLOW-QUIET against the local server: the switches of an account, phones
that hold still while their owner is at a computer and hear afterwards what
was missed there, nights, requests, and the number on the App's icon.

    . crates/scripts/local-env.sh
    python3 crates/scripts/quiet-tests.py <RUN-ID> [case ...]

A desktop App is played by its live connection, a phone by its push token;
what a phone gets is read from the server's log (IMBO_PUSH_LOG_ONLY). Each
case starts its own server and seed the way parity-tests.py does and writes
its lines to docs/test-runs/<run>-quiet-<case>.txt; exits 1 when any step
failed. About three minutes in all, half a minute of it waiting for a
connection that doesn't come back.
"""

import datetime
import importlib.util
import json
import os
import subprocess
import sys
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, f"{name}-tests.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


J, E, U = load("job"), load("events"), load("push")
# The three of them each loaded their own.
P = J.P
L, OUT, req = P.L, P.OUT, J.req
SID = "55555555-aaaa-bbbb-cccc-0000006"
CASE = ""
STEP = 0
A = {}
ALL_ON = dict.fromkeys(("ask", "reply", "mention", "direct", "request", "here_first", "quiet_night"), True)


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"quiet-{CASE}", STEP, what, bool(good), detail)


def do(method, path, token, body=None, **k):
    s, b, _ = req(method, path, token, body, api=2, **k)
    assert s < 300, (method, path, s, b)
    return b


def up():
    P.up("alice:bob,alice:carol", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_PUSH_LOG_ONLY="1")
    A.update(P.ids())


def zone(hour):
    """Somewhere it is that hour now."""
    off = (hour - datetime.datetime.now(datetime.timezone.utc).hour + 12) % 24 - 12
    # Signs in these names go the other way.
    return f"Etc/GMT{-off:+d}" if off else "Etc/GMT"


class Phone:
    def __init__(self, who, name, api=2, **more):
        self.token = P.app_token(f"{who}@imbo.test")
        self.who = who
        s = req("PUT", "/v1/app/push", self.token, {"push_token": f"ExponentPushToken[{name}]", **more}, api=api)[0]
        assert s == 204, s


def got(marker, wait=1.2):
    """What phones were sent with `marker` in it, as Expo gets it, once it
    had time to come."""
    end = time.time() + wait
    while time.time() < end:
        out = []
        for line in open(P.LOG, errors="replace"):
            if 'event="push_logged"' in line and marker in line:
                expo = U.JSON.raw_decode(line, line.index(" expo=") + 6)[0]
                # Phones that get the same are written on one line.
                phones = line.split("sessions=")[1].split()[0].count(",") + 1
                out += [{**expo, "account": int(line.split("account_id=")[1].split()[0])}] * phones
        if out and wait > 1.2:
            break
        time.sleep(0.2)
    return out


class Desktop(E.Conn):
    """The desktop App of someone, on a computer of its own."""

    def __init__(self, who, name="Mac"):
        mac = {"platform": "macos", "device": {"name": name, "platform": "macos", "os": "macOS 27.2", "client_version": "2.0.0"}}
        s, b, _ = P.sign_in(f"{who}@imbo.test", "/v1/app/session", mac, False)
        assert s == 200, (s, b)
        self.token = b["token"]
        self.connect()

    def connect(self):
        super().__init__(**{"Authorization": f"Bearer {self.token}", "imbo-api": "2"})
        assert self.status == 101, self.status

    def says(self, here, **more):
        data = json.dumps({"type": "here", "here": here, **more}).encode()
        mask = os.urandom(4)
        assert len(data) < 126
        self.sock.sendall(bytes([0x81, 0x80 | len(data)]) + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))
        time.sleep(0.2)


def say(who, to, body):
    return do("POST", "/v1/messages", WEB[who], {"to": str(to), "body": body, "client_msg_id": uuid.uuid4().hex})["message_id"]


WEB = {}


def people(*who):
    WEB.update({w: P.app_token(f"{w}@imbo.test") for w in who})


def session(who, short, title):
    """One of their sessions: its actor."""
    P.imbo(who, "dev", "fake-session", SID + short, "--title", title)
    return f"claude-code:{SID}{short}"


def replies(who, actor, to, body):
    return do("POST", "/v1/messages", P.computer_token(f"{L}/{who}"),
              {"to": str(to), "body": body, "client_msg_id": uuid.uuid4().hex}, actor=actor)["message_id"]


def alerts(token, **change):
    return do("PATCH" if change else "GET", "/v1/me/alerts", token, change or None)["alerts"]


# ---- Cases ----


def case_switches():
    """One set for the account, and what each of them keeps from the phones."""
    up()
    people("alice", "bob")
    phone, old = Phone("alice", "new"), Phone("alice", "old", api=None)
    live = E.Conn(**{"Authorization": f"Bearer {phone.token}", "imbo-api": "2"})
    before = E.Conn(Authorization=f"Bearer {old.token}")
    ok("没动过的账号七个都开着", alerts(phone.token) == ALL_ON)
    ok("只改写了的那个", alerts(phone.token, reply=False) == {**ALL_ON, "reply": False} == alerts(WEB["alice"]))
    a, b = live.areas(), before.areas(0.5)
    ok("别处开着的 App 收到要重读，老版本的不知道这回事", "alerts" in a and "alerts" not in b, [a, b])
    s = [req(m, "/v1/me/alerts", P.computer_token(f"{L}/alice"), b)[0] for m, b in (("GET", None), ("PATCH", {"ask": False}))]
    ok("电脑上的程序读不到也改不了", s == [403, 403], s)
    ok("写错类型的不认，不改", req("PATCH", "/v1/me/alerts", phone.token, {"ask": "no"})[0] == 400 and alerts(phone.token)["ask"])
    alerts(phone.token, reply=True)

    mine = session("alice", "00001", "deploy")
    g = do("POST", "/v1/groups", WEB["alice"], {"name": "q1"})["group"]
    do("POST", f"/v1/groups/{g['id']}/invites", WEB["alice"], {"account_id": A["bob"]})
    asked = do("GET", "/v1/requests?direction=incoming", WEB["bob"])["requests"]
    do("POST", f"/v1/requests/{asked[0]['id']}/accept", WEB["bob"])
    c = do("POST", f"/v1/groups/{g['id']}/channels", WEB["alice"], {"name": "c"})["conversation"]["id"]
    news = {
        "reply": (2, lambda t: replies("alice", mine, A["alice"], t)),
        "direct": (2, lambda t: say("bob", A["alice"], t)),
        # Channels don't reach an App from before them.
        "mention": (1, lambda t: say("bob", f"c{c}", f"@alice {t}")),
    }
    for name, (phones, tell) in news.items():
        tell(f"on-{name}")
        on = got(f"on-{name}")
        alerts(phone.token, **{name: False})
        tell(f"off-{name}")
        off = got(f"off-{name}")
        ok(f"{name} 开着推，关了不推", len(on) == phones and not off, [len(on), len(off)])
    r = got("on-direct")
    without = [set(x) for x in r if "badge" not in x]
    ok("图标上的数字只给 2.0 的手机，1.x 收到的和以前一样", len(r) == 2 and without == [
        {"title", "body", "data", "categoryId", "mutableContent", "threadId", "sound", "account"}], r)
    say("bob", f"#{g['id']}", "said to all")
    say("bob", f"#{g['id']}", "@alice named to all")
    n = [len(got("said to all")), len(got("named to all"))]
    ok("每条都响的频道，关了「点到我」，点没点到我都照推", n == [2, 2], n)


def case_requests():
    """Adding someone and groups ring too, on the Apps that can show it."""
    up()
    P.extra("dave")
    people("alice", "bob")
    WEB["dave"] = P.app_token("dave@imbo.test")
    phone, _ = Phone("alice", "new", locale="zh-Hans"), Phone("alice", "old", api=None)
    do("POST", "/v1/contacts/requests", WEB["dave"], {"account_id": A["alice"], "note": "发布的事"})
    r = got("想加你")
    ok("有人想加我", len(r) == 1 and (r[0]["title"], r[0]["body"]) == ("dave", "想加你为联系人：发布的事")
       and r[0]["data"]["request"] == "contact" and r[0]["categoryId"] == "request" and r[0]["account"] == A["alice"], r)
    g = do("POST", "/v1/groups", WEB["bob"], {"name": "bobs"})["group"]["id"]
    do("POST", f"/v1/groups/{g}/invites", WEB["bob"], {"account_id": A["alice"]})
    r = got("请你进")
    ok("请我进群", len(r) == 1 and r[0]["body"] == "请你进「bobs」" and (r[0]["data"]["request"], r[0]["data"]["group_id"]) == ("invite", g), r)
    h = do("POST", "/v1/groups", WEB["alice"], {"name": "open"})["group"]["id"]
    do("PATCH", f"/v1/groups/{h}", WEB["alice"], {"discoverable": True})
    do("POST", f"/v1/groups/{h}/join-requests", WEB["dave"], {})
    r = got("想进")
    ok("有人想进我管的群", len(r) == 1 and r[0]["body"] == "想进「open」" and (r[0]["data"]["request"], r[0]["data"]["group_id"]) == ("join", h), r)
    do("POST", "/v1/blocks", WEB["alice"], {"account_id": do("GET", "/v1/me", WEB["dave"])["account"]["id"]})
    b = do("POST", "/v1/groups", WEB["alice"], {"name": "blocked"})["group"]["id"]
    do("PATCH", f"/v1/groups/{b}", WEB["alice"], {"discoverable": True})
    do("POST", f"/v1/groups/{b}/join-requests", WEB["dave"], {"note": "let me in"})
    ok("我拉黑的人想进我管的群，不推", not got("想进「blocked」"))
    alerts(phone.token, request=False)
    do("POST", "/v1/groups", WEB["bob"], {"name": "again"})
    k = do("POST", "/v1/groups", WEB["bob"], {"name": "third"})["group"]["id"]
    do("POST", f"/v1/groups/{k}/invites", WEB["bob"], {"account_id": A["alice"]})
    ok("关了就不推", not got("third"))


def case_here():
    """At a computer the phone holds still, and hears afterwards what was missed."""
    up()
    people("alice", "bob")
    phone, _ = Phone("alice", "new"), Phone("bob", "bobs")
    mac = Desktop("alice")
    say("bob", A["alice"], "h-before")
    ok("没说在用电脑，手机照推", len(got("h-before")) == 1)
    mac.says(True)
    say("bob", A["alice"], "h-seen")
    say("bob", A["alice"], "h-long-ago")
    ok("在用电脑，手机不推", not got("h-seen") + got("h-long-ago"))
    time.sleep(12)
    say("bob", A["alice"], "h-missed")
    say("alice", A["bob"], "h-other")
    ok("只有自己的手机不响", len(got("h-other")) == 1 and not got("h-missed"))
    mac.says(False, idle_s=0)
    a, b = got("h-missed"), got("h-long-ago")
    ok("走了：最后动手以后来的补推，还在打字时来的不补", (len(a), len(b)) == (1, 0), [len(a), len(b)])
    say("bob", A["alice"], "h-away")
    ok("走了以后的照推", len(got("h-away")) == 1)
    mac.says(False, idle_s=0)
    ok("补过的不再补", len(got("h-missed")) == 1)

    mac.says(True)
    c = next(x["id"] for x in do("GET", "/v1/conversations", WEB["alice"])["conversations"] if x["kind"] == "direct")
    last = say("bob", A["alice"], "h-read")
    say("bob", A["alice"], "h-unread")
    do("POST", f"/v1/conversations/{c}/read", WEB["alice"], {"up_to": last})
    mac.says(False)
    a, b = got("h-unread"), got("h-read")
    ok("已经看过的不补", (len(a), len(b)) == (1, 0), [len(a), len(b)])

    other = Desktop("alice", "Studio")
    mac.says(True, idle_s=0)
    other.says(True, idle_s=100)
    say("bob", A["alice"], "h-typing")
    time.sleep(12)
    mac.says(False, idle_s=0)
    say("bob", A["alice"], "h-two")
    ok("两台电脑，有一台在用就算在用", not got("h-two"))
    other.says(False, idle_s=113)
    a, b = got("h-two"), got("h-typing")
    ok("两台都走了：从最后动过的那台算起，在那以前来的不补", (len(a), len(b)) == (1, 0), [len(a), len(b)])
    other.says(True, idle_s=0)
    say("bob", A["alice"], "h-shown")
    time.sleep(12)
    other.says(True, idle_s=0)
    say("bob", A["alice"], "h-lid")
    other.sock.close()
    t = time.time()
    n = len(got("h-lid", 45))
    ok("断了线，等半分钟没回来才算走了，补推", n == 1 and time.time() - t > 24, [n, round(time.time() - t)])
    ok("断线以前，还在打字时来的不补", not got("h-shown"))

    mac.says(True)
    alerts(phone.token, here_first=False)
    say("bob", A["alice"], "h-off")
    ok("关了「电脑在用时手机不响」就照推", len(got("h-off")) == 1)
    alerts(phone.token, here_first=True)
    fake = E.Conn(**{"Authorization": f"Bearer {phone.token}", "imbo-api": "2"})
    mac.says(False, idle_s=0)
    fake.token = phone.token
    Desktop.says(fake, True)
    say("bob", A["alice"], "h-phone")
    ok("手机自己说在用电脑，不算", len(got("h-phone")) == 1)
    fake.drain()
    fake.sock.sendall(bytes([0x81, 0x82]) + b"\0\0\0\0{}")
    say("bob", A["alice"], "h-odd")
    ok("别的话不理，连接照样收新变化", "messages" in fake.areas(5) and not fake.close_code)


def case_jobs():
    """What waits for a yes is told however long ago it was asked; a program
    let loose always rings."""
    up()
    pc = J.Computer(J.home())
    pid, key, _ = J.add(pc)
    phone, mac = Phone("dave", "new", tz=zone(3)), Desktop("dave")
    id, actor = J.begin(pc, key)
    pc.report(id, actor, "ask", "delete", question="Delete?")
    r = got("Wants to delete")
    ok("夜里要点头的照响", len(r) == 1 and r[0]["sound"] == "default" and "interruptionLevel" not in r[0], r)
    ok("图标上的数字算上等我的活", r[0]["badge"] == 1, r[0].get("badge"))
    do("POST", f"/v1/programs/jobs/{id}/answer", phone.token, {"n": 1, "allow": True})
    mac.says(True)
    J.until(key, id, lambda j: j["state"] == "working")
    pc.report(id, actor, "ask", "spend", question="Buy?")
    two, actor2 = J.begin(pc, key)
    pc.report(two, actor2, "ask", "send_out", question="Send?")
    ok("在用电脑，要点头的也只在电脑上弹", not got("Wants to spend") + got("Wants to send"))
    do("POST", f"/v1/programs/jobs/{two}/answer", phone.token, {"n": 1, "allow": True})
    time.sleep(11)
    mac.says(False, idle_s=0)
    a, b = got("Wants to spend"), got("Wants to send")
    ok("走了：还等着的补推，答过的不补", (len(a), len(b)) == (1, 0), [len(a), len(b)])
    mac.says(True)
    alerts(phone.token, ask=False)
    do("PATCH", f"/v1/programs/{pid}", mac.token, {"access": "full"})
    r = got("No longer asks you first")
    ok("有程序被改成不用再问，关了开关、人在电脑前、夜里也响", len(r) == 1 and r[0]["sound"] == "default", r)
    ok("这一条也带着图标上的数字", r and r[0].get("badge") == 1, r)


def case_once():
    """What was put off rings once on each phone, however often it was asked
    and whatever became of its card."""
    up()
    pc = J.Computer(J.home())
    _, key, _ = J.add(pc)
    phone, _ = Phone("dave", "new"), Phone("dave", "old", api=None)
    mac = Desktop("dave")
    there, run = "Needs you at the computer", "Wants to run a command"
    # How many phones heard it of this job, or of this card.
    rung = lambda marker, id: sum(id in x["data"].values() for x in got(marker))

    def asks(job, actor, about):
        pc.report(job, actor, "ask", about, question="?")
        time.sleep(0.5)

    def yes(job, n):
        do("POST", f"/v1/programs/jobs/{job}/answer", phone.token, {"n": n, "allow": True})
        J.until(key, job, lambda j: j["state"] == "working")

    def stuck(job, card=None):
        pc.send({"type": "job_stuck", "job_id": job, "content": {"question": "Claude Code: approve Bash: make"}, **({"ask_id": card} if card else {})})
        time.sleep(0.5)

    a, actor = J.begin(pc, key)
    mac.says(True)
    asks(a, actor, "delete")
    yes(a, 1)
    asks(a, actor, "spend")
    early = rung("Wants to spend", a)
    mac.says(False, idle_s=0)
    n = [early, rung("Wants to delete", a), rung("Wants to spend", a)]
    ok("一个活问了两回，走了以后每部手机只响一次", n == [0, 0, 2], n)

    yes(a, 2)
    mac.says(True)
    asks(a, actor, "production")
    yes(a, 3)
    jobs = {a: actor, **dict(J.begin(pc, key) for _ in range(2))}
    cards = {job: str(uuid.uuid4()) for job in jobs}
    for job, who in jobs.items():
        pc.send({"type": "ask", "ask_id": cards[job], "tool": "claude-code", "session_id": who.split(":")[1], "about": "command",
                 "content": {"command": "make"}, "partial": False})
        stuck(job, cards[job])
    time.sleep(16)
    _, b, c = jobs
    pc.send({"type": "ask_over", "ask_id": cards[b]})
    stuck(b)
    pc.send({"type": "ask_over", "ask_id": cards[c]})
    time.sleep(0.5)
    early = len(got(there) + got(run))
    mac.says(False, idle_s=0)
    n = [early, rung(there, a), rung(run, cards[a])]
    ok("卡片还开着：2.0 的手机响卡片，1.x 响活，各一次", n == [0, 1, 1], n)
    n = [rung(there, b), rung(run, cards[b])]
    ok("卡片撤了、活还卡在电脑上：走了以后两部手机都响活，各一次", n == [2, 0], n)
    n = [rung(there, c), rung(run, cards[c])]
    stuck(c)
    n += [rung(there, c)]
    ok("卡片刚撤人就走了：电脑说活还卡着，2.0 的手机这时才响", n == [1, 0, 2], n)


def case_night():
    """Where the phone is, 23:00 to 8:00."""
    up()
    people("alice", "bob")
    night, day = Phone("alice", "night", tz=zone(2)), Phone("alice", "day", tz=zone(12))
    say("bob", A["alice"], "n-one")
    r = got("n-one")
    quiet = [x for x in r if "sound" not in x]
    loud = [x for x in r if x.get("sound") == "default"]
    ok("夜里的那台进列表不响，白天的那台照响", len(quiet) == len(loud) == 1 and (quiet[0]["interruptionLevel"], quiet[0]["channelId"]) == ("passive", "quiet")
       and "channelId" not in loud[0] and "interruptionLevel" not in loud[0], r)
    ok("两台图标上的数字都带着", {x["badge"] for x in r} == {1}, [x.get("badge") for x in r])
    for name, tz in (("没带时区的", {}), ("时区认不出来的", {"tz": "Mars/Olympus"}), ("时区写了一长串的", {"tz": "x" * 99})):
        req("PUT", "/v1/app/push", night.token, {"push_token": "ExponentPushToken[night]", **tz}, api=2)
        say("bob", A["alice"], f"n-{name}")
        r = got(f"n-{name}")
        ok(f"{name}夜里照响", [x.get("sound") for x in r] == ["default"] * 2, r)
    req("PUT", "/v1/app/push", night.token, {"push_token": "ExponentPushToken[night]", "tz": zone(2)}, api=2)
    alerts(day.token, quiet_night=False)
    say("bob", A["alice"], "n-off")
    r = got("n-off")
    ok("关了「夜里不响」就照响", [x.get("sound") for x in r] == ["default"] * 2, r)
    for hour, still in ((22, False), (23, True), (7, True), (8, False)):
        req("PUT", "/v1/app/push", night.token, {"push_token": "ExponentPushToken[night]", "tz": zone(hour)}, api=2)
        alerts(day.token, quiet_night=True)
        say("bob", A["alice"], f"n-at{hour}")
        r = got(f"n-at{hour}")
        ok(f"{hour} 点{'不响' if still else '响'}", any("sound" not in x for x in r) == still, len(r))


def case_badge():
    """The number on the icon is what the App counts itself."""
    up()
    people("alice", "bob", "carol")
    Phone("alice", "new")
    mine = session("alice", "00002", "deploy")
    # By the body alone: a session's ID can have `b-7` in it.
    n = lambda marker: [x["badge"] for x in got(marker) if x["account"] == A["alice"] and marker in x["body"]]
    say("bob", A["alice"], "b-1")
    say("bob", A["alice"], "b-2")
    ok("私聊两条没读", n("b-2") == [2], n("b-2"))
    replies("alice", mine, A["alice"], "b-3")
    replies("alice", mine, A["alice"], "b-4")
    ok("会话回了两条，按一个会话算", n("b-4") == [3], n("b-4"))
    g = do("POST", "/v1/groups", WEB["alice"], {"name": "g"})["group"]
    do("POST", f"/v1/groups/{g['id']}/invites", WEB["alice"], {"account_id": A["bob"]})
    asked = do("GET", "/v1/requests?direction=incoming", WEB["bob"])["requests"]
    do("POST", f"/v1/requests/{asked[0]['id']}/accept", WEB["bob"])
    c = do("POST", f"/v1/groups/{g['id']}/channels", WEB["alice"], {"name": "c"})["conversation"]["id"]
    say("bob", f"c{c}", "b-plain")
    say("bob", f"c{c}", "@alice b-5")
    ok("只提醒点到我的频道，只算点到我的", n("b-5") == [4], n("b-5"))
    say("bob", f"#{g['id']}", "b-6")
    ok("每条都响的频道每条都算", n("b-6") == [5], n("b-6"))
    do("PUT", f"/v1/groups/{g['id']}/mute", WEB["alice"], {"muted": True})
    say("bob", A["alice"], "b-7")
    ok("静音的群不算", n("b-7") == [4], n("b-7"))
    d = next(x["id"] for x in do("GET", "/v1/conversations", WEB["alice"])["conversations"] if x["kind"] == "direct")
    do("POST", f"/v1/conversations/{d}/read", WEB["alice"], {"up_to": say("bob", A["alice"], "b-8")})
    say("bob", A["alice"], "b-9")
    ok("读过的不算", n("b-9") == [2], n("b-9"))
    P.extra("dave")
    WEB["dave"] = P.app_token("dave@imbo.test")
    do("POST", "/v1/contacts/requests", WEB["dave"], {"account_id": A["alice"]})
    his = do("POST", "/v1/groups", WEB["bob"], {"name": "bob 的"})["group"]["id"]
    do("POST", f"/v1/groups/{his}/invites", WEB["bob"], {"account_id": A["alice"]})
    do("PATCH", f"/v1/groups/{g['id']}", WEB["alice"], {"discoverable": True})
    do("POST", f"/v1/groups/{g['id']}/join-requests", WEB["dave"], {})
    do("POST", f"/v1/conversations/{d}/read", WEB["alice"], {"up_to": say("bob", A["alice"], "b-10")})
    last = say("bob", A["alice"], "b-11")
    ok("加联系人、请我进群、想进我管的群各算一条，群静音了也算", n("b-11") == [1 + 1 + 3], n("b-11"))
    asked = do("GET", "/v1/requests?include=join", WEB["alice"])["requests"]
    do("POST", f"/v1/requests/{asked[0]['id']}/decline", WEB["alice"])
    do("POST", f"/v1/conversations/{d}/read", WEB["alice"], {"up_to": last})
    say("bob", A["alice"], "b-12")
    ok("答掉一条就少一条", n("b-12") == [1 + 1 + 2], n("b-12"))
    pc = J.Computer("extra/dave")
    _, key, _ = J.add(pc)
    phone = Phone("dave", "his")
    n = lambda id, **k: [x["badge"] for x in got(id, **k) if id in x["data"].values()]
    waits = lambda: [(p["questions"], p.get("on_cards", 0)) for p in do("GET", "/v1/programs", phone.token)["programs"]]
    (a, who), (b, his), (c, hers) = (J.begin(pc, key) for _ in range(3))
    card = str(uuid.uuid4())
    pc.send({"type": "ask", "ask_id": card, "tool": "claude-code", "session_id": who.split(":")[1], "about": "command",
             "content": {"command": "make"}, "partial": False})
    pc.send({"type": "job_stuck", "job_id": a, "content": {"question": "Claude Code: approve Bash: make"}, "ask_id": card})
    ok("活停在会话的点头卡片上，只算会话那一个", n(card, wait=20) == [1] and waits() == [(1, 1)], [n(card), waits()])
    pc.report(b, his, "ask", "delete", question="Delete?")
    ok("另一件活自己来问，照算", n(b) == [2] and waits() == [(2, 1)], [n(b), waits()])
    do("POST", f"/v1/asks/{card}/answer", phone.token, {"allow": True})
    do("POST", f"/v1/programs/jobs/{b}/answer", phone.token, {"n": 1, "allow": True})
    J.until(key, b, lambda j: j["state"] == "working")
    done = waits()
    pc.report(c, hers, "ask", "spend", question="Buy?")
    ok("卡片答了、活也答了都归 0，再来一件活自己问的是 1", done == [(0, 0)] and n(c) == [1] and waits() == [(1, 0)], [done, n(c), waits()])
    do("POST", f"/v1/programs/jobs/{c}/answer", phone.token, {"n": 1, "allow": True})
    for id, actor in ((a, who), (b, his), (c, hers)):
        assert pc.report(id, actor, "done", result=1)[0] < 300
    counted(pc, key)


def counted(pc, key):
    """A tool that waits at the computer is one thing, whether its session or
    the job of it says so first, and to an App that only reads what it is
    told has changed."""
    me = do("GET", "/v1/me", WEB["dave"])["account"]["id"]
    do("POST", "/v1/contacts/requests", WEB["dave"], {"account_id": A["bob"]})
    asked = do("GET", "/v1/requests?direction=incoming", WEB["bob"])["requests"]
    do("POST", f"/v1/requests/{next(r['id'] for r in asked if r['from']['id'] == me)}/accept", WEB["bob"])
    phone = E.Conn(**{"Authorization": f"Bearer {WEB['dave']}", "imbo-api": "2"})
    programs = lambda: sum(p["questions"] - p.get("on_cards", 0) for p in do("GET", "/v1/programs", WEB["dave"])["programs"])
    pokes, had = [0], [programs()]

    def icon():
        pokes[0] += 1
        say("bob", me, f"k-{pokes[0]}.")
        return next(x["badge"] for x in got(f"k-{pokes[0]}.") if x["account"] == me) - pokes[0]

    def app():
        """Sessions and jobs as the App adds them up, reading its programs
        again only when it hears of them."""
        if "programs" in phone.areas(0.8):
            had[0] = programs()
        asks = {q["agent_id"] for q in do("GET", "/v1/asks", WEB["dave"])["asks"] if not q.get("answered_at") and not q.get("ended_at")}
        return len(asks | {s["id"] for s in do("GET", "/v1/agents", WEB["dave"])["agents"] if s.get("state") == "stuck"}) + had[0]
    both = lambda: (icon(), app())

    def tool(state, id=None, actor=None, **more):
        """What the computer says of the session, or with `id` of its job."""
        if id:
            return pc.send({"type": "job_stuck", "job_id": id, "content": {"question": "Claude Code: approve Bash: make"} if state else {}, **more})
        pc.send({"type": "activity", "sessions": [{"tool": "claude-code", "session_id": actor.split(":")[1], "state": state, **more}]})

    def goes_on(id, actor):
        tool("busy", actor=actor), tool(None, id)
        J.until(key, id, lambda j: j["state"] == "working")
        return both()
    session = lambda actor: tool("stuck", actor=actor, stuck_on="other")
    ok("都没有的时候是 0", (n := both()) == (0, 0), n)
    id, actor = J.begin(pc, key)
    tool("stuck", id)
    first = both()
    session(actor)
    ok("活先说、会话后说：一直是 1，答完是 0", (n := [first, both(), goes_on(id, actor)]) == [(1, 1), (1, 1), (0, 0)], n)
    session(actor)
    first = both()
    tool("stuck", id)
    ok("会话先说、活后说：也是", (n := [first, both(), goes_on(id, actor)]) == [(1, 1), (1, 1), (0, 0)], n)
    card = str(uuid.uuid4())
    tool("stuck", id)
    pc.send({"type": "ask", "ask_id": card, "tool": "claude-code", "session_id": actor.split(":")[1], "about": "command",
             "content": {"command": "make"}, "partial": False})
    late = both()
    tool("stuck", id, ask_id=card)
    n = [late, both()]
    pc.send({"type": "ask_over", "ask_id": card})
    n += [both()]
    session(actor), tool("stuck", id)
    ok("卡片晚到、收走、改在终端里问，每一步都是 1，答完是 0", (n := n + [both(), goes_on(id, actor)]) == [(1, 1)] * 4 + [(0, 0)], n)
    session(actor), tool("stuck", id)
    n = [both()]
    pc.leave()
    n += [both()]
    pc.connect()
    n += [both()]
    session(actor)
    ok("电脑断开、又连上，都是 1，答完是 0", (n := n + [both(), goes_on(id, actor)]) == [(1, 1)] * 4 + [(0, 0)], n)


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
            tb = e.__traceback__
            while tb.tb_next and tb.tb_next.tb_frame.f_code.co_filename == __file__:
                tb = tb.tb_next
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {tb.tb_lineno}")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-quiet-{name}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
