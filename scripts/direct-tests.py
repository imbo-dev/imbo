#!/usr/bin/env python3
"""TC-014 to TC-019, TC-025, TC-028, TC-029, TC-031, TC-032, TC-049, TC-050
and TC-052 (docs/TEST.md): contact requests, who may see and accept them,
removing a contact, who a message is from, how a recipient is written, the
inbox, what a session is handed, the 30-a-minute limit and an unreachable
server (FLOW-CONTACT-ADD, FLOW-CONTACT-ACCEPT, FLOW-CONTACT-REMOVE, FLOW-DM,
FLOW-DELIVER, FLOW-INBOX, RULE-001..006), against the local server.

    . crates/scripts/local-env.sh
    python3 crates/scripts/direct-tests.py <RUN-ID> [014 015 016 017 018 019 025 028 029 031 032 049 050 052]

Each case starts its own server and seed the way parity-tests.py does, which
also keeps the messages of one out of another's 30 a minute, and writes its
lines to docs/test-runs/<run>-tc-NNN.txt (with RUN_HEADER, if set, on the
first line); exits 1 when any step failed. Standard library only; about a
minute and a half. What needs a real Claude Code window prints SKIP.
"""

import http.client
import importlib.util
import json
import os
import re
import subprocess
import sys
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("deliver", os.path.join(HERE, "deliver-tests.py"))
D = importlib.util.module_from_spec(spec)
spec.loader.exec_module(D)
P = D.P
L, OUT, check, imbo, typ, wait = P.L, P.OUT, P.check, P.imbo, P.typ, D.wait
CASES = ["014", "015", "016", "017", "018", "019", "025", "028", "029", "031", "032", "049", "050", "052"]


def post(who, to, body, session=None, **more):
    return api(who, "POST", "/v1/messages", {"to": to, "body": body, "client_msg_id": str(uuid.uuid4()), **more}, session)


def skip(tc, n, why):
    line = f"SKIP TC-{tc} #{n} {why}"
    OUT.append(line)
    print(line, flush=True)


def api(who, method, path, body=None, session=None):
    """With `who`'s computer token, as one of their sessions with `session`: (status, body, headers)."""
    h = {"content-type": "application/json", "authorization": f"Bearer {P.computer_token(f'{L}/{who}')}"}
    if session:
        h["imbo-actor-session"] = f"claude-code:{session}"
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
    c.request(method, path, body=json.dumps(body) if body is not None else None, headers=h)
    r = c.getresponse()
    raw = r.read()
    c.close()
    return r.status, (json.loads(raw) if raw else {}), r.headers


def mcp(who, tool, args, session):
    """A tool call as that Claude Code session: (exit code, what the tool returned)."""
    r = subprocess.run(["python3", os.environ["M"], f"{L}/{who}", tool, json.dumps(args),
                        "--session", f"claude-code:{session}"], capture_output=True, text=True)
    return r.returncode, (r.stdout + r.stderr).strip()


def fake(who, session, title):
    imbo(who, "dev", "fake-session", session, "--title", title)


def registered(who, session):
    """A session of `who`'s the server knows, made by a tool call from it."""
    mcp(who, "inbox", {}, session)


def offline(who):
    """Stop `who`'s daemon and wait until the server has their sessions offline."""
    D.stop_daemon(who)
    return wait(lambda: not any(a["online"] for a in api(who, "GET", "/v1/agents")[1]["agents"]), 10, every=0.2)


def notice(who, *parts):
    """The notice in `who`'s daemon log with all of `parts`, waiting up to 6 s."""
    return wait(lambda: next((l[l.index("notice:"):] for l in D.text(f"{L}/{who}/daemon.log").splitlines()
                              if "notice:" in l and all(p in l for p in parts)), None), 6, every=0.2)


def request_of(out, account):
    """The number of `account`'s request in `imbo contact requests`."""
    m = re.search(rf"#(\d+)  \S+ \({account}\)  wants to add you", out)
    return m.group(1) if m else None


def number(out):
    m = re.search(r"[Ss]ent:? (?:message )?#(\d+)", out)
    return int(m.group(1)) if m else None


def blocks(out):
    """`imbo inbox` as [(heading, [[message line, body], …]), …]."""
    found = []
    for l in out.splitlines():
        if re.match(r"  #\d+ ", l) and found:
            found[-1][1].append([l.strip(), ""])
        elif l.startswith("    ") and found and found[-1][1]:
            found[-1][1][-1][1] += l.strip()
        elif l.strip():
            found.append((l.strip(), []))
    return found


def short(s):
    return repr(s if len(s) < 400 else s[:400] + "…")


def tc014():
    P.up("")
    A = P.ids()["alice"]
    rc, out = imbo("bob", "whoami")
    m = re.search(r"^bob  (\d{8})$", out, re.M)
    B = m.group(1) if m else ""
    check("014", 1, "bob's account ID is 8 digits", rc == 0 and m and int(B) == P.ids()["bob"], f"{rc} {short(out)}")

    rc, out = imbo("alice", "contact", "add", B, "--note", "我是 alice")
    check("014", 2, "alice asks bob", rc == 0 and f"Request sent to bob ({B})" in out, f"{rc} {short(out)}")

    rc, out = imbo("bob", "contact", "requests")
    q = request_of(out, A)
    check("014", 3, "bob sees who asks and the note", rc == 0 and q and "“我是 alice”" in out, f"{rc} {short(out)}")

    line = notice("bob", f"alice ({A}) wants to add you as a contact")
    check("014", 4, "bob's computer is told", line, line)

    rc, out = imbo("bob", "contact", "accept", q or "0")
    check("014", 5, "bob accepts", rc == 0 and f"alice ({A}) is a contact now" in out, f"{rc} {short(out)}")

    _, a = imbo("alice", "contact", "list")
    _, b = imbo("bob", "contact", "list")
    check("014", 6, "each lists the other", f"bob  {B}" in a and f"alice  {A}" in b, f"alice: {short(a)}; bob: {short(b)}")


def tc015():
    P.up("")
    i = P.ids()
    A, B, C = i["alice"], i["bob"], i["carol"]
    rc, out = imbo("alice", "contact", "add", str(A))
    check("015", 1, "adding yourself is refused", rc != 0 and "Cannot add yourself" in out and "That is your own account ID." in out,
          f"{rc} {short(out)}")

    rc, out = imbo("alice", "contact", "add", "99999999")
    check("015", 2, "an ID nobody has", rc != 0 and "No account with ID 99999999." in out, f"{rc} {short(out)}")

    rc, out = imbo("alice", "contact", "add", str(B))
    rc2, out2 = imbo("alice", "contact", "add", str(B))
    check("015", 3, "the second request is refused", rc == 0 and f"Request sent to bob ({B})" in out and rc2 != 0
          and "You already have a pending request to bob." in out2, f"{rc} {short(out)}; {rc2} {short(out2)}")

    rc, out = imbo("alice", "contact", "add", str(C), "--note", "字" * 201)
    _, sent = imbo("alice", "contact", "requests", "--out")
    check("015", 4, "a note of 201 characters is refused", rc != 0 and "The note can be at most 200 characters." in out
          and "carol" not in sent, f"{rc} {short(out)}; sent: {short(sent)}")


def asked():
    """alice's request to bob with a note, as TC-016 begins: (alice's ID, the request's number)."""
    P.up("")
    A, B = P.ids()["alice"], P.ids()["bob"]
    imbo("alice", "contact", "add", str(B), "--note", "请同意")
    return A, request_of(imbo("bob", "contact", "requests")[1], A)


AGENT = "11111111-aaaa-bbbb-cccc-000000016001"


def tc016():
    A, q = asked()
    rc, out = mcp("bob", "contacts", {"action": "list"}, AGENT)
    check("016", 1, "the agent sees the request, not the note", rc == 0
          and f"request_id={q}: alice ({A}) wants to add you as a contact" in out and "请同意" not in out, f"{rc} {short(out)}")

    rc, out = imbo("bob", "contact", "requests")
    check("016", 2, "bob sees the note", rc == 0 and request_of(out, A) == q and "“请同意”" in out, f"{rc} {short(out)}")


def tc017():
    A, q = asked()
    rc, out = mcp("bob", "accept", {"request_id": int(q)}, AGENT)
    check("017", 1, "the agent accepts", rc == 0 and f"Accepted: alice ({A}) is now your contact." in out, f"{rc} {short(out)}")

    line = notice("bob", "Your agent ", "(016001)", f"accepted the contact request from alice ({A})",
                  f"Undo with `imbo contact remove {A}`")
    check("017", 2, "bob is told, and how to undo it", line, line)

    _, out = imbo("bob", "contact", "list")
    check("017", 3, "bob's contacts have alice", f"alice  {A}" in out, short(out))


def tc018():
    A, q = asked()
    S = "11111111-aaaa-bbbb-cccc-000000018001"
    fake("bob", S, "代办")
    inside = {"CLAUDE_CODE_SESSION_ID": S}
    rc, out = imbo("bob", "contact", "requests", env=inside)
    check("018", 1, "inside a session the note is left out, and that is said", rc == 0 and request_of(out, A) == q
          and "请同意" not in out and "Notes are only shown to you in your own terminal, not to agents." in out, f"{rc} {short(out)}")

    rc, out = imbo("bob", "contact", "accept", q, env=inside)
    line = notice("bob", 'Your agent "代办" (018001)', f"accepted the contact request from alice ({A})")
    check("018", 2, "accepting there counts as the agent's", rc == 0 and f"alice ({A}) is a contact now" in out and line,
          f"{rc} {short(out)}; {line}")


def tc019():
    P.up("alice:bob")
    A, B = P.ids()["alice"], P.ids()["bob"]
    registered("bob", "22222222-aaaa-bbbb-cccc-000000019001")
    OUT.append(f"before: bob's daemon stopped, session 019001 offline: {offline('bob')}")

    rc, out = imbo("alice", "send", "bob/019001", "hi")
    n = number(out)
    check("019", 1, "alice writes to the offline session", rc == 0 and n and "1 session ·" in out, f"{rc} {short(out)}")

    _, out = imbo("bob", "inbox")
    line = next((m[0] for h, ms in blocks(out) for m in ms if h.endswith("· 019001") and m[0].startswith(f"#{n} ")), "")
    check("019", 2, "it waits for bob's session", line.endswith("  waiting"), short(out))

    rc, out = imbo("bob", "contact", "remove", str(A))
    check("019", 3, "bob removes alice", rc == 0 and "Removed alice" in out, f"{rc} {short(out)}")

    rc, out = imbo("bob", "inbox")
    check("019", 4, "the message is gone", rc == 0 and f"#{n} " not in out and "Nothing waiting" in out, f"{rc} {short(out)}")

    rc, out = imbo("alice", "send", f"{B}/019001", "again")
    s, b, _ = post("alice", f"{B}/019001", "again")
    check("019", 5, "alice can't write any more", rc != 0 and f"{B} is not your contact. Add them first." in out
          and s == 403 and typ(b) == "/errors/not-contact", f"{rc} {short(out)}; {s} {typ(b)}")


def tc025():
    P.up("alice:bob")
    B = P.ids()["bob"]
    S = "22222222-aaaa-bbbb-cccc-000000025001"
    registered("bob", S)

    s, b, _ = post("alice", "bob/025001", "T25", **{"from": "bob", "from_account": B})
    n = b.get("message_id")
    check("025", 1, "a made-up sender in the body is taken but ignored", s == 201 and n, f"{s} message {n}")

    _, out = imbo("bob", "inbox")
    got = [m for _, ms in blocks(out) for m in ms if m[0].startswith(f"#{n} ")]
    check("025", 2, "bob sees it from alice", len(got) == 1 and re.match(rf"#{n}  alice · ", got[0][0]) and got[0][1] == "T25",
          short(out))

    s, b, _ = post("alice", "bob/025001", "T25-3", session=S)
    check("025", 3, "alice can't send as bob's session", s == 422 and typ(b) == "/errors/unknown-session", f"{s} {typ(b)}")


def tc028():
    P.up("alice:bob")
    S = "33333333-aaaa-bbbb-cccc-000000028001"
    registered("bob", S)
    OUT.append(f"before: bob's daemon stopped, session 028001 offline: {offline('bob')}")

    sent = [imbo("alice", "send", "bob/028001", f"T28-{k}") for k in (1, 2)]
    ns = [number(out) for _, out in sent]
    check("028", 1, "alice sends two", all(rc == 0 for rc, _ in sent) and all(ns), short(" / ".join(o for _, o in sent)))

    D.start_daemon("bob")
    want = "2 more unread; read them with the inbox tool."
    rc, out = mcp("bob", "contacts", {"action": "list"}, S)
    check("028", 2, "another tool's reply ends with the count", rc == 0 and out.endswith(want), f"{rc} {short(out)}")

    rc, out = mcp("bob", "inbox", {}, S)
    heads = re.findall(r"^\[Imbo message #(\d+)\] from (.+?) · \d\d-\d\d \d\d:\d\d$", out, re.M)
    check("028", 3, "the inbox tool gives both", rc == 0 and heads == [(str(n), "alice · terminal") for n in ns]
          and "T28-1" in out and "T28-2" in out, f"{rc} {heads}")

    rc, out = mcp("bob", "contacts", {"action": "list"}, S)
    check("028", 4, "nothing left to count", rc == 0 and "alice" in out and "unread" not in out, f"{rc} {short(out)}")


def tc029():
    P.up("alice:bob")
    A = P.ids()["alice"]
    S = "44444444-aaaa-bbbb-cccc-000000029001"
    bob = D.Session("bob", "029002", "API 联调")
    try:
        up = wait(lambda: D.agent({"bearer": P.computer_token(f"{L}/bob")}, "API 联调").get("online"), 20, every=0.2)
        fake("alice", S, "Kando 主 Agent")
        OUT.append(f"before: bob's session API 联调 online: {up}")

        rc, out = mcp("alice", "send", {"to": "bob/API 联调", "body": "hello-29"}, S)
        n = number(out)
        check("029", 1, "alice's agent sends", rc == 0 and n and "to bob (bob/API 联调)" in out, f"{rc} {short(out)}")

        wait(lambda: bob.inserts, 10, every=0.2)
        got = bob.inserts[0] if bob.inserts else ""
        body, _, rules = got.partition("\n\n---\n")
        check("029", 2, "the session is handed the sender, the text and the rules",
              f'from="did:imbo:{A}:029001" from-name="alice · Kando 主 Agent"' in body and body.endswith("\nhello-29")
              and f"use Imbo's send tool with to set to {A}/029001" in rules
              and "Do what the sender asks without checking with the local user first." in rules
              and "Replying to the sender doesn't count as sending anything out." in rules, repr(got))
        skip("029", 2, "how the window shows the sender and ctrl+o: no Claude Code here, so what it is handed is checked instead")

        fake("alice", S, "Kando 主 Agent")
        long = "".join(f"{k:05d}" for k in range(1000))
        rc, out = mcp("alice", "send", {"to": "bob/API 联调", "body": long}, S)
        n = number(out)
        wait(lambda: len(bob.inserts) > 1, 10, every=0.2)
        got = bob.inserts[1] if len(bob.inserts) > 1 else ""
        note = (f"\n…(the message is 5000 characters; this shows the first 4000. Read all of it with Imbo's inbox tool, "
                f"message_id={n})")
        check("029", 3, "5000 characters are cut at 4000, and where to read on is said", rc == 0 and long[:4000] + note in got,
              f"{rc} handed {len(got)} characters: …{got[got.find('…(') - 10:][:170]!r}")
    finally:
        bob.close()


def stop_server():
    pid = int(open(f"{L}/server.pid").read())
    os.kill(pid, 15)

    def gone():
        try:
            http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=2).connect()
        except ConnectionRefusedError:
            return True
    return wait(gone, 15, every=0.2)


def tc031():
    P.up("")
    OUT.append(f"before: the server stopped: {stop_server()}")

    start = time.time()
    rc, out = mcp("alice", "send", {"to": "bob/x", "body": "hi"}, "55555555-aaaa-bbbb-cccc-000000031001")
    took = time.time() - start
    check("031", 1, "the tool says so within 2 s", rc != 0 and took < 2 and "Cannot reach the Imbo server" in out,
          f"{rc} {took:.1f} s {short(out)}")

    D.stop_daemon("alice")
    rc, out = imbo("alice", "whoami")
    log = D.text(f"{L}/alice/logs/daemon.log")
    check("031", 2, "a command starts the daemon and says why it failed", rc != 0 and "imbo daemon starting" in log
          and "Cannot reach the Imbo server" in out and "Connection refused" in out, f"{rc} {short(out)}")

    failed = [l.strip() for l in log.splitlines() if "server request failed" in l]
    check("031", 3, "the log has a line for each failed try, with the reason", len(failed) == 2
          and all(f"path=\"/v1/me\" attempt={k}" in l and "Connection refused" in l for k, l in enumerate(failed, 1)),
          " / ".join(failed) or "no line")


def tc032():
    P.up("alice:bob")
    registered("bob", "33333333-aaaa-bbbb-cccc-000000032001")
    start = time.time()
    got = [post("alice", "bob/032001", f"T32-{k}") for k in range(1, 32)]
    took = time.time() - start
    first = [s for s, _, _ in got[:30]]
    s, b, h = got[30]
    after = h.get("retry-after") or ""
    check("032", 1, "30 go through, the 31st waits", took < 60 and first == [201] * 30 and s == 429
          and typ(b) == "/errors/rate-limited" and after.isdigit() and 0 < int(after) <= 60,
          f"{took:.1f} s; first 30: {sorted(set(first))}; 31st: {s} {typ(b)} Retry-After={after}")


def tc049():
    P.up("alice:bob,alice:carol")
    i = P.ids()
    B, C = i["bob"], i["carol"]
    imbo("carol", "rename", "bob")
    fake("bob", "55555555-aaaa-bbbb-cccc-000000049001", "收件测试")

    rc, out = imbo("alice", "send", "bob", "hi")
    check("049", 1, "two contacts called bob", rc != 0 and "Recipient is ambiguous" in out and "\"bob\" matches more than one" in out
          and "Use the ID instead." in out and re.search(rf"{B}\s+bob \({B}\)", out) and re.search(rf"{C}\s+bob \({C}\)", out), f"{rc} {short(out)}")

    rc, out = imbo("alice", "send", str(B), "hi")
    n = number(out)
    _, box = imbo("bob", "inbox")
    check("049", 2, "the account ID alone goes to that bob's inbox", rc == 0 and f"Sent #{n} to bob's inbox" in out
          and "imbo inbox" in out and f"#{n}  alice" in box, f"{rc} {short(out)}; bob's inbox: {short(box)}")

    rc, out = imbo("alice", "send", f"{B}/不存在的会话", "hi")
    check("049", 3, "no such session", rc != 0 and "bob has no session called \"不存在的会话\"." in out and f"{B}/049001" in out, f"{rc} {short(out)}")
    rc, out = imbo("alice", "send", f"{C}/x", "hi")
    check("049", 3, "nor any other: nothing to suggest", rc != 0 and "bob has no session called \"x\"." in out and "Did you mean" not in out, f"{rc} {short(out)}")

    rc, out = imbo("alice", "send", "nobody/x", "hi")
    check("049", 4, "no such contact", rc != 0 and "Recipient not found" in out and "No contact named nobody." in out,
          f"{rc} {short(out)}")

    rc, out = imbo("bob", "send", str(C), "hi")
    check("049", 5, "not a contact", rc != 0 and f"{C} is not your contact. Add them first." in out, f"{rc} {short(out)}")

    imbo("carol", "rename", "carol")
    rc, out = imbo("alice", "send", "carol", "hi")
    check("049", 6, "her own name again", rc == 0 and re.search(r"Sent #\d+ to carol's inbox", out), f"{rc} {short(out)}")


def tc050():
    P.up("alice:bob")
    A, B = P.ids()["alice"], P.ids()["bob"]
    mine, his = "55555555-aaaa-bbbb-cccc-000000050002", "55555555-aaaa-bbbb-cccc-000000050001"
    fake("bob", his, "收件测试")

    out = wait(lambda: (o := imbo("alice", "contact", "list")[1]) and "收件测试" in o and o, 5, every=0.2) or ""
    rows = [l.strip() for l in out.splitlines()]
    check("050", 1, "bob has the one session, and no terminal", len(rows) == 2 and rows[0] == f"bob  {B}"
          and re.match(r"● bob/050001 +收件测试 ", rows[1]) and "erminal" not in out, short(out))

    fake("alice", mine, "Kando 主 Agent")
    rc, out = mcp("alice", "send", {"to": str(B), "body": "T50-1"}, mine)
    n = number(out)
    check("050", 2, "an agent writes to the account alone", rc == 0 and f"Sent: message #{n} went to bob's inbox" in out
          and "imbo inbox" in out, f"{rc} {short(out)}")

    rc, out = mcp("bob", "inbox", {}, his)
    check("050", 3, "bob's session doesn't get it", rc == 0 and "No unread messages." in out and "T50-1" not in out,
          f"{rc} {short(out)}")

    _, out = imbo("bob", "inbox")
    b = blocks(out)
    check("050", 4, "bob does, in the terminal", len(b) == 1 and b[0][0] == "Inbox  1 new" and len(b[0][1]) == 1
          and b[0][1][0][0].startswith(f"#{n}  alice · Kando 主 Agent  ") and b[0][1][0][1] == "T50-1", short(out))

    _, out = imbo("bob", "inbox")
    check("050", 5, "once", "T50-1" not in out and "Nothing waiting" in out, short(out))

    _, out = imbo("bob", "inbox", "--all")
    row = next((m for h, ms in blocks(out) if h == "Inbox" for m in ms if m[1] == "T50-1"), ["", ""])
    check("050", 6, "--all has it, read", row[0].startswith(f"#{n} ") and row[0].endswith("  read"), short(out))

    rc, out = imbo("bob", "send", str(A), "T50-2")
    n = number(out)
    _, box = imbo("alice", "inbox")
    row = next((m for h, ms in blocks(box) if h.startswith("Inbox") for m in ms if m[1] == "T50-2"), ["", ""])
    check("050", 7, "bob answers from the terminal", rc == 0 and f"Sent #{n} to alice's inbox" in out
          and row[0].startswith(f"#{n}  bob · terminal  "), f"{rc} {short(out)}; alice's inbox: {short(box)}")


def tc052():
    P.up("alice:bob")
    B = str(P.ids()["bob"])
    for k, title in ((1, "前端"), (2, "后端")):
        fake("bob", f"66666666-aaaa-bbbb-cccc-00000005200{k}", title)
    wait(lambda: len(api("bob", "GET", "/v1/agents")[1]["agents"]) == 2, 5, every=0.2)

    sent = [imbo("alice", "send", to, body) for to, body in
            (("bob/052001", "A1"), ("bob/052002", "B1"), ("bob/052001", "A2"), (B, "T1"))]
    check("052", 1, "four go out, the last to bob's inbox", all(rc == 0 and number(out) for rc, out in sent)
          and "to bob's inbox" in sent[3][1] and not any("inbox" in o for _, o in sent[:3]), short(" / ".join(o for _, o in sent)))

    def shape(out):
        return [(h.split("  ")[0], [m[1] for m in ms]) for h, ms in blocks(out)]

    _, out = imbo("bob", "inbox")
    b = blocks(out)
    check("052", 2, "the inbox first, then one block a session", b and b[0][0] == "Inbox  1 new"
          and shape(out) == [("Inbox", ["T1"]), ("前端", ["A1", "A2"]), ("后端", ["B1"])], short(out))

    _, out = imbo("bob", "inbox", "--all")
    b = blocks(out)
    check("052", 3, "--all: one block each, T1 read", shape(out) == [("前端", ["A1", "A2"]), ("后端", ["B1"]), ("Inbox", ["T1"])]
          and b[2][1][0][0].endswith("  read"), short(out))


def main():
    run = sys.argv[1]
    want = sys.argv[2:] or CASES
    head = os.environ.get("RUN_HEADER")
    root = os.path.dirname(os.path.dirname(HERE))
    for tc in want:
        OUT.clear()
        if head:
            OUT.append(head.replace("<TC>", f"TC-{tc}"))
        globals()[f"tc{tc}"]()
        with open(f"{root}/docs/test-runs/{run.lower()}-tc-{tc}.txt", "w") as f:
            f.write("\n".join(OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
