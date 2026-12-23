#!/usr/bin/env python3
"""What the machine is doing while the load runs. Inside the container.

    watch.py on                     turn on pg_stat_statements (restarts PostgreSQL)
    watch.py sample <seconds> <to>  memory, processor and connections every second. `used_mb` is
                                    what can't be given back (without the file cache), `cores` how
                                    many processors the server and PostgreSQL kept busy on average
    watch.py slow <to>              the statements that took the most time, then forget them
    watch.py speed                  how fast this container is right now, for comparing rounds
    watch.py explain on|off         log the plan of every statement over 50 ms (costs a little)
"""

import glob
import json
import os
import subprocess
import sys
import time

HZ, PAGE_KB = os.sysconf("SC_CLK_TCK"), os.sysconf("SC_PAGE_SIZE") // 1024
PG = ["runuser", "-u", "postgres", "--", "psql", "-d", "imbo", "-tAqc"]


def sql(q):
    return subprocess.run(PG + [q], capture_output=True, text=True).stdout.strip()


def usage(name):
    """(resident MB, processor seconds so far) of the processes called this.
    Read from /proc: `ps` counts whole seconds. Children that are gone are in
    their parent's count, which only the topmost one adds, or a connection
    that closed would take its time with it. Postgres's shared memory is in
    every process of its, so for memory look at `used_mb`."""
    kb = ticks = 0
    of = {}
    for d in glob.glob("/proc/[0-9]*"):
        try:
            with open(f"{d}/stat") as f:
                comm, rest = f.read().split("(", 1)[1].rsplit(") ", 1)
            if comm == name:
                of[d.rsplit("/", 1)[1]] = rest.split()
                with open(f"{d}/statm") as f:
                    kb += int(f.read().split()[1]) * PAGE_KB
        except OSError:
            continue
    for f in of.values():
        ticks += int(f[11]) + int(f[12]) + (0 if f[1] in of else int(f[13]) + int(f[14]))
    return round(kb / 1024, 1), ticks / HZ


def cgroup(name, default=0):
    try:
        with open(f"/sys/fs/cgroup/{name}") as f:
            return int(f.read().split()[0])
    except (OSError, ValueError):
        return default


def memory():
    with open("/sys/fs/cgroup/memory.stat") as f:
        return {k: int(v) for k, v in (line.split() for line in f)}


def mb(n):
    return round(n / 1048576, 1)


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
        # Ends early when `<to>.stop` appears: the load is over.
        secs, to = float(a[1]), a[2]
        series, end, conns = [], time.time() + secs, 0
        while time.time() < end and not os.path.exists(to + ".stop"):
            t = time.time()
            (s_mb, s_cpu), (p_mb, p_cpu) = usage("imbo-server"), usage("postgres")
            if len(series) % 10 == 0:           # asking is a connection too
                conns = int(sql("SELECT count(*) FROM pg_stat_activity WHERE datname = 'imbo'") or 0)
            stat = memory()
            series.append({"t": round(t, 1), "server_mb": s_mb, "pg_mb": p_mb, "server_cpu": s_cpu, "pg_cpu": p_cpu,
                           "conns": conns, "used_mb": mb(cgroup("memory.current") - stat["active_file"] - stat["inactive_file"]),
                           "cg_mb": mb(cgroup("memory.current")), "swap_mb": mb(cgroup("memory.swap.current"))})
            time.sleep(max(0, 1 - (time.time() - t)))
        ran = series[-1]["t"] - series[0]["t"]
        cpu = {k: round(series[-1][f"{k}_cpu"] - series[0][f"{k}_cpu"], 2) for k in ("server", "pg")}
        got = {"peak": {k: max(x[k] for x in series) for k in ("server_mb", "pg_mb", "used_mb", "cg_mb", "swap_mb", "conns")},
               "secs": round(ran), "cpu_s": cpu, "cores": round(sum(cpu.values()) / max(ran, 1), 3)}
        with open(to, "w") as f:
            json.dump({**got, "series": series}, f)
        print(json.dumps(got))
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
