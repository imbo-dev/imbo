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
MIXED = "**alpha.1 和改后的差别，不全是体检的功劳：改后那版里也有 v2 这几天的新功能。**"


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
    print("| 轮次 | 内存峰值（不算文件缓存） | 其中服务端 | 交换区 | 数据库连接 | 平均占几个核（服务端 + Postgres） | 处理器秒（服务端 / Postgres） | 当时机器负载 | 标定 |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    for n in names:
        w = load(f"{n}.watch")
        if not w:
            continue
        p, c = w["peak"], w["cpu_s"]
        print(f"| {n} | {p['used_mb']} MB | {p['server_mb']} MB | {p['swap_mb']} MB | {p['conns']} | {w['cores']} | "
              f"{c['server']} / {c['pg']}（{w['secs']} 秒里） | {w.get('load', '—')} | {w.get('speed_ms', '—')} 毫秒 |")
    print("\n容器里没有操作系统自己和 SSM 那些常驻程序，线上要另外加上。")


def main():
    for tag, a, b in (("一倍量：现在的线上", "old-1x", "new-1x"), ("十倍量", "old-10x", "new-10x")):
        compare(tag, load(a), load(b))
    print("\n### 一拥而上：所有电脑同时连\n")
    if load("fix-burst"):
        print(MIXED + "\n")
    print("| 版本 | 连上 | 一半 | 95% | 最慢 | 目标 |")
    print("| --- | --- | --- | --- | --- | --- |")
    for v, n in (("0.2.36", "old-burst"), ("2.0（alpha.1）", "new-burst"), ("036172c（底）", "base-burst"),
                 ("改后（aa8f181）", "fix-burst")):
        b = load(n)
        if not b:
            continue
        m = b["ms"] or {"p50": "—", "p95": "—", "max": "—"}
        print(f"| {v} | {b['connected']}/{b['computers']} | {m['p50']} 毫秒 | {m['p95']} 毫秒 | {m['max']} 毫秒 | 30 秒内全回来 |")
    new, base, fix = load("new-10x"), load("base-10x"), load("fix-10x")
    if new and fix:
        print("\n### 十倍量：alpha.1 和改后\n")
        print(MIXED + ("体检自己省了多少，看最后一列。\n" if base else "036172c 没赶上单量，体检自己省了多少分不出来。\n"))
        extra = (" 036172c（底） |", " --- |", " 改后 ÷ 底（p95） |") if base else ("", "", "")
        print(f"| 请求 | alpha.1 p50/p95 |{extra[0]} 改后 aa8f181 p50/p95 | 改后过没过 |{extra[2]}")
        print(f"| --- | --- |{extra[1]} --- | --- |{extra[1]}")
        for k, label in NAME.items():
            n, b, f = new["took"].get(k), base and base["took"].get(k), fix["took"].get(k)
            if not (n and f):
                continue
            ratio = f"{f['p95'] / b['p95']:.2f}" if b and b["p95"] else "—"
            print(f"| {label} | {cell(n)} |" + (f" {cell(b)} |" if base else "") +
                  f" {cell(f)} | {'过' if f['p95'] < GOAL else '**没过**'} |" + (f" {ratio} |" if base else ""))
    for one, who in ((load("new-10x-0.2core"), "alpha.1"), (load("fix-10x-0.2core"), "改后")):
        if not one:
            continue
        print(f"\n### 只给 0.2 个核的十倍量，{who}（照线上积分用完以后的份额）\n")
        print("| 请求 | p50 / p95 |")
        print("| --- | --- |")
        for k, label in NAME.items():
            s = one["took"].get(k)
            if s:
                print(f"| {label} | {cell(s)} |")
    cost(["old-1x", "new-1x", "old-10x", "new-10x", "old-burst", "new-burst",
          "new-10x-0.2core", "old-idle", "new-idle", "base-10x", "fix-10x", "base-burst", "fix-burst", "fix-10x-0.2core"])


if __name__ == "__main__":
    sys.exit(main())
