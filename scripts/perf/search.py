"""量查找（API-086、API-SEARCH-001）：照线上最大的那个账号造一份，再一条条地查。

    python3 search.py seed <消息.tsv>     造 33 个对话 61,905 条、2064 万字，另加别人的 2 万条
    python3 search.py run <查询.tsv> [每种几条]

两份 tsv 由 imbo-find/lab 的 gen 和 ask 造（内容是公开语料）。在 lab 起的机器里跑，服务端
听 8080。一个账号一分钟只能查 300 次，所以六个人看得见的都一样，轮着查。
"""

import collections
import hashlib
import http.client
import json
import os
import sys
import time
import urllib.parse
import uuid

import psycopg

DB = "postgres://imbo@%2Fvar%2Frun%2Fpostgresql/imbo"
PEOPLE = [20000001 + i for i in range(6)]
ELSE = 20000099
BIG, REST, OTHERS, LETTERS = 44_788, 61_905 - 44_788, 20_000, 20_643_950


def token(who):
    return f"imboapp_find-{who}"


def ask(who, path, body=None):
    c = http.client.HTTPConnection("127.0.0.1", 8080, timeout=120)
    began = time.perf_counter()
    c.request("POST" if body else "GET", path, json.dumps(body) if body else None,
              {"authorization": f"Bearer {token(who)}", "imbo-api": "2", "content-type": "application/json"})
    r = c.getresponse()
    raw = r.read()
    took = (time.perf_counter() - began) * 1e3
    assert r.status < 300, (path, r.status, raw[:300])
    return json.loads(raw), took


def seed(path):
    db = psycopg.connect(DB, autocommit=True)
    for i in [*PEOPLE, ELSE]:
        db.execute("INSERT INTO accounts (id, name, email) VALUES (%s, %s, %s)", (i, f"p{i}", f"p{i}@imbo.test"))
        db.execute("INSERT INTO app_sessions (id, account_id, token_hash, platform, expires_at) VALUES (%s, %s, %s, 'ios', now() + interval '90 days')",
                   (uuid.uuid4(), i, hashlib.sha256(token(i).encode()).digest()))
    chats = []
    for n in range(33):
        g = ask(PEOPLE[0], "/v1/groups", {"name": f"群 {n}"})[0]["group"]
        for p in PEOPLE[1:]:
            db.execute("INSERT INTO group_members (group_id, account_id, role) VALUES (%s, %s, 'member')", (g["id"], p))
        chats.append(g["main"])
    other = ask(ELSE, "/v1/groups", {"name": "别人的"})[0]["group"]["main"]
    lines = [l.rstrip("\n").split("\t", 4)[4] for _, l in zip(range(BIG + REST + OTHERS), open(path))]
    mine = lines[:BIG + REST]
    share = LETTERS / sum(map(len, mine))
    rows, k = [], 0
    for n, body in enumerate(lines):
        if n >= BIG + REST:
            chat, who = other, ELSE
        else:
            # 大的那个和别的 32 个穿插着说
            big = (n * BIG) // (BIG + REST) != ((n + 1) * BIG) // (BIG + REST)
            chat, who = (chats[0] if big else chats[1 + n % 32]), PEOPLE[(n * 7) % 6]
            body = body[:max(1, round(len(body) * share))]
        rows.append((chat, who, body, uuid.uuid4().hex, len(lines) - n))
    db.execute("ALTER TABLE messages DISABLE TRIGGER USER")
    with db.cursor() as cur:
        cur.execute("CREATE TEMP TABLE t (n bigserial, chat bigint, who int, body text, cid text, ago int)")
        with cur.copy("COPY t (chat, who, body, cid, ago) FROM STDIN") as cp:
            for r in rows:
                cp.write_row(r)
        cur.execute("INSERT INTO messages (conversation_id, from_account, body, client_msg_id, created_at)"
                    " SELECT chat, who, body, cid, now() - interval '5 minutes' - ago * interval '60 seconds' FROM t ORDER BY n")
        # 每 8 条带一个文件，和线上差不多（9,813 / 81,968）
        cur.execute("INSERT INTO files (id, account_id, message_id, name, size, sha256, state, expires_at)"
                    " SELECT gen_random_uuid(), from_account, id, left(regexp_replace(body, '\\s+', '', 'g'), 15) || (ARRAY['.pdf', '.png', '.mp4', '.md'])[1 + id % 4],"
                    " 1, decode(repeat('00', 32), 'hex'), 'sent', now() FROM messages WHERE id % 8 = 0")
    db.execute("ALTER TABLE messages ENABLE TRIGGER USER")
    db.execute("VACUUM ANALYZE")
    print(db.execute("SELECT count(*), sum(length(body)) FROM messages WHERE conversation_id = ANY (%s)", (chats,)).fetchone())


def memory():
    pid = next(p for p in os.listdir("/proc") if p.isdigit() and open(f"/proc/{p}/comm").read().strip() == "imbo-server")
    s = dict(l.split(":", 1) for l in open(f"/proc/{pid}/status"))
    cpu = open(f"/proc/{pid}/stat").read().split()
    return " ".join(f"{k} {int(s[k].split()[0]) / 1024:.0f} MB" for k in ("RssAnon", "RssFile")), (int(cpu[13]) + int(cpu[14])) * 10


def run(path, each):
    print("查之前：", memory()[0])
    first = ask(PEOPLE[0], "/v1/search?limit=5&q=" + urllib.parse.quote("灰度"))[1]
    print(f"第一次查（现建）：{first:.0f} ms；查过以后：{memory()[0]}")
    asks, seen = [], collections.Counter()
    for l in open(path):
        kind, q = l.rstrip("\n").split("\t")
        if seen[kind] < each and len(q) <= 100:
            seen[kind] += 1
            asks.append((kind, q))
    by, before, began, n = collections.defaultdict(list), memory()[1], time.time(), 0
    for kind, q in asks:
        r, ms = ask(PEOPLE[n % 6], "/v1/search?limit=5&q=" + urllib.parse.quote(q))
        n += 1
        by[kind].append(ms)
        by["全部"].append(ms)
        # 六个人一分钟 1,800 次
        if n % 1700 == 0:
            time.sleep(max(0, 61 - (time.time() - began)))
            began = time.time()
    used = memory()[1] - before
    for kind, v in by.items():
        v.sort()
        print(f"{kind:<14}{len(v):>5} 次  中位 {v[len(v) // 2]:7.1f}  95 分位 {v[int(len(v) * .95)]:7.1f}  最慢 {v[-1]:7.1f} ms")
    print(f"服务端用的处理器：平均每次 {used / n:.1f} ms；{memory()[0]}")


if __name__ == "__main__":
    seed(sys.argv[2]) if sys.argv[1] == "seed" else run(sys.argv[2], int(sys.argv[3]) if len(sys.argv) > 3 else 40)
