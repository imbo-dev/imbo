#!/usr/bin/env python3
"""TC-310 to 315, 317, 336, 357, 359, 361 and 366 (docs/TEST.md): files, session
names, groups and which sessions hear them, notifications and requests from
the App, and closed sessions that don't open, against the local server.

    . crates/scripts/local-env.sh
    python3 crates/scripts/app-api-tests.py <RUN-ID> [310 311 ...]

All cases share one server and seed. TC-311 goes on from TC-310, TC-314 from
TC-313 and TC-315 from TC-314: naming one runs those before it too.
Notifications are read from the server's log (IMBO_PUSH_LOG_ONLY). Sessions
are pinned with `dev fake-session`; where bob's computer opens one again,
Claude Code is played by the program of spawn-tests.py, and what only a real
one shows is skipped. Writes its lines to docs/test-runs/<run>-tc-NNN.txt (with
RUN_HEADER, if set, on the first line); exits 1 when any step failed.
"""

import hashlib
import http.client
import importlib.util
import json
import os
import re
import signal
import socket
import subprocess
import time

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", ""), os.path.join(HERE, f"{name}-tests.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


W, G, S = load("web-api"), load("group"), load("spawn")
P, L, OUT, WEB, K, check, imbo = W.P, W.L, W.OUT, W.WEB, W.K, W.check, W.imbo
ask, web, computer, refused, said, skip = W.ask, W.web, W.computer, W.refused, W.said, W.skip
sid, session, as_session, until, there, told = W.sid, W.session, W.as_session, W.until, W.there, W.told
MB = 1024 * 1024
DAY = 2048 * MB
NOBODY = "00000000-0000-0000-0000-000000000313"
FIELD = re.compile(r'(\w+)=("(?:[^"\\]|\\.)*"|\S+)')
JSON = json.JSONDecoder()
TOKEN = {}  # everyone's App sign-in
DONE = set()  # the cases others go on from


def stage():
    if K:
        return
    TOKEN.clear()
    DONE.clear()
    W.up("alice:bob,alice:carol,bob:carol", IMBO_WEB_ORIGIN=WEB, IMBO_PUSH_LOG_ONLY="1")


def after(tc):
    """Runs the case this one goes on from, unless it ran."""
    stage()
    if tc not in DONE:
        globals()[f"tc{tc}"]()


def app(who, method, path, body=None, **headers):
    """As `who`'s App, of 2.0 unless told otherwise."""
    if who not in TOKEN:
        TOKEN[who] = P.app_token(f"{who}@imbo.test")
    return ask(method, path, body, **{"authorization": f"Bearer {TOKEN[who]}", "imbo_api": "2", **headers})[:2]


def agent(who, short):
    return next((a for a in app(who, "GET", "/v1/agents")[1]["agents"] if a["short_id"] == short), {})


def send(who, to, body, id, **more):
    return app(who, "POST", "/v1/messages", {"to": to, "body": body, "client_msg_id": id, **more})


def room(who, g):
    """The group's own conversation; only a client from before channels finds it in this list."""
    cs = app(who, "GET", "/v1/conversations", imbo_api=None)[1]["conversations"]
    return next((c["id"] for c in cs if (c.get("group") or {}).get("id") == g), None)


def talk(who, at):
    return app(who, "GET", f"{at}/messages")[1].get("messages", [])


def upload(name, path, **who):
    """API-026: (status, body)."""
    who = who or {"authorization": f"Bearer {TOKEN['alice']}"}
    sha = hashlib.sha256()
    with open(path, "rb") as f:
        while part := f.read(MB):
            sha.update(part)
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=60, blocksize=MB)
    with open(path, "rb") as f:
        c.request("POST", "/v1/files", f, {"content-length": str(os.path.getsize(path)), "content-type": "application/octet-stream",
                                           "imbo-file-name": name, "imbo-file-sha256": sha.hexdigest(), **who})
        r = c.getresponse()
        raw = r.read()
    c.close()
    return r.status, json.loads(raw)


def digest(path):
    return hashlib.sha256(open(path, "rb").read()).hexdigest()


def pushes():
    out = []
    for line in open(P.LOG, errors="replace"):
        if 'event="push_logged"' in line:
            f = dict(FIELD.findall(line))
            # data is JSON written as is, spaces and all.
            data = JSON.raw_decode(line, line.index(" data=") + 6)[0]
            out.append({"to": int(f["account_id"]), "title": json.loads(f["title"]), "body": json.loads(f["body"]), "data": data})
    return out


def pushed(who, words):
    """The notifications to `who` with these words, waiting up to 6 s for one."""
    return until(lambda: [p for p in pushes() if p["to"] == K[who] and words in p["body"]], 6)


def tc310():
    stage()
    B = K["B"]
    app("alice", "GET", "/v1/me")
    session("alice", "310001", "t310")
    g = P.make_group("g310", [("bob", B)])
    png, pdf = f"{L}/work/t310.png", f"{L}/work/t310.pdf"
    open(png, "wb").write(G.png(64, 64))
    open(pdf, "wb").write(os.urandom(300000))
    rs = [upload("t310.png", png), upload("t310.pdf", pdf)]
    check(310, 1, "a picture and a file go up", [r[0] for r in rs] == [201, 201]
          and [(r[1]["file"]["name"], r[1]["file"]["size"]) for r in rs] == [("t310.png", os.path.getsize(png)), ("t310.pdf", 300000)]
          and all(r[1]["quota"]["limit"] == DAY for r in rs), "; ".join(map(said, rs)))
    one, two = (r[1]["file"]["id"] for r in rs)
    K["file"], K["agent"] = one, agent("alice", "310001").get("id")
    r = app("alice", "POST", f"/v1/agents/{K['agent']}/messages", {"body": "", "client_msg_id": "t310-a", "files": [one, two]})
    names = [f["name"] for f in (r[1].get("message") or {}).get("files", [])]
    check(310, 2, "both to a session, no words", r[0] == 201 and names == ["t310.png", "t310.pdf"], f"{r[0]} {names}")
    t = as_session("alice", "310001", "inbox", {})
    paths = re.findall(r"/\S+/alice/files/\S+/t310\.(?:png|pdf)\b", t)
    check(310, 3, "the session has them on its computer", "Attachments (2):" in t and [digest(p) for p in paths] == [digest(png), digest(pdf)],
          f"{paths}; {t[:300]!r}")
    r2 = upload("t310.png", png)
    r = send("alice", str(B), "T310 to bob", "t310-b", files=[r2[1]["file"]["id"]])
    _, t = imbo("bob", "inbox")
    check(310, 4, "a picture to bob", r2[0] == r[0] == 201 and "T310 to bob" in t and "file t310.png" in t, f"{said(r)}; {t!r}")
    r2 = upload("t310.pdf", pdf)
    r = send("alice", f"#{g}", "", "t310-c", files=[r2[1]["file"]["id"]])
    ms = talk("bob", f"/v1/conversations/{room('bob', g)}")
    m = ms[-1] if ms else {}
    check(310, 5, "a file to the group", r[0] == 201 and m.get("body") == "" and [f["name"] for f in m.get("files", [])] == ["t310.pdf"],
          f"{said(r)}; last {m.get('body')!r} {[f['name'] for f in m.get('files', [])]}")
    DONE.add(310)


def tc311():
    after(310)
    app("bob", "GET", "/v1/me")
    work = f"{L}/work"
    for n in range(1, 22):
        open(f"{work}/n{n}.txt", "w").write(f"file {n}\n")
    for name, size in (("b60", 60), ("b50", 50), ("big", 100)):
        with open(f"{work}/{name}.bin", "wb") as f:
            f.truncate(size * MB)

    def write(id, body="again", **more):
        return app("alice", "POST", f"/v1/agents/{K['agent']}/messages", {"body": body, "client_msg_id": id, **more})
    r = write("t311-1", files=[K["file"]])
    check(311, 1, "a file sent before", refused(r, 404, "not-found"), said(r))
    up = upload("n1.txt", f"{work}/n1.txt", authorization=f"Bearer {TOKEN['bob']}")
    r = write("t311-2", files=[up[1]["file"]["id"]])
    check(311, 2, "a file of bob's", up[0] == 201 and refused(r, 404, "not-found"), f"upload {up[0]}; {said(r)}")
    r = write("t311-3", "")
    check(311, 3, "no words and no file", refused(r, 422, "body-invalid"), said(r))
    ups = [upload(f"n{n}.txt", f"{work}/n{n}.txt") for n in range(1, 22)]
    r = write("t311-4", files=[u[1]["file"]["id"] for u in ups])
    check(311, 4, "21 files", {u[0] for u in ups} == {201} and refused(r, 400, "invalid-request", "A message can carry at most 20 files."),
          f"uploads {[u[0] for u in ups]}; {said(r)}")
    ups = [upload(f"{n}.bin", f"{work}/{n}.bin") for n in ("b60", "b50")]
    r = write("t311-5", files=[u[1]["file"]["id"] for u in ups])
    check(311, 5, "110 MB together", [u[0] for u in ups] == [201, 201] and refused(r, 413, "file-too-large"), f"uploads {[u[0] for u in ups]}; {said(r)}")
    web("alice", "GET", "/v1/me")
    cookie = {"cookie": W.JAR["alice"]}
    no, yes = upload("n1.txt", f"{work}/n1.txt", **cookie), upload("n1.txt", f"{work}/n1.txt", **cookie, origin=WEB)
    s, _, h = ask("OPTIONS", "/v1/files", origin=WEB, access_control_request_method="POST",
                  access_control_request_headers="imbo-file-name, imbo-file-sha256")
    may = (h["access-control-allow-headers"] or "").lower()
    check(311, 6, "from the web only with its Origin", refused(no, 403, "forbidden") and yes[0] == 201 and s == 204
          and "imbo-file-name" in may and "imbo-file-sha256" in may, f"{said(no)}; {yes[0]}; OPTIONS {s} {may}")
    used = []
    for n in range(1, DAY // (100 * MB) + 2):
        r = upload(f"big{n}.bin", f"{work}/big.bin")
        if r[0] != 201:
            break
        used.append(r[1]["quota"]["used"])
    check(311, 7, "until the day's 2 GB are gone", refused(r, 429, "upload-quota-exceeded") and used and max(used) <= DAY < used[-1] + 100 * MB,
          f"{len(used)} of 100 MB went up, {used[-1:]} used of {DAY}; then {said(r)}")


def tc312():
    stage()
    A = K["A"]
    session("alice", "312001", "API 联调")
    app("alice", "PUT", "/v1/app/push", {"push_token": "ExponentPushToken[t312]"})
    a = agent("alice", "312001")
    check(312, 1, "named by its tool", a.get("title") == a.get("tool_title") == "API 联调", f"{a.get('title')} / {a.get('tool_title')}")
    at = f"/v1/agents/{a['id']}"

    def rename(title, who="alice", at=at):
        return app(who, "PUT", f"{at}/title", {"title": title})

    def names(r):
        return (r[1].get("agent") or {}).get("title"), (r[1].get("agent") or {}).get("tool_title")
    r = rename("  后端\u0007 ")
    check(312, 2, "renamed, without the blanks and the bell", r[0] == 200 and names(r) == ("后端", "API 联调"), f"{r[0]} {names(r)}")

    def bob_sees():
        cs = app("bob", "GET", "/v1/contacts")[1]["contacts"]
        return next((s["title"] for c in cs if c["id"] == A for s in c["sessions"] if s["short_id"] == "312001"), None)
    s, b = app("alice", "POST", "/v1/groups", {"name": "g312", "sessions": [a["id"]]})
    mine = [x["title"] for x in (b.get("group") or {}).get("my_sessions", [])]
    check(312, 3, "bob and a group see the new name", (t := bob_sees()) == "后端" and s == 201 and mine == ["后端"], f"bob {t}; group {s} {mine}")
    rc, _ = imbo("bob", "send", "alice/后端", "T312 hi")
    t = as_session("alice", "312001", "inbox", {})
    rc2, out2 = imbo("bob", "send", "alice/API 联调", "T312 old name")
    t2 = as_session("alice", "312001", "inbox", {})
    check(312, 4, "found by the new name, not the old", rc == 0 and "T312 hi" in t and rc2 != 0 and "T312 old name" not in t2,
          f"exit {rc}, {'got' if 'T312 hi' in t else 'did not get'} T312 hi; exit {rc2} {out2!r}")
    as_session("alice", "312001", "send", {"to": str(A), "body": "T312 done"})
    p = pushed("A", "T312 done")
    _, box = imbo("alice", "inbox")
    m = next((m for m in talk("alice", at) if m["body"] == "T312 done"), {})
    pc = a.get("device_name")
    check(312, 5, "its reply carries it", [x["title"] for x in p] == [f"后端 · {pc}"] and re.search(r"alice · 后端\b[^\n]*\n\s*T312 done", box)
          and m["from"]["agent"]["title"] == "后端", f"push {[x['title'] for x in p]}; inbox {box!r}; from {(m.get('from') or {}).get('agent')}")
    session("alice", "312001", "API 联调 2")
    a = until(lambda: (x := agent("alice", "312001")).get("tool_title") == "API 联调 2" and x) or agent("alice", "312001")
    check(312, 6, "the tool's own name changes underneath", (a["title"], a["tool_title"]) == ("后端", "API 联调 2"), f"{a['title']} / {a['tool_title']}")
    _, t = imbo("alice", "status")
    line = next((x for x in t.splitlines() if "312001" in x), "")
    check(312, 7, "imbo status shows it", "后端" in line, repr(line))
    r = rename("")
    check(312, 8, "cleared: the tool's name again", r[0] == 200 and names(r)[0] == "API 联调 2" and (t := bob_sees()) == "API 联调 2", f"{r[0]} {names(r)}; bob {bob_sees()}")
    r, r2 = rename("x" * 201), rename("名" * 200)
    check(312, 9, "201 are too many, 200 are not", refused(r, 400, "invalid-request") and r2[0] == 200 and names(r2)[0] == "名" * 200,
          f"{said(r)}; {r2[0]} {len(names(r2)[0] or '')} characters")
    r = computer("alice", "PUT", f"{at}/title", {"title": "电脑改的"})
    rs = [rename("x", "bob"), rename("x", at=f"/v1/agents/{m['to']['id']}")]
    check(312, 10, "a computer of hers may, bob may not, nor her inbox", r[0] == 200 and names(r)[0] == "电脑改的"
          and all(refused(r, 404, "not-found") for r in rs), "; ".join(map(said, [r, *rs])))
    app("alice", "DELETE", "/v1/app/push")


def shorts(r):
    """The short IDs in `my_sessions`, which joining gives beside the group and the rest in it; None without it."""
    mine = r[1].get("my_sessions", (r[1].get("group") or {}).get("my_sessions"))
    return None if mine is None else [s["short_id"] for s in mine]


def tc313():
    stage()
    A, B = K["A"], K["B"]
    for n, title in ((1, "checkout"), (2, "docs-site"), (3, "t313c")):
        K[f"s{n}"] = session("alice", f"31300{n}", title)["id"]
    r = app("alice", "POST", "/v1/groups", {"name": "自己人", "sessions": [K["s1"], K["s2"]]})
    v = r[1].get("group") or {}
    g = K["g"] = v.get("id")
    check(313, 1, "a group with two of her sessions", r[0] == 201 and v["owner"]["id"] == A
          and sorted(s["title"] for s in v["my_sessions"]) == ["checkout", "docs-site"], f"{r[0]} owner={v.get('owner')} {[s['title'] for s in v.get('my_sessions', [])]}")
    r = app("alice", "POST", f"/v1/groups/{g}/invites", {"account_id": B})
    got = [q for q in app("bob", "GET", "/v1/requests")[1]["requests"] if (q.get("group") or {}).get("id") == g]
    check(313, 2, "bob is asked in", r[0] == 201 and [(q["kind"], q["from"]["id"], q["status"]) for q in got] == [("group", A, "pending")], f"{r[0]}; {got}")
    rc, t = imbo("bob", "group", "join", str(g))
    v = next((x for x in app("bob", "GET", "/v1/groups")[1]["groups"] if x["id"] == g), {})
    check(313, 3, "and joins", rc == 0 and f"Joined 自己人 #{g}" in t and sorted(m["name"] for m in v.get("members", [])) == ["alice", "bob"]
          and v["owner"]["id"] == A and v["my_sessions"] == [], f"exit {rc} {t!r}; members {[m['name'] for m in v.get('members', [])]} my_sessions={v.get('my_sessions')}")
    r = send("alice", f"#{g}", "T313 hello team", "t313-a")
    ts = [as_session("alice", f"31300{n}", "inbox", {}) for n in (1, 2)]
    check(313, 4, "both sessions hear her", r[0] == 201 and all("T313 hello team" in t for t in ts), f"{said(r)}; {['T313 hello team' in t for t in ts]}")
    as_session("alice", "313001", "send", {"to": f"#{g}", "body": "T313 checkout here"})
    docs, own = as_session("alice", "313002", "inbox", {}), as_session("alice", "313001", "inbox", {})
    check(313, 5, "one speaks, only the other hears it", "T313 checkout here" in docs and "[Imbo message" not in own, f"docs-site {docs[:160]!r}; checkout {own!r}")
    K["room"] = room("alice", g)
    ms = [m for m in talk("alice", f"/v1/conversations/{K['room']}") if not m.get("event")]
    last = [(m["body"], (m["from"].get("agent") or {}).get("short_id")) for m in ms[-2:]]
    check(313, 6, "both in the App", last == [("T313 hello team", None), ("T313 checkout here", "313001")], last)
    r = app("alice", "POST", "/v1/groups", {"name": "g313b"})
    check(313, 7, "a group without sessions", r[0] == 201 and shorts(r) == [], said(r))
    as_session("alice", "313001", "send", {"to": str(A), "body": "T313 to me"})
    box = next((m["to"]["id"] for m in talk("alice", f"/v1/agents/{K['s1']}") if m["body"] == "T313 to me"), None)
    rs = [app("alice", "POST", "/v1/groups", {"name": "g313c", "sessions": [x]}) for x in (box, NOBODY)]
    check(313, 8, "not with her inbox, nor one that isn't there", box and all(refused(r, 404, "session-not-found") for r in rs), "; ".join(map(said, rs)))
    DONE.add(313)


def hears(g, *sessions, who="alice"):
    return app(who, "PUT", f"/v1/groups/{g}/sessions", {"sessions": list(sessions)})


def tc314():
    after(313)
    g = K["g"]
    rc, t = imbo("bob", "send", f"#{g}", "T314 before")
    check(314, 1, "bob writes, nobody has read it", rc == 0, f"exit {rc}; {t!r}")
    r = hears(g, K["s1"], K["s3"])
    check(314, 2, "another session in docs-site's place", r[0] == 200 and sorted(shorts(r)) == ["313001", "313003"], f"{r[0]} {shorts(r)}")
    docs, one = as_session("alice", "313002", "inbox", {}), as_session("alice", "313001", "inbox", {})
    check(314, 3, "what waited is gone from docs-site only", "T314 before" not in docs and "T314 before" in one, f"docs-site {docs!r}; checkout {one[:160]!r}")
    imbo("bob", "send", f"#{g}", "T314 after")
    new, docs = as_session("alice", "313003", "inbox", {}), as_session("alice", "313002", "inbox", {})
    check(314, 4, "the next goes to the new one", "T314 after" in new and "[Imbo message" not in docs, f"t313c {new[:160]!r}; docs-site {docs!r}")
    rs = [hears(g, K["s1"], who="bob"), hears(g, NOBODY)]
    check(314, 5, "not someone else's, nor one that isn't there", all(refused(r, 404, "session-not-found") for r in rs), "; ".join(map(said, rs)))
    rs = [hears(g), hears(g, K["s1"])]
    check(314, 6, "none, then checkout alone", [r[0] for r in rs] == [200, 200] and [shorts(r) for r in rs] == [[], ["313001"]], [(r[0], shorts(r)) for r in rs])
    as_session("alice", "313001", "inbox", {})
    DONE.add(314)


def tc315():
    after(314)
    A, B, g = K["A"], K["B"], K["g"]
    open(f"{L}/work/t315.txt", "w").write("t315\n")
    bob, alice = {"id": B, "name": "bob"}, {"id": A, "name": "alice"}

    def group(body, *more):
        return imbo("bob", "send", f"#{g}", *more, *([body] if body else []))

    def rings(who, body, sender):
        """One notification, titled with the group, that leads there: (did it, what came)."""
        p = pushed(who, body)
        data = p[0]["data"] if p else {}
        want = {"conversation_id": K["room"], "message_id": data.get("message_id"), "kind": "channel", "sender": sender,
                "group": {"id": g, "name": "自己人"}, "to": f"#{g}"}
        return (len(p) == 1 and (p[0]["title"], p[0]["body"]) == ("自己人", body) and data == want
                and isinstance(data["message_id"], int)), json.dumps(p, ensure_ascii=False)
    r1 = app("alice", "PUT", "/v1/app/push", {"push_token": "ExponentPushToken[t315-a]"})
    group("T315 from bob")
    r2 = rings("A", "bob: T315 from bob", bob)
    as_session("alice", "313001", "send", {"to": f"#{g}", "body": "T315 tests pass"})
    r3 = rings("A", f"alice · {agent('alice', '313001').get('title')}: T315 tests pass", alice)
    imbo("alice", "send", f"#{g}", "T315 from the terminal")
    r4 = send("alice", f"#{g}", "T315 from the App", "t315-app")
    app("bob", "PUT", "/v1/app/push", {"push_token": "ExponentPushToken[t315-b]"})
    send("alice", f"#{g}", "T315 to bob", "t315-bob")
    r5 = rings("B", "alice: T315 to bob", alice)
    group(None, "--file", f"{L}/work/t315.txt")
    r6 = rings("A", "bob: t315.txt", bob)
    group("x" * 150)
    r6b = rings("A", "bob: " + "x" * 100, bob)
    r7 = app("alice", "POST", "/v1/blocks", {"account_id": B})
    group("T315 while blocked")
    t = as_session("alice", "313001", "inbox", {})
    r8 = app("alice", "DELETE", f"/v1/blocks/{B}")
    group("T315 unblocked")
    r8b = rings("A", "bob: T315 unblocked", bob)
    r9 = app("alice", "DELETE", "/v1/app/push")
    group("T315 after notifications off")
    app("bob", "DELETE", "/v1/app/push")
    time.sleep(6)  # what rings does within 6 s: now it is known what didn't
    hers = [p["body"] for p in pushes() if p["to"] == A and "T315" in p["body"]]

    def rang(*words):
        return [b for b in hers if any(w in b for w in words)]
    check(315, 1, "her phone is told", r1[0] == 204, said(r1))
    check(315, 2, "bob writes in the group", *r2)
    check(315, 3, "so does her own session", *r3)
    x = rang("from the terminal", "from the App")
    check(315, 4, "what she writes herself doesn't ring", r4[0] == 201 and not x, f"{said(r4)}; rang {x}")
    x = rang("to bob")
    check(315, 5, "but does on bob's phone", r5[0] and not x, f"{r5[1]}; hers {x}")
    check(315, 6, "a file by its name, long words cut to 100", r6[0] and r6b[0], f"{r6[1]}; {r6b[1]}")
    x = rang("while blocked")
    check(315, 7, "nothing from someone she blocks", r7[0] == 201 and not x and "T315 while blocked" not in t, f"{said(r7)}; rang {x}; checkout {t!r}")
    check(315, 8, "unblocked, he rings again", r8[0] == 204 and r8b[0], f"{r8[0]}; {r8b[1]}")
    x = rang("notifications off")
    check(315, 9, "notifications off", r9[0] == 204 and not x, f"{r9[0]}; rang {x}")


def tc317():
    stage()
    r = app("alice", "GET", "/v1/inbox")
    check(317, 1, "the App", refused(r, 403, "forbidden", "The Imbo app can't do this. Use imbo on your computer."), said(r))
    r = web("bob", "GET", "/v1/inbox")
    check(317, 2, "the web", refused(r, 403, "forbidden", "The web app can't do this. Use imbo on your computer."), said(r))


def tc336():
    stage()
    A, B, C = K["A"], K["B"], K["C"]
    P.extra("dave")
    D = computer("extra/dave", "GET", "/v1/me")[1]["account"]["id"]
    mine = session("bob", "336001", "t336b")["id"]
    session("carol", "336003", "t336c")

    def asked(who, call, **what):
        """The request to `who` with all of this, newest first."""
        rs = call(who, "GET", "/v1/requests")[1]["requests"]
        return next((r for r in rs if all((r.get(k) or {}).get("id") == v if k in ("from", "group") else r.get(k) == v for k, v in what.items())), {})

    def answer(who, call, r, how, body=None):
        return call(who, "POST", f"/v1/requests/{r.get('id')}/{how}", body)

    def contacts(who, call):
        return [c["id"] for c in call(who, "GET", "/v1/contacts")[1]["contacts"]]
    s, _ = computer("extra/dave", "POST", "/v1/contacts/requests", {"account_id": A, "note": "T336 dave"})
    r1 = asked("alice", app, kind="contact", **{"from": D}, note="T336 dave", status="pending")
    check(336, 1, "dave asks alice", s == 201 and r1, f"{s}; {r1}")
    r = answer("alice", app, r1, "accept")
    check(336, 2, "she says yes in the App", r[0] == 200 and "contact" in r[1] and D in contacts("alice", app), said(r))
    r = answer("alice", app, r1, "accept")
    check(336, 3, "once", refused(r, 409, "request-closed"), said(r))
    computer("extra/dave", "POST", "/v1/contacts/requests", {"account_id": C, "note": "T336 to carol"})
    r2 = asked("carol", web, kind="contact", **{"from": D})
    r = answer("carol", web, r2, "decline")
    check(336, 4, "carol says no on the web", r2.get("note") == "T336 to carol" and r[0] == 200 and r[1]["request"]["status"] == "declined"
          and D not in contacts("carol", web), f"{r2.get('note')}; {said(r)}")
    r = answer("carol", web, r2, "accept")
    check(336, 5, "and can't change her mind", refused(r, 409, "request-closed"), said(r))
    imbo("alice", "group", "create", "t336")
    g = P.group_id(P.computer_token(f"{L}/alice"), "t336")
    imbo("alice", "group", "invite", "t336", str(C))
    r = answer("carol", web, asked("carol", web, kind="group", group=g), "accept")
    check(336, 6, "into the group, with no session", r[0] == 200 and r[1]["group"]["id"] == g and shorts(r) == [], f"{said(r)[:200]}; {shorts(r)}")
    imbo("alice", "group", "invite", "t336", str(B))
    r = answer("bob", app, asked("bob", app, kind="group", group=g), "accept", {"sessions": [mine]})
    check(336, 7, "with one he picked", r[0] == 200 and shorts(r) == ["336001"], f"{r[0]} {shorts(r)}")
    imbo("alice", "group", "create", "t336b")
    other = P.group_id(P.computer_token(f"{L}/alice"), "t336b")
    imbo("alice", "group", "invite", "t336b", str(B))
    r = answer("bob", app, asked("bob", app, kind="group", group=other), "decline")
    his = [x["name"] for x in app("bob", "GET", "/v1/groups")[1]["groups"]]
    check(336, 8, "or not at all", r[0] == 200 and r[1]["request"]["status"] == "declined" and "t336b" not in his, f"{said(r)[:200]}; {his}")
    rc, _ = imbo("alice", "group", "remove", "t336", str(B), "--yes")
    rc2, _ = imbo("alice", "group", "invite", "t336", str(B))
    s, _ = app("alice", "PUT", f"/v1/groups/{g}/owner", {"account_id": C})
    r = answer("bob", app, asked("bob", app, kind="group", group=g, status="pending"), "accept")
    check(336, 9, "removed, asked by someone who no longer owns it", (rc, rc2, s) == (0, 0, 200) and refused(r, 403, "removed-from-group"),
          f"remove {rc}, invite {rc2}, owner {s}; {said(r)}")


# ---- closed sessions of bob's ----


HOME = f"{L}/bob-home"


def connects():
    return open(f"{L}/bob/daemon.log", errors="replace").read().count("connected sessions=")


def stop_daemon():
    pid = int(open(f"{L}/bob/daemon.pid").read())
    os.kill(pid, signal.SIGTERM)
    until(lambda: subprocess.run(["kill", "-0", str(pid)], capture_output=True).returncode, 10)


def start_daemon():
    before = connects()
    subprocess.run(["sh", W.ENV, "daemon", "bob"], check=True, env={**os.environ, "HOME": HOME, "PATH": f"{HOME}/bin:{os.environ['PATH']}"})
    until(lambda: connects() > before, 15)


def moves_in():
    """bob's daemon in a home folder of its own, with the stand-in for Claude Code and what that has on $L/work."""
    stage()
    if os.path.exists(HOME):
        return
    os.makedirs(f"{HOME}/bin")
    os.makedirs(f"{HOME}/.claude/projects/work")
    # As in the web's stage.py: this one also goes on with a session that is over.
    claude = S.CLAUDE.replace("id = str(uuid.uuid4())", 'id = args[args.index("--resume") + 1] if "--resume" in args else str(uuid.uuid4())')
    with open(f"{HOME}/bin/claude", "w") as f:
        f.write(claude)
    os.chmod(f"{HOME}/bin/claude", 0o755)
    json.dump({"projects": {folder(): {"hasTrustDialogAccepted": True}}}, open(f"{HOME}/.claude.json", "w"))
    stop_daemon()
    start_daemon()


def folder():
    return f"{os.path.realpath(L)}/work"


def closed(n, title, *more, record=True):
    """A session of bob's that is over, with Claude Code's record of it."""
    if record:
        with open(f"{HOME}/.claude/projects/work/{sid(n)}.jsonl", "w") as f:
            f.write(json.dumps({"type": "user", "cwd": folder(), "sessionId": sid(n)}) + "\n")
    session("bob", n, title, *more)
    return session("bob", n, title, *more, "--remove")


def heard(n):
    """What the stand-in was told in that session, in order."""
    at = f"{HOME}/heard"
    return [v["text"] for v in map(json.loads, open(at)) if v["id"] == sid(n)] if os.path.exists(at) else []


def leave():
    """The stand-ins that are open go away."""
    at = f"{HOME}/.claude/sessions"
    for f in os.listdir(at) if os.path.exists(at) else []:
        os.kill(json.load(open(f"{at}/{f}"))["pid"], signal.SIGTERM)


def wakes(who):
    """How often the server asked for a session, or bob's computer opened one."""
    log = P.ANSI.sub("", open(f"{L}/server.log" if who == "server" else f"{L}/{who}/daemon.log", errors="replace").read())
    return len(re.findall(r"\bwake agent(?:_id)?=", log))


def state(n):
    a = W.agent("bob", n)
    return a.get("online"), a.get("wakeable"), a.get("wake")


def writes(n, body):
    """bob writes to that session on the web."""
    return web("bob", "POST", f"/v1/agents/{W.agent('bob', n)['id']}/messages", {"body": body, "client_msg_id": re.sub(r"\W+", "-", body)})


def fails(n):
    """Why it couldn't be opened, within 40 s."""
    until(lambda: (state(n)[2] or {}).get("state") == "failed", 40)
    return state(n)


def tc357():
    moves_in()
    closed("357001", "t357")
    before = wakes("server"), wakes("bob")
    for step, who, to, words in ((1, "bob", f"{K['B']}/t357", "T357 from bob's terminal"), (2, "alice", "bob/t357", "T357 from alice")):
        rc, t = imbo(who, "send", to, words)
        # It would open within seconds; what doesn't in 10 stays closed.
        until(lambda: state("357001") != (False, True, None), 10)
        v, n = state("357001"), (wakes("server"), wakes("bob"))
        check(357, step, f"{who} writes from a terminal: it stays closed", rc == 0 and v == (False, True, None) and n == before,
              f"exit {rc}; online, wakeable, wake: {v}; asked to open {n[0] - before[0]} times")
    try:
        r = writes("357001", "T357 from the web")
        up = until(lambda: state("357001")[0], 40)
        words = ["T357 from bob's terminal", "T357 from alice", "T357 from the web"]
        until(lambda: len(heard("357001")) == 3, 15)
        got = [next((w for w in words if w in t), t[:80]) for t in heard("357001")]
        n = wakes("server") - before[0], wakes("bob") - before[1]
        check(357, 3, "bob writes on the web: it opens and is told all three", r[0] == 201 and up and got == words and n == (1, 1),
              f"{r[0]}; online {up}; told {got}; asked to open {n[0]} times, opened {n[1]}")
    finally:
        leave()
    skip(357, 3, "「会话记录里收到」要真的 Claude Code，claude-tests.py 的 TC-357 在走；这里核对的是扮演它的程序收到的三条和顺序")


def tc359():
    moves_in()
    closed("359001", "t359")
    before = closed("359002", "t359f", record=False).get("wakeable")
    os.rename(folder(), folder() + "-away")
    try:
        r = writes("359001", "T359 one")
        v = fails("359001")
    finally:
        os.rename(folder() + "-away", folder())
    check(359, 1, "its folder is gone", r[0] == 201 and v[1] is True and (v[2] or {}).get("detail") == f"Its folder {folder()} is gone.", f"{r[0]}; {v}")
    try:
        writes("359001", "T359 two")
        up = until(lambda: state("359001")[0], 40)
        until(lambda: len(heard("359001")) == 2, 15)
        v, got = state("359001"), heard("359001")
        check(359, 2, "the folder is back: it opens and is told both", up and v[2] is None and len(got) == 2 and "T359 one" in got[0] and "T359 two" in got[1],
              f"{v}; told {len(got)}: {['T359 one' in t for t in got]} {['T359 two' in t for t in got]}")
    finally:
        leave()
    skip(359, 2, "「会话记录里收到」要真的 Claude Code；这里核对的是扮演它的程序收到的两条")
    writes("359002", "T359 three")
    v = fails("359002")
    check(359, 3, "no record of it on the computer", before is True and (v[2] or {}).get("detail") == "No record of this session on this computer.", f"wakeable before {before}; {v}")


def tc361():
    moves_in()
    closed("361001", "t361")
    imbo("bob", "dev", "fake-session", sid("361002"), "--title", "t361x", "--tool", "codex")
    there("bob", "361002")
    imbo("bob", "dev", "fake-session", sid("361002"), "--title", "t361x", "--tool", "codex", "--remove")
    there("bob", "361002", False)
    x, v = state("361002"), state("361001")
    check(361, 1, "Codex with the switch off, and Claude Code", x[:2] == (False, False) and v[1] is True, f"t361x {x}; t361 {v}")
    stop_daemon()
    try:
        until(lambda: not state("361001")[1], 3)
        v = state("361001")
        check(361, 2, "the computer is off", v[:2] == (False, False), v)
        before = wakes("server")
        r = writes("361001", "T361 while the computer is off")
        until(lambda: state("361001")[2], 5)
        v, n = state("361001"), wakes("server") - before
        check(361, 3, "written to anyway: nobody is asked to open it", r[0] == 201 and v[2] is None and n == 0, f"{r[0]}; {v}; asked {n} times")
    finally:
        start_daemon()


def tc366():
    moves_in()
    n, at = "366001", f"{os.path.realpath(L)}/cfg-x"
    closed(n, "t366")
    os.makedirs(f"{HOME}/.claude/sessions", exist_ok=True)
    os.makedirs(at, exist_ok=True)
    for d in ("projects", "sessions"):  # what ccuse makes of a second folder
        if not os.path.islink(f"{at}/{d}"):
            os.symlink(f"{HOME}/.claude/{d}", f"{at}/{d}")
    saw = f"{HOME}/saw"
    os.rename(f"{HOME}/bin/claude", f"{HOME}/bin/claude-played")
    with open(f"{HOME}/bin/claude", "w") as f:
        f.write(f'#!/bin/sh\necho "${{CLAUDE_CONFIG_DIR:-unset}}" > {saw}\n')
    os.chmod(f"{HOME}/bin/claude", 0o755)
    window = subprocess.Popen(["sleep", "300"])
    try:
        c = socket.socket(socket.AF_UNIX)
        c.connect(f"{L}/bob/daemon.sock")
        c.sendall((json.dumps({"op": "register", "tool": "claude-code", "session_id": sid(n), "messaging_socket": None, "messaging_token": None, "pid": window.pid, "config_dir": at}) + "\n").encode())
        r = json.loads(c.makefile().readline())
        up = until(lambda: state(n)[0], 5)
        check(366, 1, "a session opened with the other folder is online", r.get("ok") is True and up is True, f"{r}; {state(n)}")
        window.kill()
        window.wait()
        until(lambda: state(n)[:2] == (False, True), 10)
        check(366, 2, "its window is gone: offline, and it can be opened again", state(n)[:2] == (False, True), state(n))
        writes(n, "T366 hello")
        got = until(lambda: os.path.exists(saw) and open(saw).read().strip(), 20)
        ran = lambda: next((l.strip() for l in P.ANSI.sub("", open(f"{L}/bob/daemon.log", errors="replace").read()).splitlines() if "claude --bg" in l and f'"--resume", "{sid(n)}"' in l), "")
        x = until(ran, 5)
        check(366, 3, "it is opened with its own folder, not the usual one", got == at and x, f"{got}; {x[-200:]}")
    finally:
        window.kill()
        window.wait()
        os.replace(f"{HOME}/bin/claude-played", f"{HOME}/bin/claude")


if __name__ == "__main__":
    W.main(globals())
