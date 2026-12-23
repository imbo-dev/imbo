#!/usr/bin/env python3
"""What the machine is doing while the load runs. Inside the container.

    watch.py on                     turn on pg_stat_statements (restarts PostgreSQL)
    watch.py sample <seconds> <to>  memory, processor and connections every second
    watch.py slow <to>              the statements that took the most time, then forget them
    watch.py speed                  how fast this container is right now, for comparing rounds
    watch.py explain on|off         log the plan of every statement over 50 ms (costs a little)
"""

import json
import re
import subprocess
import sys
import time

PG = ["runuser", "-u", "postgres", "--", "psql", "-d", "imbo", "-tAqc"]


def sql(q):
    return subprocess.run(PG + [q], capture_output=True, text=True).stdout.strip()


def rss_and_cpu(pattern):
    """(resident KB, processor seconds) of every process whose command matches.
    Postgres's shared memory is counted once per process, so `pg_mb` only says
    which way it is going; what the machine really holds is `cg_mb`."""
    out = subprocess.run(["ps", "-eo", "rss=,time=,args="], capture_output=True, text=True).stdout
    kb = secs = 0
    for line in out.splitlines():
        f = line.split(None, 2)
        if len(f) == 3 and re.search(pattern, f[2]) and "watch.py" not in f[2]:
            kb += int(f[0])
            h, m, s = (f[1] + ":0:0").split(":")[:3]
            secs += int(h) * 3600 + int(m) * 60 + float(s)
    return kb, secs


def cgroup(name, default=0):
    try:
        with open(f"/sys/fs/cgroup/{name}") as f:
            return int(f.read().split()[0])
    except (OSError, ValueError):
        return default


def timeit():
    t = time.perf_counter()
    x = 0
    for i in range(2_000_000):
        x += i * i
    return round((time.perf_counter() - t) * 1000, 1)


def main():
    a = sys.argv[1:] or sys.exit(__doc__)
    if a[0] == "on":
        # ALTER SYSTEM 写在数据目录里，容器重建了还在；写 /etc 下的那份会跟着容器没。
        sql("ALTER SYSTEM SET shared_preload_libraries = 'pg_stat_statements'")
        subprocess.run(["pg_ctlcluster", "18", "main", "restart"], check=True)
        sql("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        print(sql("SELECT count(*) FROM pg_stat_statements") or "no pg_stat_statements")
    elif a[0] == "explain":
        # Every plan of a statement over 50 ms into the log, for finding what
        # reads a whole table. Costs a little: off while timing.
        want = a[1] == "on"
        for k, v in (("session_preload_libraries", "'auto_explain'"), ("auto_explain.log_min_duration", "'50ms'"),
                     ("auto_explain.log_analyze", "on"), ("auto_explain.log_buffers", "on"),
                     ("auto_explain.log_nested_statements", "on"), ("auto_explain.log_format", "text")):
            sql(f"ALTER SYSTEM SET {k} = {v}" if want else f"ALTER SYSTEM RESET {k}")
        sql("SELECT pg_reload_conf()")
        print("auto_explain", "on" if want else "off", sql("SHOW session_preload_libraries"))
    elif a[0] == "sample":
        secs, to = float(a[1]), a[2]
        series, end = [], time.time() + secs
        was = {"server": 0, "pg": 0}
        while time.time() < end:
            t = time.time()
            s_kb, s_cpu = rss_and_cpu(r"imbo-server")
            p_kb, p_cpu = rss_and_cpu(r"postgres")
            conns = sql("SELECT count(*) FROM pg_stat_activity WHERE datname = 'imbo'")
            series.append({"t": round(t, 1), "server_mb": round(s_kb / 1024, 1), "pg_mb": round(p_kb / 1024, 1),
                           "server_cpu": round(s_cpu - was["server"], 2), "pg_cpu": round(p_cpu - was["pg"], 2),
                           "conns": int(conns or 0),
                           "cg_mb": round(cgroup("memory.current") / 1048576, 1),
                           "swap_mb": round(cgroup("memory.swap.current") / 1048576, 1)})
            was = {"server": s_cpu, "pg": p_cpu}
            time.sleep(max(0, 1 - (time.time() - t)))
        peak = lambda k: max(x[k] for x in series[1:] or series)
        with open(to, "w") as f:
            json.dump({"peak": {k: peak(k) for k in ("server_mb", "pg_mb", "cg_mb", "swap_mb", "conns")},
                       "cpu_s": {"server": round(sum(x["server_cpu"] for x in series[1:]), 1),
                                 "pg": round(sum(x["pg_cpu"] for x in series[1:]), 1)},
                       "series": series}, f)
        print(json.dumps({"peak": {k: peak(k) for k in ("server_mb", "pg_mb", "cg_mb", "swap_mb", "conns")}}))
    elif a[0] == "speed":
        # The same arithmetic every time: how much of a processor this
        # container really gets right now. Every round carries its own, so a
        # busy host can be told from a slow server.
        best = min(timeit(), timeit(), timeit())
        print(json.dumps({"speed_ms": best}))
    elif a[0] == "slow":
        rows = sql("""SELECT round(total_exec_time)::text || '|' || calls || '|' || round(mean_exec_time::numeric, 1) || '|' ||
                             round(max_exec_time) || '|' || left(regexp_replace(query, '\\s+', ' ', 'g'), 200)
                      FROM pg_stat_statements WHERE dbid = (SELECT oid FROM pg_database WHERE datname = 'imbo')
                      ORDER BY total_exec_time DESC LIMIT 15""")
        out = [dict(zip(("total_ms", "calls", "mean_ms", "max_ms", "query"), r.split("|", 4))) for r in rows.splitlines() if r]
        with open(a[1], "w") as f:
            json.dump(out, f, indent=1)
        for r in out[:10]:
            print(f"  {r['total_ms']:>8} ms  {r['calls']:>6} 次  平均 {r['mean_ms']:>7}  最慢 {r['max_ms']:>7}  {r['query'][:110]}")
        sql("SELECT pg_stat_statements_reset()")


if __name__ == "__main__":
    main()
