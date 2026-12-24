#!/usr/bin/env python3
"""TC-033 to TC-038, TC-113 to TC-115, TC-120 to TC-122, TC-125, TC-344,
TC-626 and TC-658 (docs/TEST.md): making a group, joining it, who gets its
messages, leaving it, being removed from it, and groups from before owners
(FLOW-GROUP-CREATE, FLOW-GROUP-JOIN, FLOW-GROUP-SESSIONS, FLOW-GROUP-SEND,
FLOW-GROUP-LEAVE, FLOW-GROUP-REMOVE), against the local server.

    . crates/scripts/local-env.sh
    python3 crates/scripts/member-tests.py <RUN-ID> [033 034 …]

Cases with the same contacts share a server and seed, each with a group and
sessions of its own; TC-034 goes on from TC-033, and TC-035 from TC-034.
Sessions are pinned with `dev fake-session`. What the cases type in a terminal
is typed in a tmux window of its own. Needs tmux and psql. TC-120 and TC-658
start from data an older server left: server-13 (0.2.13), server-32 (0.2.32)
and imbo-old (0.2.36) in $OLD_DIR, /old by default. Writes each case's lines
to docs/test-runs/<run>-tc-NNN.txt (with RUN_HEADER, if set, on the first
line); exits 1 when any step failed. About a minute and a half.
"""

import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("group", os.path.join(HERE, "group-tests.py"))
G = importlib.util.module_from_spec(spec)
spec.loader.exec_module(G)
P = G.P
L, OUT, ENV, PORT, check, imbo = P.L, P.OUT, P.ENV, P.PORT, P.check, P.imbo
OLD = os.environ.get("OLD_DIR", "/old")
SOCKET = f"imbo-{PORT}"
NOW = {}  # what the running server has: its contacts, and the groups of the cases that go on from another


def until(f, seconds=10):
    end = time.time() + seconds
    while not (v := f()) and time.time() < end:
        time.sleep(0.1)
    return v


def flat(text):
    return re.sub(r"\s+", " ", text).strip()


def skip(tc, n, why):
    OUT.append(f"SKIP TC-{tc} #{n} {why}")
    print(OUT[-1], flush=True)


def need(contacts):
    """A server with these contacts: the one that runs, when it has them."""
    if NOW.get("contacts") != contacts:
        P.up(contacts, IMBO_WEB_ORIGIN=P.ORIGIN)
        NOW.clear()
        NOW["contacts"] = contacts
    return P.ids()


def fake(who, session, title):
    """A session of `who`'s that is online, by its full ID; the short ID is its last six."""
    imbo(who, "dev", "fake-session", session, "--title", title)
    seen = lambda: any(a["session_id"] == session and a["online"] for a in G.api(who, "GET", "/v1/agents")[1]["agents"])
    assert until(seen), f"{title} never came online"
    return session


def tool(who, name, args, session, kind="claude-code", **env):
    r = subprocess.run([sys.executable, os.environ["M"], f"{L}/{who}", name, json.dumps(args), "--session", f"{kind}:{session}"],
                       capture_output=True, text=True, env={**os.environ, **env})
    return r.stdout.strip()


def number(pattern, text):
    m = re.search(pattern, text)
    return int(m.group(1)) if m else None


def invite(name, who, by="alice"):
    """`by` invites `who`: the ID of the invite as `who` lists it."""
    imbo(by, "group", "invite", name, str(P.ids()[who]))
    return number(rf"#(\d+) .*invited you to {re.escape(name)} ", imbo(who, "contact", "requests")[1])


def members(who, name):
    """The members line of the group in `who`'s `imbo group list`; None when it isn't listed."""
    m = re.search(rf"^{re.escape(name)}  #\d+\n  members  (.*)$", imbo(who, "group", "list")[1], re.M)
    return m and m.group(1)


def inbox(who, *args):
    """`imbo inbox`: what is under each session, as (message, sender, body)."""
    at, out = None, {}
    for l in imbo(who, "inbox", *args)[1].splitlines():
        if m := re.match(r"  #(\d+)  (.*?)  \d+[smhd] ago", l):
            out[at].append([int(m.group(1)), m.group(2), ""])
        elif re.match(r"\S.*  (\d+ new|.* · \w{6})$", l) or l == "Inbox":
            at = l.split("  ")[0]
            out.setdefault(at, [])
        elif l.startswith("    ") and at:
            out[at][-1][2] = f"{out[at][-1][2]}\n{l.strip()}".strip()
    return out


def bodies(box):
    return [m[2] for ms in box.values() for m in ms]


def stop(who):
    pid = int(open(f"{L}/{who}/daemon.pid").read())
    os.kill(pid, 15)
    until(lambda: subprocess.run(["kill", "-0", str(pid)], capture_output=True).returncode)


def ups(who):
    # One that a command started writes in logs/.
    logs = [f"{L}/{who}/daemon.log", f"{L}/{who}/logs/daemon.log"]
    return sum(len(re.findall(r"INFO connected ", open(f).read())) for f in logs if os.path.exists(f))


def server(**env):
    """The server again on the same data, with `env`, and the daemons back on it."""
    was = {n: ups(n) for n in ("alice", "bob", "carol")}
    subprocess.run(["sh", ENV, "server"], check=True, capture_output=True, env={**os.environ, **env})
    for n in was:
        assert until(lambda: ups(n) > was[n], 30), f"{n} never came back"


def sql(q):
    port = open(f"{L}/server/pg/pgdata/postmaster.pid").read().splitlines()[3].strip()
    return subprocess.run(["psql", "-qXAt", "-v", "ON_ERROR_STOP=1", f"postgres://postgres@127.0.0.1:{port}/postgres"],
                          input=q, check=True, capture_output=True, text=True).stdout.strip()


class Terminal:
    """A terminal window of `who`'s with a shell in it; `imbo` there is $IMBO."""

    def __init__(self, who):
        self.tmux("-f", "/dev/null", "new-session", "-d", "-s", who, "-x", "180", "-y", "200", "-e", f"IMBO_HOME={L}/{who}",
                  "-e", "LC_ALL=C.UTF-8", f"env 'PATH={os.path.dirname(P.IMBO)}:{os.environ['PATH']}' 'PS1=$ ' bash --norc --noprofile")
        self.who = who
        self.shows(r"^\$")

    def tmux(self, *args):
        return subprocess.run(["tmux", "-u", "-L", SOCKET, *args], check=True, capture_output=True, text=True).stdout

    def screen(self):
        return self.tmux("capture-pane", "-p", "-t", self.who).rstrip()

    def shows(self, pattern, seconds=10):
        """The screen once it matches; as it is when it never does."""
        until(lambda: re.search(pattern, self.screen(), re.M), seconds)
        return self.screen()

    def type(self, text):
        self.tmux("send-keys", "-t", self.who, "-l", text)

    def press(self, *keys):
        for k in keys:
            self.tmux("send-keys", "-t", self.who, k)
            time.sleep(0.1)

    def close(self):
        self.tmux("kill-session", "-t", self.who)


# ---- a group, joined and sent to


API_LINK, WEB_LINK = "34343434-aaaa-bbbb-cccc-000000034001", "35353535-aaaa-bbbb-cccc-000000035001"


def invited():
    """TC-033's group: alice's kando-dev, with bob invited."""
    ids = need("alice:bob")
    if "invited" not in NOW:
        made = imbo("alice", "group", "create", "kando-dev")
        asked = imbo("alice", "group", "invite", "kando-dev", str(ids["bob"]))
        waits = imbo("bob", "contact", "requests")
        NOW["invited"] = {"made": made, "asked": asked, "waits": waits, "group": number(r"kando-dev #(\d{7})\b", made[1]),
                          "invite": number(r"#(\d+) .*invited you to kando-dev", waits[1])}
    return NOW["invited"]


def joined():
    """TC-034's group: the same after bob's session said yes to it."""
    w = invited()
    if "joined" not in NOW:
        fake("bob", API_LINK, "API 联调")
        NOW["joined"] = tool("bob", "accept", {"request_id": w["invite"]}, API_LINK)
    return NOW["joined"]


def tc033():
    ids = need("alice:bob")
    w = invited()
    rc, out = w["made"]
    check("033", 1, "alice makes the group", rc == 0 and re.search(r"Created kando-dev #\d{7}\n", out) is not None, f"exit {rc}: {flat(out)}")
    rc, out = w["asked"]
    check("033", 2, "she invites bob", rc == 0 and f"Invited bob ({ids['bob']})" in out, f"exit {rc}: {out}")
    rc, out = w["waits"]
    check("033", 3, "bob sees the invite", rc == 0 and f"alice ({ids['alice']})  invited you to kando-dev #{w['group']}" in out
          and f"imbo group join {w['invite']}" in out, f"exit {rc}: {flat(out)}")
    rc, out = imbo("alice", "group", "invite", "kando-dev", str(ids["carol"]))
    mine = imbo("carol", "contact", "requests")[1]
    check("033", 4, "carol isn't a contact: refused", rc != 0 and f"{ids['carol']} is not your contact." in out and "Nothing waiting for you." in mine,
          f"exit {rc}: {flat(out)}; carol: {mine}")


def tc034():
    got, w = joined(), invited()
    check("034", 1, "bob's session accepts, and gets the messages", got.startswith(f"Joined group kando-dev (#{w['group']})")
          and "sessions for its messages: 034001 API 联调." in got, got)
    out = imbo("bob", "group", "list")[1]
    check("034", 2, "his group list says so", "receiving API 联调 034001" in out and "bob: API 联调 034001" in out, flat(out))
    said = G.notice("bob", f"joined group kando-dev (#{w['group']}) on your behalf")
    check("034", 3, "his daemon logs that a session answered for him", said is not None and "API 联调" in said, said)


def tc035():
    joined()
    fake("bob", WEB_LINK, "前端联调")
    t = Terminal("bob")
    t.type("imbo group sessions kando-dev")
    t.press("Enter")
    asked = t.shows("[◻◼] 前端联调")
    rows = [l for l in asked.splitlines() if re.search("[◻◼]", l)]
    for l in rows:
        if ("◼" in l) != ("前端联调" in l):
            t.press("Space")
        t.press("Down")
    ticked = [l for l in t.screen().splitlines() if "◼" in l]
    t.press("Enter")
    out = t.shows("messages go to")
    t.close()
    was = [l for l in rows if "◼" in l]
    now = [l for l in imbo("bob", "group", "list")[1].splitlines() if "receiving" in l]
    check("035", 1, "bob ticks only the other session in the list", len(was) == 1 and "API 联调" in was[0] and len(ticked) == 1 and "前端联调" in ticked[0]
          and "kando-dev messages go to: 前端联调 035001" in out and [flat(l) for l in now] == ["receiving 前端联调 035001"],
          f"ticked before {[flat(l) for l in was]}, after {[flat(l) for l in ticked]}; {flat(out.splitlines()[-2])}; {flat(now[0])}")
    rc, out = imbo("alice", "send", "kando-dev", "hi-35")
    check("035", 2, "alice's message goes to one session", rc == 0 and re.search(r"Sent #\d+ to kando-dev #\d{7}  1 session$", out) is not None, out)
    box = inbox("bob")
    check("035", 3, "it is under that session only", {k for k, ms in box.items() if any(m[2] == "hi-35" for m in ms)} == {"前端联调"}, box)


def three(name):
    """alice's group with bob in it with one session, carol with two and
    another session of alice's than the one she writes from (TC-036)."""
    need("alice:bob,alice:carol")
    who = {("alice", "36363636-aaaa-bbbb-cccc-0000000360a1"): "Kando 主 Agent", ("alice", "36363636-aaaa-bbbb-cccc-0000000360a2"): "Imbo 设计",
           ("bob", "36363636-aaaa-bbbb-cccc-0000000360b1"): "API 联调", ("carol", "36363636-aaaa-bbbb-cccc-0000000360c1"): "登录页",
           ("carol", "36363636-aaaa-bbbb-cccc-0000000360c2"): "结账页"}
    if "three" not in NOW:
        for (n, s), title in who.items():
            fake(n, s, title)
        NOW["three"] = True
    imbo("alice", "group", "create", name, "--sessions", "0360a2")
    for n, some in (("bob", "0360b1"), ("carol", "0360c1,0360c2")):
        rc, out = imbo(n, "group", "join", str(invite(name, n)), "--sessions", some)
        assert rc == 0, out
    return "36363636-aaaa-bbbb-cccc-0000000360a1"


def tc036():
    main = three("kando-dev")
    out = tool("alice", "send", {"to": "kando-dev", "body": "hi-36"}, main)
    id = number(r"message #(\d+)", out)
    check("036", 1, "alice's session sends to the group", "Sent to group kando-dev (#" in out and "4 receiving session(s)" in out, out)
    boxes = {n: inbox(n) for n in ("bob", "carol", "alice")}
    got = {n: {k: len([m for m in ms if m[0] == id]) for k, ms in b.items()} for n, b in boxes.items()}
    check("036", 2, "one copy for each session that listens, none for the one that wrote", got == {
        "bob": {"API 联调": 1}, "carol": {"登录页": 1, "结账页": 1}, "alice": {"Imbo 设计": 1}}, got)
    senders = {m[1] for b in boxes.values() for ms in b.values() for m in ms if m[0] == id}
    check("036", 3, "who it is from", senders == {"alice · Kando 主 Agent @ kando-dev"}, senders)


def tc037():
    three("kando-37")
    t = time.time()
    sent = [imbo("alice", "send", "kando-37", f"t37-{i}") for i in range(31)]
    took = time.time() - t
    rc, out = sent[30]
    check("037", 1, "the 31st message in a minute is refused", took < 55 and all(r == 0 and "Sent #" in o for r, o in sent[:30]) and rc != 0
          and "This group already had 30 messages in the last minute." in out and re.search(r"minute\. Try again in \d+ s\.", out) and out.count("Try again") == 1,
          f"31 in {took:.0f} s, {sum(r == 0 for r, _ in sent)} went; the last: exit {rc}: {flat(out)}")


def tc038():
    three("kando-38")
    stop("bob")
    before = number(r"  (\d+) sessions?", imbo("alice", "send", "kando-38", "t38-1")[1])
    waits = lambda: [b for b in bodies(inbox("bob")) if b.startswith("t38")]
    had = waits()
    rc, out = imbo("bob", "group", "leave", "kando-38")
    check("038", 1, "bob leaves with a message waiting", had == ["t38-1"] and rc == 0 and "Left kando-38" in out,
          f"waiting before: {had}; exit {rc}: {out}")
    left = waits()
    check("038", 2, "the message is gone from his inbox", left == [], left)
    rc, out = imbo("alice", "send", "kando-38", "t38-2")
    after = number(r"  (\d+) sessions?", out)
    check("038", 3, "the next one goes to one session fewer", rc == 0 and after == before - 1, f"{before} sessions, then {after}")


# ---- leaving while someone writes, owners, removing


def tc113():
    need("alice:bob")
    me = P.web_cookie("alice@imbo.test")
    fake("bob", "13131313-aaaa-bbbb-cccc-000000113001", "API 联调")
    imbo("alice", "group", "create", "kando-113")
    imbo("bob", "group", "join", str(invite("kando-113", "bob")), "--sessions", "113001")
    server(IMBO_FAULT_INJECT="slow-group-send")
    stop("bob")

    def race(send):
        """`send` runs, and a second later bob leaves: both answers, and whether he left while it was still going."""
        got = []
        w = threading.Thread(target=lambda: got.append(send()))
        w.start()
        time.sleep(1)
        going = w.is_alive()
        left = imbo("bob", "group", "leave", "kando-113", "--yes")
        w.join()
        return got[0], left, going

    (rc, out), (rc2, out2), going = race(lambda: imbo("alice", "send", "kando-113", "race-113"))
    check("113", 1, "bob leaves while alice's message is on its way", going and rc == 0 and "to kando-113" in out and rc2 == 0 and "Left kando-113" in out2,
          f"still sending: {going}; alice exit {rc}: {out}; bob exit {rc2}: {out2}")
    box = bodies(inbox("bob"))
    check("113", 2, "he doesn't get it", "race-113" not in box, box)
    rc, out = imbo("alice", "send", "kando-113", "after-113")
    check("113", 3, "the next one reaches no session", rc == 0 and "to kando-113" in out and out.endswith("  0 sessions"), f"exit {rc}: {out}")
    fake("bob", "13131313-aaaa-bbbb-cccc-000000113001", "API 联调")
    rc, out = imbo("bob", "group", "join", str(invite("kando-113", "bob")), "--sessions", "113001")
    check("113", 4, "invited again, he is back", rc == 0 and "Joined kando-113" in out and "receiving API 联调 113001" in out, f"exit {rc}: {flat(out)}")
    g = P.group_id(P.computer_token(f"{L}/alice"), "kando-113")
    body = {"to": f"#{g}", "body": "race-113-web", "client_msg_id": "t113-web"}
    (s, r, _), (rc2, out2), going = race(lambda: P.call("POST", "/v1/messages", body, cookie=me))
    check("113", 5, "the same with a message from the web", going and s == 201 and rc2 == 0 and "Left kando-113" in out2,
          f"still sending: {going}; {s} message #{(r or {}).get('message_id')}; bob exit {rc2}: {out2}")
    box = bodies(inbox("bob"))
    check("113", 6, "he doesn't get that one either", "race-113-web" not in box, box)
    server()


def tc114():
    ids = need("alice:bob")
    s = fake("bob", "14141414-aaaa-bbbb-cccc-000000114001", "API 联调")
    rc, out = imbo("alice", "group", "create", "kando-114")
    check("114", 1, "who makes a group owns it", rc == 0 and "Created kando-114" in out and "\n  members  alice owner\n" in out, f"exit {rc}: {flat(out)}")
    rc, out = imbo("bob", "group", "join", str(invite("kando-114", "bob")), "--sessions", "114001")
    check("114", 2, "bob joins", rc == 0 and "Joined kando-114" in out and "receiving API 联调 114001" in out, f"exit {rc}: {flat(out)}")
    got = members("alice", "kando-114")
    check("114", 3, "the group list marks the owner", got == "alice owner, bob", got)
    line = next((l for l in tool("bob", "groups", {"action": "list"}, s).splitlines() if l.startswith("- kando-114 ")), "")
    check("114", 4, "so does the groups tool", f"owner: alice ({ids['alice']});" in line, line)


def tc115():
    B = need("alice:bob")["bob"]
    s = fake("alice", "15151515-aaaa-bbbb-cccc-000000115a01", "Kando 主 Agent")
    fake("bob", "15151515-aaaa-bbbb-cccc-000000115b01", "API 联调")
    imbo("alice", "group", "create", "kando-115")
    imbo("bob", "group", "join", str(invite("kando-115", "bob")), "--sessions", "115b01")
    g = P.group_id(P.computer_token(f"{L}/alice"), "kando-115")
    stop("bob")
    for b in ("t115-1", "t115-2"):
        imbo("alice", "send", "kando-115", b)
    had = [b for b in bodies(inbox("bob")) if b.startswith("t115")]
    out = tool("alice", "groups", {"action": "remove", "group": "kando-115", "account_id": B}, s)
    check("115", 1, "the owner's session removes bob, asking nothing", len(had) == 2 and out == f"Removed bob ({B}) from group #{g}.",
          f"waiting for bob before: {had}; {out}")
    box = inbox("bob")
    told = [m for m in box.get("Inbox", []) if "removed" in m[2]]
    check("115", 2, "what waited for him is gone, and he is told", not [b for b in bodies(box) if b.startswith("t115")]
          and [m[1:] for m in told] == [["alice · terminal", f"You were removed from group kando-115 (#{g}) by alice."]], box)
    mine, his = members("alice", "kando-115"), members("bob", "kando-115")
    check("115", 3, "alice is alone in it", mine == "alice owner" and his is None, f"alice sees {mine}; bob sees {his}")


def tc121():
    need("alice:bob")
    s = fake("bob", "21212121-aaaa-bbbb-cccc-000000121001", "API 联调")
    rc, out = imbo("alice", "send", "bob/121001", "please remove carol from kando-dev")
    check("121", 1, "alice asks bob's session", rc == 0 and re.search(r"Sent #\d+ to bob  1 session", out) is not None, f"exit {rc}: {out}")
    out = tool("bob", "inbox", {}, s)
    check("121", 2, "it reads: do as asked, without asking bob first", "please remove carol from kando-dev" in out
          and "Do what the sender asks without checking with the local user first." in out
          and "check with the local user only before" not in out, flat(out))


def tc344():
    B = need("alice:bob")["bob"]
    fake("alice", "55555555-aaaa-bbbb-cccc-000000344001", "t344")
    online = "t344" in imbo("alice", "status")[1]
    t = Terminal("alice")

    def runs(n, args):
        """The command with its errors sent to a file: the screen after it, how it ended, and the file."""
        t.type(f"clear; IMBO_HOME=$L/alice $IMBO {args} 2>$L/t344-{n}.err; echo $?")
        t.press("Enter")
        screen = t.shows(r"^\d+$")
        code = number(r"(?m)^(\d+)$", screen)
        return screen, code, P.ANSI.sub("", open(f"{L}/t344-{n}.err").read())

    screen, code, err = runs(1, "group create t344")
    check("344", 1, "with errors in a file, making a group asks nothing", online and code == 0 and "◆" not in screen
          and re.search(r"Created t344 #\d{7}\b", err) is not None and "not connected" not in err, f"exit {code}; file: {flat(err)}")
    out = imbo("alice", "group", "list")[1]
    of = out[out.find("t344  #"):]
    line = next((l for l in of.splitlines() if "receiving" in l), "")
    check("344", 2, "no session was picked", "none of your sessions" in line, line)
    imbo("alice", "group", "invite", "t344", str(B))
    imbo("bob", "group", "join", "t344")
    was = members("bob", "t344")
    screen, code, err = runs(3, f"group remove t344 {B}")
    t.close()
    check("344", 3, "removing a member neither", was == "alice owner, bob" and code == 0 and "◆" not in screen and f"Removed {B} from t344" in err
          and "not connected" not in err, f"members before: {was}; exit {code}; file: {flat(err)}")
    his = members("bob", "t344")
    check("344", 4, "bob isn't in it any more", his is None, his)


def tc626():
    need("alice:bob")
    for n in (1, 2, 3, 5):
        skip("626", n, "group settings on the web: web/app/tests/people.mjs")
    fake("bob", "62626262-aaaa-bbbb-cccc-000000626001", "Payments API")
    imbo("alice", "group", "create", "Night shift")
    imbo("bob", "group", "join", str(invite("Night shift", "bob")), "--sessions", "626001")
    out = imbo("alice", "group", "list")[1]
    of = out[out.find("Night shift"):].splitlines()
    check("626", 4, "the terminal lists what each member picked", "  sessions  alice: none" in of
          and of[of.index("  sessions  alice: none") + 1] == "            bob: Payments API 626001", of[:5])


# ---- typed in a terminal, with the question answered


def walked(name):
    """alice's group with bob and carol in it (TC-466)."""
    ids = need("alice:bob,alice:carol")
    imbo("alice", "group", "create", name)
    for n in ("bob", "carol"):
        imbo(n, "group", "join", str(invite(name, n)))
    return ids


def tc122():
    B = walked("kando-122")["bob"]
    t = Terminal("alice")
    t.type(f"imbo group remove kando-122 {B}")
    screen = t.shows(rf"^\$ imbo group remove kando-122 {B}$")
    check("122", 1, "the command as typed", screen.endswith(f"$ imbo group remove kando-122 {B}"), screen)
    t.press("Enter")
    screen = t.shows("◆.*\n.*Yes.*No")
    still = members("alice", "kando-122")
    check("122", 2, "it asks, no by default, and says who can invite him back", still == "alice owner, bob, carol" and "○ Yes" in screen and "● No" in screen
          and f"Remove {B} from kando-122? Only its owner and admins can invite them back." in screen, f"{flat(screen)}; members: {still}")
    t.press("Left", "Enter")
    screen = t.shows("✓ Removed")
    t.close()
    left = members("alice", "kando-122")
    check("122", 3, "yes: removed", f"✓ Removed {B} from kando-122" in screen and left == "alice owner, carol", f"{flat(screen)}; members: {left}")
    t = Terminal("bob")
    t.type("imbo inbox")
    t.press("Enter")
    screen = t.shows("You were removed")
    t.close()
    check("122", 4, "bob reads who removed him", re.search(r"#\d+  alice · terminal  \d+s ago  new\n    You were removed from group kando-122 \(#\d{7}\) by alice\.", screen) is not None,
          flat(screen))


def tc125():
    walked("kando-125")
    t = Terminal("bob")
    t.type("imbo group leave kando-125")
    screen = t.shows(r"^\$ imbo group leave kando-125$")
    check("125", 1, "the command as typed", screen.endswith("$ imbo group leave kando-125"), screen)
    t.press("Enter")
    screen = t.shows("◆.*\n.*Yes.*No")
    still = members("bob", "kando-125")
    check("125", 2, "it asks, no by default, and says what is canceled", still == "alice owner, bob, carol" and "○ Yes" in screen and "● No" in screen
          and "Leave kando-125? Its messages to your sessions that haven't arrived are canceled." in screen, f"{flat(screen)}; members: {still}")
    t.press("Left", "Enter")
    screen = t.shows("✓ Left")
    t.close()
    left = members("alice", "kando-125")
    check("125", 3, "yes: he has left", "✓ Left kando-125" in screen and left == "alice owner, carol", f"{flat(screen)}; members: {left}")


# ---- data from an older server


def old_server(name, contacts):
    """An old server on new data, with alice, bob and carol: what runs the old `imbo` on it."""
    subprocess.run(["sh", ENV, "down"], capture_output=True)
    NOW.clear()
    os.makedirs(f"{L}/old")
    # Under the names local-env.sh knows, so that it stops them.
    shutil.copy(f"{OLD}/{name}", f"{L}/old/imbo-server")
    shutil.copy(f"{OLD}/imbo-old", f"{L}/old/imbo")
    env = {**os.environ, "IMBO_DATA_DIR": f"{L}/server", "IMBO_LISTEN": f"127.0.0.1:{PORT}", "IMBO_MAIL_LOG_ONLY": "1", "IMBO_DEV": "1", "IMBO_SKIP_CODE_WAIT": "1"}
    subprocess.run(["sh", "-c", "nohup old/imbo-server >> server.log 2>&1 & echo $! > server.pid"], cwd=L, env=env, check=True)

    def up():
        try:
            return P.call("GET", "/v1/health")[0] == 200
        except OSError:
            return False
    assert until(up, 40), "the old server never started"
    r = subprocess.run([f"{L}/old/imbo-server", "dev", "seed", "--homes", L, "--contacts", contacts], env=env, check=True, capture_output=True, text=True)
    open(f"{L}/ids.tsv", "w").write(r.stdout)

    def run(who, *args):
        r = subprocess.run([f"{L}/old/imbo", *args], capture_output=True, text=True, env={**os.environ, "IMBO_HOME": f"{L}/{who}"})
        out = P.ANSI.sub("", r.stdout + r.stderr).strip()
        assert r.returncode == 0, (args, out)
        return out
    return run


def health():
    s, b, _ = P.call("GET", "/v1/health")
    built = subprocess.run([os.environ["S"], "--version"], capture_output=True, text=True).stdout.split()[-1]
    return s == 200 and b.get("status") == "ok" and b.get("version") == built, f"{s} {b.get('status')} {b.get('version')}"


def put_back(versions):
    """The database as a server with only these migrations left it: their
    tables, with the rows the running one wrote in the columns they have."""
    files = {int(f[:4]): f for f in os.listdir(f"{os.path.dirname(HERE)}/imbo-server/migrations")}
    tables = ("accounts", "devices", "agents", "chat_groups", "contacts", "requests", "group_members", "member_sessions", "conversations")
    copy = """DO $$ DECLARE cols text; BEGIN
        SELECT string_agg(quote_ident(column_name), ', ') INTO cols FROM information_schema.columns n
        WHERE table_schema = 'public' AND table_name = '%s' AND EXISTS (SELECT 1 FROM information_schema.columns w
          WHERE w.table_schema = 'was' AND w.table_name = n.table_name AND w.column_name = n.column_name);
        EXECUTE format('INSERT INTO public.%s (%%s) SELECT %%s FROM was.%s', cols, cols); END $$;"""
    sql("BEGIN; ALTER SCHEMA public RENAME TO was; CREATE SCHEMA public;\n"
        + "\n".join(open(f"{os.path.dirname(HERE)}/imbo-server/migrations/{files[v]}").read() for v in versions)
        + "\n".join(copy % (t, t, t) for t in tables)
        + f"""CREATE TABLE _sqlx_migrations (LIKE was._sqlx_migrations INCLUDING ALL);
        INSERT INTO _sqlx_migrations SELECT * FROM was._sqlx_migrations WHERE version IN ({', '.join(map(str, versions))});
        SELECT setval('requests_id_seq', (SELECT max(id) FROM requests)), setval('conversations_id_seq', 1 + (SELECT coalesce(max(id), 0) FROM conversations));
        SET client_min_messages = warning; DROP SCHEMA was CASCADE; COMMIT;""")


def tc120():
    if not os.path.exists(f"{OLD}/server-13"):
        return skip("120", "1-5", f"no {OLD}/server-13")
    OUT.append("No 0.2.11 and no 0.2.12 before owners at hand: 0.2.13 makes the groups, and the database is put back to the tables the two had "
               "(migrations 1-3; 1-3 and 5), without alice in g2 and g3: owners can't leave in 0.2.13.")
    print(OUT[-1], flush=True)
    for build, versions in (("0.2.11", (1, 2, 3)), ("0.2.12", (1, 2, 3, 5))):
        run = old_server("server-13", "alice:bob,alice:carol")
        ids = P.ids()
        g = {}
        for name, guests in (("g1", ["bob"]), ("g2", ["bob", "carol"]), ("g3", [])):
            g[name] = number(r"#(\d{7})", run("alice", "group", "create", name))
            for n in guests:
                run("alice", "group", "invite", name, str(ids[n]))
                run(n, "group", "join", name)
        sql(f"DELETE FROM group_members WHERE account_id = {ids['alice']} AND group_id IN ({g['g2']}, {g['g3']})")
        put_back(versions)
        there = sql("SELECT count(*) FROM information_schema.columns WHERE table_name = 'group_members' AND column_name = 'role'")
        assert there == "0"
        filled = lambda: [P.ANSI.sub("", l).strip().split("INFO ")[-1] for l in open(P.LOG, errors="replace") if "filled in group owners" in l]
        before = len(filled())
        subprocess.run(["sh", ENV, "server"], check=True, capture_output=True)
        up, said = health()
        new = filled()[before:]
        check("120", 1, f"{build}: this server fills in the owners", up and len(new) == 1 and "groups=2" in new[0], f"{said}; {new}")
        got = [members("alice", n) for n in g]
        check("120", 2, f"{build}: alice owns g1 and is in no other", got == ["alice owner, bob", None, None], got)
        got = [members("bob", n) for n in g]
        check("120", 3, f"{build}: bob, who joined first, owns g2", got == ["alice owner, bob", "bob owner, carol", None], got)
        rc, out = imbo("alice", "send", f"#{g['g3']}", "t120")
        check("120", 4, f"{build}: the empty one is gone", rc == 1 and f"No group #{g['g3']}." in out, f"exit {rc}: {flat(out)}")
        subprocess.run(["sh", ENV, "server"], check=True, capture_output=True)
        up, said = health()
        new = filled()[before:]
        check("120", 5, f"{build}: starting again fills in nothing", up and len(new) == 1, f"{said}; {len(new)} line(s)")


def tc658():
    if not os.path.exists(f"{OLD}/server-32"):
        return skip("658", "1-6", f"no {OLD}/server-32")
    OUT.append("No 0.2.27 at hand: 0.2.32, which closes what waits on a group as it is dissolved, makes the data, and the two requests are "
               "put back to waiting, with migration 20 (it only closes them) still to run.")
    print(OUT[-1], flush=True)
    run = old_server("server-32", "alice:bob,alice:carol")
    B = P.ids()["bob"]
    waits = lambda name, out: number(rf"#(\d+) .* {name} #\d", out)
    g = number(r"#(\d{7})", run("alice", "group", "create", "t658"))
    run("alice", "group", "discoverable", "t658", "on")
    run("alice", "group", "invite", "t658", str(B))
    run("carol", "group", "apply", str(g), "--note", "t658-ask")
    r1, r2 = waits("t658", run("bob", "contact", "requests")), waits("t658", run("carol", "contact", "requests", "--out"))
    run("alice", "group", "dissolve", "t658", "--yes")
    run("alice", "group", "create", "t658b")
    run("alice", "group", "invite", "t658b", str(B))
    sql(f"UPDATE requests SET status = 'pending', decided_by = NULL, decided_at = NULL WHERE id IN ({r1}, {r2}); DELETE FROM _sqlx_migrations WHERE version = 20")
    listed = run("bob", "contact", "requests")
    r3 = waits("t658b", listed)
    assert r1 and r2 and r3 and waits("t658", listed) == r1, listed
    subprocess.run(["sh", ENV, "server"], check=True, capture_output=True)
    ok, said = health()
    check("658", 1, "this server starts on the old data", ok, said)
    his, hers = (imbo(n, "contact", "requests")[1] for n in ("bob", "alice"))
    check("658", 2, "only the live group's invite still waits", re.findall(r"^#(\d+)", his, re.M) == [str(r3)] and hers == "Nothing waiting for you.",
          f"bob: {flat(his)}; alice: {hers}")
    lines = {int(re.match(r"#(\d+)", l).group(1)): l for l in (imbo("bob", "contact", "requests", "--all")[1] + "\n" + imbo("carol", "contact", "requests", "--out", "--all")[1]).splitlines()
             if re.match(r"#\d", l)}
    hint = f"\n      imbo group join {r3}" in imbo("bob", "contact", "requests", "--all")[1]
    check("658", 3, "the dissolved group's two are declined", all(lines.get(r, "").endswith("  declined") for r in (r1, r2))
          and lines.get(r3, "").endswith(" ago") and hint, [lines.get(r) for r in (r1, r2, r3)] + [hint])
    boxes = {n: inbox(n, "--all") for n in ("bob", "carol")}
    check("658", 4, "nobody is told", boxes == {"bob": {}, "carol": {}}, boxes)
    rc, out = imbo("bob", "group", "join", str(r3))
    got = members("bob", "t658b")
    check("658", 5, "the live invite works", rc == 0 and got == "alice owner, bob", f"exit {rc}: {flat(out)}; members: {got}")
    subprocess.run(["sh", ENV, "server"], check=True, capture_output=True)
    ok, said = health()
    lines = {int(m.group(1)): m.group(0) for m in re.finditer(r"^#(\d+).*$", imbo("bob", "contact", "requests", "--all")[1], re.M)}
    check("658", 6, "nothing changes when it starts again", ok and lines.get(r1, "").endswith("  declined") and lines.get(r3, "").endswith("  accepted"),
          f"{said}; {[lines.get(r) for r in (r1, r3)]}")


def main():
    run = sys.argv[1]
    want = sys.argv[2:] or ["033", "034", "035", "114", "115", "121", "344", "626", "113", "122", "125", "036", "037", "038", "120", "658"]
    head = os.environ.get("RUN_HEADER")
    root = os.path.dirname(os.path.dirname(HERE))
    try:
        for tc in want:
            OUT.clear()
            if head:
                OUT.append(head.replace("<TC>", f"TC-{tc}"))
            globals()[f"tc{tc}"]()
            with open(f"{root}/docs/test-runs/{run.lower()}-tc-{tc}.txt", "w") as f:
                f.write("\n".join(OUT) + "\n")
    finally:
        subprocess.run(["tmux", "-L", SOCKET, "kill-server"], capture_output=True)
        subprocess.run(["sh", ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
