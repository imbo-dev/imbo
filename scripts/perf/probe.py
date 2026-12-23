#!/usr/bin/env python3
"""One send, one computer, every frame printed: for when end to end measures
nothing. Beside the server's container: lab side python3 /lab/probe.py [plan 文件]"""

import asyncio
import json
import sys

import aiohttp

U = "http://127.0.0.1:8080"
PLAN = f"/out/{sys.argv[1] if len(sys.argv) > 1 else 'plan-new.json'}"


async def main():
    plan = json.load(open(PLAN))
    tok = {t["id"]: t for t in json.load(open("/out/tokens.json"))}
    a, b = plan[0], plan[1]
    print("甲", a["id"], "发给", a["to"], "；乙", b["id"], "报的会话", [s["title"] for s in b["sessions"]])
    async with aiohttp.ClientSession() as http:
        ws = await http.ws_connect(U + "/v1/ws", headers={"authorization": "Bearer " + tok[b["id"]]["pc"]},
                                   timeout=30, heartbeat=None)
        await ws.send_json({"type": "hello", "client_version": "2.0.0", "api": 2,
                            "sessions": [{**s, "online": True} for s in b["sessions"]]})
        got = []

        async def read():
            async for m in ws:
                if m.type != aiohttp.WSMsgType.TEXT:
                    break
                f = json.loads(m.data)
                got.append(f.get("type"))
                print("  收到", f.get("type"), json.dumps(f)[:200])

        task = asyncio.create_task(read())
        await asyncio.sleep(2)
        h = {"authorization": "Bearer " + tok[a["id"]]["app"], "imbo-api": "2", "content-type": "application/json"}
        async with http.post(U + "/v1/messages", headers=h,
                             json={"to": a["to"], "body": "probe 看一下这个", "client_msg_id": f"probe-{a['id']}"}) as r:
            print("  发出", r.status, (await r.text())[:300])
        await asyncio.sleep(8)
        task.cancel()
        await ws.close()
    print("一共收到：", got)


asyncio.run(main())
