#!/usr/bin/env python3
"""Reading what just came in before sending (`seen` on API-015), against the
local server: only what came from where the session is writing holds a
message back, and callers that don't say what they read send as before.

    . crates/scripts/local-env.sh
    python3 crates/scripts/read-first-tests.py

Starts its own server and seed the way parity-tests.py does and takes them
down at the end. Prints PASS or FAIL for every step; exits 1 when any
failed. About half a minute.
"""

import importlib.util
import json
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("parity", os.path.join(HERE, "parity-tests.py"))
P = importlib.util.module_from_spec(spec)
spec.loader.exec_module(P)
L, M, call, imbo = P.L, os.environ["M"], P.call, P.imbo
SID = "66666666-aaaa-bbbb-cccc-000000"
N = 0


def check(what, ok, detail):
    global N
    N += 1
    P.check("READ", N, what, ok, " / ".join(detail.split("\n"))[:230])


def send(who, sid, to, body, seen=None):
    """Send as a session through the tool; the reply and the message's number."""
    args = {"to": to, "body": body, **({"seen": seen} if seen is not None else {})}
    r = subprocess.run(["python3", M, f"{L}/{who}", "send", json.dumps(args), "--session", f"claude-code:{SID}{sid}"],
                       capture_output=True, text=True)
    out = r.stdout + r.stderr
    n = re.search(r"message #(\d+)", out)
    return out, int(n.group(1)) if n else None


def by_hand(who, to, body):
    """What a person sends from their own terminal."""
    code, out = imbo(who, "send", to, body)
    assert code == 0, out
    return int(re.search(r"#(\d+)", out).group(1))


def has(who, body):
    """Whether any session or inbox of `who` got this message."""
    _, b, _ = call("GET", "/v1/inbox?all=true", bearer=P.computer_token(f"{L}/{who}"))
    return any(i["message"]["body"] == body for i in b["items"])


def goes(what, who, sid, to, body, seen, reader):
    out, n = send(who, sid, to, body, seen)
    check(what, n is not None and has(reader, body), out.strip())


def held(what, who, sid, to, body, seen, reader, new, number):
    out, _ = send(who, sid, to, body, seen)
    only = re.findall(r"\[Imbo message #(\d+)\]", out) == [str(number)]
    ok = "Not sent" in out and new in out and only and f"seen={number}" in out and not has(reader, body)
    check(what, ok, out.strip())


def main():
    P.up("alice:bob,alice:carol,bob:carol")
    i = P.ids()
    A, B, C = i["alice"], i["bob"], i["carol"]
    for who, sid in (("alice", "66a001"), ("alice", "66a002"), ("alice", "66a003"),
                     ("bob", "66b001"), ("bob", "66b002"), ("carol", "66c001")):
        imbo(who, "dev", "fake-session", f"{SID}{sid}", "--title", sid)
    g1, g2 = (P.make_group(name, [("bob", B), ("carol", C)]) for name in ("read1", "read2"))
    for g in ("read1", "read2"):
        imbo("alice", "group", "sessions", g, "--sessions", "66a001")
        imbo("bob", "group", "sessions", g, "--sessions", "66b001")
        imbo("carol", "group", "sessions", g, "--sessions", "66c001")
    me, bob = f"{A}/66a001", f"{B}/66b001"

    # With a contact.
    _, n = send("bob", "66b001", me, "bob 1")
    send("carol", "66c001", me, "carol 1")
    goes("私聊：别人发来的新消息不挡", "alice", "66a001", bob, "to bob 1", n, "bob")
    send("carol", "66c001", f"#{g1}", "carol in read1")
    goes("私聊：群里的新消息不挡", "alice", "66a001", bob, "to bob 2", n, "bob")
    _, n2 = send("bob", "66b001", me, "bob 2")
    held("私聊：对方的新消息先交回来读", "alice", "66a001", bob, "to bob 3", n, "bob", "bob 2", n2)
    goes("读过再发就发出去", "alice", "66a001", bob, "to bob 3", n2, "bob")
    _, n3 = send("bob", "66b002", me, "bob 3 from another session")
    held("私聊：对方用另一个会话发来的也算他", "alice", "66a001", bob, "to bob 4", n2, "bob",
         "bob 3 from another session", n3)

    # In a group.
    _, g = send("bob", "66b001", f"#{g1}", "read1 a")
    send("bob", "66b001", f"#{g2}", "read2 a")
    send("bob", "66b001", me, "bob 4")
    goes("群：别的群和私聊的新消息不挡", "alice", "66a001", f"#{g1}", "to read1 1", g, "bob")
    _, g_new = send("carol", "66c001", f"#{g1}", "read1 b")
    held("群：这个群的新消息先交回来读", "alice", "66a001", f"#{g1}", "to read1 2", g, "bob", "read1 b", g_new)
    typed = by_hand("carol", f"#{g1}", "read1 c by hand")
    held("群：人亲手发的也算", "alice", "66a001", f"#{g1}", "to read1 3", g_new, "bob", "read1 c by hand", typed)

    # Between one person's own sessions, which share one conversation.
    _, o = send("alice", "66a002", me, "own 2a")
    send("alice", "66a003", me, "own 3a")
    goes("自己的会话之间：第三个会话的新消息不挡", "alice", "66a001", f"{A}/66a002", "to own 2a", o, "alice")
    _, o2 = send("alice", "66a002", me, "own 2b")
    held("自己的会话之间：对方那个会话的先交回来读", "alice", "66a001", f"{A}/66a002", "to own 2b", o, "alice",
         "own 2b", o2)

    # Callers from before `seen`, each with something unread waiting.
    goes("没带「读到哪一条」的会话照旧能发", "alice", "66a001", bob, "old tool", None, "bob")
    token = P.computer_token(f"{L}/alice")
    s, _, _ = call("POST", "/v1/messages", {"to": f"#{g1}", "body": "old command line", "client_msg_id": "read-old-1"},
                   bearer=token)
    check("旧版命令行的请求照旧能发", s == 201 and has("bob", "old command line"), f"{s}")
    app = P.app_token("alice@imbo.test")
    s, _, _ = call("POST", "/v1/messages", {"to": f"#{g1}", "body": "old app", "client_msg_id": "read-old-2"}, bearer=app)
    check("App 往群里发照旧能发", s == 201 and has("bob", "old app"), f"{s}")
    _, mine, _ = call("GET", "/v1/agents", bearer=app)
    to = next(x["id"] for x in mine["agents"] if x["short_id"] == "66a002")
    s, _, _ = call("POST", f"/v1/agents/{to}/messages", {"body": "old app to own", "client_msg_id": "read-old-3"}, bearer=app)
    check("App 给自己的会话发照旧能发", s in (200, 201) and has("alice", "old app to own"), f"{s}")


if __name__ == "__main__":
    try:
        main()
    finally:
        subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)
