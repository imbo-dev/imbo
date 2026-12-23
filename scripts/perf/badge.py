#!/usr/bin/env python3
"""App 图标上的数字一次要算多久（imbo-server/src/push.rs 的 badge()，SQL 在 badge.sql）。
每推一条，每个收推送的账号各算一遍，一个接一个。

在 2.0 那台的容器里跑，服务端先停：
    lab in systemctl stop imbo-server
    lab in su postgres -c "python3 /lab/badge.py"
库里最大的群 28 人、进群最多的账号 14 个群，量不出想知道的，所以在一份副本里造：一个进了
300 个群、每个频道都有 60 条没读的账号，和一个 100 人的群。原库不动，副本跑完删掉。
写 /out/badge.json 和 /out/badge.plan.txt。
"""

import json
import statistics
import time

import psycopg

GROUPS, UNREAD, CROWD, TIMES = 300, 60, 100, 20
BLOCKED = "SELECT coalesce(array_agg(blocked_id), '{}') FROM blocks WHERE account_id = %s"


def open_db(name="badge"):
    return psycopg.connect(dbname=name, autocommit=True, prepare_threshold=None)


def behind(db, who, n):
    """这些人在 1 号参数那些群里，每个频道都剩最后 n 条没读；主频道的消息会进终端收件箱，
    没读的在那里等着。who 是「账号, 群」的查询。"""
    db.execute(f"""INSERT INTO conversation_prefs (account_id, conversation_id, read_up_to)
        SELECT w.account_id, c.id, coalesce((SELECT m.id FROM messages m WHERE m.conversation_id = c.id
                                             ORDER BY m.id DESC OFFSET {n} LIMIT 1), 0)
        FROM ({who}) w JOIN conversations c ON c.in_group = w.group_id
        ON CONFLICT (account_id, conversation_id) DO UPDATE SET read_up_to = excluded.read_up_to""")
    db.execute(f"""INSERT INTO deliveries (message_id, agent_id, account_id)
        SELECT m.id, a.id, w.account_id
        FROM ({who}) w JOIN conversations c ON c.in_group = w.group_id AND c.kind = 'group'
        JOIN agents a ON a.account_id = w.account_id AND a.tool = 'terminal'
        JOIN conversation_prefs cp ON cp.account_id = w.account_id AND cp.conversation_id = c.id
        JOIN messages m ON m.conversation_id = c.id AND m.id > cp.read_up_to ON CONFLICT DO NOTHING""")


def build(db):
    """造出大账号和 100 人的群，返回 (大账号, 群里的 100 个人)。"""
    db.execute("SET session_replication_role = replica")        # 造数据不发事件
    # 夜里的库只迁到 0035，句子里要用的这一列是 0041 才加的。
    db.execute("ALTER TABLE messages ADD COLUMN IF NOT EXISTS event jsonb")
    who = [r[0] for r in db.execute("""SELECT account_id FROM agents WHERE tool = 'terminal'
        GROUP BY account_id ORDER BY account_id LIMIT %s""", (CROWD + 1,))]
    big, crowd = who[0], who[1:]
    # 有频道的群排在前面，三种会话才都数得到。
    db.execute("""INSERT INTO group_members (group_id, account_id)
        SELECT in_group, %s FROM conversations WHERE in_group IS NOT NULL
        GROUP BY in_group ORDER BY count(*) DESC, in_group LIMIT %s ON CONFLICT DO NOTHING""", (big, GROUPS))
    behind(db, f"SELECT account_id, group_id FROM group_members WHERE account_id = {big}", UNREAD)
    room = db.execute("""SELECT in_group FROM conversations WHERE kind = 'group'
        ORDER BY last_id DESC NULLS LAST LIMIT 1""").fetchone()[0]
    db.execute("INSERT INTO group_members (group_id, account_id) SELECT %s, unnest(%s::int[]) ON CONFLICT DO NOTHING",
               (room, crowd))
    behind(db, f"SELECT account_id, group_id FROM group_members WHERE group_id = {room} AND account_id <> {big}", 20)
    db.execute("VACUUM ANALYZE")
    return big, crowd


def ask(db, who):
    """照 ring() 的做法：先查拉黑了谁，再算。返回 (那个数, 毫秒)。"""
    t0 = time.perf_counter()
    blocked = db.execute(BLOCKED, (who,)).fetchone()[0]
    n = db.execute(f"EXECUTE badge({int(who)}, ARRAY{list(blocked)}::integer[], '{{}}')").fetchone()[0]
    return n, (time.perf_counter() - t0) * 1000


def fresh(mode="auto"):
    """一条新连接，语句刚准备好，和服务端的连接池一样自己记着计划。"""
    db = open_db()
    db.execute("SET jit = off")                                 # 服务端连库时就是关的（db.rs）
    db.execute(f"SET plan_cache_mode = {mode}")
    db.execute(open("/lab/badge.sql").read())
    return db


def spread(ms):
    s = sorted(ms)
    return {"n": len(s), "p50": round(statistics.median(s), 1), "p95": round(s[int(0.95 * (len(s) - 1))], 1),
            "max": round(s[-1], 1), "sum": round(sum(s), 1)}


def explain(db, who):
    plan = db.execute(f"EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) EXECUTE badge({who}, '{{}}', '{{}}')").fetchone()[0][0]
    top = plan["Plan"]
    return {"plan_ms": round(plan["Planning Time"], 1), "run_ms": round(plan["Execution Time"], 1),
            "buffers": top["Shared Hit Blocks"] + top["Shared Read Blocks"], "read": top["Shared Read Blocks"]}


def main():
    with open_db("postgres") as pg:
        pg.execute("DROP DATABASE IF EXISTS badge")
        pg.execute("CREATE DATABASE badge TEMPLATE imbo")
    try:
        with open_db() as db:
            big, crowd = build(db)
            shape = db.execute("""SELECT (SELECT count(*) FROM group_members WHERE account_id = %(b)s),
                (SELECT count(*) FROM conversations c JOIN group_members gm ON gm.group_id = c.in_group
                 WHERE gm.account_id = %(b)s),
                (SELECT count(*) FROM deliveries d JOIN agents a ON a.id = d.agent_id
                 WHERE a.account_id = %(b)s AND a.tool = 'terminal' AND d.state IN ('pending', 'pushed'))""",
                               {"b": big}).fetchone()
        out = {"big": {"groups": shape[0], "rooms": shape[1], "waiting": shape[2]}}
        # 自动：头 5 次按参数现做计划，之后可能换成通用计划；另外两种各自钉死，看哪种吃亏。
        for mode in ("auto", "force_custom_plan", "force_generic_plan"):
            with fresh(mode) as db:
                got = [ask(db, big) for _ in range(TIMES)]
                out["big"][mode] = {"first": round(got[0][1], 1), **spread([ms for _, ms in got[1:]])}
                out["big"][mode]["explain"] = explain(db, big)
                out["big"]["badge"] = got[0][0]
        # 频道缺省只提醒「提到我」，没读的不算进去；全设成「全部」，才是真要数的几万条。
        with fresh() as db:
            db.execute("""INSERT INTO conversation_prefs (account_id, conversation_id, notify)
                SELECT %s, c.id, 'all' FROM conversations c JOIN group_members gm ON gm.group_id = c.in_group
                WHERE gm.account_id = %s AND c.kind = 'channel'
                ON CONFLICT (account_id, conversation_id) DO UPDATE SET notify = 'all'""", (big, big))
            got = [ask(db, big) for _ in range(TIMES)]
            out["big_all"] = {"badge": got[0][0], "first": round(got[0][1], 1),
                              **spread([ms for _, ms in got[1:]]), "explain": explain(db, big)}
        # 群里来一句：100 个人一个接一个。第一遍是刚起来的连接，后面是热的。
        with fresh() as db:
            rounds = [[ask(db, w) for w in crowd] for _ in range(5)]
        out["crowd"] = {"people": len(crowd), "badge_p50": statistics.median(n for n, _ in rounds[0]),
                        "first": spread([ms for _, ms in rounds[0]]),
                        "warm": spread([ms for _, ms in rounds[-1]])}
        with fresh("force_custom_plan") as db, open("/out/badge.plan.txt", "w") as f:
            for who in (big, crowd[0]):
                for r in db.execute(f"EXPLAIN (ANALYZE, BUFFERS) EXECUTE badge({who}, '{{}}', '{{}}')"):
                    f.write(r[0] + "\n")
                f.write("\n")
        with open("/out/badge.json", "w") as f:
            json.dump(out, f, indent=1)
        print(json.dumps(out))
    finally:
        with open_db("postgres") as pg:
            pg.execute("DROP DATABASE IF EXISTS badge WITH (FORCE)")


if __name__ == "__main__":
    main()
