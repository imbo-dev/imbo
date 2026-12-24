#!/usr/bin/env python3
"""The desktop App's sign-in, against the local server: by email code, with the
account this computer already has, that sign-in confirmed to be the person,
switching accounts with a session open, with the server out of reach or no
room on this computer, signing out from either end, and FLOW-QR in both
directions; and what its lists and lookups carry that older clients don't get.

    export IMBO_TEST_HOME=/tmp/imbo-l IMBO_TEST_PORT=18420
    . crates/scripts/local-env.sh
    python3 crates/scripts/desktop-login-tests.py          # about half a minute
    python3 crates/scripts/desktop-login-tests.py expiry   # codes running out, two minutes

Starts its own server and leaves it up for `expiry`; `local-env.sh down` ends
it. Exits 1 when any step failed. Needs psql.
"""

import http.client
import json
import os
import pty
import re
import select
import signal
import socket
import subprocess
import sys
import threading
import time

L = os.environ["L"]
PORT = int(os.environ["IMBO_TEST_PORT"])
IMBO = os.environ["IMBO"]
ENV = os.path.join(os.path.dirname(os.path.abspath(__file__)), "local-env.sh")
LOG = f"{L}/server.log"
FAILS = 0
MAC = {"name": "Studio", "platform": "macos-aarch64", "os": "macOS 27.2", "client_version": "2.0.0"}
PHONE = {"name": "iPhone 18", "platform": "ios", "os": "iOS 27", "client_version": "2.0.0"}


def call(method, path, body=None, token=None, ip=None, timeout=40, api=None):
    h = {"content-type": "application/json"}
    if api:
        h["imbo-api"] = str(api)
    if token:
        h["authorization"] = f"Bearer {token}"
    if ip:
        h["x-forwarded-for"] = ip
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=timeout)
    c.request(method, path, body=json.dumps(body) if body is not None else None, headers=h)
    r = c.getresponse()
    raw = r.read()
    c.close()
    return r.status, (json.loads(raw) if raw else None)


def check(what, ok, got=None):
    global FAILS
    print(("PASS " if ok else "FAIL ") + what + ("" if ok else f"  got {got}"), flush=True)
    FAILS += not ok


def problem(r, status, kind):
    return r[0] == status and (r[1] or {}).get("type") == f"/errors/{kind}"


def codes(email):
    pat = re.compile(rf"mail-log-only code=(\d{{6}}) email={re.escape(email)}$")
    return [m.group(1) for m in map(pat.search, open(LOG, errors="replace")) if m]


def code_for(email):
    before = len(codes(email))
    assert call("POST", "/v1/auth/code", {"email": email})[0] == 202
    return new_code(email, before)


def new_code(email, before):
    until(lambda: len(codes(email)) > before)
    return codes(email)[-1]


def until(f, seconds=10):
    end = time.time() + seconds
    while time.time() < end:
        v = f()
        if v:
            return v
        time.sleep(0.1)
    return f()


def desktop(email, name=None):
    r = call("POST", "/v1/app/session",
             {"email": email, "code": code_for(email), "name": name, "platform": "macos", "device": MAC})
    assert r[0] == 200, r
    return r[1]


def phone(email, name=None):
    r = call("POST", "/v1/app/session", {"email": email, "code": code_for(email), "name": name, "platform": "ios"})
    assert r[0] == 200, r
    return r[1]


def daemon(home, **req):
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(40)
    s.connect(f"{L}/{home}/daemon.sock")
    s.sendall(json.dumps(req).encode() + b"\n")
    return json.loads(s.makefile().readline())


def status(home):
    return daemon(home, op="status")["body"]


def hand_over(home, login):
    a, d = login["account"], login["device"]
    return daemon(home, op="sign_in", server=f"http://127.0.0.1:{PORT}", token=d["token"], device_id=d["id"],
                  account_id=a["id"], name=a["name"], email=a["email"])


def connected(home, account):
    def f():
        s = status(home)
        return s["connected"] and (s["account"] or {}).get("id") == account and s
    return until(f)


def agent(token, sid):
    s, b = call("GET", "/v1/agents", token=token)
    assert s == 200, (s, b)
    return next((a for a in b["agents"] if a["session_id"] == sid), None)


def alive(token):
    return call("GET", "/v1/me", token=token)[0]


class Wait(threading.Thread):
    """A long poll running beside the test."""

    def __init__(self, secret, seen):
        super().__init__(daemon=True)
        self.args, self.r = {"secret": secret, "seen": seen}, None
        self.start()
        time.sleep(0.2)

    def run(self):
        t = time.time()
        self.r = call("POST", "/v1/qr/wait", self.args)
        self.took = time.time() - t

    def get(self):
        self.join(35)
        return self.r


def show(purpose, token=None, ip=None):
    s, b = call("POST", "/v1/qr", {"for": purpose, "device": MAC}, token, ip)
    assert s == 201, (s, b)
    b["code"] = b["url"].rsplit("/", 1)[1]
    return b


def scan(code, token=None, device=None, ip=None, **more):
    return call("POST", "/v1/qr/scan", {"code": code, "device": device, **more}, token, ip)


def answer(secret, allow, token):
    return call("POST", "/v1/qr/answer", {"secret": secret, "allow": allow}, token)


def wait(secret, seen=None):
    return call("POST", "/v1/qr/wait", {"secret": secret, "seen": seen})


def sql(q):
    port = open(f"{L}/server/pg/pgdata/postmaster.pid").read().splitlines()[3].strip()
    subprocess.run(["psql", "-qX", f"postgres://postgres@127.0.0.1:{port}/postgres", "-c", q], check=True)


class Live:
    """The raw bytes of `/v1/events`; its text frames come unmasked."""

    def __init__(self, token):
        self.sock = socket.create_connection(("127.0.0.1", PORT), timeout=5)
        self.sock.sendall((f"GET /v1/events HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nUpgrade: websocket\r\n"
                           "Connection: Upgrade\r\nSec-WebSocket-Key: MDEyMzQ1Njc4OWFiY2RlZg==\r\n"
                           f"Sec-WebSocket-Version: 13\r\nAuthorization: Bearer {token}\r\n\r\n").encode())
        self.quiet(0.5)

    def quiet(self, seconds):
        self.hears(b"\0nothing", seconds)

    def hears(self, what, seconds=3):
        end, got = time.time() + seconds, b""
        while what not in got and (left := end - time.time()) > 0:
            self.sock.settimeout(left)
            try:
                got += self.sock.recv(4096)
            except socket.timeout:
                break
        return what in got


def by_email():
    print("-- email code")
    email = "mac@example.com"
    code = code_for(email)
    base = {"email": email, "code": code, "platform": "macos"}
    check("a computer without its details is refused", problem(call("POST", "/v1/app/session", base), 400, "invalid-request"))
    r = call("POST", "/v1/app/session", {**base, "device": MAC})
    check("a new account is asked for a name", problem(r, 422, "name-required"), r)
    r = call("POST", "/v1/app/session", {**base, "device": MAC, "name": "Lin"})
    check("the same code then signs in, daemon included", r[0] == 200 and r[1]["new_account"] and r[1]["device"]["token"], r)
    a = r[1]
    check("both halves work", (alive(a["token"]), alive(a["device"]["token"])) == (200, 200))
    d = call("GET", "/v1/devices", token=a["token"])[1]["devices"]
    check("one computer listed, by its name", [x["name"] for x in d] == ["Studio"], d)
    check("the desktop may read its chats", call("GET", "/v1/conversations", token=a["token"])[0] == 200)
    return a


def switching(a):
    print("-- one sign-in for App and daemon, switching accounts")
    subprocess.run(["bash", ENV, "daemon", "desk"], check=True)
    until(lambda: os.path.exists(f"{L}/desk/daemon.sock"))
    s = status("desk")
    check("the daemon starts signed out", not s["logged_in"] and s["account"] is None, s)
    sid = "99999999-aaaa-bbbb-cccc-000000000001"
    daemon("desk", op="fake_session", tool="claude-code", session_id=sid, title="pay-gateway")
    r = hand_over("desk", a)
    check("it takes the App's sign-in", r["ok"] and connected("desk", a["account"]["id"]), r)
    check("the open session shows under this account", until(lambda: (agent(a["token"], sid) or {}).get("online")))

    b = desktop("mac2@example.com", "Mei")
    live = Live(b["token"])
    hand_over("desk", b)
    check("other sign-ins of the account hear of the computer at once", live.hears(b"agents"))
    check("the daemon moves to the other account", connected("desk", b["account"]["id"]), status("desk"))
    check("the open session now belongs to it", until(lambda: (agent(b["token"], sid) or {}).get("online")))
    check("both halves of the old sign-in ended", (alive(a["token"]), alive(a["device"]["token"])) == (401, 401))
    old = phone("mac@example.com")
    check("and the session is offline there", agent(old["token"], sid)["online"] is False)

    # Back and forth quickly: the last one counts.
    logins = [desktop("mac@example.com"), desktop("mac2@example.com"), desktop("mac@example.com")]
    for x in logins:
        hand_over("desk", x)
    check("three switches in a row end on the last", connected("desk", a["account"]["id"]), status("desk"))
    last = logins[-1]
    check("with only that sign-in alive", [alive(x["token"]) for x in logins] == [401, 401, 200])
    time.sleep(1)
    check("and it stays connected", status("desk")["connected"])
    return last, old, sid


def existing(a):
    print("-- the account this computer already has")
    s = status("desk")
    check("the daemon says who", s["account"]["name"] == "Lin" and s["account"]["email"] == "mac@example.com", s["account"])
    ask = lambda: daemon("desk", op="call", method="POST", path="/v1/app/session/computer")
    r = ask()
    one = r["body"]
    check("an App sign-in without a code", r["ok"] and alive(one["token"]) == 200 and one.get("device") is None, r)
    check("the one made with a code stays", alive(a["token"]) == 200)
    two = ask()["body"]
    check("asked again, only the newest of these is good", (alive(one["token"]), alive(two["token"]), alive(a["token"])) == (401, 200, 200))
    r = daemon("desk", op="call", method="POST", path="/v1/app/session/computer", actor="claude-code:99999999-aaaa-bbbb-cccc-000000000001")
    check("a session can't ask for one", not r["ok"], r)
    r = call("POST", "/v1/app/session/computer", token=two["token"])
    check("nor can an App", r[0] == 403, r)


def confirming(ph):
    """The person shows who they are where the App only had the computer's word."""
    print("-- confirming it's you")
    made = lambda: daemon("desk", op="call", method="POST", path="/v1/app/session/computer")["body"]["token"]
    unsure = lambda t: problem(call("POST", "/v1/me/email/code", {"email": "new@example.com"}, t), 403, "owner-unconfirmed")
    computers = lambda: [d["id"] for d in call("GET", "/v1/devices", token=ph["token"])[1]["devices"]]
    daemons = re.search(r'^token = "(.*)"', open(f"{L}/desk/credentials").read(), re.M).group(1)
    mail = lambda email, code, t: call("POST", "/v1/app/session", {"email": email, "code": code, "platform": "macos"}, t)
    had, one = computers(), made()
    check("a sign-in made of the computer's isn't the person", unsure(one) and alive(one) == 200)
    r = mail("mac2@example.com", code_for("mac2@example.com"), one)
    check("another account's email doesn't confirm it", problem(r, 409, "other-account"), r)
    code = code_for("mac@example.com")
    r = mail("mac@example.com", "000000" if code != "000000" else "000001", one)
    check("nor does a wrong code", r[0] >= 400 and unsure(one), r)
    r = mail("mac@example.com", code, one)
    two = (r[1] or {}).get("token")
    check("the emailed code does: a new sign-in, no computer added", r[0] == 200 and "device" not in r[1] and not unsure(two) and computers() == had, r)
    check("the one before ends, the daemon's stays", (alive(one), alive(two), alive(daemons)) == (401, 200, 200) and status("desk")["connected"])
    three = made()
    check("another made of the computer's leaves it alone", alive(two) == 200 and unsure(three))

    r = call("POST", "/v1/qr", {"for": "phone", "device": MAC}, three)
    check("one that isn't the person signs no phone in", problem(r, 403, "owner-unconfirmed"), r)
    q = show("computer", three)
    r = scan(q["code"], phone("mac2@example.com")["token"])
    check("a phone of another account can't confirm it", problem(r, 409, "other-account"), r)
    p = scan(q["code"], ph["token"])
    check("the phone is told what it is for", p[0] == 200 and p[1]["confirm"] is True and p[1]["computer"]["name"] == "Studio", p)
    w = Wait(q["secret"], "scanned")
    answer(p[1]["secret"], True, ph["token"])
    b = w.get()[1]
    si = b.get("sign_in") or {}
    check("the phone's yes confirms it, no computer added", b["state"] == "done" and "device" not in si and not unsure(si.get("token")) and computers() == had, b)
    check("the ones before end, the daemon's stays", (alive(two), alive(three), alive(daemons)) == (401, 401, 200) and status("desk")["connected"])
    return si


def signing_out(a, old, sid):
    print("-- signing out")
    call("PATCH", "/v1/me", {"name": "Lin L"}, a["token"])
    daemon("desk", op="reload")
    check("a new name reaches the daemon", until(lambda: status("desk")["account"]["name"] == "Lin L"), status("desk"))
    r = daemon("desk", op="sign_out")
    s = status("desk")
    check("through the daemon", r["ok"] and not s["logged_in"] and s["account"] is None and not os.path.exists(f"{L}/desk/credentials"), s)
    check("the App's half ends with it", alive(a["token"]) == 401)
    b = desktop("mac@example.com")
    hand_over("desk", b)
    connected("desk", b["account"]["id"])
    check("in again, session back", until(lambda: agent(old["token"], sid)["online"]))
    check("the App's own sign-out", call("DELETE", "/v1/app/session", token=b["token"])[0] == 204)
    check("ends the daemon's half", alive(b["device"]["token"]) == 401 and until(lambda: not status("desk")["logged_in"]))
    b = desktop("mac@example.com")
    hand_over("desk", b)
    connected("desk", b["account"]["id"])
    r = call("DELETE", f"/v1/devices/{b['device']['id']}", token=old["token"])
    check("removed from the phone", r[0] == 204 and alive(b["token"]) == 401 and until(lambda: not status("desk")["logged_in"]), r)


def terminal():
    print("-- imbo login in a terminal")
    a = desktop("mac@example.com")
    hand_over("desk", a)
    connected("desk", a["account"]["id"])
    before = len(codes("mac2@example.com"))
    pid, fd = pty.fork()
    if pid == 0:
        os.environ["IMBO_HOME"] = f"{L}/desk"
        os.execv(IMBO, [IMBO, "login", "--email", "mac2@example.com"])
    out = b""

    def read(needle, seconds=15):
        nonlocal out
        end = time.time() + seconds
        while time.time() < end and needle not in out:
            if select.select([fd], [], [], 0.2)[0]:
                try:
                    out += os.read(fd, 4096)
                except OSError:
                    break
        return needle in out

    read(b"Code from the email")
    os.write(fd, new_code("mac2@example.com", before).encode() + b"\r")
    check("signs in", read(b"Signed in as"), out[-300:])
    os.waitpid(pid, 0)
    check("the daemon follows", until(lambda: (status("desk")["account"] or {}).get("name") == "Mei"), status("desk"))
    check("the sign-in it replaced ended, App included", (alive(a["token"]), alive(a["device"]["token"])) == (401, 401))


def qr_computer(ph):
    print("-- a phone signs a computer in")
    q = show("computer", ip="203.0.113.9")
    check("a code to show for two minutes", q["url"].startswith("https://imbo.dev/q/") and q["expires_in_s"] == 120, q)
    w = Wait(q["secret"], "shown")
    r = scan(q["code"], ph["token"], ip="203.0.113.9", later="unknown fields are fine")
    check("the phone sees which computer, same network", r[0] == 200 and r[1]["computer"] == {"name": "Studio", "os": "macOS 27.2"} and r[1]["same_network"] and r[1]["for"] == "computer", r)
    p = r[1]
    s, b = w.get()
    check("the computer sees who scanned, at once", b["state"] == "scanned" and b["account"]["id"] == ph["account"]["id"] and not b["account"].get("email") and w.took < 2, b)
    again = scan(q["code"], ph["token"], ip="198.51.100.7")
    check("the same phone may scan again; the network is compared anew", again[0] == 200 and again[1]["same_network"] is False, again)
    check("it is for signing the computer in", "confirm" not in again[1], again)
    p = again[1]
    other = phone("mac2@example.com")
    check("another phone may not", problem(scan(q["code"], other["token"]), 409, "qr-used"))
    check("nobody else can agree", problem(answer(p["secret"], True, other["token"]), 409, "qr-wrong-side"))
    check("nor the computer itself", problem(answer(q["secret"], True, ph["token"]), 409, "qr-wrong-side"))
    check("nor anyone signed out", answer(p["secret"], True, None)[0] == 401)
    w = Wait(q["secret"], "scanned")
    check("the phone agrees", answer(p["secret"], True, ph["token"])[0] == 204)
    s, b = w.get()
    si = b.get("sign_in") or {}
    check("the computer is signed in, both halves", b["state"] == "done" and si["account"]["id"] == ph["account"]["id"] and (alive(si["token"]), alive(si["device"]["token"])) == (200, 200), b)
    check("a lost reply can be asked for again", wait(q["secret"])[1].get("sign_in") == si)
    check("the phone sees it went through, not the sign-in", wait(p["secret"])[1]["state"] == "done" and "sign_in" not in wait(p["secret"])[1])
    check("agreeing twice is harmless", answer(p["secret"], True, ph["token"])[0] == 204)
    check("a code works once", problem(scan(q["code"], ph["token"]), 409, "qr-used"))
    n = [d["name"] for d in call("GET", "/v1/devices", token=ph["token"])[1]["devices"]]
    check("one computer was added", n.count("Studio") == 1, n)

    q = show("computer")
    p = scan(q["code"], ph["token"])[1]
    w = Wait(q["secret"], "scanned")
    answer(p["secret"], False, ph["token"])
    b = w.get()[1]
    check("refused: told so, nothing signed in", b["state"] == "refused" and "sign_in" not in b, b)
    check("agreeing afterwards does nothing", problem(answer(p["secret"], True, ph["token"]), 409, "qr-used"))
    q = show("computer")
    check("a phone that isn't signed in can't use it", problem(scan(q["code"], device=PHONE), 409, "qr-wrong-side"))
    check("a computer can't scan", problem(scan(q["code"], si["token"]), 409, "qr-wrong-side"))
    check("an unknown code", problem(scan("nope", ph["token"]), 410, "qr-expired"))
    check("a signed-in computer needs none", problem(call("POST", "/v1/qr", {"for": "computer", "device": MAC}, si["token"]), 409, "qr-wrong-side"))
    banned = phone("banned@example.com", "Ban")
    q5 = show("computer")
    p5 = scan(q5["code"], banned["token"])[1]
    answer(p5["secret"], True, banned["token"])
    sql(f"UPDATE accounts SET banned_at = now() WHERE id = {banned['account']['id']}")
    r = wait(q5["secret"], "scanned")
    check("an account banned in between is not signed in", problem(r, 403, "account-banned"), r)
    q6 = show("computer", ip="2001:db8:1:2::1")
    check("IPv6 is compared by network", scan(q6["code"], ph["token"], ip="2001:db8:1:2:9:9:9:9")[1]["same_network"])
    return si


def qr_phone(mac, ph):
    print("-- a computer signs a phone in")
    check("only a signed-in desktop shows this code", call("POST", "/v1/qr", {"for": "phone", "device": MAC})[0] == 401
          and call("POST", "/v1/qr", {"for": "phone", "device": MAC}, ph["token"])[0] == 401)
    q = show("phone", mac["token"], ip="203.0.113.9")
    check("a signed-in phone is told so, the code stays good", problem(scan(q["code"], ph["token"]), 409, "qr-wrong-side"))
    w = Wait(q["secret"], "shown")
    r = scan(q["code"], device=PHONE, ip="203.0.113.9")
    check("the phone sees which computer", r[0] == 200 and r[1]["for"] == "phone" and r[1]["computer"]["name"] == "Studio", r)
    p = r[1]
    b = w.get()[1]
    check("the computer sees which phone", b["state"] == "scanned" and b["phone"] == {"name": "iPhone 18", "os": "iOS 27"} and b["same_network"], b)
    check("a second phone can't take it", problem(scan(q["code"], device=PHONE), 409, "qr-used"))
    check("the phone can't agree for itself", problem(answer(p["secret"], True, ph["token"]), 409, "qr-wrong-side"))
    w = Wait(p["secret"], "scanned")
    check("the computer agrees", answer(q["secret"], True, mac["token"])[0] == 204)
    b = w.get()[1]
    si = b.get("sign_in") or {}
    check("the phone is signed in", b["state"] == "done" and alive(si.get("token")) == 200 and "device" not in si, b)
    check("and stays so when the computer signs out", call("DELETE", "/v1/app/session", token=mac["token"])[0] == 204 and alive(si["token"]) == 200)


def lists():
    print("-- what the desktop's lists carry")
    a, b = desktop("ana@example.com", "Ana"), desktop("ben@example.com", "Ben")
    x, y = a["account"]["id"], b["account"]["id"]
    get = lambda path, who=a, api=2: call("GET", path, token=who["token"], api=api)
    hand_over("desk", a)
    connected("desk", x)
    d = until(lambda: next((d for d in get("/v1/devices")[1]["devices"] if d.get("online")), None))
    check("a connected computer: online, its system", d and d["os"] == "macOS 27.2", d)
    d = get("/v1/devices", b)[1]["devices"][0]
    check("one whose daemon isn't there: offline", d["online"] is False, d)
    d = get("/v1/devices", api=None)[1]["devices"][0]
    check("older clients get neither", "online" not in d and "os" not in d, d)

    find = lambda q, who=a: get(f"/v1/accounts/find?q={q}", who)
    r = find("BEN%40example.com")
    check("found by email, any case", r[0] == 200 and r[1]["account"]["id"] == y and (r[1]["contact"], r[1]["asked"]) == (False, False), r)
    check("no email in the answer", not r[1]["account"].get("email"), r)
    check("found by ID", find(y)[1]["account"]["name"] == "Ben")
    check("nobody", [find(q)[1].get("account") for q in ("nobody%40example.com", 1, "Ben")] == [None] * 3)
    check("not oneself", (find(x)[1] or {}).get("type") == "/errors/cannot-add-self", find(x))

    call("POST", "/v1/contacts/requests", {"account_id": y, "note": "hi"}, a["token"])
    check("then it says asked", find(y)[1]["asked"])
    g = call("POST", "/v1/groups", {"name": "Lists"}, a["token"], api=2)[1]["group"]["id"]
    asked = get("/v1/requests", b)[1]["requests"]
    call("POST", f"/v1/requests/{asked[0]['id']}/accept", {}, b["token"])
    r = find(y)[1]
    check("and contact once accepted", r["contact"] and not r["asked"], r)
    call("POST", f"/v1/groups/{g}/invites", {"account_id": y}, a["token"])
    r = get("/v1/requests", b)[1]["requests"][0]
    check("an invite says how many are in", r["member_count"] == 1, r)
    r = get("/v1/requests", b, None)[1]["requests"][0]
    check("not to older clients", "member_count" not in r, r)
    r = [get("/v1/contacts", a, v)[1]["contacts"][0] for v in (2, None)]
    check("contacts carry what they may see of mine, to newer clients", "share" in r[0] and "share" not in r[1], r)

    r = lambda q: get(f"/v1/conversations?with={q}")[1]["conversations"]
    check("no chat with them yet", r(y) == [], r(y))
    call("POST", "/v1/messages", {"to": str(y), "body": "hi", "client_msg_id": "lists-0"}, a["token"], api=2)
    c = r(y)
    check("the chat with one person", len(c) == 1 and c[0]["peer"]["id"] == y and c[0]["last"]["body"] == "hi", c)
    check("nor anyone else's", r(1) == [] and get(f"/v1/conversations?with={x}")[1]["conversations"] == [], r(x))

    sid = "99999999-aaaa-bbbb-cccc-000000000009"
    daemon("desk", op="fake_session", tool="claude-code", session_id=sid, title="pay")
    s = until(lambda: agent(a["token"], sid))
    m = call("POST", f"/v1/agents/{s['id']}/messages", {"body": "hello", "client_msg_id": "lists-1"}, a["token"])[1]["message"]["id"]
    call("PUT", f"/v1/messages/{m}/like", None, a["token"])
    mine = lambda v: next(x for x in get("/v1/agents", a, v)[1]["agents"] if x["id"] == s["id"])
    check("a session carries its newest message, to newer clients", mine(2)["last"]["body"] == "hello" and "last" not in mine(None), mine(2))
    r = get(f"/v1/agents/{s['id']}/messages")[1]["messages"][0]
    check("its page carries likes", [l["id"] for l in r["likes"]] == [x], r)


class Full:
    """No room for a sign-in in that Imbo home: a folder is where the file it
    is written to first would go. As root too, which a read-only one doesn't
    stop."""

    def __init__(self, home):
        self.at = f"{L}/{home}/credentials.tmp"

    def __enter__(self):
        os.mkdir(self.at)

    def __exit__(self, *_):
        os.rmdir(self.at)


def mishaps():
    print("-- switching accounts when something fails")
    ana, ben = phone("ana@example.com"), phone("ben@example.com")
    a, b = desktop("ana@example.com"), desktop("ben@example.com")
    x, y = a["account"]["id"], b["account"]["id"]
    halves = lambda who: (alive(who["token"]), alive(who["device"]["token"]))
    hand_over("desk", a)
    connected("desk", x)
    server = int(open(f"{L}/server.pid").read())
    os.kill(server, signal.SIGTERM)
    until(lambda: subprocess.run(["kill", "-0", str(server)], capture_output=True).returncode, 15)
    r, s = hand_over("desk", b), status("desk")
    check("the server is out of reach: switched all the same", r["ok"] and s["logged_in"] and s["account"]["id"] == y and not s["connected"], (r, s))
    subprocess.run(["bash", ENV, "server"], check=True, stderr=subprocess.DEVNULL)
    check("and connected to the new account once it is back", connected("desk", y), status("desk"))
    d = next((d for d in call("GET", "/v1/devices", token=ana["token"], api=2)[1]["devices"] if d["id"] == a["device"]["id"]), {})
    check("the old sign-in stays listed there, offline", d.get("online") is False and halves(a) == (200, 200), (d, halves(a)))
    r = call("DELETE", f"/v1/devices/{a['device']['id']}", token=ana["token"])
    check("until it is removed from the phone, which leaves the new one alone", r[0] == 204 and halves(a) == (401, 401) and status("desk")["connected"], r)

    sid = "99999999-aaaa-bbbb-cccc-000000000010"
    daemon("desk", op="fake_session", tool="claude-code", session_id=sid, title="full")
    until(lambda: (agent(ben["token"], sid) or {}).get("online"))
    c = desktop("ana@example.com")
    out = lambda: not (s := status("desk"))["logged_in"] and not s["connected"]
    with Full("desk"):
        r = hand_over("desk", c)
        p = r.get("problem") or {}
        check("the new sign-in can't be kept: says so", not r["ok"] and p["type"] == "/errors/unavailable"
              and p["detail"].startswith("The sign-in couldn't be saved on this computer"), r)
        check("signed out then, not half of each: the old one ended, its session offline, the new account has none of it",
              until(out) and halves(b) == (401, 401) and until(lambda: not agent(ben["token"], sid)["online"]) and agent(ana["token"], sid) is None, (status("desk"), halves(b)))
        t = subprocess.run([IMBO, "contact", "list"], capture_output=True, text=True, env={**os.environ, "IMBO_HOME": f"{L}/desk"})
        check("a terminal says to sign in again", t.returncode == 1 and "imbo login" in t.stderr + t.stdout, t)
        os.kill(int(open(f"{L}/desk/daemon.pid").read()), signal.SIGTERM)
        until(lambda: not os.path.exists(f"{L}/desk/daemon.sock"))
        subprocess.run(["bash", ENV, "daemon", "desk"], check=True)
        until(lambda: os.path.exists(f"{L}/desk/daemon.sock"))
        check("still signed out after its daemon restarts", until(out), status("desk"))
    r = hand_over("desk", c)
    check("the same sign-in goes in once there is room", r["ok"] and connected("desk", x) and halves(c) == (200, 200), r)


def endings():
    print("-- why a sign-in ended")
    old = "UPDATE {} SET expires_at = now() WHERE account_id = {}"
    why = lambda token: (r := call("GET", "/v1/me", token=token))[0] == 401 and r[1].get("reason")
    a = phone("ends@example.com", "Ends")
    b = desktop("ends@example.com")
    x = a["account"]["id"]
    ears, eyes = Live(a["token"]), Live(b["token"])
    check("nobody by that token", why("imboapp_nobody") == "revoked" and why("imbo_nobody") == "revoked", why("imboapp_nobody"))
    call("DELETE", "/v1/app/session", token=b["token"])
    check("signed out: revoked, its computer too", why(b["token"]) == "revoked" and why(b["device"]["token"]) == "revoked", why(b["token"]))
    sql(old.format("app_sessions", x))
    check("not used for 90 days: expired", why(a["token"]) == "expired", why(a["token"]))
    check("one signed out before that stays revoked", why(b["token"]) == "revoked", why(b["token"]))
    check("an open connection hears why, 4401 and the reason", ears.hears(b"\x11\x31expired", 35))
    check("and why the other one ended", eyes.hears(b"\x11\x31revoked", 35))
    a = phone("ends@example.com")
    check("deleting the account", call("DELETE", "/v1/account", {"confirm": "DELETE"}, a["token"])[0] == 204 and why(a["token"]) == "revoked", why(a["token"]))


def restart(ph):
    print("-- the server restarts")
    q = show("computer")
    p = scan(q["code"], ph["token"])[1]
    subprocess.run(["bash", ENV, "server"], check=True)
    check("the code on screen is gone", problem(wait(q["secret"], "scanned"), 404, "not-found"))
    check("and can't be scanned or agreed to", problem(scan(q["code"], ph["token"]), 410, "qr-expired") and problem(answer(p["secret"], True, ph["token"]), 410, "qr-expired"))
    check("phones stay signed in", alive(ph["token"]) == 200)


def expiry():
    print("-- codes run out")
    ph = phone("old-phone@example.com", "Old")
    a, b, c = show("computer"), show("computer"), show("computer")
    time.sleep(2)
    p = scan(b["code"], ph["token"])[1]
    pc = scan(c["code"], ph["token"])[1]
    answer(pc["secret"], True, ph["token"])
    t = time.time()
    while (r := wait(a["secret"], "shown"))[1]["state"] == "shown":
        pass
    check(f"not scanned in two minutes ({time.time() - t:.0f} s more)", r[1]["state"] == "expired" and 115 < time.time() - t < 122, r)
    check("then it can't be scanned", problem(scan(a["code"], ph["token"]), 410, "qr-expired"))
    r = wait(b["secret"], "scanned")
    check(f"scanned but not answered in two minutes ({time.time() - t:.0f} s)", r[1]["state"] == "expired" and time.time() - t < 125, r)
    check("then agreeing is too late", problem(answer(p["secret"], True, ph["token"]), 410, "qr-expired"))
    n = len(call("GET", "/v1/devices", token=ph["token"])[1]["devices"])
    check("agreed to but never picked up: no computer added", n == 0, n)


def main():
    if sys.argv[1:] == ["expiry"]:
        expiry()
        return
    subprocess.run(["bash", ENV, "down"], check=False)
    subprocess.run(["bash", ENV, "up"], check=True, stdout=subprocess.DEVNULL)
    a = by_email()
    last, old, sid = switching(a)
    existing(last)
    signing_out(confirming(old), old, sid)
    terminal()
    mac = qr_computer(old)
    qr_phone(mac, old)
    lists()
    mishaps()
    endings()
    restart(old)


if __name__ == "__main__":
    main()
    print(f"{FAILS} failed")
    sys.exit(FAILS > 0)
