#!/usr/bin/env python3
"""What a small server takes: how long the everyday requests take, with how
many computers connected. Runs beside the server's container, sharing its
network, so it doesn't eat the processor being measured.

    load.py plan <accounts>                 pick accounts, find what each can read, write /out/plan.json
    load.py mix <accounts> <minutes>        the everyday mix, one account's worth of use per account
    load.py burst <computers>               all of them connect at once
    load.py once [accounts]                 one of each request, to look at the plans

`mix` and `burst` write /out/<name>.json; `--name` says which, `--old` leaves
out what 0.2.36 doesn't have (channels, jobs), `--plan <file>` is the plan to
use when there is more than one machine. Times are milliseconds.
"""

import asyncio
import json
import os
import random
import statistics
import sys
import time

import aiohttp

U = "http://127.0.0.1:8080"
OUT = "/out"
R = random.Random(7)
PLAN = f"{OUT}/plan.json"

# Per account per minute, from what people do: open the App six times an
# hour, read twice as many conversations, send what the account's share of
# 15,000 messages a week comes to, search now and then, a job now and then.
RATES = {"open": 0.10, "agents": 0.10, "channels": 0.08, "messages": 0.20, "send": 0.16,
         "search": 0.02, "job": 0.01}
OLD_OUT = ("channels", "job")


def tokens():
    with open(f"{OUT}/tokens.json") as f:
        return [t for t in json.load(f) if not t.get("gone") and t.get("pc") and (t.get("app") or t.get("web"))]


def auth(t):
    """Headers of this account's App (or web) sign-in."""
    if t.get("app"):
        return {"authorization": "Bearer " + t["app"], "imbo-api": "2"}
    return {"cookie": t["web"], "origin": "https://app.imbo.dev", "imbo-api": "2"}


class Run:
    def __init__(self, http, old=False):
        self.http, self.old = http, old
        self.took = {}          # action -> [ms, …]
        self.bad = {}           # action -> {status: count}
        self.sent = {}          # marker -> time sent
        self.e2e = []           # ms from sent to the peer's session hearing it
        self.stop = False

    async def call(self, action, method, path, headers, body=None):
        t0 = time.perf_counter()
        status = 0
        try:
            async with self.http.request(method, U + path, headers={"content-type": "application/json", **headers},
                                         json=body, timeout=aiohttp.ClientTimeout(total=30)) as r:
                status = r.status
                out = await r.json(content_type=None)
        except (aiohttp.ClientError, asyncio.TimeoutError, OSError):
            out = None
        ms = (time.perf_counter() - t0) * 1000
        if action:
            self.took.setdefault(action, []).append(ms)
            if not 200 <= status < 300:
                self.bad.setdefault(action, {})[str(status)] = self.bad.setdefault(action, {}).get(str(status), 0) + 1
        return out

    # ---- what one account does ----

    async def act(self, who, what):
        h = auth(who["t"])
        if what == "open":                      # the App's first screen
            await self.call("open:me", "GET", "/v1/me", h)
            await self.call("open:conversations", "GET", "/v1/conversations", h)
            await self.call("open:groups", "GET", "/v1/groups", h)
        elif what == "agents":
            await self.call("agents", "GET", "/v1/agents", h)
        elif what == "channels" and who.get("group"):
            await self.call("channels", "GET", f"/v1/groups/{who['group']}/channels", h)
        elif what == "messages":
            await self.call("messages", "GET", f"/v1/conversations/{who['channel']}/messages?limit=30", h)
        elif what == "search":
            await self.call("search", "GET", f"/v1/conversations/{who['channel']}/search?q={R.choice(['the', '改', 'code', '好'])}", h)
        elif what == "send" and who["to"]:
            mark = f"perf-{who['t']['id']}-{len(self.sent)}"
            self.sent[mark] = time.perf_counter()
            await self.call("send", "POST", "/v1/messages", h,
                            {"to": who["to"], "body": f"{mark} 看一下这个", "client_msg_id": mark})
        elif what == "job" and who.get("key"):
            await self.call("job", "POST", "/v1/jobs", {"authorization": "Bearer " + who["key"]},
                            {"key": f"perf-{time.time()}", "content": {"task": "Find the cause of the error in <input>.",
                                                                       "input": {"message": "KeyError: price"}}})

    async def person(self, who, minutes):
        """One account's requests, each kind arriving on its own clock."""
        async def one(what, rate):
            while not self.stop:
                await asyncio.sleep(R.expovariate(rate / 60))
                if self.stop:
                    return
                await self.act(who, what)
        kinds = [k for k in RATES if not (self.old and k in OLD_OUT)]
        await asyncio.gather(*[one(k, RATES[k]) for k in kinds])

    async def probe(self, every=15):
        """What the monitoring (and install.sh, which waits 3 seconds) sees."""
        while not self.stop:
            await asyncio.sleep(every)
            if self.stop:
                return
            await self.call("health", "GET", "/v1/health", {})

    # ---- a computer of this account, connected the whole time ----

    async def computer(self, who, ready):
        t = who["t"]
        sessions = [{"tool": "claude-code", "session_id": who["sessions"][k], "title": f"体检 {k}", "online": True}
                    for k in range(len(who["sessions"]))]
        hello = {"type": "hello", "client_version": "2.0.0", "api": None if self.old else 2, "sessions": sessions}
        while not self.stop:
            try:
                async with self.http.ws_connect(U + "/v1/ws", headers={"authorization": "Bearer " + t["pc"]},
                                                timeout=60, heartbeat=None) as ws:
                    await ws.send_json(hello)
                    if not ready.done():
                        ready.set_result(time.perf_counter())
                    async for m in ws:
                        if m.type != aiohttp.WSMsgType.TEXT:
                            break
                        f = json.loads(m.data)
                        if f.get("type") == "deliver":
                            mark = (f.get("message") or {}).get("body", "").split(" ")[0]
                            if mark in self.sent:
                                self.e2e.append((time.perf_counter() - self.sent.pop(mark)) * 1000)
            except (aiohttp.ClientError, asyncio.TimeoutError, OSError):
                if self.stop:
                    return
                await asyncio.sleep(1)


def spread(ms):
    ms = sorted(ms)
    if not ms:
        return None
    at = lambda q: ms[min(len(ms) - 1, int(q * len(ms)))]
    return {"n": len(ms), "p50": round(statistics.median(ms), 1), "p95": round(at(0.95), 1), "max": round(ms[-1], 1)}


async def plan(n):
    """Which accounts to use, and what each of them can read."""
    out = []
    async with aiohttp.ClientSession(connector=aiohttp.TCPConnector(limit=0)) as http:
        run = Run(http)
        have = tokens()
        mine = {t["id"] for t in have}
        for t in have:
            if len(out) >= n:
                break
            h = auth(t)
            cs = ((await run.call(None, "GET", "/v1/conversations", h)) or {}).get("conversations", [])
            pick = lambda kind: next((c for c in cs if c["kind"] == kind), None)
            direct = pick("direct")
            if not (direct and direct.get("peer", {}).get("id") in mine):
                continue
            # 2.0 的第一屏只给私聊和临时群，群和频道要再问一次；0.2.36 的会话列表里就有群。
            gs = ((await run.call(None, "GET", "/v1/groups", h)) or {}).get("groups", [])
            group = gs[0]["id"] if gs else None
            channel = None
            if group:
                cl = (await run.call(None, "GET", f"/v1/groups/{group}/channels", h)) or {}
                # 主频道，两个版本读的是同一批历史消息，才比得出来。
                chans = cl.get("channels", [])
                channel = next((c["id"] for c in chans if c["kind"] == "group"), None) \
                    or next((c["id"] for c in chans), None)
            channel = channel or (pick("channel") or pick("group") or {}).get("id")
            if not channel:
                continue
            made = await run.call(None, "POST", "/v1/programs", {"authorization": "Bearer " + t["pc"]},
                                  {"name": f"体检 {t['id']}", "tool": "claude-code", "folder": "~/work"})
            out.append({"id": t["id"],
                        "group": group,
                        "channel": channel, "direct": direct["id"],
                        "to": str(direct["peer"]["id"]), "key": (made or {}).get("key"),
                        "sessions": [f"99999999-0000-4000-8000-{t['id']:06d}{k:06d}" for k in range(3)]})
    with open(PLAN, "w") as f:
        json.dump(out, f)
    print(f"{len(out)} accounts, {sum(1 for x in out if x['group'])} of them in a group, "
          f"{sum(1 for x in out if x['key'])} with a program")


async def once(n, old):
    """One of each kind of request, for the first few accounts. For looking at
    the plans: turn auto_explain on first, then read them out of the log."""
    with open(PLAN) as f:
        plan = json.load(f)[:n]
    by_id = {t["id"]: t for t in tokens()}
    async with aiohttp.ClientSession(connector=aiohttp.TCPConnector(limit=0)) as http:
        run = Run(http, old)
        for p in plan:
            if p["id"] not in by_id:
                continue
            for what in RATES:
                if not (old and what in OLD_OUT):
                    await run.act({**p, "t": by_id[p["id"]]}, what)
            await run.call("health", "GET", "/v1/health", {})
    for k, v in sorted(run.took.items()):
        print(f"  {k:22} {max(v):8.0f} 毫秒 × {len(v)}")
    print("没成：", json.dumps(run.bad))


async def mix(n, minutes, name, old):
    with open(PLAN) as f:
        plan = json.load(f)[:n]
    by_id = {t["id"]: t for t in tokens()}
    who = [{**p, "t": by_id[p["id"]]} for p in plan if p["id"] in by_id]
    async with aiohttp.ClientSession(connector=aiohttp.TCPConnector(limit=0)) as http:
        run = Run(http, old)
        ready = [asyncio.get_event_loop().create_future() for _ in who]
        pcs = [asyncio.create_task(run.computer(w, r)) for w, r in zip(who, ready)]
        t0 = time.perf_counter()
        await asyncio.wait(ready, timeout=120)
        on = sum(1 for r in ready if r.done())
        print(f"{on}/{len(who)} computers connected in {time.perf_counter() - t0:.1f}s", flush=True)
        people = [asyncio.create_task(run.person(w, minutes)) for w in who]
        people.append(asyncio.create_task(run.probe()))
        await asyncio.sleep(minutes * 60)
        run.stop = True
        for p in people + pcs:
            p.cancel()
        await asyncio.sleep(0.2)
    got = {k: spread(v) for k, v in sorted(run.took.items())}
    got["deliver"] = spread(run.e2e)
    with open(f"{OUT}/{name}.json", "w") as f:
        json.dump({"accounts": len(who), "minutes": minutes, "old": old, "connected": on,
                   "took": got, "bad": run.bad, "never_delivered": len(run.sent)}, f, indent=1)
    for k, v in got.items():
        print(f"  {k:22} {v and v['n']:>5} 次  p50 {v and v['p50']:>7}  p95 {v and v['p95']:>7}  最慢 {v and v['max']:>8}")
    print("没成：", json.dumps(run.bad), " 没送到：", len(run.sent))


async def burst(n, name, old):
    """Every computer connects at once, as after the server restarts."""
    with open(PLAN) as f:
        plan = json.load(f)
    by_id = {t["id"]: t for t in tokens()}
    who = [{**p, "t": by_id[p["id"]]} for p in plan if p["id"] in by_id][:n]
    async with aiohttp.ClientSession(connector=aiohttp.TCPConnector(limit=0)) as http:
        run = Run(http, old)
        ready = [asyncio.get_event_loop().create_future() for _ in who]
        t0 = time.perf_counter()
        pcs = [asyncio.create_task(run.computer(w, r)) for w, r in zip(who, ready)]
        await asyncio.wait(ready, timeout=180)
        up = sorted((r.result() - t0) * 1000 for r in ready if r.done())
        run.stop = True
        for p in pcs:
            p.cancel()
        await asyncio.sleep(0.2)
    got = {"computers": len(who), "connected": len(up), "ms": spread(up)}
    with open(f"{OUT}/{name}.json", "w") as f:
        json.dump(got, f, indent=1)
    print(f"{len(up)}/{len(who)} connected; first {up[0]:.0f} ms, half {up[len(up) // 2]:.0f} ms, last {up[-1]:.0f} ms")


def main():
    global PLAN
    a = sys.argv[1:]
    if not a:
        sys.exit(__doc__)
    old = "--old" in a
    a = [x for x in a if x != "--old"]
    if "--plan" in a:
        i = a.index("--plan")
        PLAN = f"{OUT}/{a[i + 1]}"
        a = a[:i] + a[i + 2:]
    name = a[0]
    if "--name" in a:
        i = a.index("--name")
        name = a[i + 1]
        a = a[:i] + a[i + 2:]
    if a[0] == "plan":
        asyncio.run(plan(int(a[1])))
    elif a[0] == "mix":
        asyncio.run(mix(int(a[1]), float(a[2]), name, old))
    elif a[0] == "once":
        asyncio.run(once(int(a[1]) if len(a) > 1 else 3, old))
    elif a[0] == "burst":
        asyncio.run(burst(int(a[1]), name, old))


if __name__ == "__main__":
    main()
