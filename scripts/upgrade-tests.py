#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""Migrations 0022 on, on a database that 0.2.36 filled: every account is
asked for everything it can read before and after, by the released server, by
this one as a client from before, and by this one as a client that knows
channels. Then the released server is put back on the same database, and the
released command line sends and receives through this server.

    . crates/scripts/local-env.sh
    OLD_SERVER=<imbo-server 0.2.36> OLD_IMBO=<imbo 0.2.36> crates/scripts/upgrade-tests.py <RUN-ID>

60 accounts, 45 groups and 40,000 messages, the same ones every time. Prints
PASS or FAIL for every step and writes them to
docs/test-runs/<run>-upgrade.txt; exits 1 when any step failed. About a
minute.
"""

import concurrent.futures
import datetime
import hashlib
import http.client
import importlib.util
import json
import os
import random
import re
import subprocess
import sys
import time
import uuid

import psycopg

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("parity", os.path.join(HERE, "parity-tests.py"))
P = importlib.util.module_from_spec(spec)
spec.loader.exec_module(P)
L, PORT, ENV = P.L, P.PORT, os.path.join(HERE, "local-env.sh")
OLD, OLD_IMBO, NEW = os.environ["OLD_SERVER"], os.environ["OLD_IMBO"], os.environ["S"]
R = random.Random(23)
N = 0
UTC = datetime.timezone.utc
NOW = datetime.datetime.now(UTC).replace(microsecond=0)


def check(what, ok, detail=""):
    global N
    N += 1
    P.check("UPGRADE", N, what, ok, str(detail)[:900])


def serve(binary):
    """Stop the server that runs and start `binary` on the same data."""
    if os.path.exists(f"{L}/server.pid"):
        pid = int(open(f"{L}/server.pid").read())
        os.kill(pid, 15)
        while subprocess.run(["kill", "-0", str(pid)], capture_output=True).returncode == 0:
            time.sleep(0.1)
    env = {**os.environ, "IMBO_DATA_DIR": f"{L}/server", "IMBO_LISTEN": f"127.0.0.1:{PORT}",
           "IMBO_MAIL_LOG_ONLY": "1", "IMBO_DEV": "1", "IMBO_SKIP_CODE_WAIT": "1"}
    t = time.time()
    subprocess.run(["sh", "-c", 'nohup "$0" >> server.log 2>&1 & echo $! > server.pid', binary],
                   cwd=L, env=env, check=True)
    while True:
        try:
            if P.call("GET", "/v1/health")[0] == 200:
                return time.time() - t
        except OSError:
            pass
        time.sleep(0.1)


def db():
    port = open(f"{L}/server/pg/pgdata/postmaster.pid").read().splitlines()[3].strip()
    return psycopg.connect(f"postgres://postgres@127.0.0.1:{port}/postgres", autocommit=True)


def ask(method, path, token, body=None, api=None):
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=60)
    c.request(method, path, json.dumps(body) if body is not None else None,
              {"authorization": f"Bearer {token}", "content-type": "application/json", **({"imbo-api": str(api)} if api else {})})
    r = c.getresponse()
    return r.status, json.loads(r.read() or b"null")


def get(path, token, api=None):
    return ask("GET", path, token, api=api)


def each(f, items):
    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        return dict(zip(items, pool.map(f, items)))


# ---- what 0.2.36 left behind

def fill():
    """Groups with people who joined late, left or were removed, dissolved
    ones, some only sessions talk in; direct conversations; inboxes read and
    not; muted, pinned and marked conversations."""
    people = [20000000 + i * 1009 for i in range(60)]
    rows = {t: [] for t in ("accounts", "devices", "app_sessions", "agents", "contacts", "blocks", "chat_groups",
                            "group_members", "group_removals", "member_sessions", "conversations", "messages",
                            "deliveries", "conversation_prefs", "message_likes", "requests")}
    start = NOW - datetime.timedelta(days=60)
    uid = lambda: uuid.UUID(int=R.getrandbits(128), version=4)
    sessions, inbox, device = {}, {}, {}
    for p in people:
        rows["accounts"].append((p, f"p{p % 100000}", f"p{p}@imbo.test", start))
        device[p] = uid()
        rows["devices"].append((device[p], p, "mac", "macos", "0.2.36", hashlib.sha256(f"d{p}".encode()).digest(), start))
        rows["app_sessions"].append((uid(), p, hashlib.sha256(f"imboapp_{p}".encode()).digest(), "ios",
                                     NOW + datetime.timedelta(days=80)))
        inbox[p] = uid()
        rows["agents"].append((inbox[p], p, None, "terminal", "terminal", "terminal", "terminal", None))
        sessions[p] = []
        for i in range(R.randint(0, 5)):
            a, sid = uid(), str(uid())
            sessions[p].append(a)
            rows["agents"].append((a, p, device[p], "claude-code", sid, sid.replace("-", "")[-6:], f"s{p % 1000}-{i}",
                                   start + datetime.timedelta(hours=R.randint(1, 1400))))
    pairs = [(a, b) for i, a in enumerate(people) for b in people[i + 1:] if R.random() < 0.15]
    for a, b in pairs:
        rows["contacts"] += [(a, b, R.choice(["all", "chosen", "none"])), (b, a, "all")]
    for a, b in R.sample(pairs, 12):
        rows["blocks"].append((a, b))
    # A conversation is (id, group or None, who reads it with when they joined, sessions that listen, only sessions talk)
    talks = []
    for i in range(45):
        g, dissolved, quiet = 3000000 + i * 977, i % 9 == 8, i % 11 == 10
        ever = R.sample(people, R.randint(2, 20))
        joined = {p: start + datetime.timedelta(hours=R.choice([0, 0, R.randint(1, 1300)]), seconds=n) for n, p in enumerate(ever)}
        gone = set(ever if dissolved else R.sample(ever[1:], len(ever) // 5))
        rows["chat_groups"].append((g, f"g{i}", ever[0], start, NOW if dissolved else None))
        listens = []
        for n, p in enumerate(ever):
            if p in gone:
                if not dissolved and R.random() < 0.5:
                    rows["group_removals"].append((g, p))
                continue
            rows["group_members"].append((g, p, joined[p], "owner" if n == 0 else R.choice(["member", "member", "admin"])))
            for a in sessions[p]:
                if R.random() < 0.4:
                    listens.append((a, p))
                    rows["member_sessions"].append((g, p, a))
        rows["conversations"].append((i + 1, "group", None, None, g, start))
        if not quiet:
            talks.append((i + 1, g, joined, gone, listens, i % 7 == 6))
    for n, (a, b) in enumerate(R.sample(pairs, 120) + [(p, p) for p in people[:5]]):
        rows["conversations"].append((100 + n, "direct", min(a, b), max(a, b), None, start))
        talks.append((100 + n, None, {a: start, b: start}, set(), [(s, p) for p in {a, b} for s in sessions[p]], False))
    said = {t[0]: [] for t in talks}
    span = (NOW - start).total_seconds() - 600
    for m in range(1, 40001):
        c, g, joined, gone, listens, only = R.choice(talks[:40] if R.random() < 0.7 else talks)
        at = start + datetime.timedelta(seconds=span * m / 40000 + 300)
        here = [p for p in joined if joined[p] <= at and (only is False or sessions[p])] or [next(iter(joined))]
        who = R.choice(here)
        agent = R.choice(sessions[who]) if sessions[who] and (only or R.random() < 0.6) else None
        to = None
        if g is None:
            peer = next((p for p in joined if p != who), who)
            to = R.choice(sessions[peer] + [inbox[peer]])
            if peer == who and to == agent:
                to = inbox[peer]
            reach = [(to, peer)]
        else:
            reach = [(a, p) for a, p in listens if a != agent]
            if R.random() < 0.2:
                reach += [(inbox[p], p) for p in here if p != who and p not in gone and R.random() < 0.2]
        quote = R.choice(said[c]) if said[c] and R.random() < 0.05 else None
        rows["messages"].append((m, c, who, agent, to, f"message {m} 第 {m} 条", f"c{m}", at,
                                 None if agent else R.choice(["terminal", "app", "web"]), quote))
        said[c].append(m)
        for a, p in reach:
            state = "delivered" if at < NOW - datetime.timedelta(days=R.randint(0, 20)) else R.choice(["pending", "delivered", "canceled"])
            rows["deliveries"].append((m, a, p, state, at + datetime.timedelta(seconds=2) if state == "delivered" else None,
                                       NOW + datetime.timedelta(days=30)))
        for p in here:
            if R.random() < 0.01:
                rows["message_likes"].append((m, p))
    for c, g, joined, gone, *_ in talks:
        for p in joined:
            if said[c] and R.random() < 0.8:
                rows["conversation_prefs"].append((p, c, R.random() < 0.1, R.random() < 0.1, R.random() < 0.25,
                                                   R.choice([0, said[c][-1], R.choice(said[c]), said[c][int(len(said[c]) * 0.9)]])))
    for i in range(30):
        a, b = R.sample(people, 2)
        kind, g = R.choice([("contact", None), ("group", 3000000 + R.randint(0, 40) * 977)])
        rows["requests"].append((kind, a, b, g, f"r{i}"))
    columns = {
        "accounts": "id, name, email, created_at",
        "devices": "id, account_id, name, platform, client_version, token_hash, created_at",
        "app_sessions": "id, account_id, token_hash, platform, expires_at",
        "agents": "id, account_id, device_id, tool, session_id, short_id, title, last_online_at",
        "contacts": "account_id, peer_id, share",
        "blocks": "account_id, blocked_id",
        "chat_groups": "id, name, created_by, created_at, dissolved_at",
        "group_members": "group_id, account_id, joined_at, role",
        "group_removals": "group_id, account_id",
        "member_sessions": "group_id, account_id, agent_id",
        "conversations": "id, kind, account_lo, account_hi, group_id, created_at",
        "messages": "id, conversation_id, from_account, from_agent_id, to_agent_id, body, client_msg_id, created_at, from_via, quote",
        "deliveries": "message_id, agent_id, account_id, state, delivered_at, next_push_at",
        "conversation_prefs": "account_id, conversation_id, pinned, marked_unread, muted, read_up_to",
        "message_likes": "message_id, account_id",
        "requests": "kind, from_account, to_account, group_id, note",
    }
    with db() as c, c.cursor() as cur:
        cur.execute("SET session_replication_role = replica")
        for t, data in rows.items():
            with cur.copy(f"COPY {t} ({columns[t]}) FROM STDIN") as copy:
                for row in dict.fromkeys(data):
                    copy.write_row(row)
        for t in ("conversations", "messages", "requests"):
            cur.execute(f"SELECT setval(pg_get_serial_sequence('{t}', 'id'), (SELECT max(id) FROM {t}))")
        cur.execute("ANALYZE")
    return people


TABLES = {
    "accounts": "id, name, email", "devices": "id, account_id, token_hash", "agents": "id, account_id, session_id, title",
    "contacts": "account_id, peer_id, share", "blocks": "account_id, blocked_id",
    "chat_groups": "id, name, created_by, dissolved_at", "group_members": "group_id, account_id, joined_at, role",
    "group_removals": "group_id, account_id", "member_sessions": "group_id, account_id, agent_id",
    "conversations": "id, kind, account_lo, account_hi, group_id",
    "messages": "id, conversation_id, from_account, from_agent_id, to_agent_id, body, created_at, from_via, quote",
    "deliveries": "message_id, agent_id, account_id, state", "message_likes": "message_id, account_id",
    "conversation_prefs": "account_id, conversation_id, pinned, marked_unread, muted", "requests": "id, kind, status",
}


def kept(most=None):
    """How many rows each table has and a sum over them."""
    out = {}
    with db() as c:
        for t, cols in TABLES.items():
            keep = f"WHERE id <= {most[t]}" if most and t in most else ""
            out[t] = c.execute(f"SELECT count(*), coalesce(sum(hashtext(({cols})::text)::bigint), 0)::bigint FROM {t} {keep}").fetchone()
    return out


def seen_by(p, api=None):
    """Everything the App and the computer of `p` can read."""
    app, pc, out = f"imboapp_{p}", f"d{p}", {}
    for path in ("/v1/conversations", "/v1/groups", "/v1/contacts?offline=true", "/v1/requests", "/v1/agents"):
        out[path] = get(path, app, api)
    for path in ("/v1/inbox?all=true", "/v1/groups"):
        out["pc " + path] = get(path, pc, api)
    if api:
        return out
    for c in out["/v1/conversations"][1]["conversations"]:
        page = out[f"messages {c['id']}"] = get(f"/v1/conversations/{c['id']}/messages?limit=60", app)
        if page[1].get("has_more"):
            first = page[1]["messages"][0]["id"]
            out[f"messages {c['id']} before"] = get(f"/v1/conversations/{c['id']}/messages?limit=60&before={first}", app)
    return out


def differs(a, b, at=""):
    """Where two answers differ; sessions may have a picture, an ID and who manages channels more."""
    if isinstance(a, dict) and isinstance(b, dict):
        return [d for k in a.keys() | b.keys() if not (k in ("avatar", "id", "manages") and k not in a and "short_id" in a)
                for d in ([f"{at}.{k}: only in one"] if (k in a) != (k in b) else differs(a[k], b[k], f"{at}.{k}"))]
    if isinstance(a, (list, tuple)) and isinstance(b, (list, tuple)):
        if len(a) != len(b):
            return [f"{at}: {len(a)} and {len(b)} items"]
        return [d for i, (x, y) in enumerate(zip(a, b)) for d in differs(x, y, f"{at}[{i}]")]
    return [] if a == b else [f"{at}: {str(a)[:80]} / {str(b)[:80]}"]


def compare(what, before, after):
    bad = [f"{p} {path}{d}" for p in before for path in sorted(before[p].keys() | after[p].keys())
           for d in differs(before[p].get(path), after[p].get(path))]
    answers = sum(len(v) for v in before.values())
    check(what, not bad and all(v[0] == 200 for b in before.values() for v in b.values()),
          f"{answers} answers compared; {len(bad)} differ {bad[:4]}")


def as_channels(before, after, people):
    """The unread, muting and last message of 1.x against what channels show."""
    bad, groups, direct, muted = [], 0, 0, 0
    for p in people:
        old = {c["id"]: c for c in before[p]["/v1/conversations"][1]["conversations"]}
        lists = {c["id"]: c for c in after[p]["/v1/conversations"][1]["conversations"]}
        for id, c in old.items():
            last = (c.get("last_message") or {}).get("id")
            if c["kind"] == "direct":
                direct += 1
                n = lists.get(id) or {}
                want = (c["pending"], "mentions" if c.get("muted") else "all", last, c.get("pinned", False))
                got = (n.get("unread"), n.get("notify"), (n.get("last") or {}).get("id"), n.get("pinned", False))
            else:
                groups += 1
                muted += bool(c.get("muted"))
                g = next(g for g in after[p]["/v1/groups"][1]["groups"] if g["id"] == c["group"]["id"])
                _, b = get(f"/v1/groups/{g['id']}/channels", f"imboapp_{p}", 2)
                n = b["channels"][0]
                want = (1, id, id, c["pending"], c["pending"], "mentions" if c.get("muted") else "all", last, [], False)
                got = (len(b["channels"]), g["main"], n["id"], n["unread"], g["unread"], n["notify"],
                       (n.get("last") or {}).get("id"), b["topics"], g["muted"])
            if want != got:
                bad.append(f"{p} c{id} {c['kind']}: {want} became {got}")
        extra = set(lists) - {i for i, c in old.items() if c["kind"] == "direct"}
        bad += [f"{p} lists c{i}" for i in extra]
    check("a client that knows channels: same unread, last message and muting", not bad,
          f"{groups} group and {direct} direct conversations, {muted} groups muted; {len(bad)} differ {bad[:4]}")


def main():
    run = sys.argv[1] if len(sys.argv) > 1 else "local"
    subprocess.run(["sh", ENV, "down"], capture_output=True)
    os.makedirs(f"{L}/work")
    serve(OLD)
    people = fill()
    old_rows = kept()
    before = each(seen_by, people)
    size = {t: n for t, (n, _) in old_rows.items()}
    P.OUT.append(f"0.2.36: {size}")

    took = serve(NEW)
    with db() as c:
        done = [r[0] for r in c.execute("SELECT version FROM _sqlx_migrations WHERE success ORDER BY 1")]
        most = {t: c.execute(f"SELECT max(id) FROM {t}").fetchone()[0] for t in ("conversations", "messages")}
    there = sorted(int(f[:4]) for f in os.listdir(f"{os.path.dirname(HERE)}/imbo-server/migrations"))
    check("the migrations since run in one go", done == there and done[-1] > 21, f"{done[done.index(21) + 1:]}, started in {took:.1f} s")
    new_rows = kept()
    bad = {t: (old_rows[t], new_rows[t]) for t in TABLES if old_rows[t] != new_rows[t] and t != "conversation_prefs"}
    check("every row from before is there and unchanged", not bad, bad or size)
    after = each(seen_by, people)
    compare("a client from before reads the same as before", before, after)
    as_channels(before, each(lambda p: seen_by(p, 2), people), people)
    with db() as c:
        lost = c.execute("""SELECT count(*) FROM agents WHERE tool <> 'terminal' AND avatar IS NULL""").fetchone()[0]
        events = c.execute("""SELECT (SELECT count(*) FROM channel_events WHERE kind = 'migrated'),
                              (SELECT count(*) FROM chat_groups WHERE dissolved_at IS NULL)""").fetchone()
    check("sessions have pictures, living groups one line that they moved", lost == 0 and events[0] == events[1], (lost, events))

    # Used for a while, then put back.
    g = next(g for p in people for g in after[p]["/v1/groups"][1]["groups"] if g["owner"]["id"] == p)
    p, gid = g["owner"]["id"], g["id"]
    app = f"imboapp_{p}"

    def post(path, body, method="POST"):
        s, b = ask(method, path, app, {**body, "client_msg_id": uuid.uuid4().hex}, 2)
        assert s < 300, (path, s, b)
        return b
    ch = post(f"/v1/groups/{gid}/channels", {"name": "设计"})["conversation"]
    said = post("/v1/messages", {"to": ch["to"], "body": "in a channel"})
    topic = post("/v1/topics", {"message": said["message_id"], "title": "T", "body": "in a topic"})["conversation"]
    other = next(m["id"] for m in g["members"] if m["id"] != p)
    friend = next((c["id"] for c in before[p]["/v1/contacts?offline=true"][1]["contacts"]), other)
    temp = post("/v1/temps", {"title": "H", "body": "in a huddle", "accounts": [friend]})["conversation"]
    post(f"/v1/groups/{gid}/mute", {"muted": False}, "PUT")
    compare("still the same once there are channels, topics and huddles", before, each(seen_by, people))

    serve(OLD)
    compare("0.2.36 put back on the same database reads the same", before, each(seen_by, people))
    hidden = [get(f"/v1/conversations/{c['id']}/messages", app)[0] for c in (ch, topic)]
    check("0.2.36 doesn't open what it doesn't know", hidden == [404, 404], hidden)
    s, b = ask("POST", "/v1/messages", app, {"to": f"#{gid}", "body": "after going back", "client_msg_id": uuid.uuid4().hex})
    s2, _ = ask("POST", "/v1/groups", app, {"name": "made by 0.2.36"})
    check("0.2.36 sends and makes a group on it", (s, s2) == (201, 201), (s, s2))

    serve(NEW)
    _, b2 = get(f"/v1/groups/{gid}/channels", app, 2)
    main_channel = b2["channels"][0]
    _, b3 = get("/v1/groups", app, 2)
    fresh = next(x for x in b3["groups"] if x["name"] == "made by 0.2.36")
    _, b4 = get(f"/v1/groups/{fresh['id']}/channels", app, 2)
    check("forward again: the message is in the main channel, the new group has one, what was made before is there",
          main_channel["last"]["id"] == b["message_id"] and [c["id"] for c in b2["channels"]][1:] == [ch["id"]]
          and [t["id"] for t in b2["topics"]] == [topic["id"]] and [c["main"] for c in b4["channels"]] == [True]
          and get(f"/v1/conversations/{temp['id']}", app, 2)[0] == 200,
          [c["to"] for c in b2["channels"]])
    check("every row from before is still there", {t: v for t, v in kept(most).items() if t in ("messages", "conversations")}
          == {t: old_rows[t] for t in ("messages", "conversations")}, most)

    commands()
    root = os.path.dirname(HERE)
    out = next((d for d in (f"{root}/docs/test-runs", f"{root}/../docs/test-runs") if os.path.isdir(d)), None)
    if out:
        open(f"{out}/{run.lower()}-upgrade.txt", "w").write("\n".join(P.OUT) + "\n")
    subprocess.run(["sh", ENV, "down"], capture_output=True)
    sys.exit(1 if P.FAILS else 0)


# ---- the released command line

def commands():
    """alice and carol on 0.2.36, bob on this build."""
    seeded = subprocess.run([NEW, "dev", "seed", "--homes", L, "--contacts", "alice:bob,alice:carol,bob:carol"],
                            capture_output=True, text=True, env={**os.environ, "IMBO_DATA_DIR": f"{L}/server"})
    open(f"{L}/ids.tsv", "w").write(seeded.stdout)
    ids = P.ids()
    program = {"alice": OLD_IMBO, "bob": os.environ["I"], "carol": OLD_IMBO}
    running = []
    for who, exe in program.items():
        env = {**os.environ, "IMBO_HOME": f"{L}/{who}", "CODEX_HOME": f"{L}/{who}/codex-none",
               "ANTIGRAVITY_APP_DATA_DIR": f"{L}/{who}/agy-none"}
        os.makedirs(f"{L}/{who}/codex-none", exist_ok=True)
        running.append(subprocess.Popen([exe, "daemon"], env=env, stdout=open(f"{L}/{who}/daemon.log", "a"), stderr=subprocess.STDOUT))

    def run(who, *args):
        r = subprocess.run([program[who], *args], capture_output=True, text=True, env={**os.environ, "IMBO_HOME": f"{L}/{who}"})
        return P.ANSI.sub("", r.stdout + r.stderr).strip()

    def wait(who, text, there=True, *args):
        for _ in range(40):
            out = run(who, *(args or ("inbox", "--all")))
            if (text in out) == there:
                break
            time.sleep(0.2)
        return out

    try:
        for who in program:
            wait(who, "onnected", True, "status")
            run(who, "dev", "fake-session", f"77777777-aaaa-bbbb-cccc-0000007{'abc'[list(program).index(who)]}0001", "--title", f"{who}-s")
        time.sleep(0.5)
        run("alice", "group", "create", "old-and-new")
        for who in ("bob", "carol"):
            run("alice", "group", "invite", "old-and-new", str(ids[who]))
            run(who, "group", "join", "old-and-new")
            run(who, "group", "sessions", "old-and-new", "--sessions", f"7{'abc'[list(program).index(who)]}0001")
        out = run("alice", "send", "old-and-new", "from the released one to the group")
        check("0.2.36 sends to a group", "Sent #" in out, out)
        got = {who: "from the released one to the group" in wait(who, "from the released one to the group") for who in ("bob", "carol")}
        check("the sessions of this build and of 0.2.36 get it", all(got.values()), got)
        out = run("bob", "send", "carol/7c0001", "from this build to a session on 0.2.36")
        check("this build sends to a session on 0.2.36", "from this build to a session" in wait("carol", "from this build to a session"), out)
        out = run("carol", "send", "alice", "to the inbox")
        got = wait("alice", "to the inbox", True, "inbox")
        check("0.2.36 sends to an inbox and reads it", "to the inbox" in got, out + got)

        ta, tc = (P.computer_token(f"{L}/{who}") for who in ("alice", "carol"))
        got = [get("/v1/devices", t, 2)[1]["devices"][0].get("tools", "left out") for t in (ta, P.computer_token(f"{L}/bob"))]
        check("a computer on 0.2.36 never said which tools it has, one on this build has none", got == ["left out", []], got)

        gid = P.group_id(ta, "old-and-new")
        c = ask("POST", f"/v1/groups/{gid}/channels", ta, {"name": "new-only"}, 2)[1]["conversation"]["id"]
        agent = get("/v1/agents", tc)[1]["agents"][0]["id"]
        s, b = ask("PUT", f"/v1/conversations/{c}/sessions/{agent}", tc, api=2)
        check("a session on 0.2.36 can't be set to listen in a channel", (s, P.typ(b)) == (409, "/errors/session-outdated"), (s, b))
        new = {"client_msg_id": uuid.uuid4().hex, "body": "x"}
        m = ask("POST", "/v1/messages", tc, {"to": f"#{gid}", **new}, 2)[1]["message_id"]
        got = [ask("POST", f"/v1/groups/{gid}/channels", ta, {"name": "with-old", "sessions": [get("/v1/agents", ta)[1]["agents"][0]["id"]]}, 2),
               ask("POST", "/v1/topics", tc, {"message": m, "title": "with-old", "sessions": [agent], **new, "client_msg_id": uuid.uuid4().hex}, 2)]
        check("nor does a channel or a topic start with one", [(s, P.typ(b)) for s, b in got] == [(409, "/errors/session-outdated")] * 2
              and "with-old" not in json.dumps(ask("GET", f"/v1/groups/{gid}/channels", ta, api=2)[1]), got)
        out = run("bob", "send", f"c{c}", "@carol only for channels")
        time.sleep(1.5)
        seen = {who: "only for channels" in run(who, "inbox", "--all") for who in ("alice", "carol")}
        log = {who: [l for l in open(f"{L}/{who}/daemon.log") if re.search("WARN|ERROR|panic", l)] for who in ("alice", "carol")}
        check("0.2.36 gets nothing from a channel and logs no error", "Sent #" in out and not any(seen.values()) and not any(log.values()),
              (out, seen, log))
        out = run("alice", "group", "list")
        check("0.2.36 lists the group as before", "old-and-new" in out and "new-only" not in out, out)
        out = run("bob", "send", f"#{gid}", "back in the main channel")
        check("and still gets the main channel", "back in the main channel" in wait("carol", "back in the main channel"), out)
    finally:
        for p in running:
            p.terminate()
            p.wait()


if __name__ == "__main__":
    main()
