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
import random
import statistics
import sys
import time

import aiohttp

U = "http://127.0.0.1:8080"
OUT = "/out"
R = random.Random(7)
STAMP = int(time.time()) % 100000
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
        self.n = 0              # 发出去的第几条，只增不减：标记不能重复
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
            self.n += 1
            # 带上轮次：同一个账号重复的 client_msg_id 服务端当成重发，不会再推一次。
            mark = f"perf-{STAMP}-{who['t']['id']}-{self.n}"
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
            # 每个账号的每种动作自己一串随机数，种子按账号号和动作名定：两台机器上
            # 到达的时刻就一模一样，样本少的那几轮也比得出来（共用一串的话，动作种数
            # 不同的两边抽到的是不同的时刻，0.2.36 那边少了频道和起活，就会错开）。
            rnd = random.Random(f"{who['id']}-{what}")
            while not self.stop:
                await asyncio.sleep(rnd.expovariate(rate / 60))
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
        sessions = [{**s, "online": True} for s in who["sessions"]]
        hello = {"type": "hello", "client_version": "2.0.0", "api": None if self.old else 2, "sessions": sessions}
        while not self.stop:
            try:
                async with self.http.ws_connect(U + "/v1/ws", headers={"authorization": "Bearer " + t["pc"]},
                                                timeout=60, heartbeat=None, autoping=False) as ws:
                    # 服务端一帧处理完才读下一帧，而 welcome 在登记会话之前就回了，所以跟一个
                    # ping：pong 回来才是这台电脑的会话都登记上了。
                    await ws.send_json(hello)
                    await ws.ping()
                    async for m in ws:
                        if m.type == aiohttp.WSMsgType.PONG:
                            if not ready.done():
                                ready.set_result(time.perf_counter())
                            continue
                        if m.type == aiohttp.WSMsgType.PING:
                            await ws.pong(m.data)
                            continue
                        if m.type != aiohttp.WSMsgType.TEXT:
                            break
                        f = json.loads(m.data)
                        if f.get("type") == "deliver":
                            mark = (f.get("message") or {}).get("body", "").split(" ")[0]
                            if mark in self.sent:
                                self.e2e.append((time.perf_counter() - self.sent.pop(mark)) * 1000)
                            # 和真客户端一样回执，不然 30 秒后又推一遍。
                            await ws.send_json({"type": "ack", "message_id": f["message"]["id"],
                                                "agent_id": f["agent_id"], "via": "inject"})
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


def sessions_of(t):
    """三个固定的会话号，每个账号一套，标题拿来当地址用。"""
    return [{"tool": "claude-code", "session_id": f"99999999-0000-4000-8000-{t['id']:06d}{k:06d}",
             "title": f"量{k}"} for k in range(3)]


async def shares_all(run, t, mine):
    """这个账号把自己的会话全给谁看了。库里的老会话最后在线都是十几天前，接口按
    「在线或 7 天内在线过」筛，谁也看不见，所以量的时候一律用新报上去的会话；
    对方要能找到它，分享得是 all。"""
    cs = ((await run.call(None, "GET", "/v1/contacts", auth(t))) or {}).get("contacts", [])
    return {c["id"] for c in cs if c["id"] in mine and (c.get("share") or {}).get("share") == "all"}


async def entry(run, t, sessions):
    """One account's row of the plan: what it reads and what it works with."""
    h = auth(t)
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
    if not channel:
        cs = ((await run.call(None, "GET", "/v1/conversations", h)) or {}).get("conversations", [])
        channel = next((c["id"] for c in cs if c["kind"] in ("channel", "group")), None)
    if not channel:
        return None
    # 名字每次不一样：同一个账号下重名的程序建不出来，建不出来就没有钥匙，起不了活。
    made = await run.call(None, "POST", "/v1/programs", {"authorization": "Bearer " + t["pc"]},
                          {"name": f"体检 {t['id']}-{STAMP}", "tool": "claude-code", "folder": "~/work"})
    return {"id": t["id"], "group": group, "channel": channel, "to": None,
            "key": (made or {}).get("key"), "sessions": sessions}


async def plan(n, like=None):
    """Which accounts to use, and what each of them can read. Two at a time,
    writing to each other's session and next to each other in the file: a round
    takes the first so many, and end to end is only measured when both are in.
    `--like <别的 plan>` 照搬那份的账号和地址，只把频道、钥匙按这台重查一遍：
    0.2.36 的联系人列表里没有「分享给谁」这一项，配不了对，而两份库是同一批数据
    升级前后的样子，所以照搬反而更好比。"""
    out, done = [], set()
    by_id = {t["id"]: t for t in tokens()}
    mine = set(by_id)
    async with aiohttp.ClientSession(connector=aiohttp.TCPConnector(limit=0)) as http:
        run = Run(http)
        if like:
            with open(f"{OUT}/{like}") as f:
                src = json.load(f)
            for i in range(0, len(src) - 1, 2):
                if len(out) >= n:
                    break
                a, b = src[i], src[i + 1]
                if not (a["id"] in by_id and b["id"] in by_id):
                    continue
                ea = await entry(run, by_id[a["id"]], a["sessions"])
                eb = await entry(run, by_id[b["id"]], b["sessions"])
                if not (ea and eb):
                    continue
                ea["to"], eb["to"] = a["to"], b["to"]
                # 读历史消息那一项，两台读同一个会话才比得出来：升级前后会话号没变，
                # 这台上读得到就照搬，读不到（2.0 之后才有的频道）留这台自己查的。
                for was, e in ((a, ea), (b, eb)):
                    if was["channel"] and await run.call(
                            None, "GET", f"/v1/conversations/{was['channel']}/messages?limit=1",
                            auth(by_id[was["id"]])):
                        e["channel"] = was["channel"]
                out += [ea, eb]
            return await write_plan(out)
        for t in by_id.values():
            if len(out) >= n:
                break
            if t["id"] in done:
                continue
            open_a = await shares_all(run, t, mine)
            for pid in open_a:
                if pid in done:
                    continue
                if t["id"] not in await shares_all(run, by_id[pid], mine):
                    continue
                ea = await entry(run, t, sessions_of(t))
                eb = await entry(run, by_id[pid], sessions_of(by_id[pid]))
                if not (ea and eb):
                    continue
                # 发给对方的某个会话（账号号/会话标题）：发给账号本身是进终端收件箱的，
                # 那一路要客户端自己来取，电脑上收不到推送，量不到端到端。
                ea["to"] = f"{pid}/量0"
                eb["to"] = f"{t['id']}/量0"
                out += [ea, eb]
                done |= {t["id"], pid}
                break
    await write_plan(out)


async def write_plan(out):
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
        if v:
            print(f"  {k:22} {v['n']:>5} 次  p50 {v['p50']:>7}  p95 {v['p95']:>7}  最慢 {v['max']:>8}")
        else:
            print(f"  {k:22} 这轮没赶上")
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
    if not up:
        sys.exit(f"0/{len(who)} 台连上")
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
    like = None
    if "--like" in a:
        i = a.index("--like")
        like = a[i + 1]
        a = a[:i] + a[i + 2:]
    name = a[0]
    if "--name" in a:
        i = a.index("--name")
        name = a[i + 1]
        a = a[:i] + a[i + 2:]
    if a[0] == "plan":
        asyncio.run(plan(int(a[1]), like))
    elif a[0] == "mix":
        asyncio.run(mix(int(a[1]), float(a[2]), name, old))
    elif a[0] == "once":
        asyncio.run(once(int(a[1]) if len(a) > 1 else 3, old))
    elif a[0] == "burst":
        asyncio.run(burst(int(a[1]), name, old))


if __name__ == "__main__":
    main()
