#!/usr/bin/env python3
"""TC-726 to TC-728 (docs/TEST.md): a message's read mark, the count
`receipts` on a message and the list behind it (REQ-156, RULE-041, API-031,
API-036, API-043, API-098, INV-041), against the local server.

    . crates/scripts/local-env.sh
    python3 crates/scripts/receipt-tests.py <RUN-ID> [726 727 728]

Each case starts its own server and seed the way parity-tests.py does and
writes its lines to docs/test-runs/<run>-tc-NNN.txt (with RUN_HEADER, if set,
on the first line); exits 1 when any step failed.
"""

import http.client
import importlib.util
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


P = load("parity", "parity-tests.py")
I = load("inbox", "inbox-tests.py")
L, OUT, call, check, imbo, typ = P.L, P.OUT, P.call, P.check, P.imbo, P.typ
conv_with, msgs, by_body = I.conv_with, I.msgs, I.by_body
ENV = os.path.join(HERE, "local-env.sh")
SID = "55555555-aaaa-bbbb-cccc-000000"


def fake(who, sid, title):
    return imbo(who, "dev", "fake-session", f"{SID}{sid}", "--title", title)


def as_session(who, sid, method, path, body=None):
    """`who`'s session `sid` calling with the computer token: (status, body)."""
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
    c.request(method, path, body=json.dumps(body) if body is not None else None,
              headers={"content-type": "application/json",
                       "authorization": f"Bearer {P.computer_token(f'{L}/{who}')}",
                       "imbo-actor-session": f"claude-code:{SID}{sid}"})
    r = c.getresponse()
    raw = r.read()
    c.close()
    return r.status, (json.loads(raw) if raw else {})


def take(who, sid):
    """The session takes what waits for it, as a turn of its tool would."""
    return as_session(who, sid, "POST", "/v1/inbox/pull", {})


def send(auth, to, body, cid):
    s, b, _ = call("POST", "/v1/messages", {"to": to, "body": body, "client_msg_id": cid}, **auth)
    return s, b or {}


def mark(auth, conv, body):
    """`receipts` of the message with `body`, as API-031 lists it."""
    return by_body(msgs(auth, conv), body).get("receipts")


def listed(auth, mid):
    """API-098 as (owner, short ID or `inbox`, read), in the order it came."""
    s, b, _ = call("GET", f"/v1/messages/{mid}/receipts", **auth)
    rows = [(r["account"]["name"], "inbox" if r["agent"]["tool"] == "terminal" else r["agent"]["short_id"], r["read"])
            for r in (b or {}).get("receipts", [])]
    return s, rows


def n(read, total):
    return {"read": read, "total": total}


def tc726():
    P.up("alice:bob,alice:carol,bob:carol")
    i = P.ids()
    B, C = i["bob"], i["carol"]
    gid = P.make_group("t726", [("bob", B), ("carol", C)])
    fake("alice", "726001", "a726")
    fake("bob", "726002", "b726a")
    fake("bob", "726003", "b726b")
    fake("carol", "726004", "c726")
    imbo("alice", "group", "sessions", "t726", "--sessions", "726001")
    imbo("bob", "group", "sessions", "t726", "--sessions", "726002,726003")
    imbo("carol", "group", "sessions", "t726", "--sessions", "726004")
    alice = {"bearer": P.app_token("alice@imbo.test")}
    bob = {"bearer": P.app_token("bob@imbo.test")}
    carol = {"bearer": P.app_token("carol@imbo.test")}

    s, _ = send(alice, f"#{gid}", "T726 一", "t726-1")
    g = conv_with(alice, group="t726").get("id")
    mid = by_body(msgs(alice, g), "T726 一").get("id")
    OUT.append(f"前置:群 t726 #{gid},群对话 {g};<m> {mid}")
    a, b = mark(alice, g, "T726 一"), by_body(msgs(bob, g), "T726 一")
    check(726, 1, "发出后都没读", s == 201 and a == n(0, 4) and b.get("receipts") == n(0, 2)
          and b.get("state") in ("pending", "pushed"), f"{s};alice 看 {a};bob 看 {b.get('receipts')},state {b.get('state')}")

    take("bob", "726002")
    a = mark(alice, g, "T726 一")
    s, rows = listed(alice, mid)
    want = [("alice", "726001", False), ("bob", "726002", True), ("bob", "726003", False), ("carol", "726004", False)]
    order = sorted(want, key=lambda r: (i[r[0]], r[1]))
    check(726, 2, "一个会话取走,发送方看得到全部", a == n(1, 4) and s == 200 and rows == order, f"alice 看 {a};名单 {s} {rows}")

    b = by_body(msgs(bob, g), "T726 一")
    s, rows = listed(bob, mid)
    check(726, 3, "别人发的只算本人的会话", b.get("receipts") == n(1, 2) and "state" not in b and s == 200
          and rows == [("bob", "726002", True), ("bob", "726003", False)], f"bob 看 {b.get('receipts')},state {b.get('state')};名单 {s} {rows}")

    c0 = mark(carol, g, "T726 一")
    take("carol", "726004")
    c1, a = mark(carol, g, "T726 一"), mark(alice, g, "T726 一")
    check(726, 4, "carol 的会话取走", c0 == n(0, 1) and c1 == n(1, 1) and a == n(2, 4), f"carol 先 {c0} 后 {c1};alice 看 {a}")

    imbo("bob", "group", "sessions", "t726", "--sessions", "726002")
    a = mark(alice, g, "T726 一")
    s, rows = listed(alice, mid)
    check(726, 5, "取消的送达不算", a == n(2, 3) and ("bob", "726003", False) not in rows and len(rows) == 3,
          f"alice 看 {a};名单 {s} {rows}")

    send(alice, f"#{gid}", "@carol T726 二", "t726-2")
    m2 = by_body(msgs(alice, g), "@carol T726 二").get("id")
    a0, c0 = mark(alice, g, "@carol T726 二"), mark(carol, g, "@carol T726 二")
    _, rows0 = listed(alice, m2)
    s, _, _ = call("POST", f"/v1/conversations/{g}/read", {"up_to": m2}, **carol)
    a1 = mark(alice, g, "@carol T726 二")
    _, rows1 = listed(alice, m2)
    check(726, 6, "点名进收件箱的也算,看过即已读", a0 == n(0, 4) and c0 == n(0, 1) and ("carol", "inbox", False) in rows0
          and s == 200 and a1 == n(1, 4) and ("carol", "inbox", True) in rows1,
          f"<m2> {m2}:alice 先 {a0} 后 {a1};carol 看 {c0};名单先 {rows0} 后 {rows1};记已读 {s}")

    s, _ = as_session("alice", "726001", "POST", "/v1/messages",
                      {"to": f"#{gid}", "body": "T726 三", "client_msg_id": "t726-3"})
    a = mark(alice, g, "T726 三")
    _, rows = listed(alice, by_body(msgs(alice, g), "T726 三").get("id"))
    want = sorted([("bob", "726002", False), ("carol", "726004", False)], key=lambda r: i[r[0]])
    check(726, 7, "本人的会话发的也是我方", s == 201 and a == n(0, 2) and rows == want, f"{s};alice 看 {a};名单 {rows}")


def tc727():
    P.up("alice:bob")
    i = P.ids()
    A, B = i["alice"], i["bob"]
    fake("bob", "727001", "b727")
    fake("alice", "727002", "a727")
    alice = {"bearer": P.app_token("alice@imbo.test")}
    bob = {"bearer": P.app_token("bob@imbo.test")}

    s, _ = send(alice, f"{B}/727001", "T727 给会话", "t727-1")
    cv = conv_with(alice, peer="bob").get("id")
    a0, b0 = mark(alice, cv, "T727 给会话"), mark(bob, cv, "T727 给会话")
    take("bob", "727001")
    a1, b1 = mark(alice, cv, "T727 给会话"), mark(bob, cv, "T727 给会话")
    OUT.append(f"前置:alice 与 bob 的对话 {cv}")
    check(727, 1, "发给对方的会话", s == 201 and (a0, b0, a1, b1) == (n(0, 1), n(0, 1), n(1, 1), n(1, 1)),
          f"{s};alice 先 {a0} 后 {a1};bob 先 {b0} 后 {b1}")

    send(alice, str(B), "T727 进收件箱", "t727-2")
    mid = by_body(msgs(alice, cv), "T727 进收件箱").get("id")
    a0, b0 = mark(alice, cv, "T727 进收件箱"), mark(bob, cv, "T727 进收件箱")
    _, rows0 = listed(alice, mid)
    s, _, _ = call("POST", f"/v1/conversations/{cv}/read", {"up_to": mid}, **bob)
    a1 = mark(alice, cv, "T727 进收件箱")
    _, rows1 = listed(alice, mid)
    check(727, 2, "发进对方收件箱,对方看过即已读", a0 == n(0, 1) and b0 is None and rows0 == [("bob", "inbox", False)]
          and s == 200 and a1 == n(1, 1) and rows1 == [("bob", "inbox", True)],
          f"<m> {mid}:alice 先 {a0} 后 {a1};bob 看 {b0};名单先 {rows0} 后 {rows1};记已读 {s}")

    _, b, _ = call("GET", "/v1/agents", **alice)
    agent = next((x["id"] for x in b["agents"] if x["short_id"] == "727002"), None)
    s, b, _ = call("POST", f"/v1/agents/{agent}/messages", {"body": "T727 给自己的会话", "client_msg_id": "t727-3"}, **alice)
    sent = (b or {}).get("message", {}).get("receipts")
    _, page, _ = call("GET", f"/v1/agents/{agent}/messages", **alice)
    p0 = by_body(page["messages"], "T727 给自己的会话").get("receipts")
    take("alice", "727002")
    _, page, _ = call("GET", f"/v1/agents/{agent}/messages", **alice)
    p1 = by_body(page["messages"], "T727 给自己的会话").get("receipts")
    check(727, 3, "发给本人的会话", s == 201 and (sent, p0, p1) == (n(0, 1), n(0, 1), n(1, 1)), f"{s};发出时 {sent};会话页先 {p0} 后 {p1}")

    s, _ = as_session("alice", "727002", "POST", "/v1/messages", {"to": str(A), "body": "T727 回复", "client_msg_id": "t727-4"})
    _, page, _ = call("GET", f"/v1/agents/{agent}/messages", **alice)
    reply = by_body(page["messages"], "T727 回复")
    check(727, 4, "会话回进本人收件箱的不带", s == 201 and reply.get("id") and "receipts" not in reply, f"{s};{reply.get('receipts')}")

    send(alice, f"{B}/727001", "T727 没送到", "t727-5")
    mid = by_body(msgs(alice, cv), "T727 没送到").get("id")
    a0 = mark(alice, cv, "T727 没送到")
    s, _, _ = call("DELETE", f"/v1/contacts/{B}", **alice)
    a1 = mark(alice, cv, "T727 没送到")
    s2, rows = listed(alice, mid)
    check(727, 5, "删联系人后取消的不算", a0 == n(0, 1) and s == 204 and a1 is None and (s2, rows) == (200, []),
          f"先 {a0};删联系人 {s};后 {a1};名单 {s2} {rows}")


def tc728():
    P.up("alice:bob,alice:carol,bob:carol", IMBO_WEB_ORIGIN=P.ORIGIN)
    i = P.ids()
    B, C = i["bob"], i["carol"]
    gid = P.make_group("t728", [("bob", B), ("carol", C)])
    fake("alice", "728001", "a728")
    fake("bob", "728002", "b728")
    fake("carol", "728003", "c728")
    for who, sid in (("alice", "728001"), ("bob", "728002"), ("carol", "728003")):
        imbo(who, "group", "sessions", "t728", "--sessions", sid)
    alice = {"bearer": P.app_token("alice@imbo.test")}
    bob = {"bearer": P.app_token("bob@imbo.test")}
    carol = {"bearer": P.app_token("carol@imbo.test")}
    send(alice, f"#{gid}", "T728 群", "t728-1")
    send(alice, f"{B}/728002", "T728 私聊", "t728-2")
    g = conv_with(alice, group="t728").get("id")
    m = by_body(msgs(alice, g), "T728 群").get("id")
    d = by_body(msgs(alice, conv_with(alice, peer="bob").get("id")), "T728 私聊").get("id")
    OUT.append(f"前置:群 t728 #{gid},群对话 {g};<m> {m},<d> {d}")

    take("carol", "728003")
    b = mark(bob, g, "T728 群")
    s, rows = listed(bob, m)
    check(728, 1, "别人发的群消息只给本人的会话", b == n(0, 1) and (s, rows) == (200, [("bob", "728002", False)]),
          f"bob 看 {b};名单 {s} {rows}")

    s, body, _ = call("GET", f"/v1/messages/{d}/receipts", **carol)
    check(728, 2, "不在这个私聊里的人取不到", (s, typ(body)) == (404, "/errors/not-found"), f"{s} {body}")

    s1, b1, _ = call("GET", f"/v1/messages/{m}/receipts", bearer=P.computer_token(f"{L}/alice"))
    s2, b2 = as_session("alice", "728001", "GET", f"/v1/messages/{m}/receipts")
    check(728, 3, "终端与会话取不了", (s1, typ(b1), s2, typ(b2)) == (403, "/errors/forbidden", 403, "/errors/forbidden"),
          f"终端 {s1} {b1};会话 {s2} {b2}")

    s, body, _ = call("GET", "/v1/messages/99999999/receipts", **alice)
    check(728, 4, "不存在的消息", (s, typ(body)) == (404, "/errors/not-found"), f"{s} {body}")

    s, rows = listed({"cookie": P.web_cookie("alice@imbo.test")}, m)
    check(728, 5, "网页登录取得到", s == 200 and len(rows) == 3 and ("carol", "728003", True) in rows, f"{s} {rows}")

    as_session("carol", "728003", "POST", "/v1/messages", {"to": f"#{gid}", "body": "T728 会话发的", "client_msg_id": "t728-3"})
    _, b, _ = call("GET", "/v1/agents", **carol)
    agent = next((x["id"] for x in b["agents"] if x["short_id"] == "728003"), None)
    _, page, _ = call("GET", f"/v1/agents/{agent}/messages", **carol)
    before = by_body(page["messages"], "T728 会话发的").get("receipts")

    imbo("carol", "group", "leave", "t728")
    s, body, _ = call("GET", f"/v1/messages/{m}/receipts", **carol)
    check(728, 6, "退群后取不到", (s, typ(body)) == (404, "/errors/not-found"), f"{s} {body}")

    _, page, _ = call("GET", f"/v1/agents/{agent}/messages", **carol)
    left = by_body(page["messages"], "T728 会话发的")
    check(728, 7, "退群后会话页里发进这个群的消息不带", before == n(0, 2) and left.get("id") and "receipts" not in left,
          f"退群前 {before};退群后 {left.get('receipts')}")


def main():
    run = sys.argv[1]
    want = sys.argv[2:] or ["726", "727", "728"]
    head = os.environ.get("RUN_HEADER")
    root = os.path.dirname(os.path.dirname(HERE))
    for tc in want:
        OUT.clear()
        if head:
            OUT.append(head.replace("<TC>", f"TC-{tc}"))
        globals()[f"tc{tc}"]()
        with open(f"{root}/docs/test-runs/{run.lower()}-tc-{tc}.txt", "w") as f:
            f.write("\n".join(OUT) + "\n")
    subprocess.run(["sh", ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
