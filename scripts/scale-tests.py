#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""How long what the App opens with takes for one account in 100 groups of
50 channels with a million messages, and how long migrations 0022 on take
on a database that size.

    SERVER=<imbo-server, built with --release> OLD_SERVER=<imbo-server 0.2.36> \\
        crates/scripts/scale-tests.py <postgres://… of a PostgreSQL to make databases in> [fill] [ask] [migrate]

Makes the databases imbo_scale and imbo_scale_old there and leaves them;
`fill` makes the first again, `ask` only asks. Every request is made 9
times; the slowest and the middle one are printed, over 50 ms with a `!`.
Each statement over 10 ms goes to PostgreSQL's log with its plan.
"""

import hashlib
import http.client
import json
import os
import random
import shutil
import statistics
import subprocess
import sys
import time
import urllib.request
import uuid

import psycopg

PG = sys.argv[1].rstrip("/")
WHAT = sys.argv[2:] or ["fill", "ask", "migrate"]
PORT = int(os.environ.get("PORT", "18430"))
ME, GROUPS, CHANNELS, PEOPLE, MESSAGES = 10000000, 100, 50, 2000, 1_000_000
TOKEN = "imboapp_scale"
SCRATCH = f"/tmp/imbo-scale-{os.getpid()}"


def db(name):
    return psycopg.connect(f"{PG}/{name}", autocommit=True)


def timed(what, f):
    t = time.time()
    out = f()
    print(f"   {what}: {time.time() - t:.1f} s", flush=True)
    return out


def fresh(name):
    with db("postgres") as c:
        c.execute(f"DROP DATABASE IF EXISTS {name} WITH (FORCE)")
        c.execute(f"CREATE DATABASE {name}")


def serve(binary, name):
    """Start `binary` on the database; the seconds until it answers."""
    os.makedirs(SCRATCH, exist_ok=True)
    env = {"PATH": os.environ["PATH"], "HOME": SCRATCH, "DATABASE_URL": f"{PG}/{name}", "IMBO_LISTEN": f"127.0.0.1:{PORT}",
           "IMBO_MAIL_LOG_ONLY": "1", "IMBO_DEV": "1", "IMBO_DATA_DIR": f"{SCRATCH}/data", "IMBO_PUSH_LOG_ONLY": "1"}
    log = open(f"{SCRATCH}/{name}.log", "a")
    t = time.time()
    p = subprocess.Popen([binary], env=env, cwd=SCRATCH, stdout=log, stderr=log)
    while True:
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{PORT}/v1/health", timeout=2).read()
            return p, time.time() - t
        except OSError:
            if p.poll() is not None or time.time() - t > 300:
                p.kill()
                sys.exit(open(f"{SCRATCH}/{name}.log").read()[-3000:])
            time.sleep(0.05)


def stop(p):
    p.terminate()
    p.wait(30)


PEOPLE_SQL = f"""
SET session_replication_role = replica;
INSERT INTO accounts (id, name, email) SELECT {ME} + i, 'person ' || i, i || '@scale.test' FROM generate_series(0, {PEOPLE}) i;
INSERT INTO devices (id, account_id, name, platform, client_version, token_hash)
    SELECT gen_random_uuid(), {ME} + i, 'Mac', 'macos', '2.0.0', sha256(('d' || i)::bytea) FROM generate_series(0, {PEOPLE}) i;
INSERT INTO agents (id, account_id, device_id, tool, session_id, short_id, title)
    SELECT gen_random_uuid(), d.account_id, d.id, CASE n WHEN 0 THEN 'terminal' ELSE 'claude-code' END, n || '-' || d.account_id, 's' || n, 'session ' || n
    FROM devices d, generate_series(0, 3) n;
INSERT INTO app_sessions (id, account_id, token_hash, platform, expires_at)
    VALUES (gen_random_uuid(), {ME}, sha256('{TOKEN}'::bytea), 'ios', now() + interval '90 days');
INSERT INTO contacts (account_id, peer_id, share, created_at)
    SELECT a, b, 'all', now() - interval '1 year' FROM generate_series(1, 500) i, LATERAL (VALUES ({ME}, {ME} + i), ({ME} + i, {ME})) v (a, b);
INSERT INTO chat_groups (id, name, created_by) SELECT 1000000 + g, 'group ' || g, {ME} + (g % 2) * (1 + (g * 7) % 19) FROM generate_series(0, {GROUPS - 1}) g;
-- The account and 19 more in each group, its owner among them.
INSERT INTO group_members (group_id, account_id, joined_at, role)
    SELECT id, a, now() - interval '1 year', CASE WHEN a = created_by THEN 'owner' ELSE 'member' END
    FROM (SELECT id, created_by, {ME} AS a FROM chat_groups
          UNION SELECT id, created_by, created_by FROM chat_groups
          UNION SELECT id, created_by, {ME} + 20 + ((id - 1000000) * 19 + k) % 1900 FROM chat_groups, generate_series(0, 17) k) m;
INSERT INTO conversations (kind, account_lo, account_hi) SELECT 'direct', {ME}, {ME} + i FROM generate_series(1, 500) i;
"""

# A message goes to the conversation at `n * random()^3`: the busiest gets
# about 6 in 100, half of them hardly any.
FILL_SQL = f"""
INSERT INTO conversations (kind, group_id, in_group) SELECT 'group', id, id FROM chat_groups;
INSERT INTO channel_sections (group_id, name, place) SELECT id, 'section ' || k, k FROM chat_groups, generate_series(1, 3) k;
INSERT INTO conversations (kind, in_group, name, about, section_id, place, opened_by, archived_at)
    SELECT 'channel', g.id, 'channel ' || k, 'what it is about', (SELECT s.id FROM channel_sections s WHERE s.group_id = g.id AND s.place = k % 4), k, g.created_by,
           CASE WHEN k > 45 THEN now() END
    FROM chat_groups g, generate_series(1, {CHANNELS - 1}) k;
INSERT INTO conversations (kind, title, opened_by) SELECT 'temp', 'huddle ' || k, {ME} FROM generate_series(1, 200) k;
INSERT INTO channel_people (conversation_id, account_id) SELECT id, {ME} + p * 7 FROM conversations, generate_series(0, 3) p WHERE kind = 'temp';
CREATE TEMP TABLE c AS SELECT row_number() OVER (ORDER BY hashtext('c' || id)) - 1 AS n, id, kind, in_group FROM conversations;
CREATE TEMP TABLE m AS SELECT g AS n, (SELECT count(*) FROM c) AS all_of, power(random(), 3) AS r, floor(random() * 20)::int AS who, random() AS x
    FROM generate_series(1, {MESSAGES}) g;
CREATE TEMP TABLE w AS SELECT group_id, account_id, row_number() OVER (PARTITION BY group_id ORDER BY account_id) - 1 AS k,
    count(*) OVER (PARTITION BY group_id) AS of FROM group_members;
CREATE UNIQUE INDEX ON c (n); CREATE UNIQUE INDEX ON w (group_id, k);
ANALYZE c; ANALYZE m; ANALYZE w;
INSERT INTO messages (id, conversation_id, from_account, body, client_msg_id, from_via, created_at)
    SELECT m.n, c.id, coalesce(w.account_id, {ME} + CASE WHEN c.kind = 'temp' THEN 7 * (m.who % 4) WHEN m.who % 2 = 0 THEN 0 ELSE v.account_hi - {ME} END),
           repeat('word ' || m.n % 977 || ' ', 3 + m.who * 2), 'm' || m.n, 'app', now() - ({MESSAGES} - m.n) * interval '30 seconds'
    FROM m JOIN c ON c.n = floor(m.r * m.all_of)
    JOIN conversations v ON v.id = c.id
    LEFT JOIN w ON w.group_id = c.in_group AND w.k = m.who % w.of
    ORDER BY m.n;
SELECT setval('messages_id_seq', {MESSAGES} + 1);
-- 40 topics in a group, a quarter closed; every sixth message of a channel
-- with topics is in one of them.
INSERT INTO conversations (kind, in_group, channel_id, root_id, title, opened_by, closed_at, closed_by)
    SELECT 'topic', in_group, conversation_id, id, 'topic ' || id, from_account, CASE WHEN k % 4 = 0 THEN now() END, CASE WHEN k % 4 = 0 THEN from_account END
    FROM (SELECT m.*, c.in_group, row_number() OVER (PARTITION BY c.in_group ORDER BY hashtext('r' || m.id)) AS k
          FROM messages m JOIN conversations c ON c.id = m.conversation_id WHERE c.in_group IS NOT NULL AND m.id % 50 = 0) r WHERE k <= 40;
CREATE TEMP TABLE t AS SELECT channel_id, id, root_id, row_number() OVER (PARTITION BY channel_id ORDER BY id) - 1 AS k, count(*) OVER (PARTITION BY channel_id) AS of
    FROM conversations WHERE kind = 'topic';
UPDATE messages m SET conversation_id = t.id FROM t WHERE m.id % 6 = 0 AND m.conversation_id = t.channel_id AND t.k = (m.id / 6) % t.of
    AND NOT EXISTS (SELECT 1 FROM conversations WHERE root_id = m.id);
INSERT INTO channel_people (conversation_id, account_id, group_id)
    SELECT c.id, g.account_id, g.group_id FROM conversations c JOIN group_members g ON g.group_id = c.in_group
    WHERE c.kind = 'topic' AND hashtext(c.id || '-' || g.account_id) % 4 = 0;
UPDATE conversations c SET last_id = (SELECT max(id) FROM messages m WHERE m.conversation_id = c.id);
-- One message in 50 names the account, one in 20 someone's session.
INSERT INTO message_mentions (message_id, conversation_id, account_id)
    SELECT m.id, m.conversation_id, {ME} FROM messages m JOIN conversations c ON c.id = m.conversation_id AND c.kind <> 'direct'
    WHERE m.id % 50 = 7 AND m.from_account <> {ME};
INSERT INTO message_mentions (message_id, conversation_id, account_id, agent_id)
    SELECT m.id, m.conversation_id, a.account_id, a.id FROM messages m JOIN conversations c ON c.id = m.conversation_id AND c.kind <> 'direct'
    JOIN agents a ON a.account_id = m.from_account AND a.tool <> 'terminal' AND a.short_id = 's1' WHERE m.id % 20 = 3;
-- Two sessions listen in one channel of five; what was said there reached them.
INSERT INTO channel_sessions (conversation_id, agent_id, account_id, group_id)
    SELECT c.id, a.id, a.account_id, c.in_group FROM conversations c
    JOIN group_members g ON g.group_id = c.in_group JOIN agents a ON a.account_id = g.account_id AND a.short_id = 's1'
    WHERE c.kind IN ('channel', 'topic') AND c.id % 5 = 0 AND hashtext(c.id || 's' || g.account_id) % 10 = 0;
INSERT INTO deliveries (message_id, agent_id, account_id, state, via, delivered_at)
    SELECT m.id, s.agent_id, s.account_id, 'delivered', 'inject', m.created_at FROM channel_sessions s JOIN messages m ON m.conversation_id = s.conversation_id;
-- In direct conversations and main channels the account's inbox gets it.
INSERT INTO deliveries (message_id, agent_id, account_id, state, via, delivered_at)
    SELECT m.id, a.id, {ME}, CASE WHEN m.id > {MESSAGES} * 0.98 THEN 'pending' ELSE 'delivered' END, CASE WHEN m.id > {MESSAGES} * 0.98 THEN NULL ELSE 'app' END,
           CASE WHEN m.id > {MESSAGES} * 0.98 THEN NULL ELSE m.created_at END
    FROM messages m JOIN conversations c ON c.id = m.conversation_id AND c.kind IN ('direct', 'group') JOIN agents a ON a.account_id = {ME} AND a.tool = 'terminal'
    WHERE m.from_account <> {ME};
INSERT INTO channel_events (id, conversation_id, kind, by_account)
    SELECT {MESSAGES} + 10 + row_number() OVER (), id, 'created', opened_by FROM conversations WHERE kind <> 'direct' AND kind <> 'group';
SELECT setval('messages_id_seq', 2 * {MESSAGES});
-- Six conversations in ten read to the end, three with the last fiftieth
-- unread, one never opened.
INSERT INTO conversation_prefs (account_id, conversation_id, read_up_to)
    SELECT {ME}, id, CASE WHEN abs(hashtext('p' || id)) % 10 < 6 THEN last_id ELSE {MESSAGES} * 0.98 END FROM conversations
    WHERE last_id IS NOT NULL AND abs(hashtext('p' || id)) % 10 < 9;
"""

# The same people, groups and messages as 0.2.36 knows them.
OLD_SQL = f"""
INSERT INTO conversations (kind, group_id) SELECT 'group', id FROM chat_groups;
CREATE TEMP TABLE c AS SELECT row_number() OVER (ORDER BY hashtext('c' || id)) - 1 AS n, id, kind, group_id, account_hi FROM conversations;
CREATE UNIQUE INDEX ON c (n);
INSERT INTO messages (id, conversation_id, from_account, body, client_msg_id, from_via, created_at)
    SELECT m.n, c.id, {ME} + CASE WHEN c.kind = 'group' OR m.n % 2 = 0 THEN 0 ELSE c.account_hi - {ME} END,
           repeat('word ' || m.n % 977 || ' ', 3 + m.n % 40), 'm' || m.n, 'app', now() - ({MESSAGES} - m.n) * interval '30 seconds'
    FROM (SELECT g AS n, power(random(), 3) AS r FROM generate_series(1, {MESSAGES}) g) m JOIN c ON c.n = floor(m.r * (SELECT count(*) FROM c)) ORDER BY m.n;
SELECT setval('messages_id_seq', {MESSAGES} + 1);
"""


def ask(c, method, path, body=None, api=2):
    h = {"authorization": f"Bearer {TOKEN}", "content-type": "application/json"}
    if api:
        h["imbo-api"] = str(api)
    t = time.perf_counter()
    c.request(method, path, json.dumps(body) if body is not None else None, h)
    r = c.getresponse()
    raw = r.read()
    ms = (time.perf_counter() - t) * 1000
    if r.status >= 300:
        sys.exit(f"{method} {path}: {r.status} {raw[:300]}")
    return ms, len(raw), json.loads(raw) if raw else None


def measure():
    with db("imbo_scale") as d:
        one = lambda q, *a: d.execute(q, a).fetchone()
        size = "SELECT c.id, c.in_group, count(*) FROM conversations c JOIN messages m ON m.conversation_id = c.id WHERE c.kind = %s GROUP BY c.id ORDER BY 3 DESC LIMIT 1"
        big, big_group, n = one(size, "channel")
        main, main_group, _ = one(size, "group")
        topic, direct = one(size, "topic")[0], one(size, "direct")[0]
        most = one("SELECT c.in_group FROM conversations c JOIN messages m ON m.conversation_id = c.id WHERE c.in_group IS NOT NULL GROUP BY 1 ORDER BY count(*) DESC LIMIT 1")[0]
        mine = one("SELECT id FROM chat_groups WHERE created_by = %s LIMIT 1", ME)[0]
        middle = one("SELECT id FROM messages WHERE conversation_id = %s ORDER BY id OFFSET %s LIMIT 1", big, n // 2)[0]
        root = [x[0] for x in d.execute("SELECT m.id FROM messages m WHERE m.conversation_id = %s AND NOT EXISTS (SELECT 1 FROM conversations t WHERE t.root_id = m.id) ORDER BY id DESC LIMIT 20", (big,))]
        others = [x[0] for x in d.execute("SELECT account_id FROM group_members WHERE group_id = %s AND account_id <> %s LIMIT 9", (mine, ME))]
        d.execute("DROP TABLE IF EXISTS gone")
        d.execute("CREATE TABLE gone AS SELECT group_id, account_id FROM group_members WHERE group_id = %s AND account_id = ANY (%s)", (mine, others))
        total = one("SELECT count(*), max(id) FROM messages")
        print(f"   {total[0]} messages; the busiest channel has {n}")
    http_ = http.client.HTTPConnection("127.0.0.1", PORT, timeout=60)
    new = lambda: uuid.uuid4().hex
    late = MESSAGES - 200
    asks = [
        ("对话列表", "GET", "/v1/conversations"),
        ("群列表", "GET", "/v1/groups"),
        ("联系人", "GET", "/v1/contacts"),
        ("我的会话", "GET", "/v1/agents"),
        ("消息最多的群的频道", "GET", f"/v1/groups/{most}/channels"),
        ("收了尾的话题", "GET", f"/v1/groups/{most}/topics?state=closed"),
        ("补 200 条新消息", "GET", f"/v1/messages?after={late}&limit=200"),
        ("从头补 200 条", "GET", "/v1/messages?after=0&limit=200"),
        ("往回补 200 条，从最近", "GET", f"/v1/messages?before={MESSAGES}&limit=200"),
        ("往回补 200 条，从中间", "GET", f"/v1/messages?before={MESSAGES // 2}&limit=200"),
        ("最大的频道：最新一页", "GET", f"/v1/conversations/{big}/messages?limit=50"),
        ("最大的频道：中间一页", "GET", f"/v1/conversations/{big}/messages?limit=50&before={middle}"),
        ("最大的话题：最新一页", "GET", f"/v1/conversations/{topic}/messages?limit=50"),
        ("私聊：最新一页", "GET", f"/v1/conversations/{direct}/messages?limit=50"),
        ("最大的频道：信息", "GET", f"/v1/conversations/{big}"),
        ("最大的频道：搜得到的词", "GET", f"/v1/conversations/{big}/search?q=word%20976"),
        ("最大的频道：搜不到的词", "GET", f"/v1/conversations/{big}/search?q=nothing%20like%20it"),
        ("一条消息", "GET", f"/v1/messages/{middle}"),
        ("在最大的频道说一句", "POST", "/v1/messages", lambda: {"to": f"c{big}", "body": "hello", "client_msg_id": new()}),
        ("在「日常」说一句", "POST", "/v1/messages", lambda: {"to": f"c{main}", "body": "hello", "client_msg_id": new()}),
        ("开话题", "POST", "/v1/topics", lambda: {"message": root.pop(), "title": "T", "body": "b", "client_msg_id": new()}),
        ("标已读", "POST", f"/v1/conversations/{big}/read", lambda: {"up_to": random.randrange(1, MESSAGES)}),
        ("提醒改一档", "POST", f"/v1/conversations/{big}/prefs", lambda: {"notify": random.choice(["all", "mentions"])}),
        ("建频道", "POST", f"/v1/groups/{mine}/channels", lambda: {"name": "new"}),
        ("把人移出群", "DELETE", lambda: f"/v1/groups/{mine}/members/{others.pop()}"),
        ("1.x：对话列表", "GET", "/v1/conversations", None, None),
        ("1.x：群列表", "GET", "/v1/groups", None, None),
        ("1.x：「日常」一页", "GET", f"/v1/conversations/{main}/messages?limit=50", None, None),
        ("1.x：补新消息", "GET", f"/v1/messages?after={late}&limit=200", None, None),
    ]
    report(http_, asks)
    # The worst: nothing of the million ever read.
    with db("imbo_scale") as d:
        d.execute("CREATE TABLE kept AS SELECT * FROM conversation_prefs")
        d.execute("DELETE FROM conversation_prefs")
    print("   一条都没读过时：")
    report(http_, asks[:2] + [asks[4]] + asks[-4:-2])
    with db("imbo_scale") as d:
        # What that left, the members taken out and all.
        d.execute("INSERT INTO group_members (group_id, account_id, joined_at) SELECT x.group_id, x.account_id, now() - interval '1 year' FROM gone x")
        d.execute("DELETE FROM conversation_prefs")
        d.execute("INSERT INTO conversation_prefs SELECT * FROM kept")
        d.execute("DROP TABLE kept, gone")


def report(c, asks):
    for name, method, path, *more in asks:
        body, api = (more + [None])[0], (more[1] if len(more) > 1 else 2)
        got = [ask(c, method, path() if callable(path) else path, body() if body else None, api) for _ in range(9)]
        ms = sorted(g[0] for g in got[1:])
        flag = "!" if ms[-1] > 50 else " "
        print(f" {flag} {statistics.median(ms):7.1f} {ms[-1]:7.1f} ms  首次 {got[0][0]:6.1f}  {got[-1][1] / 1024:7.1f} KB  {name}  {method} {'' if callable(path) else path.split('?')[0]}", flush=True)


def main():
    if "fill" in WHAT:
        fresh("imbo_scale")
        p, _ = serve(os.environ["SERVER"], "imbo_scale")
        stop(p)
        with db("imbo_scale") as d:
            d.execute("SELECT setseed(0.23)")
            timed("people and groups", lambda: d.execute(PEOPLE_SQL))
            timed("messages", lambda: d.execute(FILL_SQL))
            timed("analyze", lambda: d.execute("VACUUM ANALYZE"))
        with db("postgres") as d:
            d.execute("ALTER DATABASE imbo_scale SET session_preload_libraries = 'auto_explain'")
            for k, v in (("log_min_duration", "10ms"), ("log_analyze", "on"), ("log_buffers", "on"), ("log_timing", "off"), ("log_nested_statements", "on")):
                d.execute(f"ALTER DATABASE imbo_scale SET auto_explain.{k} = '{v}'")
    if "ask" in WHAT:
        p, _ = serve(os.environ["SERVER"], "imbo_scale")
        try:
            measure()
        finally:
            stop(p)
    if "migrate" in WHAT:
        fresh("imbo_scale_old")
        p, _ = serve(os.environ["OLD_SERVER"], "imbo_scale_old")
        stop(p)
        with db("imbo_scale_old") as d:
            timed("a database from before", lambda: d.execute(PEOPLE_SQL + OLD_SQL))
            d.execute("ANALYZE")
        p, s = serve(os.environ["SERVER"], "imbo_scale_old")
        stop(p)
        print(f"   migrated {MESSAGES} messages, answering after {s:.1f} s")


if __name__ == "__main__":
    try:
        main()
    finally:
        shutil.rmtree(SCRATCH, ignore_errors=True)
