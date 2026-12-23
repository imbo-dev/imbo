#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""Drafts of what came of a topic (FLOW-DRAFT), against the local server: who
can ask for one, which of their sessions writes it, what they see of it while
it is written, when it can't be, and when it goes.

    . crates/scripts/local-env.sh
    crates/scripts/draft-tests.py <RUN-ID> [case ...]

One server and seed for all cases, started the way channel-tests.py does. The
computers are played by this script, over the daemon's own connection, so no
tool is needed and nothing is written by a model. Every case has people of its
own: an account can ask for 10 drafts in 10 minutes. `gone` restarts the
server and comes last. Writes its lines to docs/test-runs/<run>-drafts.txt;
exits 1 when any step failed. Under a minute.
"""

import concurrent.futures
import importlib.util
import os
import subprocess
import sys
import time
import uuid

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("channel", os.path.join(HERE, "channel-tests.py"))
C = importlib.util.module_from_spec(spec)
spec.loader.exec_module(C)
J = C.load("job")
P, L, A, S, APP = C.P, C.L, C.A, C.S, C.APP
ok, ask, do, code, cid, said, sql, group, topic = C.ok, C.ask, C.do, C.code, C.cid, C.said, C.sql, C.group, C.topic


def people(*names):
    """New accounts, signed in on their phones."""
    P.extra(",".join(names))
    A.update(sql("SELECT name, id FROM accounts WHERE name = ANY(%s)", list(names)))
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        APP.update(zip(names, pool.map(lambda w: P.app_token(f"{w}@imbo.test"), names)))


def until(f, seconds=8):
    end = time.time() + seconds
    while not (v := f()) and time.time() < end:
        time.sleep(0.1)
    return v


class Mac(J.Computer):
    """A new computer of theirs. `drafts` is what its daemon says it can draft
    with, None from one that doesn't know how."""
    made = 0

    def __init__(self, who, drafts=("claude-code",)):
        Mac.made += 1
        self.home = f"mac{Mac.made}/{who}"
        subprocess.run([os.environ["S"], "dev", "seed", "--homes", f"{L}/mac{Mac.made}", "--names", who],
                       check=True, capture_output=True, env={**os.environ, "IMBO_DATA_DIR": f"{L}/server"})
        self.tools, self.drafts, self.drafting = {}, drafts, []
        super().__init__(self.home, api=2)

    def presence(self):
        return [{**s, "tool": self.tools[s["session_id"]]} for s in super().presence()]

    def send(self, f):
        if f["type"] == "hello" and self.drafts is not None:
            f = {**f, "drafts": list(self.drafts), "drafting": self.drafting}
        super().send(f)

    def opens(self, title, tool="claude-code"):
        s = str(uuid.uuid4())
        self.tools[s] = tool
        self.sessions[s] = title
        self.send({"type": "presence", "sessions": self.presence()})
        row = until(lambda: sql("SELECT a.id FROM agents a JOIN devices d ON d.id = a.device_id WHERE a.session_id = %s AND d.api = 2", s))
        assert row, f"session {title} didn't arrive"
        S[title] = (str(row[0][0]), self.home, s)

    def answers(self, draft, **how):
        self.send({"type": "drafted", "draft_id": draft, **how})


def opened(c, who, *sessions):
    """A topic of theirs, from something alice said in the channel."""
    s, b = topic(who, said("alice", c, "root"), sessions=[S[x][0] for x in sessions])
    assert s == 201, (s, b)
    return b["conversation"]["id"]


def brings(who, t, *sessions):
    do("POST", f"/v1/conversations/{t}/pull", who, {"sessions": [S[x][0] for x in sessions]})


def speaks(session, t, text):
    """A session says something there, having read it all."""
    return said(None, t, text, actor=session, seen=sql("SELECT max(id) FROM messages WHERE conversation_id = %s", t)[0][0])


def draft(who, t, session=None, **more):
    return ask("POST", f"/v1/topics/{t}/draft", who, {"client_msg_id": cid(), **({"session": S[session][0]} if session else {}), **more})


def seen(who, t):
    """The draft as they see it now, {} without one."""
    return do("GET", f"/v1/topics/{t}/draft", who).get("draft", {})


def sessions(who, t):
    """Theirs in the topic, in order, with why each can't."""
    return [(s["title"], s.get("cannot")) for s in do("GET", f"/v1/topics/{t}/draft", who)["sessions"]]


def begun(who, t, pc, session=None):
    """One that is being written: its ID."""
    s, b = draft(who, t, session)
    assert s == 201, (s, b)
    f = pc.got("draft")
    assert f and f["draft_id"] == b["draft"]["id"], (f, b)
    return f["draft_id"]


def over(who, t, id):
    """That one once it is no longer being written."""
    return until(lambda: (d := seen(who, t)).get("id") == id and d["state"] != "writing" and d) or seen(who, t)


def rows(t):
    return sql("SELECT count(*) FROM topic_drafts WHERE conversation_id = %s", t)[0][0]


# ---- cases

def asks():
    people("ann", "ben")
    pc, other = Mac("ann"), Mac("ben")
    pc.opens("ann1"), pc.opens("ann2"), other.opens("ben1")
    g, main = group("as", "ann", "ben")
    t = opened(main, "ann", "ann1", "ann2")
    brings("ben", t, "ben1")
    for s in ("ann1", "ann2", "ben1"):
        speaks(s, t, f"{s} says")
    b = do("GET", f"/v1/topics/{t}/draft", "ann")
    ok("before any: only my sessions, whoever spoke last first, nobody else's", "draft" not in b and [s["title"] for s in b["sessions"]] == ["ann2", "ann1"]
       and set(b["sessions"][0]) == {"id", "short_id", "title", "tool", "avatar"}, b)
    last = speaks("ann1", t, "ann1 again")
    ok("another one spoke since: that one is first", sessions("ann", t) == [("ann1", None), ("ann2", None)], sessions("ann", t))
    key = cid()
    s, b = draft("ann", t, client_msg_id=key)
    d = b.get("draft", {})
    ok("asked: being written, by the one that spoke last", s == 201 and d["state"] == "writing" and d["session"]["title"] == "ann1" and not {"body", "ended_at", "reason", "newer"} & set(d) and len(b["sessions"]) == 2, [s, b])
    f = pc.got("draft")
    ok("its computer is told which topic and which session", f == {"type": "draft", "draft_id": d["id"], "conversation": t, "tool": "claude-code", "session_id": S["ann1"][2]}, f)
    ok("the session itself hears nothing, nor does anyone else's computer", not other.got("draft", wait=0.3) and not sql("SELECT 1 FROM deliveries WHERE agent_id = %s AND message_id > %s", S["ann1"][0], last))
    s, b = draft("ann", t, "ann2")
    ok("asked again meanwhile: the one being written, no second one", s == 200 and (b["draft"]["id"], b["draft"]["state"]) == (d["id"], "writing") and not pc.got("draft", wait=0.5), [s, b])
    pc.answers(d["id"], body="Kept until 30 December.", up_to=last, read=5, left_out=2)
    v = over("ann", t, d["id"])
    ok("done: the text, what it was written from, nothing newer", (v["state"], v.get("body"), v.get("up_to"), v.get("read"), v.get("left_out"), v.get("newer")) == ("ready", "Kept until 30 December.", last, 5, 2, 0)
       and v.get("ended_at") and not {"reason", "detail"} & set(v), v)
    said("ann", t, "one more"), said("ben", t, "and another")
    ok("two more said since: newer is 2, the text stays", (seen("ann", t)["newer"], seen("ann", t)["body"]) == (2, v["body"]), seen("ann", t))
    do("POST", "/v1/blocks", "ann", {"account_id": A["ben"]})
    ok("what someone I block says doesn't count: I wouldn't see it", seen("ann", t)["newer"] == 1, seen("ann", t))
    do("DELETE", f"/v1/blocks/{A['ben']}", "ann")
    s, b = draft("ann", t, client_msg_id=key)
    ok("the first request sent again: what came of it, not a new one", s == 200 and b["draft"]["id"] == d["id"] and b["draft"]["state"] == "ready" and not pc.got("draft", wait=0.5), [s, b])
    s, b = draft("ann", t, "ann2")
    new, f = b["draft"], pc.got("draft")
    ok("asked anew, of another session: a new one instead of the old", s == 201 and new["id"] != d["id"] and new["state"] == "writing" and new["session"]["title"] == "ann2" and not {"body", "up_to", "read", "left_out", "newer"} & set(new)
       and f["session_id"] == S["ann2"][2] and rows(t) == 1, [s, b, f])
    pc.answers(d["id"], body="too late")
    time.sleep(0.4)
    ok("an answer to the old one doesn't count", (seen("ann", t)["id"], seen("ann", t)["state"]) == (new["id"], "writing"), seen("ann", t))
    pc.answers(new["id"], body="Second.", up_to=last, read=7, left_out=0)
    v = over("ann", t, new["id"])
    ok("the new one's does", (v["state"], v.get("body"), v.get("read")) == ("ready", "Second.", 7), v)
    ok("a request needs a client_msg_id", code(ask("POST", f"/v1/topics/{t}/draft", "ann", {}))[1] == "invalid-request", ask("POST", f"/v1/topics/{t}/draft", "ann", {}))


def who():
    people("hob", "hub", "hut", "hag")
    pc, other = Mac("hob"), Mac("hub")
    pc.opens("hob1"), pc.opens("hob2"), other.opens("hub1")
    g, main = group("wh", "hob", "hub", "hut", "hag", admins=("hag",))
    t = opened(main, "hob", "hob1")
    brings("hub", t, "hub1")
    path = f"/v1/topics/{t}/draft"
    r = [code(ask(m, path, None, {"client_msg_id": cid()} if m == "POST" else None, actor="hob1")) for m in ("GET", "POST", "DELETE")]
    ok("a session can't, it writes its own", r == [(403, "forbidden")] * 3, r)
    r = [ask("GET", path, "eve"), draft("eve", t)]
    ok("someone outside the group finds no such topic", [x[0] for x in r] == [404] * 2, r)
    r = [ask("GET", path, "hut"), draft("hut", t)]
    ok("someone of the group who isn't in the topic can't", [code(x) for x in r] == [(403, "forbidden")] * 2, r)
    r = [ask("GET", path, w) for w in ("alice", "hag")]
    ok("the group's owner and admins can, though they aren't in it", r == [(200, {"sessions": []})] * 2, r)
    ok("but there has to be a session of theirs in it", code(draft("alice", t)) == (404, "not-found"), draft("alice", t))
    r = [draft("hob", t, x) for x in ("hub1", "hob2")]
    ok("not of someone else's session, nor of mine that isn't in the topic", [code(x) for x in r] == [(404, "not-found")] * 2 and rows(t) == 0, r)
    r = ask("GET", f"/v1/topics/{main}/draft", "hob")
    ok("a channel has none", r[0] == 404, r)
    mine = begun("hob", t, pc)
    ok("the other one in it sees nothing of mine", seen("hub", t) == {} and [x for x, _ in sessions("hub", t)] == ["hub1"], do("GET", path, "hub"))
    theirs = begun("hub", t, other)
    pc.answers(mine, body="hob's", up_to=1, read=1, left_out=0), other.answers(theirs, body="hub's", up_to=1, read=1, left_out=0)
    v = [over("hob", t, mine), over("hub", t, theirs)]
    ok("each has their own", [(x["id"], x.get("body")) for x in v] == [(mine, "hob's"), (theirs, "hub's")] and not pc.got("draft", wait=0.3), v)
    ok("one thrown away leaves the other's", ask("DELETE", path, "hub")[0] == 204 and seen("hub", t) == {} and seen("hob", t).get("body") == "hob's", seen("hob", t))


def cannot():
    people("cat")
    near, old, away, far = Mac("cat"), Mac("cat", drafts=None), Mac("cat"), Mac("cat")
    near.opens("c-good"), near.opens("c-tool", "cursor"), old.opens("c-old"), away.opens("c-away"), far.opens("c-far")
    g, main = group("ca", "cat")
    t, t2 = opened(main, "cat", "c-old", "c-good", "c-tool", "c-away"), opened(main, "cat", "c-away")
    speaks("c-old", t, "last word")
    away.leave()
    until(lambda: dict(sessions("cat", t))["c-away"])
    v = sessions("cat", t)
    ok("why each can't: its computer is away, has an older Imbo, or the tool can't", dict(v) == {"c-good": None, "c-tool": "tool", "c-old": "outdated", "c-away": "offline"}, v)
    ok("the one that can is first, though another spoke last", [x for x, _ in v][:2] == ["c-good", "c-old"], v)
    r = [draft("cat", t, x) for x in ("c-tool", "c-old", "c-away")]
    ok("asking one of them says why", [(code(x), x[1].get("reason")) for x in r] == [((503, "unavailable"), w) for w in ("tool", "outdated", "offline")] and rows(t) == 0, r)
    r = draft("cat", t2)
    ok("none that can: the same, without naming one", (code(r), r[1].get("reason")) == ((503, "unavailable"), "offline"), r)
    away.connect()
    until(lambda: not dict(sessions("cat", t2))["c-away"])
    ok("its computer back, it can", draft("cat", t2)[0] == 201 and away.got("draft"), sessions("cat", t2))

    brings("cat", t, "c-far")
    s, b, _ = P.call("POST", "/v1/app/session/computer", bearer=near.token)
    assert s == 200, (s, b)
    APP["cat-desk"] = b["token"]
    r = draft("cat-desk", t, "c-far")
    ok("the desktop App that isn't known to be me can't have another computer write", code(r) == (403, "owner-unconfirmed") and rows(t) == 0 and not far.got("draft", wait=0.3), r)
    s, b = draft("cat-desk", t, "c-good")
    ok("but its own can", s == 201 and near.got("draft"), [s, b])
    near.answers(b["draft"]["id"], reason="other")
    over("cat", t, b["draft"]["id"])
    s, b = draft("cat", t, "c-far")
    ok("from my phone any of them can", s == 201 and (far.got("draft") or {}).get("session_id") == S["c-far"][2], [s, b])


def fails():
    people("deb")
    pc, pc2 = Mac("deb"), Mac("deb")
    pc.opens("deb1")
    g, main = group("fa", "deb")
    t = opened(main, "deb", "deb1")

    def told(**how):
        id = begun("deb", t, pc)
        pc.answers(id, **how)
        return over("deb", t, id)
    v = told(reason="quota", detail="You've hit your limit · resets 9pm")
    ok("out of usage: failed, in the tool's own words", (v["state"], v.get("reason"), v.get("detail")) == ("failed", "quota", "You've hit your limit · resets 9pm") and v["ended_at"] and "body" not in v, v)
    v = told(reason="exploded", detail="x" * 600, up_to=3)
    ok("a reason nobody knows is `other`, a long detail is cut to 500", (v["state"], v.get("reason"), len(v.get("detail", ""))) == ("failed", "other", 500) and not {"up_to", "newer"} & set(v), v)
    v = told(body=" \n\t ", up_to=3, read=1, left_out=0)
    ok("an empty one is `other`", (v["state"], v.get("reason")) == ("failed", "other") and "body" not in v, v)
    v = told(body="  a\0b\x07\n第二行" + "字" * 5000, up_to=3, read=1, left_out=0)
    ok("a long one is cut to 4000, without control characters, its lines kept", v["state"] == "ready" and v["body"] == ("ab\n第二行" + "字" * 5000)[:4000], [v["state"], v.get("reason"), len(v.get("body", "")), v.get("body", "")[:20]])

    id = begun("deb", t, pc)
    pc.leave()
    time.sleep(0.3)
    a = seen("deb", t)["state"]
    pc.connect()
    v = over("deb", t, id)
    ok("its computer comes back without it: lost", (a, v["state"], v.get("reason")) == ("writing", "failed", "lost"), [a, v])
    id = begun("deb", t, pc)
    pc.leave()
    stray = str(uuid.uuid4())
    pc.drafting = [id, stray]
    pc.connect()
    f = pc.got("draft_stop")
    ok("back and still at it: goes on; one nobody wants is stopped", seen("deb", t)["state"] == "writing" and f == {"type": "draft_stop", "draft_id": stray} and not pc.got("draft_stop", wait=0.3), [seen("deb", t), f])
    pc2.answers(id, body="not mine to give")
    time.sleep(0.4)
    ok("another computer's answer doesn't count", seen("deb", t)["state"] == "writing", seen("deb", t))
    sql("UPDATE topic_drafts SET asked_at = asked_at - interval '200 seconds' WHERE id = %s", id)
    v = over("deb", t, id)
    ok("no answer in 150 seconds: lost", (v["state"], v.get("reason")) == ("failed", "lost"), v)
    pc.answers(id, body="late")
    time.sleep(0.4)
    ok("and stays so", seen("deb", t)["state"] == "failed", seen("deb", t))


def close():
    people("eli", "eva")
    pc, other = Mac("eli"), Mac("eva")
    pc.opens("eli1"), other.opens("eva1")
    g, main = group("cl", "eli", "eva")
    t = opened(main, "eli", "eli1")
    brings("eva", t, "eva1")
    count = lambda: sql("SELECT count(*) FILTER (WHERE conversation_id = %s), count(*) FILTER (WHERE conversation_id = %s) FROM messages", main, t)[0]
    n = count()
    mine = begun("eli", t, pc)
    pc.answers(mine, body="A draft.", up_to=1, read=1, left_out=0)
    over("eli", t, mine)
    theirs = begun("eva", t, other)
    ok("a finished one is posted nowhere by itself", count() == n, [n, count()])
    s, b = ask("POST", f"/v1/topics/{t}/close", "eli", {"body": "What I made of it.", "client_msg_id": cid()})
    ok("closed: only what I wrote is said in the channel", s == 200 and b["conversation"]["closed"]["body"] == "What I made of it." and count() == (n[0] + 1, n[1]), [s, b, count()])
    f = other.got("draft_stop")
    ok("everyone's are gone, and the one being written is stopped", rows(t) == 0 and f == {"type": "draft_stop", "draft_id": theirs} and not pc.got("draft_stop", wait=0.3) and [seen(w, t) for w in ("eli", "eva")] == [{}, {}], [rows(t), f])
    other.answers(theirs, body="late")
    r = draft("eli", t)
    ok("no new one of a closed topic", code(r) == (409, "topic-closed") and rows(t) == 0, r)
    do("POST", f"/v1/topics/{t}/reopen", "eli", {})
    ok("opened again, there can be", begun("eli", t, pc))

    t = opened(main, "eli", "eli1")
    id = begun("eli", t, pc)
    r = ask("DELETE", f"/v1/topics/{t}/draft", "eli")
    f = pc.got("draft_stop")
    ok("canceled while it is written: stopped", r == (204, None) and f == {"type": "draft_stop", "draft_id": id} and seen("eli", t) == {}, [r, f])
    pc.answers(id, body="late")
    time.sleep(0.4)
    ok("what it wrote by then goes nowhere", seen("eli", t) == {}, seen("eli", t))
    ok("nothing there to throw away: the same", ask("DELETE", f"/v1/topics/{t}/draft", "eli") == (204, None))
    id = begun("eli", t, pc)
    pc.answers(id, body="A draft.", up_to=1, read=1, left_out=0)
    over("eli", t, id)
    r = ask("DELETE", f"/v1/topics/{t}/draft", "eli")
    ok("a finished one thrown away: nothing to stop", r == (204, None) and seen("eli", t) == {} and not pc.got("draft_stop", wait=0.3), r)


def live():
    people("flo", "fox")
    pc = Mac("flo")
    pc.opens("flo1")
    g, main = group("li", "flo", "fox")
    t = opened(main, "flo", "flo1")
    said("fox", t, "in it too")
    mine, theirs, old = C.Conn2(APP["flo"]), C.Conn2(APP["fox"]), C.E.Conn(Authorization=f"Bearer {APP['flo']}")
    for c in (mine, theirs):
        c.frames(0.3)
    old.areas(0.3)

    def heard():
        end = time.time() + 5
        while time.time() < end:
            if got := [x for x in mine.frames(0.2) if x.get("area") == "drafts"]:
                return got
    word = [{"type": "changed", "area": "drafts", "conversation": t}]
    id = begun("flo", t, pc)
    got = [heard()]
    pc.answers(id, body="A draft.", up_to=1, read=1, left_out=0)
    got.append(heard())
    ok("my apps hear when it begins and when it is done, and of which topic", got == [word, word] and seen("flo", t)["state"] == "ready", got)
    do("DELETE", f"/v1/topics/{t}/draft", "flo")
    got = [heard()]
    begun("flo", t, pc)
    got.append(heard())
    ask("POST", f"/v1/topics/{t}/close", "fox", {"body": "Done.", "client_msg_id": cid()})
    got.append(heard())
    ok("when it is thrown away, and when someone else closes the topic", got == [word] * 3, got)
    a, b = [x for x in theirs.frames(0.5) if x["area"] == "drafts"], old.areas(0.5)
    ok("nobody else hears of it, nor does a client from before", a == [] and "drafts" not in b, [a, b])


def limit():
    people("gem")
    pc = Mac("gem")
    pc.opens("gem1")
    g, main = group("lm", "gem")
    t = opened(main, "gem", "gem1")
    r = []
    for _ in range(10):
        do("DELETE", f"/v1/topics/{t}/draft", "gem")
        r.append(draft("gem", t))
    ok("ten in ten minutes", [x[0] for x in r] == [201] * 10, [x[0] for x in r])
    id = r[-1][1]["draft"]["id"]
    r = draft("gem", t)
    ok("the one being written is still the answer to an eleventh", r[0] == 200 and r[1]["draft"]["id"] == id, r)
    pc.answers(id, body="The tenth.", up_to=1, read=1, left_out=0)
    over("gem", t, id)
    r = draft("gem", t)
    ok("a new one isn't begun, and it says when it can be", code(r) == (429, "rate-limited") and 0 < r[1].get("retry_after_s", 0) <= 600, r)
    ok("the last one stays", (seen("gem", t)["id"], seen("gem", t).get("body")) == (id, "The tenth."), seen("gem", t))


def gone():
    """What takes them away besides their owner. Restarts the server."""
    people("ida", "ivy")
    pc, other = Mac("ida"), Mac("ivy")
    pc.opens("ida1"), other.opens("ivy1")
    g, main = group("go", "ida", "ivy")
    t, t2 = opened(main, "ida", "ida1"), opened(main, "ida", "ida1")
    brings("ivy", t, "ivy1")
    begun("ivy", t, other)
    for x in (t, t2):
        id = begun("ida", x, pc)
        pc.answers(id, body="A draft.", up_to=1, read=1, left_out=0)
        over("ida", x, id)
    r = ask("DELETE", "/v1/account", "ivy", {"confirm": "DELETE"})
    ok("someone gone: theirs with them, mine stays", r[0] == 204 and rows(t) == 1 and seen("ida", t).get("body") == "A draft.", [r, rows(t)])
    device = sql("SELECT device_id FROM agents WHERE id = %s", S["ida1"][0])[0][0]
    do("DELETE", f"/v1/devices/{device}", "ida")
    pc.leave()
    until(lambda: dict(sessions("ida", t))["ida1"])
    r = draft("ida", t)
    ok("its computer signed out: the finished one is still there, a new one can't be written", seen("ida", t)["state"] == "ready" and sessions("ida", t) == [("ida1", "offline")]
       and (code(r), r[1].get("reason")) == ((503, "unavailable"), "offline"), [do("GET", f"/v1/topics/{t}/draft", "ida"), r])
    for x, days in ((t, 8), (t2, 6)):
        sql("UPDATE topic_drafts SET asked_at = asked_at - make_interval(days => %s) WHERE conversation_id = %s", days, x)
    # What the server does every hour, it does first as it starts.
    subprocess.run(["sh", os.path.join(HERE, "local-env.sh"), "server"], check=True, capture_output=True)
    until(lambda: rows(t) == 0)
    ok("never posted: gone after 7 days, not before", (rows(t), rows(t2)) == (0, 1) and seen("ida", t) == {} and seen("ida", t2).get("body") == "A draft.", [rows(t), rows(t2)])


CASES = [asks, who, cannot, fails, close, live, limit, gone]

if __name__ == "__main__":
    C.CASES, C.NAME = CASES, "drafts"
    C.main()
