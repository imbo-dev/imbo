#!/usr/bin/env python3
"""2.0 自己的东西，补进还原出来的库：频道、话题、提到谁、已读到哪。库是 0.2.36 造的，
升上来以后一个频道一个话题都没有，直接量「频道列表」「某个频道的消息」等于量空表。
线上现在也没有这类数据，所以这里的量是假设，报告里要写明。
另外补「我和自己会话的对话」：线上有，那份库里一段都没有，会话列表取每个会话最后一条时要读它。

在容器里跑：
    lab in su postgres -c "python3 /lab/fill.py [几个群] [每群几个频道] [每频道几条] [每频道几个话题] [每话题几条] [每人和自己会话几条]"
缺省 120 个群、每群 3 个频道、每频道 150 条、每频道 2 个话题、每话题 20 条、每人和自己的会话 500 条。
"""

import sys
import time

import psycopg

a = [int(x) for x in sys.argv[1:]] + [0] * 6
GROUPS, CHANS, MSGS, TOPICS, TMSGS, OWN = [x or d for x, d in zip(a, (120, 3, 150, 2, 20, 500))]
WORDS = "'接口改好了','PR 已经合了','重启看看','日志里有这条报错','收到','这个等下聊'"

STEPS = [
    ("群", f"""CREATE TEMP TABLE g AS
        SELECT c.group_id AS gid FROM conversations c
        JOIN chat_groups cg ON cg.id = c.group_id AND cg.dissolved_at IS NULL
        WHERE c.kind = 'group' ORDER BY c.last_id DESC NULLS LAST LIMIT {GROUPS}"""),
    ("群里的人", """CREATE TEMP TABLE mem AS
        SELECT group_id, array_agg(account_id ORDER BY account_id) AS a
        FROM group_members WHERE group_id IN (SELECT gid FROM g) GROUP BY 1"""),
    ("频道", f"""CREATE TEMP TABLE ch AS
        WITH ins AS (
          INSERT INTO conversations (kind, in_group, name, place, created_at)
          SELECT 'channel', gid, 'ch' || gid || '-' || k, k,
                 now() - interval '60 days' + interval '2 days' * k
          FROM g CROSS JOIN generate_series(1, {CHANS}) k
          RETURNING id, in_group)
        SELECT * FROM ins"""),
    ("频道里的消息", f"""INSERT INTO messages (conversation_id, from_account, body, client_msg_id, created_at)
        SELECT ch.id, mem.a[1 + (i * 7 + ch.id) % cardinality(mem.a)],
               (ARRAY[{WORDS}])[1 + i % 6] || ' ' || i, 'fill-' || ch.id || '-' || i,
               now() - interval '58 days' + interval '14 minutes' * i
        FROM ch JOIN mem ON mem.group_id = ch.in_group CROSS JOIN generate_series(1, {MSGS}) i"""),
    ("话题", f"""CREATE TEMP TABLE tp AS
        WITH roots AS (
          SELECT m.id AS root, m.conversation_id AS cid,
                 row_number() OVER (PARTITION BY m.conversation_id ORDER BY m.id) AS rn
          FROM messages m JOIN ch ON ch.id = m.conversation_id),
        ins AS (
          INSERT INTO conversations (kind, in_group, channel_id, root_id, title, opened_by, created_at)
          SELECT 'topic', ch.in_group, ch.id, r.root, '话题 ' || r.root,
                 mem.a[1 + r.rn % cardinality(mem.a)], now() - interval '20 days'
          FROM roots r JOIN ch ON ch.id = r.cid JOIN mem ON mem.group_id = ch.in_group
          WHERE r.rn <= {TOPICS}
          RETURNING id, in_group, channel_id, opened_by)
        SELECT * FROM ins"""),
    ("话题里的消息", f"""INSERT INTO messages (conversation_id, from_account, body, client_msg_id, created_at)
        SELECT tp.id, mem.a[1 + (i * 3 + tp.id) % cardinality(mem.a)],
               (ARRAY[{WORDS}])[1 + i % 6] || ' ' || i, 'fill-' || tp.id || '-' || i,
               now() - interval '19 days' + interval '20 minutes' * i
        FROM tp JOIN mem ON mem.group_id = tp.in_group CROSS JOIN generate_series(1, {TMSGS}) i"""),
    ("话题里有谁", """INSERT INTO channel_people (conversation_id, account_id, group_id)
        SELECT tp.id, mem.a[1 + (k + tp.id) % cardinality(mem.a)], tp.in_group
        FROM tp JOIN mem ON mem.group_id = tp.in_group CROSS JOIN generate_series(0, 3) k
        ON CONFLICT DO NOTHING"""),
    ("听频道的会话", """INSERT INTO channel_sessions (conversation_id, agent_id, account_id, group_id)
        SELECT ch.id, s.agent_id, s.account_id, ch.in_group
        FROM ch JOIN LATERAL (
          SELECT agent_id, account_id FROM member_sessions ms
          WHERE ms.group_id = ch.in_group ORDER BY ms.agent_id LIMIT 2) s ON true
        ON CONFLICT DO NOTHING"""),
    ("提到谁", """INSERT INTO message_mentions (message_id, conversation_id, account_id)
        SELECT m.id, m.conversation_id, mem.a[1 + (m.id % cardinality(mem.a))::int]
        FROM messages m
        JOIN (SELECT id, in_group FROM ch UNION ALL SELECT id, in_group FROM tp) x ON x.id = m.conversation_id
        JOIN mem ON mem.group_id = x.in_group
        WHERE m.id % 10 = 0
        ON CONFLICT DO NOTHING"""),
    ("已读到哪", """INSERT INTO conversation_prefs (account_id, conversation_id, read_up_to)
        SELECT gm.account_id, c.id, greatest(0, coalesce(c.last_id, 0) - (gm.account_id % 5) * 3)
        FROM conversations c
        JOIN (SELECT id FROM ch UNION ALL SELECT id FROM tp) x ON x.id = c.id
        JOIN group_members gm ON gm.group_id = c.in_group
        WHERE (gm.account_id + c.id) % 10 < 7
        ON CONFLICT (account_id, conversation_id) DO NOTHING"""),
    ("每人的会话", """CREATE TEMP TABLE mine AS
        SELECT account_id, array_agg(id ORDER BY id) AS s FROM agents GROUP BY 1"""),
    ("和自己会话的对话", """INSERT INTO conversations (kind, account_lo, account_hi)
        SELECT 'direct', account_id, account_id FROM mine ON CONFLICT DO NOTHING"""),
    ("和自己会话说的话，一来一回", f"""INSERT INTO messages (conversation_id, from_account, from_agent_id, to_agent_id, body, client_msg_id, created_at)
        SELECT c.id, account_id, CASE WHEN i % 2 = 0 THEN s[1 + i / 2 % cardinality(s)] END,
               CASE WHEN i % 2 = 1 THEN s[1 + i / 2 % cardinality(s)] END,
               (ARRAY[{WORDS}])[1 + i % 6] || ' ' || i, 'fill-' || c.id || '-' || i,
               now() - interval '18 days' + interval '20 minutes' * i
        FROM mine JOIN conversations c ON c.account_lo = account_id AND c.account_hi = account_id
        CROSS JOIN generate_series(1, {OWN}) i"""),
    ("重算统计", "ANALYZE"),
]

with psycopg.connect("dbname=imbo", autocommit=False) as db:
    with db.cursor() as cur:
        for what, sql in STEPS:
            t0 = time.perf_counter()
            cur.execute(sql)
            print(f"{what}：{cur.rowcount if cur.rowcount >= 0 else 0} 行，{time.perf_counter() - t0:.1f} 秒", flush=True)
        db.commit()
    with db.cursor() as cur:
        cur.execute("""SELECT kind, count(*), sum((SELECT count(*) FROM messages m WHERE m.conversation_id = c.id))
                       FROM conversations c GROUP BY 1 ORDER BY 1""")
        for kind, n, msgs in cur.fetchall():
            print(f"{kind:8} {n:7} 个，消息 {msgs or 0}")
        cur.execute("SELECT pg_size_pretty(pg_database_size('imbo'))")
        print("库", cur.fetchone()[0])
