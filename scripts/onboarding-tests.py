#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""What someone new meets first: the mail with the link to Imbo for their
computer, the tools each computer has, and the note and the sessions online a
group link shows, in the App and on the site.

    . crates/scripts/local-env.sh
    crates/scripts/onboarding-tests.py <RUN-ID> [case ...]

One server and seed for all cases, started the way parity-tests.py does. Mail
only goes to the log. `imbo setup` runs with a home folder and a Cursor of its
own; on a Mac the checkout can't be in Documents, Desktop or Downloads, where
launchd isn't let start the daemon from. Prints PASS or FAIL for every step
and writes them to docs/test-runs/<run>-onboarding.txt; exits 1 when any step
failed. Under a minute.
"""

import http.client
import importlib.util
import json
import os
import re
import subprocess
import sys
import time

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("channel", os.path.join(HERE, "channel-tests.py"))
C = importlib.util.module_from_spec(spec)
spec.loader.exec_module(C)
P, E, L, A, APP, S = C.P, C.E, C.L, C.A, C.APP, C.S
ok, ask, code, do, sql = C.ok, C.ask, C.code, C.do, C.sql
ENV = os.path.join(HERE, "local-env.sh")
LINK = "/v1/me/download-link"
PAGE = "https://imbo.dev/download"
REVIEW = "review@imbo.test"


def mails():
    """(link, address) of every download mail so far."""
    return re.findall(r"mail-log-only download=(\S+) email=(\S+)", open(P.LOG, errors="replace").read())


def send(body=None, **headers):
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
    c.request("POST", LINK, json.dumps(body) if body is not None else None, {k.replace("_", "-"): v for k, v in headers.items()})
    r = c.getresponse()
    raw = r.read()
    return r.status, (json.loads(raw) if raw else None), int(r.getheader("retry-after") or 0)


def app(who):
    return {"authorization": f"Bearer {APP[who]}"}


def download():
    r = send(**app("alice"))
    ok("the App sends it, without a body or an answer", r == (204, None, 0) and mails() == [(PAGE, "alice@imbo.test")], (r, mails()))
    r = send({"email": "bob@imbo.test", "to": "bob@imbo.test"}, content_type="application/json", **app("alice"))
    ok("always to one's own address, whatever is asked", r[0] == 204 and mails()[1:] == [(PAGE, "alice@imbo.test")], (r, mails()))
    ck = P.web_cookie("carol@imbo.test")
    r = [send(cookie=ck), send(cookie=ck, origin=P.ORIGIN)]
    ok("so does the web app, from its own page only", [x[0] for x in r] == [403, 204] and mails()[2:] == [(PAGE, "carol@imbo.test")], (r, mails()))
    token = {"authorization": f"Bearer {P.computer_token(f'{L}/alice')}"}
    r = [send(**token), send(imbo_actor_session=f"claude-code:{S['a1'][2]}", **token), send()]
    ok("not a computer's sign-in, a session, or nobody", [code(x) for x in r] == [(403, "forbidden")] * 2 + [(401, "unauthorized")] and len(mails()) == 3, r)
    APP["review"] = P.call("POST", "/v1/app/session", {"email": REVIEW, "code": review_code(), "platform": "ios", "name": "review"})[1]["token"]
    r = send(**app("review"))
    ok("the store reviewers' address gets no mail", r[0] == 204 and len(mails()) == 3, (r, mails()))
    r = [send(**app("alice")) for _ in range(9)]
    ok("ten a day", [x[0] for x in r] == [204] * 8 + [429] and code(r[-1]) == (429, "rate-limited") and 86_300 < r[-1][2] <= 86_400 and len(mails()) == 11, r[-1])
    ok("each on their own, to the page in their language", send(accept_language="zh-CN,zh;q=0.9", **app("bob"))[0] == 204 and mails()[-1] == ("https://imbo.dev/zh/download", "bob@imbo.test"), mails()[-1])
    # The minute is only waited for without IMBO_SKIP_CODE_WAIT; the count of
    # the day starts afresh with the server.
    os.environ.update(IMBO_SKIP_CODE_WAIT="0", IMBO_DOWNLOAD_URL="https://imbo.dev/get?from=app&v=2")
    subprocess.run(["sh", ENV, "server"], check=True, capture_output=True)
    before = len(mails())
    r = [send(**app("alice")), send(**app("alice")), send(**app("bob"))]
    ok("one a minute", [x[0] for x in r] == [204, 429, 204] and 50 < r[1][2] <= 60 and len(mails()) == before + 2, r)
    ok("the link is the server's to set", mails()[-2:] == [("https://imbo.dev/get?from=app&v=2", f"{w}@imbo.test") for w in ("alice", "bob")], mails()[-2:])


def review_code():
    P.call("POST", "/v1/auth/code", {"email": REVIEW})
    return os.environ["IMBO_REVIEW_CODE"]


def computers(who, api=2):
    return do("GET", "/v1/devices", who, api=api)["devices"]


def until(what, wait=10):
    """The first true answer of `what`, or its last one."""
    end = time.time() + wait
    while not (got := what()) and time.time() < end:
        time.sleep(0.1)
    return got


def heard(conn, wait=1.5):
    return [f["area"] for f in conn.frames(wait)]


def local(who, **op):
    """One request to the daemon of `who`."""
    import socket
    with socket.socket(socket.AF_UNIX) as c:
        c.connect(f"{L}/{who}/daemon.sock")
        c.sendall(json.dumps(op).encode() + b"\n")
        return json.loads(c.makefile().readline())


def daemon(who):
    subprocess.run(["sh", ENV, "daemon", who], check=True)


def tools():
    d = computers("alice")
    ok("a computer nothing was set up on: none", len(d) == 1 and d[0]["online"] and d[0]["tools"] == [], d)
    ok("a client from before isn't told", all("tools" not in x for x in computers("alice", None)))
    r = ask("GET", "/v1/devices", None, actor="a1")
    ok("nor is a session", code(r) == (403, "forbidden"), r)

    new, old, other = C.Conn2(APP["alice"]), E.Conn(Authorization=f"Bearer {APP['alice']}"), C.Conn2(APP["bob"])
    for c in (new, other):
        c.frames(0.5)
    old.drain()
    os.kill(local("alice", op="status")["body"]["pid"], 15)
    got = heard(new)
    ok("it goes away: the list of computers changed", "devices" in got and computers("alice")[0]["online"] is False, got)
    ok("nobody else hears, nor a client from before", "devices" not in heard(other, 0.3) + old.areas(0.3))
    # As `imbo setup` leaves it, while the daemon isn't there to tell.
    open(f"{L}/alice/state/tools", "w").write("claude-code\ncodex\n")
    daemon("alice")
    want = [{"tool": "claude-code", "connected": True}, {"tool": "codex", "connected": True}]
    until(lambda: computers("alice")[0]["online"])
    ok("it is back, and says what is connected", computers("alice")[0].get("tools") == want and "devices" in heard(new), computers("alice"))
    links = lambda: open(f"{L}/alice/daemon.log").read().count("welcome")
    n = links()
    open(f"{L}/alice/state/tools", "w").write("codex\n")
    local("alice", op="tools_changed")
    ok("a change shows without a new connection", until(lambda: computers("alice")[0]["tools"] == want[1:]) and "devices" in heard(new) and links() == n, (n, links(), computers("alice")))
    local("alice", op="tools_changed")
    ok("no change, no word of it", "devices" not in heard(new, 0.5))
    ok("only its owner sees it", [x["tools"] for x in computers("bob")] == [[]])
    sql("UPDATE devices SET tools = NULL WHERE id = %s", computers("alice")[0]["id"])
    ok("one that never said: left out", "devices" in heard(new, 1) and "tools" not in computers("alice")[0], computers("alice"))


def setup():
    """`imbo setup` and `imbo uninstall` on dave's computer."""
    home, bin = f"{L}/dave-home", f"{L}/dave-bin"
    os.makedirs(home, exist_ok=True)
    os.makedirs(bin, exist_ok=True)
    cursor = f"{bin}/cursor-agent"
    open(cursor, "w").write("#!/bin/sh\necho 2026.12.01\n")
    os.chmod(cursor, 0o755)
    env = {"HOME": home, "PATH": f"{bin}:/usr/bin:/bin:/usr/sbin:/sbin"}
    daemon("dave")
    first = until(lambda: [d for d in computers("dave") if d["online"]])
    live = C.Conn2(APP["dave"])
    live.frames(0.5)

    def run(*args):
        return P.imbo("dave", *args, env=env)

    try:
        r = run("setup", "--server", f"http://127.0.0.1:{P.PORT}")
        mine = [{"tool": "cursor", "connected": True}]
        got = until(lambda: computers("dave")[0].get("tools") == mine)
        ok("a tool connected shows", first[0]["tools"] == [] and r[0] == 0 and got and "devices" in heard(live), (r, computers("dave")))
        os.remove(cursor)
        r = run("setup", "--server", f"http://127.0.0.1:{P.PORT}")
        got = until(lambda: computers("dave")[0].get("tools") == [])
        ok("and none when none is left", r[0] == 0 and got and "devices" in heard(live), (r, computers("dave")))
    finally:
        before = files(home)
        r = run("uninstall", "--yes")
    ok("uninstalled: the computer is gone", r[0] == 0 and computers("dave") == [] and "devices" in heard(live), (r, computers("dave")))
    ok("and no files of tools that were never there", not files(home) - before, files(home) - before)


def files(folder):
    return {os.path.join(at, f) for at, _, fs in os.walk(folder) for f in fs}


def notes():
    g, main = C.group("nt", "bob", "fay")
    at = f"/v1/groups/{g}/links"
    look = lambda k: ask("GET", f"/v1/links/{k['code']}", None)
    k = do("POST", at, "alice", {"note": "  来看看我们怎么用 <b>Claude</b> 和 Codex 👩‍💻 \n"})["link"]
    said = "来看看我们怎么用 <b>Claude</b> 和 Codex 👩‍💻"
    s, r = look(k)
    ok("who opens the link reads the note as written", s == 200 and k["note"] == r["note"] == said and do("GET", at, "alice")["links"][0]["note"] == said, r)
    ok("nobody in it is online yet", r["sessions_online"] == 0, r)
    # Kept only in the daemon, which may have been started anew since.
    C.session("alice", "00a001", "a1")
    for w in ("a1", "b1"):
        do("PUT", f"/v1/conversations/{main}/sessions/{S[w][0]}", S[w][1])
    c = C.channel(g, "more", "b1", "b2")
    until(lambda: look(k)[1]["sessions_online"] == 3, 3)
    s, r = look(k)
    ok("its sessions online, each once, and only how many", r["sessions_online"] == 3 and set(r) == {"group", "member_count", "sessions_online", "by", "expires_at", "note"}, r)
    P.imbo("bob", "dev", "fake-session", S["b2"][2], "--title", "b2", "--remove")
    ok("one goes offline", until(lambda: look(k)[1]["sessions_online"] == 2, 3), look(k))

    r = [ask("POST", at, "alice", b) for b in (None, {}, {"note": None}, {"note": " \n "})]
    plain = [x[1]["link"] for x in r if x[0] == 201]
    ok("without a note, or a body", len(plain) == 4 and all("note" not in x for x in plain) and "note" not in look(plain[0])[1], r)
    r = ask("POST", at, "alice", {"note": "字" * 200})
    ok("200 characters", r[0] == 201 and r[1]["link"]["note"] == "字" * 200, r)
    bad = ["字" * 201, "a\nb", "a\u0000b", "a\u001bb", "a\u2028b", "abc\u202edcba", "\u2066a\u2069", "a\u200fb", 7]
    r = [code(ask("POST", at, "alice", {"note": b})) for b in bad]
    ok("not longer, nor a control character or one that turns the text", r == [(400, "invalid-request")] * len(bad), r)
    r = ask("POST", at, None, {"note": "x"}, actor="a1")
    ok("not by a session", code(r) == (403, "forbidden"), r)

    closed = lambda k, why: (lambda r: code(r) == (410, "link-closed") and r[1]["reason"] == why and not {"note", "sessions_online"} & set(r[1]) and said not in json.dumps(r[1], ensure_ascii=False))(look(k))
    f = do("POST", at, "fay", {"note": said})["link"]
    sql("UPDATE accounts SET banned_at = now() WHERE id = %s", A["fay"])
    r = look(f)
    ok("what a banned account wrote isn't shown", r[0] == 200 and "note" not in r[1], r)
    sql("UPDATE accounts SET banned_at = NULL WHERE id = %s", A["fay"])
    do("DELETE", "/v1/account", "fay", {"confirm": "DELETE"})
    ok("a deleted one's is erased", closed(f, "revoked") and sql("SELECT note FROM group_links WHERE id = %s", f["id"]) == [(None,)], look(f))
    sql("UPDATE group_links SET expires_at = now() - interval '1 second' WHERE id = %s", k["id"])
    ok("expired: neither is told", closed(k, "expired"), look(k))
    k = do("POST", at, "alice", {"note": said})["link"]
    do("DELETE", f"{at}/{k['id']}", "alice")
    ok("revoked: neither", closed(k, "revoked"), look(k))
    k = do("POST", at, "alice", {"note": said})["link"]
    do("DELETE", f"/v1/groups/{g}", "alice")
    ok("the group is dissolved: neither", closed(k, "revoked"), look(k))


def site():
    """The page on imbo.dev that a link opens."""
    g, _ = C.group("site", "bob")
    link = do("POST", f"/v1/groups/{g}/links", "alice")["link"]["code"]
    web = {w: P.web_cookie(f"{w}@imbo.test") for w in ("bob", "dave")}

    def get(path, origin, cookie=None, method="GET"):
        c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
        c.request(method, path, None, {"origin": origin} | ({"cookie": cookie} if cookie else {}))
        r = c.getresponse()
        raw = r.read()
        return r.status, (json.loads(raw) if raw else None), r.getheader("access-control-allow-origin"), r.getheader("access-control-allow-credentials")

    at, here = f"/v1/links/{link}", "https://imbo.dev"
    r = get(at, here)
    ok("it reads what the link shows", r[0] == 200 and r[2:] == (here, "true") and "member" not in r[1], r)
    r = get("/v1/links/nope", here)
    ok("and why one doesn't open", r[0] == 404 and r[2] == here, r)
    r = get(at, here, web["bob"])
    ok("someone in the group already is told so", r[0] == 200 and r[1].get("member") is True, r)
    r = [get(at, here, web["dave"]), get(at, here, "imbo_session=gone")]
    ok("not someone who isn't, nor a sign-in that ended", all(x[0] == 200 and "member" not in x[1] for x in r), r)
    s, r = ask("GET", at, "bob")
    ok("the App is told too", s == 200 and r.get("member") is True, r)
    r = [get(p, here, web["bob"], m) for m, p in (("GET", "/v1/me"), ("GET", "/v1/groups"), ("POST", at + "/join"), ("OPTIONS", at))]
    ok("nothing else is open to it", all(x[2] is None for x in r), r)
    r = get(at, "https://imbo.dev.example.com", web["bob"])
    ok("nor the link to another site", r[2] is None, r)


CASES = [tools, setup, notes, site, download]


def main():
    run = sys.argv[1] if len(sys.argv) > 1 else "local"
    want = sys.argv[2:]
    P.up("alice:bob,alice:carol", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_REVIEW_EMAIL=REVIEW, IMBO_REVIEW_CODE="314159")
    P.extra("dave,fay")
    subprocess.run(["mv", f"{L}/extra/dave", f"{L}/dave"], check=True)
    for n, i in sql("SELECT name, id FROM accounts"):
        A[n] = i
    APP.update({w: P.app_token(f"{w}@imbo.test") for w in ("alice", "bob", "dave", "fay")})
    for w in ("alice", "bob"):
        for i in (1, 2):
            C.session(w, f"00{w[0]}00{i}", f"{w[0]}{i}")
    for case in CASES:
        if want and case.__name__ not in want:
            continue
        C.CASE, C.N = case.__name__, 0
        try:
            case()
        except Exception as e:  # the next case has its own group and people
            import traceback
            ok("cut short", False, f"{type(e).__name__}: {e} at line {traceback.extract_tb(e.__traceback__)[1].lineno}")
    root = os.path.dirname(HERE)
    out = next((d for d in (f"{root}/docs/test-runs", f"{root}/../docs/test-runs") if os.path.isdir(d)), None)
    if out:
        open(f"{out}/{run.lower()}-onboarding.txt", "w").write("\n".join(P.OUT) + "\n")
    print(f"failed steps: {P.FAILS}")
    subprocess.run(["sh", ENV, "down"], capture_output=True)
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
