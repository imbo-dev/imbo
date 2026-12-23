#!/usr/bin/env python3
"""把夜里跑出来的几轮拼成报告里的表格。只读 out/，不跑任何东西。

    table.py            一倍量和十倍量的对照表、一拥而上、内存处理器
"""

import json
import os
import sys

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "out")
# 任务书点名要量的那几项，顺序照它写的来；「某个频道的消息」两个版本读的是同一批历史。
NAME = {
    "open:me": "开 App：拿自己的信息",
    "open:conversations": "开 App：会话列表",
    "open:groups": "开 App：群列表",
    "agents": "会话里的人",
    "channels": "频道列表（2.0 才有）",
    "messages": "某个频道的消息",
    "send": "发一条",
    "deliver": "端到端送达",
    "search": "搜索",
    "job": "起一个活（2.0 才有）",
    "health": "查健康（监控每 15 秒一次）",
}
GOAL = 200.0


def load(name):
    try:
        with open(f"{OUT}/{name}.json") as f:
            return json.load(f)
    except FileNotFoundError:
        return None


def cell(s):
    return f"{s['p50']} / {s['p95']}（{s['n']} 次）" if s else "没赶上"


def compare(tag, old, new):
    if not (old and new):
        print(f"\n**{tag}**：缺 {'0.2.36' if not old else '2.0'} 那一轮。\n")
        return
    print(f"\n### {tag}（{new['accounts']} 个账号，{new['minutes']} 分钟）\n")
    print("| 请求 | 0.2.36 p50/p95 | 2.0 p50/p95 | 2.0 ÷ 0.2.36（p95） | 目标 | 过没过 |")
    print("| --- | --- | --- | --- | --- | --- |")
    for k, label in NAME.items():
        o, n = old["took"].get(k), new["took"].get(k)
        if not (o or n):
            continue
        ratio = f"{n['p95'] / o['p95']:.2f}" if (o and n and o["p95"]) else "—"
        goal = "p95 < 200 毫秒"
        ok = "—" if not n else ("过" if n["p95"] < GOAL else "**没过**")
        print(f"| {label} | {cell(o)} | {cell(n)} | {ratio} | {goal} | {ok} |")
    for v, w in (("0.2.36", old), ("2.0", new)):
        print(f"\n- {v}：{w['connected']}/{w['accounts']} 台电脑连上，没成 {json.dumps(w['bad'], ensure_ascii=False)}，"
              f"发了没送到 {w['never_delivered']} 条")


def cost(names):
    print("\n### 机器吃掉多少\n")
    print("| 轮次 | 容器内存峰值 | 服务端 | Postgres | 交换区 | 数据库连接 | 处理器秒（服务端 / pg） | 当时机器负载 | 标定 |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    for n in names:
        w = load(f"{n}.watch")
        if not w:
            continue
        p, c = w["peak"], w.get("cpu_s", {})
        print(f"| {n} | {p['cg_mb']} MB | {p['server_mb']} MB | {p['pg_mb']} MB | {p['swap_mb']} MB | {p['conns']} | "
              f"{c.get('server', '—')} / {c.get('pg', '—')} | {w.get('load', '—')} | {w.get('speed_ms', '—')} 毫秒 |")
    print("\n容器内存峰值是 cgroup 记的那一个数，服务端和 Postgres 两列各算各的常驻内存，"
          "Postgres 那一列把共享内存重复算进了每个后台进程，所以两列加起来会超过容器那一个数。")


def main():
    for tag, a, b in (("一倍量：现在的线上", "old-1x", "new-1x"), ("十倍量", "old-10x", "new-10x")):
        compare(tag, load(a), load(b))
    print("\n### 一拥而上：所有电脑同时连\n")
    print("| 版本 | 连上 | 一半 | 95% | 最慢 | 目标 |")
    print("| --- | --- | --- | --- | --- | --- |")
    for v, n in (("0.2.36", "old-burst"), ("2.0", "new-burst"), ("改后", "fix-burst")):
        b = load(n)
        if not b:
            continue
        m = b["ms"] or {"p50": "—", "p95": "—", "max": "—"}
        print(f"| {v} | {b['connected']}/{b['computers']} | {m['p50']} 毫秒 | {m['p95']} 毫秒 | {m['max']} 毫秒 | 30 秒内全回来 |")
    new, fix = load("new-10x"), load("fix-10x")
    if new and fix:
        print("\n### 十倍量：改前和改后\n")
        print("| 请求 | 改前 p50/p95 | 改后 p50/p95 | 过没过 |")
        print("| --- | --- | --- | --- |")
        for k, label in NAME.items():
            n, f = new["took"].get(k), fix["took"].get(k)
            if n and f:
                print(f"| {label} | {cell(n)} | {cell(f)} | {'过' if f['p95'] < GOAL else '**没过**'} |")
    one = load("new-10x-0.2core")
    if one:
        print("\n### 只给 0.2 个核的十倍量（照线上积分用完以后的份额）\n")
        print("| 请求 | p50 / p95 |")
        print("| --- | --- |")
        for k, label in NAME.items():
            s = one["took"].get(k)
            if s:
                print(f"| {label} | {cell(s)} |")
    cost(["old-1x", "new-1x", "old-10x", "new-10x", "old-burst", "new-burst",
          "new-10x-0.2core", "old-idle", "new-idle", "fix-10x", "fix-burst"])


if __name__ == "__main__":
    sys.exit(main())
