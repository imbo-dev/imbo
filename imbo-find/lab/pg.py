#!/usr/bin/env python3
"""The Postgres way: tokens in an int[] beside each message, a GIN index over them. Also pg_trgm on
the text itself, and no index at all. Runs on the Studio, on a throwaway cluster."""
import os, re, subprocess, sys, statistics, time
D = os.path.expanduser("~/imbo-find-lab"); B = "/opt/homebrew/opt/postgresql@18/bin"
env = dict(os.environ, PGHOST=D, PGPORT="18620", PGDATABASE="postgres", LC_ALL="C", PATH=B + ":" + os.environ["PATH"])
def sh(*a, **k): return subprocess.run(a, env=env, check=True, text=True, capture_output=True, **k).stdout
def sql(s): return sh("psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-c", s).strip()
def timed(s):
    t = time.time(); sql(s); return time.time() - t
step = sys.argv[1]
if step == "up":
    sh("initdb", "-D", D + "/pg", "-U", os.environ["USER"], "--locale=C.UTF-8", "-E", "UTF8")
    open(D + "/pg/postgresql.conf", "a").write(f"listen_addresses=''\nport=18620\nunix_socket_directories='{D}'\nshared_buffers=128MB\njit=off\nmaintenance_work_mem=64MB\nmax_wal_size=4GB\n")
    subprocess.run(["pg_ctl", "-D", D + "/pg", "-l", D + "/pg.log", "-w", "start"], env=env, check=True, stdout=subprocess.DEVNULL)
elif step == "down":
    sh("pg_ctl", "-D", D + "/pg", "-m", "fast", "stop")
elif step == "load":
    sql("CREATE EXTENSION pg_trgm; CREATE EXTENSION intarray; CREATE UNLOGGED TABLE raw (id bigint, chat int, sender int, body text, words int[])")
    sh("psql", "-XAtq", "-c", f"\\copy raw FROM '{D}/run/pg.tsv'")
    sql("CREATE TABLE messages AS SELECT id, chat, sender, body FROM raw ORDER BY id; ALTER TABLE messages ADD PRIMARY KEY (id); CREATE INDEX ON messages (chat, id); CREATE TABLE message_words AS SELECT id, words FROM raw ORDER BY id; ALTER TABLE message_words ADD PRIMARY KEY (id); DROP TABLE raw; VACUUM ANALYZE")
    print("build gin on numbers: %.0f s" % timed("CREATE INDEX words_gin ON message_words USING gin (words gin__int_ops)"))
    print("build pg_trgm: %.0f s" % timed("CREATE INDEX body_trgm ON messages USING gin (body gin_trgm_ops)"))
    for t in ("messages", "message_words", "words_gin", "body_trgm"):
        print(t, sql(f"SELECT pg_size_pretty(pg_table_size('{t}'))"))
    print("one message more, us:", sql("""DO $$ BEGIN END $$; CREATE TEMP TABLE t AS SELECT * FROM message_words LIMIT 200"""))
    w = sql("EXPLAIN (ANALYZE, WAL, COSTS OFF) INSERT INTO message_words SELECT id + 10000000, words FROM t") if False else sql("EXPLAIN (ANALYZE, WAL, BUFFERS OFF, COSTS OFF) INSERT INTO message_words SELECT id + 10000000, words FROM message_words WHERE id < 200")
    print(w); sql("DELETE FROM message_words WHERE id >= 10000000")
else:
    rows = [l.rstrip("\n").split("\t") for l in open(D + "/run/pg-asks.tsv")]
    q = ["SET log_executor_stats = on; SET client_min_messages = log; SET enable_seqscan = " + ("on" if step == "like" else "off") + ";"]
    for kind, typed, cond in rows:
        lit = typed.replace("'", "''")
        if step == "gin":
            if not cond: continue
            inner = f"SELECT id FROM message_words WHERE words @@ '{cond}'::query_int ORDER BY id DESC LIMIT 300"
        else:
            inner = "SELECT id FROM messages WHERE " + " AND ".join(f"body ILIKE '%{w}%'" for w in lit.split()) + " ORDER BY id DESC LIMIT 300"
        q.append(f"\\echo ASK\t{kind}\nSELECT count(*), sum(length(body)) FROM (SELECT m.body FROM ({inner}) x JOIN messages m USING (id)) y;")
    if step == "like": q = q[:1] + q[1:81]
    r = subprocess.run(["psql", "-XAtq"], input="\n".join(q), env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
    by = {}
    for part in r.split("ASK\t")[1:]:
        kind = part.split("\n")[0]
        m = re.search(r"([\d.]+) s user, ([\d.]+) s system, ([\d.]+) s elapsed", part)
        if m: by.setdefault(kind, []).append((float(m[1]) + float(m[2])) * 1e3)
    every = sorted(x for v in by.values() for x in v)
    for k, v in list(by.items()) + [("ALL", every)]:
        v = sorted(v); print(f"{k:<14}{len(v):>4} asked  p50 {v[len(v)//2]:8.2f}  p95 {v[int(len(v)*.95)]:8.2f}  max {v[-1]:8.2f} ms (processor)")
