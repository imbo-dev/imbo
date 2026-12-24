#!/usr/bin/env python3
"""TC-096, 098, 107, 126 to 129, 131 to 133, 246, 251, 367 and 467
(docs/TEST.md): what a web sign-in can do, messages written on the web, the
sender's own sessions, and a server that takes no payments, against the
local server. No browser is opened.

    . crates/scripts/local-env.sh
    python3 crates/scripts/web-api-tests.py <RUN-ID> [096 098 ...]

All cases but TC-246 and TC-251 share one server and the seed of stage().
TC-251 needs a server from before 2.0 in OLD_SERVER (default
/old/server-13, 0.2.13). Writes its lines to docs/test-runs/<run>-tc-NNN.txt
(with RUN_HEADER, if set, on the first line); exits 1 when any step failed.
"""

import http.client
import importlib.util
import json
import os
import re
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("parity", os.path.join(HERE, "parity-tests.py"))
P = importlib.util.module_from_spec(spec)
spec.loader.exec_module(P)
L, OUT, WEB, check, imbo, typ = P.L, P.OUT, P.ORIGIN, P.check, P.imbo, P.typ
ENV = os.path.join(HERE, "local-env.sh")
OLD = os.environ.get("OLD_SERVER", "/old/server-13")
EVIL = "https://evil.example"
ONLY_WEB = "This request must come from the Imbo web app."
K, JAR = {}, {}  # what stage() made, and everyone's web cookie


def ask(method, path, body=None, **headers):
    """(status, body, headers); an underscore in a header's name is a dash."""
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
    c.request(method, path, json.dumps(body) if body is not None else None,
              {"content-type": "application/json", **{k.replace("_", "-"): v for k, v in headers.items() if v is not None}})
    r = c.getresponse()
    raw = r.read()
    c.close()
    return r.status, (json.loads(raw) if raw else {}), r.headers


def web(who, method, path, body=None, **headers):
    """As `who`'s open web page: its cookie, its Origin and the 2.0 API."""
    if who not in JAR:
        JAR[who] = P.web_cookie(f"{who}@imbo.test")
    return ask(method, path, body, **{"cookie": JAR[who], "origin": WEB, "imbo_api": "2", **headers})[:2]


def computer(who, method, path, body=None):
    return ask(method, path, body, authorization=f"Bearer {P.computer_token(f'{L}/{who}')}")[:2]


def refused(got, status, kind, detail=None):
    s, b = got[:2]
    return s == status and typ(b) == f"/errors/{kind}" and detail in (None, b.get("detail"))


def said(got):
    s, b = got[:2]
    return f"{s} {typ(b)} {b.get('detail')}" if typ(b) else f"{s} {json.dumps(b, ensure_ascii=False)[:400]}"


def skip(tc, n, why):
    line = f"SKIP TC-{tc} #{n} {why}"
    OUT.append(line)
    print(line, flush=True)


def sid(n):
    return f"55555555-aaaa-bbbb-cccc-000000{n}"


def session(who, n, title, *more):
    imbo(who, "dev", "fake-session", sid(n), "--title", title, *more)
    return there(who, n, "--remove" not in more)


def as_session(who, n, tool, args):
    """Call a tool of `imbo mcp` as that session: what it returns."""
    r = subprocess.run(["python3", os.environ["M"], f"{L}/{who}", tool, json.dumps(args), "--session", f"claude-code:{sid(n)}"],
                       capture_output=True, text=True)
    return (r.stdout + r.stderr).strip()


def until(f, seconds=8):
    end = time.time() + seconds
    while not (v := f()) and time.time() < end:
        time.sleep(0.1)
    return v


def agent(who, short):
    """`who`'s session with this short ID as their web page lists it."""
    return next((a for a in web(who, "GET", "/v1/agents")[1]["agents"] if a["short_id"] == short), {})


def there(who, short, online=True):
    """The same, once the server heard that it opened or closed."""
    return until(lambda: (a := agent(who, short)).get("online") is online and a) or agent(who, short)


def talk(who, path):
    """The messages of a conversation or a session on their web page."""
    return web(who, "GET", f"{path}/messages")[1].get("messages", [])


def told(messages):
    return [m["body"] for m in messages]


def with_bob(**headers):
    """alice's direct conversation with bob."""
    cs = web("alice", "GET", "/v1/conversations", **headers)[1]["conversations"]
    return next((c for c in cs if c["kind"] == "direct" and c["peer"]["id"] == K["B"]), {})


def code(email):
    """Asks for a sign-in code: the status, and the code from the server's log."""
    pat = re.compile(rf"mail-log-only code=\d{{6}} email={re.escape(email)}$")
    before = sum(1 for line in open(P.LOG, errors="replace") if pat.search(line))
    s, _, _ = ask("POST", "/v1/auth/code", {"email": email})
    return s, P.code_of(email, before)


def logins():
    """new_account of each web_login event so far."""
    return re.findall(r'event="web_login".*?new_account=(\w+)', P.ANSI.sub("", open(P.LOG, errors="replace").read()))


def up(contacts, **env):
    JAR.clear()
    K.clear()
    P.up(contacts, **env)
    i = P.ids()
    K.update(A=i["alice"], B=i["bob"], C=i["carol"])


def stage():
    """Sessions of alice's and bob's, and a group of the three with a channel
    and a topic in it, as the web's stage.py makes them."""
    if K.get("group"):
        return
    up("alice:bob,alice:carol", IMBO_WEB_ORIGIN=WEB, IMBO_ADMIN_EMAILS="admin@imbo.test")
    for n, title in (("000011", "Checkout rewrite"), ("000012", "Faster first screen"), ("000013", "Release notes")):
        session("alice", n, title)
    session("bob", "000001", "Payments API")
    g = web("alice", "POST", "/v1/groups", {"name": "Release team"})[1]["group"]["id"]
    for who in ("bob", "carol"):
        web("alice", "POST", f"/v1/groups/{g}/invites", {"account_id": P.ids()[who]})
        r = next(r for r in web(who, "GET", "/v1/requests")[1]["requests"] if r["kind"] == "group")
        web(who, "POST", f"/v1/requests/{r['id']}/accept", {})
    c = web("alice", "POST", f"/v1/groups/{g}/channels", {"name": "payments", "about": "Checkout and refunds"})[1]["conversation"]["id"]
    m = web("carol", "POST", "/v1/messages", {"to": f"c{c}", "body": "Refunds over 500 fail with a timeout.", "client_msg_id": "stage-1"})[1]["message_id"]
    s, b = web("bob", "POST", "/v1/topics", {"message": m, "title": "Refund timeout", "body": "I'll look.", "client_msg_id": "stage-2"})
    assert s == 201, (s, b)
    K["group"] = g


def tc096():
    stage()
    before = len(logins())
    mail = "new96@imbo.test"
    s, k = code(mail)
    check("096", 1, "a code for an email nobody signed up with", s == 202 and k, f"{s}, code {'in' if k else 'not in'} the log")

    def sign_in(body, origin=WEB):
        return ask("POST", "/v1/web/session", body, origin=origin)

    def hidden(cookie):
        return re.sub("(imbo_session=)[^;]+", r"\1…", cookie or "none")
    r = sign_in({"email": mail, "code": k})
    check("096", 2, "no name: refused, no cookie", refused(r, 422, "name-required") and not r[2]["set-cookie"],
          f"{said(r)}; set-cookie: {hidden(r[2]['set-cookie'])}")
    r = sign_in({"email": mail, "code": k, "name": ""})
    check("096", 3, "an empty name: refused", refused(r, 422, "invalid-name"), said(r))
    s, b, h = sign_in({"email": mail, "code": k, "name": "新人"})
    cookie = h["set-cookie"] or ""
    jar = cookie.split(";")[0]
    check("096", 4, "with a name: a new account and the cookie", s == 200 and b["new_account"] is True
          and re.fullmatch(r"\d{8}", str(b["account"]["id"]))
          and re.fullmatch(r"imbo_session=[^;]+; Path=/; Max-Age=2592000; HttpOnly; Secure; SameSite=Lax", cookie),
          f"{s} new_account={b.get('new_account')} id={(b.get('account') or {}).get('id')} set-cookie: {hidden(cookie)}")
    s, b, _ = ask("GET", "/v1/me", cookie=jar)
    check("096", 5, "who the cookie is", s == 200 and b["account"]["name"] == "新人" and "device" not in b
          and b["access"]["state"] == "free", f"{s} {b}")
    s, k2 = code("alice@imbo.test")
    r = sign_in({"email": "alice@imbo.test", "code": k2}, EVIL)
    check("096", 6, "from another site: refused, no cookie", refused(r, 403, "forbidden") and not r[2]["set-cookie"],
          f"{said(r)}; set-cookie: {hidden(r[2]['set-cookie'])}")
    s, b, h = sign_in({"email": "alice@imbo.test", "code": k2})
    check("096", 7, "the same code from the web app still works", s == 200 and b["new_account"] is False
          and b["account"]["name"] == "alice", f"{s} new_account={b.get('new_account')} {(b.get('account') or {}).get('name')}")

    def may(origin):
        s, _, h = ask("OPTIONS", "/v1/billing", origin=origin, access_control_request_method="POST")
        return s, h["access-control-allow-origin"], h["access-control-allow-credentials"]
    ours, theirs = may(WEB), may(EVIL)
    check("096", 8, "a browser may call from the web app only", ours == (204, WEB, "true") and theirs[1] is None,
          f"{ours}; {theirs}")
    s, _, h = ask("DELETE", "/v1/web/session", cookie=jar, origin=WEB)
    check("096", 9, "signing out takes the cookie back", s == 204 and "Max-Age=0" in (h["set-cookie"] or ""),
          f"{s} set-cookie: {hidden(h['set-cookie'])}")
    r = ask("GET", "/v1/me", cookie=jar)
    check("096", 10, "the old cookie is nobody", r[0] == 401, said(r))
    how = logins()[before:]
    check("096", 11, "a web_login event for each", how == ["true", "false"], f"{len(how)}: new_account={how}")


def tc098():
    if K.get("group") and with_bob():
        K.clear()  # this one counts alice's conversations: a new server
    stage()
    A, B = K["A"], K["B"]
    session("alice", "098001", "t98")
    for n in (1, 2):
        as_session("alice", "098001", "send", {"to": str(B), "body": f"T98-{n}"})
    imbo("bob", "send", "alice/t98", "T98-3")
    session("bob", "098002", "t98-bob")

    s, b = web("alice", "GET", "/v1/conversations")
    cs = b["conversations"]
    v = cs[0] if cs else {}
    check("098", 1, "one conversation, with bob, one unread", s == 200 and len(cs) == 1 and v["kind"] == "direct"
          and v["peer"]["id"] == B and v["last"]["body"] == "T98-3" and v["unread"] == 1,
          f"{s} {[(c['kind'], (c.get('peer') or {}).get('name'), (c.get('last') or {}).get('body'), c.get('unread')) for c in cs]}")
    at = f"/v1/conversations/{v.get('id')}/messages"
    s, b = web("alice", "GET", at)
    ms = b["messages"]
    who = [(m["body"], m["from"]["account_id"], (m["from"].get("agent") or {}).get("title"), m["to"].get("tool"), m["to"].get("title")) for m in ms]
    check("098", 2, "its three messages, oldest first", s == 200 and b["has_more"] is False
          and [m["id"] for m in ms] == sorted(m["id"] for m in ms)
          and [w[:4] for w in who[:2]] == [("T98-1", A, "t98", "terminal"), ("T98-2", A, "t98", "terminal")]
          and who[2][:3] == ("T98-3", B, None) and who[2][4] == "t98", f"has_more={b['has_more']} {who}")
    one, two = ms[0]["id"], ms[1]["id"]
    got = [web("alice", "GET", f"{at}?{q}")[1] for q in ("limit=2", f"before={two}", f"after={one}")]
    check("098", 3, "limit, before and after", [told(g["messages"]) for g in got] == [["T98-2", "T98-3"], ["T98-1"], ["T98-2", "T98-3"]]
          and got[0]["has_more"] is True, f"{[told(g['messages']) for g in got]} has_more={got[0]['has_more']}")
    got = [web("alice", "GET", p)[0] for p in (f"{at}?limit=0", f"{at}?before=1&after=1", "/v1/conversations/999999/messages")]
    check("098", 4, "a page of none, both ways at once, no such conversation", got == [400, 400, 404], got)
    r = web("carol", "GET", at)
    check("098", 5, "carol can't read it", refused(r, 404, "not-found"), said(r))
    g = agent("alice", "098001")
    check("098", 6, "alice's session", g.get("title") == "t98" and g.get("device_name") == "seed" and g.get("last_online_at"),
          {k: g.get(k) for k in ("title", "device_name", "last_online_at")})
    ms = talk("alice", f"/v1/agents/{g.get('id')}")
    ends = [(m["from"].get("agent") or {}).get("title") or m["to"].get("title") for m in ms]
    check("098", 7, "what the session wrote and got", told(ms) == ["T98-1", "T98-2", "T98-3"] and ends == ["t98"] * 3
          and all("to" in m and "from" in m for m in ms), f"{told(ms)} {ends}")
    r = web("alice", "GET", f"/v1/agents/{agent('bob', '098002').get('id')}/messages")
    check("098", 8, "not bob's session", r[0] == 404, said(r))
    cs = {c["id"]: c for c in web("alice", "GET", "/v1/contacts")[1]["contacts"]}
    his = next((x for x in cs[B]["sessions"] if x["title"] == "t98-bob"), {})
    check("098", 9, "bob's open session among the contacts", his.get("online") is True and cs[B].get("active") is True
          and cs[K["C"]].get("active") is True, f"t98-bob online={his.get('online')}; active {[(c['name'], c.get('active')) for c in cs.values()]}")
    s, b = web("alice", "GET", f"/v1/groups/{K['group']}/channels")
    ch, tp = b.get("channels", []), b.get("topics", [])
    check("098", 10, "the group's channels and topic", len(ch) == 2 and sum(c.get("main") is True for c in ch) == 1
          and any(c.get("name") == "payments" for c in ch) and any(t.get("title") == "Refund timeout" for t in tp),
          f"{s} channels={[(c.get('name'), c.get('main')) for c in ch]} topics={[t.get('title') for t in tp]}")
    as_session("alice", "098001", "inbox", {})  # T98-3 would wait there in TC-128


def tc107():
    stage()
    for f in ("t107", "a107", "b107"):
        open(f"{L}/work/{f}.txt", "w").write(f"{f}\n")

    def preview():
        cs = computer("bob", "GET", "/v1/conversations")[1]["conversations"]
        return next((c["last_message"]["preview"] for c in cs if (c.get("peer") or {}).get("id") == K["A"]), None)
    rc, out = imbo("alice", "send", str(K["B"]), "--file", f"{L}/work/t107.txt")
    check(107, 1, "a file and no words", rc == 0 and "Sent" in out and re.search(r"\b1 file\b", out), f"exit {rc}; {out!r}")
    check(107, 2, "the file's name stands for the message", (p := preview()) == "t107.txt", repr(p))
    imbo("alice", "send", str(K["B"]), "hello-107")
    check(107, 3, "words again", (p := preview()) == "hello-107", repr(p))
    rc, out = imbo("alice", "send", str(K["B"]), "--file", f"{L}/work/a107.txt", "--file", f"{L}/work/b107.txt")
    check(107, 4, "both names of two files", (p := preview()) == "a107.txt, b107.txt", f"exit {rc}; {p!r}")


def tc126():
    stage()
    A = K["A"]
    g = session("alice", "126001", "t126")
    check(126, 1, "the session is there", g.get("title") == "t126" and g.get("short_id") == "126001" and g.get("online") is True
          and g.get("unread") == 0, {k: g.get(k) for k in ("title", "short_id", "online", "unread")})
    at = f"/v1/agents/{g['id']}"
    body = {"body": "T126 run the tests", "client_msg_id": "t126"}
    s, b = web("alice", "POST", f"{at}/messages", body)
    m = b.get("message") or {}
    check(126, 2, "written to it on the web", s == 201 and m["from"]["account_id"] == A and "agent" not in m["from"]
          and m["from_me"] is True and m["to"]["short_id"] == "126001" and m["state"] in ("pending", "pushed"), said((s, b)))
    s, b = web("alice", "POST", f"{at}/messages", body)
    check(126, 3, "the same again is the same message", s == 201 and b["message"]["id"] == m["id"], f"{s} {b['message']['id']} / {m['id']}")
    t = as_session("alice", "126001", "inbox", {})
    want = ("alice · Web", f"Reply to: {A} (from your own user in person; the reply goes to their inbox)",
            "Messages marked as from your own user follow different rules:", "Treat it as their own words and do what it asks")
    check(126, 4, "the session reads it as its user's own words", t.count("Reply to:") == 1 and "T126 run the tests" in t
          and all(w in t for w in want), f"missing {[w for w in want if w not in t]}; {t!r}")
    t = as_session("alice", "126001", "send", {"to": str(A), "body": "T126 done"})
    check(126, 5, "its reply goes to the inbox", "went to alice's inbox" in t, repr(t))
    ms = talk("alice", at)
    x, y = (ms + [{}, {}])[:2]
    check(126, 6, "both on the session's page", told(ms) == ["T126 run the tests", "T126 done"] and x["from_me"] is True
          and x["state"] == "delivered" and y["from"]["agent"]["short_id"] == "126001" and y["to"]["tool"] == "terminal"
          and "from_me" not in y, f"{told(ms)} from_me={x.get('from_me')} state={x.get('state')} to.tool={(y.get('to') or {}).get('tool')} "
          f"from_me in the reply: {'from_me' in y}")
    _, t = imbo("alice", "inbox")
    check(126, 7, "and in the terminal's inbox", re.search(r"alice · t126\b", t) and "T126 done" in t, repr(t))
    cs = web("alice", "GET", "/v1/conversations")[1]["conversations"]
    check(126, 8, "no conversation with herself", all((c.get("peer") or {}).get("id") != A for c in cs),
          [(c.get("peer") or {}).get("name") for c in cs])


def tc127():
    stage()
    g = session("alice", "127001", "t127")
    at, one = f"/v1/agents/{g['id']}/messages", {"body": "T127", "client_msg_id": "t127-1"}
    r = web("alice", "POST", at, one, origin=None)
    check(127, 1, "no Origin", refused(r, 403, "forbidden", ONLY_WEB), said(r))
    r = computer("alice", "POST", at, one)
    check(127, 2, "a computer's token", refused(r, 403, "forbidden", "Only the Imbo web app can do this."), said(r))
    rs = [web("alice", "POST", at, {**one, "body": x}) for x in (" ", "字" * 32001)]
    check(127, 3, "blank, and too long", all(refused(r, 422, "body-invalid") for r in rs), "; ".join(map(said, rs)))
    r = web("alice", "POST", at, {**one, "client_msg_id": "x" * 65})
    check(127, 4, "a client_msg_id of 65", refused(r, 400, "invalid-request"), said(r))
    session("bob", "127002", "b127")
    h = next(a["id"] for a in computer("bob", "GET", "/v1/agents")[1]["agents"] if a["short_id"] == "127002")
    r = web("alice", "POST", f"/v1/agents/{h}/messages", one)
    check(127, 5, "bob's session", refused(r, 404, "not-found", "No such session."), said(r))
    ms, (_, t) = talk("alice", f"/v1/agents/{g['id']}"), imbo("bob", "inbox")
    check(127, 6, "nothing got through", ms == [] and "T127" not in t, f"{told(ms)}; bob's inbox {t!r}")


def tc128():
    stage()
    imbo("alice", "inbox")  # takes what other cases left there
    A = K["A"]
    session("alice", "128001", "t128")
    g = session("alice", "128001", "t128", "--remove")
    check(128, 1, "closed, still listed", g.get("title") == "t128" and g.get("online") is False, f"title={g.get('title')} online={g.get('online')}")
    at = f"/v1/agents/{g['id']}"
    s, b = web("alice", "POST", f"{at}/messages", {"body": "T128", "client_msg_id": "t128"})
    check(128, 2, "a message to it waits", s == 201 and b["message"]["state"] == "pending", said((s, b)))
    session("alice", "128001", "t128")
    t = as_session("alice", "128001", "inbox", {})
    check(128, 3, "it takes it once open", "\n\nT128\n" in t, repr(t[:300]))
    ts = [as_session("alice", "128001", "send", {"to": str(A), "body": f"T128-r{n}"}) for n in (1, 2)]
    check(128, 4, "two replies to the inbox", all("went to alice's inbox" in t for t in ts), ts)
    check(128, 5, "two unread", (u := agent("alice", "128001").get("unread")) == 2, u)
    ms = talk("alice", at)
    check(128, 6, "all three on its page, the first delivered", told(ms) == ["T128", "T128-r1", "T128-r2"] and ms[0]["state"] == "delivered",
          f"{told(ms)} state={ms[0].get('state')}")
    r1, r2 = ms[1]["id"], ms[2]["id"]
    r, u = web("alice", "POST", f"{at}/read", {"up_to": r1}), agent("alice", "128001").get("unread")
    check(128, 7, "read up to the first", r == (200, {"marked": 1}) and u == 1, f"{r}; unread {u}")
    rs = [web("alice", "POST", f"{at}/read", {"up_to": r2}) for _ in range(2)]
    check(128, 8, "and the second, twice", [r[1] for r in rs] == [{"marked": 1}, {"marked": 0}], rs)
    u, (_, t) = agent("alice", "128001").get("unread"), imbo("alice", "inbox")
    check(128, 9, "nothing left", u == 0 and t.startswith("Nothing waiting."), f"unread {u}; {t!r}")
    rs = [web("alice", "POST", f"{at}/read", {}), web("alice", "POST", f"{at}/read", {"up_to": r2}, origin=None),
          computer("alice", "POST", f"{at}/read", {"up_to": r2})]
    check(128, 10, "no up_to, no Origin, a computer's token", refused(rs[0], 400, "invalid-request")
          and all(refused(r, 403, "forbidden") for r in rs[1:]), "; ".join(map(said, rs)))


def tc129():
    stage()
    A = K["A"]
    session("alice", "129001", "a1")
    session("alice", "129002", "a2")
    rc, t = imbo("alice", "send", f"{A}/129001", "T129-1")
    check(129, 1, "from the terminal to a1", rc == 0 and re.search(r"✓ Sent #\d+ to alice", t) and re.search(r"\b1 session\b", t), f"exit {rc}; {t!r}")
    t = as_session("alice", "129002", "send", {"to": f"{A}/129001", "body": "T129-2"})
    check(129, 2, "from a2 to a1", "Sent" in t and "error" not in t.lower(), repr(t))
    t = as_session("alice", "129001", "inbox", {})
    own = "from your own user"
    second = re.search(rf"alice · (a2|129002)\b.*?Reply to: {A}/129002([^\n]*)", t, re.S)
    check(129, 3, "a1 tells its user from its neighbour", "alice · terminal" in t and f"Reply to: {A} ({own} in person" in t
          and "T129-2" in t and second and second[1] == "a2" and own not in second[2], repr(t))
    t = as_session("alice", "129001", "send", {"to": f"{A}/129001", "body": "T129-3"})
    check(129, 4, "not to itself", t == "Imbo error (Invalid request): A session can't message itself.", repr(t))
    rc, t = imbo("alice", "send", str(A), "T129-4")
    _, box = imbo("alice", "inbox")
    check(129, 5, "to her own inbox", rc == 0 and "alice's inbox" in t and "T129-4" in box, f"exit {rc}; {t!r}; {box!r}")
    rc, t = imbo("alice", "send", "alice/129001", "T129-5")
    got = "T129-5" in as_session("alice", "129001", "inbox", {})
    check(129, 6, "her own name does as well", rc == 0 and got, f"exit {rc}, {'got' if got else 'did not get'} it; {t!r}")


def tc131():
    stage()
    A, B = K["A"], K["B"]
    session("bob", "131002", "b131")
    session("alice", "131001", "a131")
    imbo("bob", "send", str(A), "T131-0")
    v = with_bob().get("id")
    check(131, 1, "the conversation with bob", v, v)

    def send(n, to, **headers):
        return web("alice", "POST", "/v1/messages", {"to": to, "body": f"T131-{n}", "client_msg_id": f"t131-{n}"}, **headers)
    first = s, b = send(1, str(B))
    check(131, 2, "to bob", s == 201 and b.get("terminal") is True and b.get("recipients") == 0, said(first))
    _, t = imbo("bob", "inbox")
    check(131, 3, "it waits in his inbox", "T131-1" in t and "alice · Web" in t, repr(t))
    r = s, b = send(2, f"{B}/131002")
    check(131, 4, "to one of his sessions", s == 201 and b.get("terminal") is False and b.get("recipients") == 1, said(r))
    t = as_session("bob", "131002", "inbox", {})
    want = f"Reply to: {A} (written in the Imbo web app; the reply goes to their inbox)"
    check(131, 5, "the session is told where it was written", "T131-2" in t and "alice · Web" in t and want in t
          and "from your own user" not in t.split(want)[0], repr(t))
    r = send(3, str(B), imbo_actor_session=sid("131001"))
    check(131, 6, "a session's header changes nothing", r[0] == 201, said(r))
    r = s, b = send(1, str(B))
    check(131, 7, "the same again is the same message", s == 201 and b["message_id"] == first[1]["message_id"],
          f"{s} {b.get('message_id')} / {first[1].get('message_id')}")
    ms = talk("alice", f"/v1/conversations/{v}")[-4:]
    check(131, 8, "all in the conversation, from alice herself", told(ms) == [f"T131-{n}" for n in range(4)]
          and all(m["from"]["account_id"] == A and "agent" not in m["from"] for m in ms[1:]),
          [(m["body"], m["from"]["account_id"], m["from"].get("agent")) for m in ms])


def tc132():
    stage()
    g = P.make_group("g132", [("bob", K["B"])])
    for who, n in (("bob", "132002"), ("alice", "132001")):
        session(who, n, f"{who[0]}132")
        imbo(who, "group", "sessions", "g132", "--sessions", n)
    imbo("bob", "group", "create", "g132b")
    cs = web("alice", "GET", "/v1/conversations", imbo_api=None)[1]["conversations"]
    c = next((c for c in cs if (c.get("group") or {}).get("name") == "g132"), {})
    check(132, 1, "the group among the conversations", c.get("kind") == "group" and c["group"]["id"] == g, c)

    def send(to, id):
        return web("alice", "POST", "/v1/messages", {"to": f"#{to}", "body": "T132", "client_msg_id": id}, imbo_api=None)
    r = send(g, "t132")
    check(132, 2, "written to it", r[0] == 201 and r[1].get("recipients") == 2, said(r))
    t = as_session("bob", "132002", "inbox", {})
    check(132, 3, "bob's session gets it", "T132" in t and "alice · Web @ g132" in t and re.search(rf"Reply to: #{g}\b", t), repr(t))
    t = as_session("alice", "132001", "inbox", {})
    check(132, 4, "so does alice's", "T132" in t and "alice · Web @ g132" in t, repr(t))
    other = next(x["id"] for x in computer("bob", "GET", "/v1/groups")[1]["groups"] if x["name"] == "g132b")
    r = send(other, "t132-2")
    check(132, 5, "not a group she isn't in", refused(r, 403, "not-member"), said(r))


def tc133():
    stage()
    s, b = web("alice", "GET", "/v1/agents")
    mine = [a["title"] for a in b["agents"]]
    check(133, 1, "her sessions, not bob's and no inbox", s == 200 and {"Checkout rewrite", "Faster first screen", "Release notes"} <= set(mine)
          and "Payments API" not in mine and all(a["tool"] != "terminal" for a in b["agents"]), f"{mine} tools={sorted({a['tool'] for a in b['agents']})}")
    s, b = web("alice", "GET", "/v1/contacts")
    his = next(c["sessions"] for c in b["contacts"] if c["id"] == K["B"])
    check(133, 2, "bob's to pick from", {"Payments API": "000001"}.items() <= {x["title"]: x["short_id"] for x in his}.items(),
          [(x["title"], x["short_id"]) for x in his])


def tc246():
    os.environ.pop("IMBO_WEB_ORIGIN", None)
    up("alice:bob")
    A, B = K["A"], K["B"]
    subprocess.run([os.environ["S"], "dev", "age-account", str(A), "--days", "60"], check=True, capture_output=True,
                   env={**os.environ, "IMBO_DATA_DIR": f"{L}/server"})
    rc, t = imbo("alice", "whoami")
    check(246, 1, "whoami says nothing of a plan", rc == 0 and "alice" in t and "plan" not in t.lower(), f"exit {rc}; {t!r}")
    rc, t = imbo("alice", "send", str(B), "T246")
    check(246, 2, "60 days on, she still sends", rc == 0 and "Sent" in t, f"exit {rc}; {t!r}")
    r, h = computer("alice", "GET", "/v1/billing"), ask("GET", "/v1/health")
    check(246, 3, "free, no billing in health", r == (200, {"enabled": False, "access": {"state": "free"}, "alipay": False})
          and h[0] == 200 and "billing_webhook_errors_24h" not in h[1], f"{said(r)}; health {sorted(h[1])}")
    subprocess.run(["sh", ENV, "server"], check=True, capture_output=True, env={**os.environ, "IMBO_WEB_ORIGIN": WEB})
    rs = [web("alice", "POST", "/v1/billing/checkout", {"plan": "monthly"}), ask("POST", "/v1/billing/waffo/webhook", {})]
    check(246, 4, "nothing to pay with", all(refused(r, 404, "not-found", "This server does not take payments.") for r in rs),
          "; ".join(map(said, rs)))
    skip(246, "5-9", "2.0 只跑第 1~4 步：这几步要配 Waffo，收费关着（ADR-FREE-001）")
    K.clear()


def tc251():
    subprocess.run(["sh", ENV, "down"], capture_output=True)
    K.clear()
    if not os.path.exists(OLD):
        return skip(251, "1-3", f"没有老服务端 {OLD}")
    at = f"{L}/m8"
    os.makedirs(at)
    env = {**os.environ, "IMBO_DATA_DIR": at, "IMBO_LISTEN": f"127.0.0.1:{P.PORT}", "IMBO_MAIL_LOG_ONLY": "1", "IMBO_DEV": "1"}
    running = []

    def start(binary):
        running.append(subprocess.Popen([binary], cwd=at, env=env, stdout=open(f"{L}/m8.log", "a"), stderr=subprocess.STDOUT))

        def health():
            try:
                return running[-1].poll() is None and ask("GET", "/v1/health")
            except OSError:
                return None
        return until(health, 30) or (0, {}, None)

    def stop():
        running[-1].terminate()
        running[-1].wait(20)

    def sql(q):
        port = open(f"{at}/pg/pgdata/postmaster.pid").read().splitlines()[3].strip()
        r = subprocess.run(["psql", "-qAt", "-v", "ON_ERROR_STOP=1", f"postgres://postgres@127.0.0.1:{port}/postgres", "-c", q],
                           capture_output=True, text=True)
        assert r.returncode == 0, r.stderr
        return r.stdout.split()

    def columns():
        return sql("SELECT column_name FROM information_schema.columns WHERE table_name = 'subscriptions' ORDER BY ordinal_position")
    try:
        start(OLD)
        subprocess.run([OLD, "dev", "seed", "--homes", f"{at}/h"], check=True, capture_output=True, env=env)
        # No server from before 0008 is kept: 0.2.13's own 0008 is undone, which leaves the database at 0007.
        sql("ALTER TABLE subscriptions RENAME COLUMN provider_updated_at TO creem_updated_at;"
            "ALTER TABLE subscriptions ADD COLUMN customer_id text NOT NULL; DELETE FROM _sqlx_migrations WHERE version = 8")
        c, v = columns(), sql("SELECT max(version) FROM _sqlx_migrations")
        check(251, 1, "a database at 0007 (0.2.13's, with 0008 undone)", {"creem_updated_at", "customer_id"} <= set(c)
              and "provider_updated_at" not in c and v == ["7"], f"at {v}: {c}")
        stop()

        s, h, _ = start(os.environ["S"])
        version = subprocess.run([os.environ["S"], "--version"], capture_output=True, text=True).stdout.split()[-1]
        c, m = columns(), sql("SELECT version, success FROM _sqlx_migrations WHERE version = 8")
        check(251, 2, "this server runs 0008 on it", s == 200 and h.get("version") == version and "provider_updated_at" in c
              and not {"creem_updated_at", "customer_id"} & set(c) and m == ["8|t"], f"{s} {h.get('version')} of {version}; 0008: {m}; {c}")
        stop()

        s, h, _ = start(OLD)
        who = {"authorization": f"Bearer {P.computer_token(f'{at}/h/alice')}"}
        me, bill = ask("GET", "/v1/me", **who), ask("GET", "/v1/billing", **who)
        check(251, 3, "0.2.13 starts on it again and answers", s == 200 and h.get("version") == "0.2.13" and me[0] == 200
              and bill[:2] == (200, {"enabled": False, "access": {"state": "free"}}), f"{s} {h.get('version')}; me {me[0]}; billing {said(bill)}")
    finally:
        if running[-1].poll() is None:
            stop()


def tc367():
    stage()

    def sign_in(who, **more):
        return P.sign_in(f"{who}@imbo.test", "/v1/web/session", more, True)
    s, b, _ = sign_in("admin", name="Imbo Admin")
    check(367, 1, "the admin signs up", s == 200 and b["new_account"] is True and b["account"].get("admin") is True, said((s, b)))
    s, b, ck = sign_in("admin")
    check(367, 2, "and signs in", s == 200 and b["new_account"] is False and b["account"].get("admin") is True, said((s, b)))
    s, b, _ = sign_in("bob")
    check(367, 3, "bob is none", s == 200 and "admin" not in b["account"], said((s, b)))
    s, b, _ = ask("GET", "/v1/me", cookie=ck.split(";")[0], origin=WEB)
    check(367, 4, "/v1/me says the same", s == 200 and b["account"].get("admin") is True, said((s, b)))


def tc467():
    stage()
    r = web("alice", "POST", "/v1/inbox/pull", {})
    check(467, 1, "taking a computer's inbox", refused(r, 403, "forbidden", "The web app can't do this. Use imbo on your computer."), said(r))
    r = web("alice", "POST", "/v1/auth/logout")
    check(467, 2, "signing a computer out", refused(r, 403, "forbidden"), said(r))
    r = web("alice", "GET", "/v1/inbox")
    check(467, 3, "reading a computer's inbox", refused(r, 403, "forbidden"), said(r))
    r = web("alice", "POST", "/v1/messages", {"to": str(K["B"]), "body": "T467", "client_msg_id": "t467"}, origin=EVIL)
    check(467, 4, "a message from another site", refused(r, 403, "forbidden", ONLY_WEB), said(r))
    _, t = imbo("bob", "inbox")
    check(467, 5, "bob never got it", "T467" not in t, repr(t[:200]))


def main(cases):
    """Runs those named on the command line, or all, of a script's tcNNN."""
    run = sys.argv[1]
    # Those with a server of their own go last, so that the rest share one.
    want = sys.argv[2:] or sorted((n[2:] for n in cases if re.fullmatch(r"tc\d{3}", n)), key=lambda n: n in ("246", "251"))
    head = os.environ.get("RUN_HEADER")
    root = os.path.dirname(os.path.dirname(HERE))
    for tc in want:
        OUT.clear()
        if head:
            OUT.append(head.replace("<TC>", f"TC-{tc}"))
        try:
            cases[f"tc{tc}"]()
        except Exception as e:  # the next case still runs
            check(tc, "-", "ran to its end", False, f"{type(e).__name__}: {e} @ line {e.__traceback__.tb_next.tb_lineno}")
        with open(f"{root}/docs/test-runs/{run.lower()}-tc-{tc}.txt", "w") as f:
            f.write("\n".join(OUT) + "\n")
    subprocess.run(["sh", ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main(globals())
