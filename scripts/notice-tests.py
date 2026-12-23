#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""What someone is told who was taken out of a group, or whose group was
dissolved (API-037, API-039, ADR-028), against the local server: a client of
2.0 gets it as something that happened, which isn't unread and rings no
phone; one from before gets the words it always got.

    . crates/scripts/local-env.sh
    crates/scripts/notice-tests.py <RUN-ID> [case ...]

Run it directly so uv supplies psycopg. Each case starts its own server and
seed the way parity-tests.py does and writes its lines to
docs/test-runs/<run>-notice-<case>.txt; exits 1 when any step failed. About
three quarters of a minute.
"""

import importlib.util
import os
import subprocess
import sys

import psycopg

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("quiet", os.path.join(HERE, "quiet-tests.py"))
Q = importlib.util.module_from_spec(spec)
spec.loader.exec_module(Q)
P, L, A, WEB, req, do, say = Q.P, Q.L, Q.A, Q.WEB, Q.req, Q.do, Q.say
STEP = 0
CASE = ""


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"notice-{CASE}", STEP, what, bool(good), detail)


def sql(q, *args):
    port = open(f"{L}/server/pg/pgdata/postmaster.pid").read().splitlines()[3].strip()
    with psycopg.connect(f"postgres://postgres@127.0.0.1:{port}/postgres", autocommit=True) as c:
        cur = c.execute(q, args)
        return cur.fetchall() if cur.description else None


def up():
    P.up("alice:bob,alice:carol,bob:carol", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_PUSH_LOG_ONLY="1")
    A.update(P.ids())
    Q.people("alice", "bob", "carol")


def group(name, *members):
    """A group of alice's."""
    g = do("POST", "/v1/groups", WEB["alice"], {"name": name})["group"]["id"]
    for w in members:
        do("POST", f"/v1/groups/{g}/invites", WEB["alice"], {"account_id": A[w]})
        asked = do("GET", "/v1/requests?direction=incoming", WEB[w])["requests"]
        do("POST", f"/v1/requests/{asked[0]['id']}/accept", WEB[w])
    return g


def chats(who):
    """Their list of a client of 2.0."""
    return do("GET", "/v1/conversations", WEB[who])["conversations"]


def direct(who, peer, of=None):
    return next((c for c in of or chats(who) if c["kind"] == "direct" and c["peer"]["id"] == A[peer]), None)


def old_direct(who, peer):
    """The same in a client from before."""
    all = req("GET", "/v1/conversations", WEB[who])[1]["conversations"]
    return next((c for c in all if c["kind"] == "direct" and c["peer"]["id"] == A[peer]), None)


def lines(who, conversation, api=2):
    return req("GET", f"/v1/conversations/{conversation}/messages", WEB[who], api=api)[1]["messages"]


def named(who):
    return {"account": A[who], "name": who}


def removed(by, who, g, name):
    return {"kind": "removed", "by": named(by), "accounts": [named(who)], "group": {"id": g, "name": name}}


def dissolved(by, g, name):
    return {"kind": "dissolved", **({"by": named(by)} if by else {}), "group": {"id": g, "name": name}}


def case_removed():
    """alice takes bob out: he was in touch with her, and carol writes him after."""
    up()
    new, old = Q.Phone("bob", "new"), Q.Phone("bob", "old", api=None)
    g = group("结账改版", "bob")
    first = say("alice", A["bob"], "早")
    talk = direct("bob", "alice")["id"]
    do("POST", f"/v1/conversations/{talk}/read", WEB["bob"], {"up_to": first})
    was = direct("alice", "bob")
    do("DELETE", f"/v1/groups/{g}/members/{A['bob']}", WEB["alice"])
    do("PATCH", f"/v1/groups/{g}", WEB["alice"], {"name": "后来改的名字"})
    words = f"You were removed from group 结账改版 (#{g}) by alice."
    event = removed("alice", "bob", g, "结账改版")

    c = direct("bob", "alice")
    m = c["last"]
    ok("他的列表：最后一条是这件事，名字是当时的", m.get("event") == event and m["body"] == words, m)
    ok("不算未读", c["unread"] == 0, c["unread"])
    for what, all in (("那段对话", lines("bob", talk)), ("新到的", do("GET", f"/v1/messages?after={first}", WEB["bob"])["messages"])):
        seen = [x for x in all if x["conversation"]["id"] == talk]
        ok(f"{what}里也是这件事", seen and seen[-1].get("event") == event and seen[-1]["id"] == m["id"], seen[-1:])
    c = old_direct("bob", "alice")
    x = lines("bob", talk, api=None)[-1]
    ok("1.x 照旧：一句英文，算未读", c["pending"] == 1 and c["last_message"]["preview"] == words and x["body"] == words and "event" not in x, [c, x])
    r = Q.got("You were removed")
    ok("只推给 1.x 的手机", len(r) == 1 and "badge" not in r[0], r)
    say("carol", A["bob"], "数一下")
    r = [x.get("badge") for x in Q.got("数一下") if "badge" in x]
    ok("图标上的数字没有数它", r == [1], r)
    rc, out = P.imbo("bob", "inbox")
    ok("命令行的收件箱照旧看得到", rc == 0 and words in out, out)

    found = do("GET", f"/v1/conversations/{talk}/search?q=removed", WEB["bob"])["messages"]
    old_found = req("GET", f"/v1/conversations/{talk}/search?q=removed", WEB["bob"], api=None)[1]["messages"]
    ok("2.0 搜不到，1.x 搜得到", found == [] and [x["id"] for x in old_found] == [m["id"]], [found, old_found])
    rc, out, _ = req("POST", "/v1/forwards", WEB["bob"], {"messages": [m["id"]], "to": [{"to": str(A["carol"]), "client_msg_id": os.urandom(8).hex()}]}, api=2)
    ok("转不走这条", rc == 404 and out["type"] == "/errors/not-found", [rc, out])

    now = direct("alice", "bob")
    ok("做的人的列表和之前一样", (now["last"]["id"], now["unread"]) == (first, 0) and now["last"] == was["last"], now)
    x = lines("alice", talk)[-1]
    ok("做的人进到对话里看得到，没有已读数", x.get("event") == event and x["from_me"] and "receipts" not in x, x)


def case_dissolved():
    """alice dissolves a group of three; she had written bob, never carol."""
    up()
    g = group("发版", "bob", "carol")
    first = say("alice", A["bob"], "早")
    do("POST", f"/v1/conversations/{direct('bob', 'alice')['id']}/read", WEB["bob"], {"up_to": first})
    group("别的", "bob")
    before = [(c["id"], c["last"]["id"]) for c in chats("alice")]
    do("DELETE", f"/v1/groups/{g}", WEB["alice"])
    event = dissolved("alice", g, "发版")
    after = [(c["id"], c["last"]["id"]) for c in chats("alice")]
    ok("做的人的列表：顺序和条数都不变", after == before and len(after) == 1, [before, after])
    for who in ("bob", "carol"):
        c = chats(who)[0]
        ok(f"{who} 的列表最上面是这件事，不算未读", c.get("last", {}).get("event") == event and c["unread"] == 0, c)
    talk = direct("carol", "alice")["id"]
    ok("没聊过的那段，做的人点名要也看得到", lines("alice", talk)[-1].get("event") == event)
    with_carol = do("GET", f"/v1/conversations?with={A['carol']}", WEB["alice"])["conversations"]
    ok("单独问那一段：有这段，没有最后一条", [(c["id"], c.get("last")) for c in with_carol] == [(talk, None)], with_carol)
    ok("1.x 照旧列出来", old_direct("alice", "carol")["id"] == talk)
    said = say("alice", A["carol"], "刚把发版群解散了")
    ok("说上话以后就列出来", chats("alice")[0]["last"]["id"] == said)
    h = group("又一个", "carol")
    do("DELETE", f"/v1/groups/{h}/members/{A['carol']}", WEB["alice"])
    group2 = do("POST", "/v1/groups", WEB["carol"], {"name": "carol 的"})["group"]["id"]
    do("POST", f"/v1/groups/{group2}/invites", WEB["carol"], {"account_id": A["alice"]})
    asked = do("GET", "/v1/requests?direction=incoming", WEB["alice"])["requests"]
    do("POST", f"/v1/requests/{asked[0]['id']}/accept", WEB["alice"])
    do("DELETE", f"/v1/groups/{group2}/members/{A['alice']}", WEB["carol"])
    a, c = direct("alice", "carol")["last"].get("event"), direct("carol", "alice")["last"].get("event")
    ok("互相移出过：各自看到对方做的那件", a == removed("carol", "alice", group2, "carol 的") and c == removed("alice", "carol", h, "又一个"), [a, c])


def case_deleted():
    """alice deletes her account, and her group goes with it."""
    up()
    g = group("发版", "bob")
    say("alice", A["bob"], "早")
    do("DELETE", "/v1/account", WEB["alice"], {"confirm": "DELETE"})
    m = direct("bob", "alice")["last"]
    ok("没有是谁做的", m.get("event") == dissolved(None, g, "发版"), m)
    ok("话还是那句", m["body"] == f"Group 发版 (#{g}) was dissolved because its owner deleted their account.", m["body"])
    ok("不算未读", direct("bob", "alice")["unread"] == 0)


def case_upgrade():
    """What was sent before the server knew, on a database from then."""
    up()
    g, h = group("老群 (#1) x", "bob"), group("解散的", "bob", "carol")
    first = say("alice", A["bob"], f"You were removed from group 老群 (#1) x (#{g}) by alice.")
    do("DELETE", f"/v1/groups/{g}/members/{A['bob']}", WEB["alice"])
    do("DELETE", f"/v1/groups/{h}", WEB["alice"])
    talk = direct("bob", "alice")["id"]
    real = [m["id"] for m in lines("bob", talk) if m["id"] > first]
    put = lambda body: sql(
        "INSERT INTO messages (conversation_id, from_account, body, client_msg_id) VALUES (%s, %s, %s, 'group-notice-' || gen_random_uuid()) RETURNING id",
        talk, A["alice"], body)[0][0]
    gone = put(f"Group 解散的 (#{h}) was dissolved because its owner's account was deleted.")
    odd = [put("You were removed from group 没有这个群 (#1) by alice."), put(f"Group 解散的 (#{h}) was dissolved because of rain."),
           put(f"Look: Group 解散的 (#{h}) was dissolved by alice.")]
    sql("ALTER TABLE messages DROP COLUMN event")
    sql("DROP FUNCTION imbo_blocks_changed() CASCADE")
    sql("DELETE FROM _sqlx_migrations WHERE version = 41")
    again = subprocess.run(["sh", os.path.join(HERE, "local-env.sh"), "server"], capture_output=True, text=True)
    ok("在从前的库上装得上", again.returncode == 0, again.stderr[-400:])
    now = {m["id"]: m.get("event") for m in lines("bob", talk)}
    want = {first: None, real[0]: removed("alice", "bob", g, "老群 (#1) x"), real[1]: dissolved("alice", h, "解散的"), gone: dissolved(None, h, "解散的"),
            **dict.fromkeys(odd)}
    ok("服务端发过的三种整句都认出来，本人打的、群号对不上的、不是整句的不动", {k: now.get(k) for k in want} == want, now)


def main():
    global CASE, STEP
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for name in want or cases:
        CASE, STEP = name, 0
        P.OUT.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            tb = e.__traceback__
            while tb.tb_next and tb.tb_next.tb_frame.f_code.co_filename == __file__:
                tb = tb.tb_next
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {tb.tb_lineno}")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            with open(os.path.join(where, f"{run}-notice-{name}.txt"), "w") as f:
                f.write("\n".join(([head] if head else []) + P.OUT) + "\n")
    subprocess.run(["sh", os.path.join(HERE, "local-env.sh"), "down"], capture_output=True)
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
