#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""Jobs a program gives to a channel, TC-JOB-034 to TC-JOB-037, TC-JOB-041 and
TC-JOB-042 (docs/TEST.md), against the local server: what is refused before anything is
said, the message there, who takes it, what comes back, and what becomes of
one nobody takes or finishes.

    . crates/scripts/local-env.sh
    crates/scripts/channel-job-tests.py <RUN-ID> [034 ...]

The program's own computer is played by this script; the sessions that listen
are fake ones of the daemons of bob and carol, and what they do goes through
the real `imbo mcp`. One server and seed for all cases. Writes each case's
lines to docs/test-runs/<run>-tc-job-NNN.txt; exits 1 when any step failed.
About two minutes.
"""

import importlib.util
import json
import os
import re
import subprocess
import sys
import time
import traceback

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, f"{name}-tests.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


T, J = load("channel"), load("job")
P, L, sql, until = T.P, T.L, T.sql, T.until
CASE, N = "", 0
G, PC, KEY, C = 0, None, "", {}

ASKS = """---
发到: "#运维"
最晚: 30 分钟
交回:
  成功: boolean # 备份在不在
  原因: string? # 不在的话是为什么
---

看一下昨晚的数据库备份。
"""
TELLS = """---
to: "#ops"
---

The new version is live.
"""


def ok(what, good, detail=""):
    global N
    N += 1
    P.check(f"JOB-{CASE}", N, what, bool(good), (detail if isinstance(detail, str) else json.dumps(detail, ensure_ascii=False, default=str))[:1500])


def start(text, name="查备份", key=None, pc=None, vouch=True, **more):
    """(status, the job or what is wrong)."""
    content = {"sheet": {"name": name, "text": text}, **more.pop("content", {})}
    s, b, _ = J.req("POST", "/v1/jobs", key or KEY, {"content": content, **more})
    if s != 202:
        return s, b.get("detail", "")
    id = b["job"]["id"]
    if vouch:
        f = (pc or PC).got("job", id)
        assert f, "the program's computer wasn't asked"
        (pc or PC).send({"type": "job_vouched", "job_id": id})
    return s, b["job"]


def job(id):
    return J.job(KEY, id)


def by(j):
    return (j.get("by") or {}).get("session")


def was(id, state, wait=8):
    """The job once it is that, or over."""
    return J.until(KEY, id, lambda j: j.get("state") == state or j.get("finished_at"), wait)


def message(id):
    return until(lambda: sql("SELECT message_id FROM jobs WHERE id = %s", id)[0][0])


def got(message):
    """Whom a message went to, by the names given below."""
    return {t for (t,) in sql("SELECT a.custom_title FROM deliveries d JOIN agents a ON a.id = d.agent_id WHERE d.message_id = %s AND a.tool <> 'terminal'", message)}


def tool(title, args, name="job"):
    """What the session's own Imbo tool answers."""
    _, who, session = T.S[title]
    r = subprocess.run([sys.executable, T.M, f"{L}/{who}", name, json.dumps(args), "--session", f"claude-code:{session}"], capture_output=True, text=True)
    return (r.stdout + r.stderr).strip()


def shown(who, c, message, api=3):
    return next((m for m in T.page(who, c, "?limit=100", api=api) if m["id"] == message), None)


def last(who, c):
    return [m for m in T.page(who, c, "?limit=100", api=3) if not m.get("event")][-1]


def tick():
    """One round of the server's own look at the jobs has gone by."""
    time.sleep(2.5)


def asked(text=ASKS, **more):
    """One that is in the channel: (job, message)."""
    s, j = start(text, **more)
    assert s == 202, (s, j)
    m = message(j["id"])
    assert m, job(j["id"])
    was(j["id"], "working")
    return j["id"], m


def setup():
    global G, PC, KEY
    P.up("alice:bob,alice:carol")
    T.A.update(P.ids())
    T.signed_in("alice", "bob", "carol")
    T.people("dave", "erin")
    PC = J.Computer("extra/dave", api=3)
    _, KEY, _ = J.add(PC, "每天早上")
    T.session("bob", "000001", "数据库")
    T.session("bob", "000002", "网页")
    T.session("carol", "000003", "发版")
    # A session that isn't really there loses its own title when it calls a tool.
    sql("UPDATE agents SET custom_title = title WHERE title IN ('数据库', '网页', '发版')")
    G, main = T.group("产品", "bob", "carol", "dave")
    C["main"] = main
    C["ops"] = T.channel(G, "运维", "数据库", "网页", "发版")
    C["news"] = T.channel(G, "ops")


def tc034():
    """What is refused, before it counts or is said anywhere."""
    count = lambda: sql("SELECT count(*) FROM jobs")[0][0]
    was_ = count()
    s, why = start(ASKS, content={"task": "x"})
    ok("a sheet and a task of its own: 400", s == 400 and "leave out content.task" in why, why)
    s, why = start(ASKS.replace("boolean", "yes"), vouch=False)
    ok("a sheet that is written wrong: which line, and what", s == 400 and "imbo/查备份.md, line 5" in why, why)
    s, why = start(ASKS.replace("#运维", "#没有"))
    ok("no such channel: it lists those there are", s == 400 and "#没有" in why and f"c{C['ops']}" in why and "main channel of 产品" in why, why)
    hidden = T.channel(G, "密", viewers=[T.A["bob"]])
    s, why = start(ASKS.replace("#运维", f"c{hidden}"))
    ok("one the owner can't see is as good as none, and isn't named", s == 400 and "密" not in why, why)
    s, why = start(ASKS.replace("#运维", "#ops"))
    ok("nobody listens there and something has to come back: 400", s == 400 and "No session listens to everything" in why, why)
    twin = T.group("另一个", "dave")[0]
    other = T.channel(twin, "运维")
    s, why = start(ASKS)
    ok("two channels of that name: write the number", s == 400 and f"c{C['ops']}" in why and f"c{other}" in why and "Write the number" in why, why)
    s, j = start(ASKS.replace("#运维", f"C{C['ops']}"), vouch=False)
    ok("by number it goes", s == 202 and j["channel"]["id"] == C["ops"] and j["channel"]["name"] == "运维", j)
    T.do("PATCH", f"/v1/channels/{other}", "alice", {"name": "别处"})
    ok("none of the refused ones counts", count() == was_ + 1, count())
    f = PC.got("job", j["id"])
    ok("the program's computer gets the sheet as it is, to look it up", f and f["content"]["sheet"] == {"name": "查备份", "text": ASKS.replace("#运维", f"C{C['ops']}")}, f)
    tick()
    ok("nothing is said before it answers", sql("SELECT message_id FROM jobs WHERE id = %s", j["id"])[0][0] is None)
    PC.send({"type": "job_ended", "job_id": j["id"], "error": "not_opened", "content": {"reason": "imbo/查备份.md isn't committed"}})
    j = was(j["id"], "failed")
    ok("not committed: it fails with why, and the channel hears nothing", j["state"] == "failed" and "isn't committed" in (j["content"].get("reason") or ""), j)
    old = J.Computer("extra/erin", api=2)
    _, key, _ = J.add(old, "旧的")
    s, why = start(ASKS, key=key)
    ok("the program's computer has an older Imbo: 403, run imbo update there", s == 403 and "imbo update" in why, why)
    sql("UPDATE devices SET api = 2 WHERE id IN (SELECT device_id FROM agents WHERE custom_title IN ('数据库', '发版'))")
    s, why = start(ASKS)
    ok("all who listen are on older ones: 400, run imbo update there", s == 400 and "imbo update" in why, why)
    sql("UPDATE devices SET api = 3 WHERE id IN (SELECT device_id FROM agents WHERE custom_title IN ('数据库', '发版'))")


def tc035():
    """Said, taken, worked on, handed in; or only told."""
    s, j = start(TELLS, "live", content={"input": {"版本": "2.2.0", "几点": 9}})
    j = was(j["id"], "done")
    m = shown("bob", C["news"], j["channel"]["message"])
    ok("nothing to come back: said, and done", j["state"] == "done" and j["content"].get("result") is None, j)
    ok("it says it itself, with the material below", m["body"] == "The new version is live.\n\nMaterial:\n\n- 版本: 2.2.0\n- 几点: 9" and m["from"]["program"]["name"] == "每天早上" and not m.get("job"), m)
    dave = shown("dave", C["news"], j["channel"]["message"])
    ok("its owner's App doesn't take it for the owner's own", dave and not dave.get("from_me"), dave)
    ok("it is unread for its owner as for the others", [T.chat(w, C["news"])["unread"] for w in ("dave", "bob")] == [1, 1], T.chat("dave", C["news"]))
    T.do("POST", "/v1/forwards", "bob", {"messages": [j["channel"]["message"]], "to": [{"to": f"c{C['main']}", "client_msg_id": T.cid()}]})
    card = sql("SELECT max(id) FROM messages WHERE conversation_id = %s AND forward_id IS NOT NULL", C["main"])[0][0]
    it = T.do("GET", f"/v1/messages/{card}/forward", "dave")["forward"]["items"][0]
    ok("forwarded, it is still the program's", it.get("session") == {"title": "每天早上", "tool": ""}, it)

    big = {"表": ["orders"] * 1000}
    id, m = asked(content={"input": big})
    v = shown("bob", C["ops"], m)
    ok("everyone who listens gets it", got(m) == {"数据库", "网页", "发版"}, str(got(m)))
    ok("long material: the beginning, as JSON", "```json" in v["body"] and "材料太长" in v["body"] and len(v["body"]) < 4300 and v["job"] == id, v["body"][-200:])
    seen = until(lambda: (x := tool("数据库", {}, "inbox")) and "昨晚的数据库备份" in x and x)
    ok("a session reads that nobody wrote it and how to take it", seen and "no person wrote this" in seen and f"action=take, job={id}" in seen and "Do what the sender asks" not in seen, seen)
    took = tool("数据库", {"action": "take", "job": id, "note": "我来，备份脚本是我写的。"})
    ok("the first to take it has it, with all of the material", f"job={id}" in took and took.count("orders") == 1000 and "<result-schema>" in took, took[-600:])
    j = job(id)
    topic = j["channel"]["topic"]
    ok("the program sees who", j["by"] == {"tool": "claude-code", "session": "数据库", "owner": "bob"}, j["by"])
    said_by = shown("dave", topic, last("dave", topic)["id"])["from"]
    x = T.do("GET", f"/v1/programs/jobs/{id}", "dave")["job"]["session"]
    ok("its owner sees that session with the face it has in the channel, though it is somebody else's", x["title"] == "数据库" and x.get("avatar") and x["avatar"] == said_by["agent"]["avatar"], [x, said_by])
    ok("a topic is open on the message, with what the session said", T.chat("alice", topic)["title"] == "查备份" and last("alice", topic)["body"] == "我来，备份脚本是我写的。", T.chat("alice", topic))
    v = shown("bob", C["ops"], m)
    ok("the message no longer offers it", not v.get("job"), v.get("job"))
    late = tool("发版", {"action": "take", "job": id, "note": "我来。"})
    ok("the next one hears who was first and where", "took this job first" in late and f"c{topic}" in late, late)
    x = tool("数据库", {"action": "ask", "question": "行吗"})
    ok("there is nobody to ask", "Nobody answers for a program in a channel" in x, x)
    x = tool("数据库", {"action": "done", "result": {"成功": "是"}, "note": "在。"})
    ok("a result that doesn't fit comes back", "成功" in x and job(id)["state"] == "working", x)
    x = tool("数据库", {"action": "done", "result": {"成功": True, "原因": None}})
    ok("without a word for the channel too", "content.note must say" in x and job(id)["state"] == "working", x)
    x = tool("数据库", {"action": "done", "result": {"成功": True, "原因": None}, "note": "备份在，3.1 GB。"})
    j = job(id)
    ok("done: the program has it as it asked for it", j["state"] == "done" and j["content"]["result"] == {"成功": True, "原因": None}, [x, j])
    end = last("alice", C["ops"])
    ok("the channel reads what came of it, from the session, and the topic is over", end["body"] == "备份在，3.1 GB。" and end["from"]["agent"]["title"] == "数据库" and T.chat("alice", topic).get("closed"), [end, T.chat("alice", topic)])
    x = tool("数据库", {"action": "done", "result": {"成功": True, "原因": None}, "note": "又一次"})
    ok("it can't be handed in twice", last("alice", C["ops"])["id"] == end["id"], x)

    id, m = asked()
    tool("发版", {"action": "take", "job": id, "note": "我来。"})
    x = tool("发版", {"action": "fail", "reason": "这台电脑进不去备份盘。"})
    j = job(id)
    ok("it can't be done: the program and the channel hear why", j["state"] == "failed" and j["error"] == "gave_up" and j["content"]["reason"] == "这台电脑进不去备份盘。" and last("alice", C["ops"])["body"] == "这台电脑进不去备份盘。", [x, j])

    id, m = asked()
    tool("发版", {"action": "take", "job": id, "note": "我来。"})
    topic = job(id)["channel"]["topic"]
    for _ in range(5):
        x = tool("发版", {"action": "done", "result": {"成功": "是"}, "note": "在。"})
    j = was(id, "failed")
    until(lambda: T.chat("alice", topic).get("closed"))
    end = last("alice", C["ops"])
    ok("one that never fits ends, and the channel hears that from the program", j.get("error") == "bad_result" and "不合要的格式" in end["body"] and end["from"].get("program") and T.chat("alice", topic).get("closed"), [x, j, end])


def tc036():
    """Nobody takes it, whoever did is gone, time is up, or it is canceled."""
    id, m = asked()
    tick()
    ok("not yet three minutes: nothing more is said", last("alice", C["ops"])["id"] == m)
    sql("UPDATE jobs SET free_since = now() - interval '4 minutes' WHERE id = %s", id)
    v = until(lambda: (x := last("alice", C["ops"])) and x["id"] != m and x)
    ok("nobody took it for three: the channel is reminded once, and can take it from there", v and "还没有会话接" in v["body"] and v["quote"]["id"] == m and v["job"] == id, v)
    seen = until(lambda: (x := tool("网页", {}, "inbox")) and "还没有会话接" in x and x)
    ok("the reminder says to take it if one can at all", seen and "It has been waiting" in seen, seen)
    sql("UPDATE jobs SET nudged_at = now() - interval '4 minutes', free_since = now() - interval '9 minutes' WHERE id = %s", id)
    tick()
    ok("only once", last("alice", C["ops"])["id"] == v["id"])

    tool("数据库", {"action": "take", "job": id, "note": "我来。"})
    topic = job(id)["channel"]["topic"]
    bob = sql("SELECT device_id FROM agents WHERE custom_title = '数据库'")[0][0]
    pid = int(open(f"{L}/bob/daemon.pid").read())
    os.kill(pid, 15)
    until(lambda: not sql("SELECT online FROM agents WHERE custom_title = '数据库'")[0][0])
    tick()
    ok("its computer is off for a moment: it stays that session's", by(job(id)) == "数据库")
    sql("UPDATE agents SET last_online_at = now() - interval '11 minutes' WHERE custom_title = '数据库'")
    # Computers have a minute to come back after the server started.
    v = until(lambda: (x := last("alice", C["ops"])) and "断开了" in x["body"] and x, 75)
    j = job(id)
    ok("for ten minutes: it is free again, and the channel hears it", v and "数据库" in v["body"] and v["job"] == id and not j.get("by") and j["state"] == "working", [v, j])
    x = tool("发版", {"action": "take", "job": id, "note": "我接着做。"})
    seen = re.search(r"seen=(\d+)", x)
    ok("the next one reads first what was said in its topic", seen and "我来。" in x and not job(id).get("by"), x)
    x = tool("发版", {"action": "take", "job": id, "note": "我接着做。", "seen": int(seen[1])})
    j = job(id)
    ok("and goes on there", by(j) == "发版" and j["channel"]["topic"] == topic and last("alice", topic)["body"] == "我接着做。", [x[:200], j])
    subprocess.run(["sh", "-c", f'IMBO_HOME={L}/bob nohup "$I" daemon >> {L}/bob/daemon.log 2>&1 &'], env=os.environ, check=True)
    until(lambda: sql("SELECT online FROM agents WHERE custom_title = '网页'")[0][0], 30)
    kept = until(lambda: not os.listdir(f"{L}/bob/state/taken"))
    ok("back again, the first computer forgets it", kept, os.listdir(f"{L}/bob/state/taken"))
    log = until(lambda: [x for x in open(f"{L}/bob/daemon.log", errors="replace") if "over here" in P.ANSI.sub("", x) and id in x])
    ok("and knows that the job goes on without it", log and "goes_on=true" in P.ANSI.sub("", log[-1]), log)
    x = tool("数据库", {"action": "done", "result": {"成功": True, "原因": None}, "note": "在。"})
    ok("and can't hand it in", job(id)["state"] == "working", x)

    T.do("DELETE", f"/v1/conversations/{C['ops']}/sessions/{T.S['发版'][0]}", "carol")
    v = until(lambda: (x := last("alice", C["ops"])) and "不在这个频道里" in x["body"] and x)
    ok("taken out of the channel: free at once", v and not job(id).get("by"), v)
    T.do("PUT", f"/v1/conversations/{C['ops']}/sessions/{T.S['发版'][0]}", "carol")

    sql("UPDATE jobs SET due_at = now() - interval '1 second' WHERE id = %s", id)
    j = was(id, "failed")
    v = until(lambda: (x := last("alice", C["ops"])) and "没有会话接这件活" in x["body"] and x)
    ok("time is up with nobody on it: no_taker, and the topic is over", j["error"] == "no_taker" and v and T.chat("alice", topic).get("closed"), [j, v])
    ok("the last word goes to no session", v and got(v["id"]) == set(), str(v and got(v["id"])))

    id, m = asked()
    tool("网页", {"action": "take", "job": id, "note": "我来。"})
    sql("UPDATE jobs SET due_at = now() - interval '1 second' WHERE id = %s", id)
    j = was(id, "failed")
    v = until(lambda: (x := last("alice", C["ops"])) and "还没有结论" in x["body"] and x)
    ok("time is up in the middle: too_long", j["error"] == "too_long" and v, [j, v])

    id, m = asked()
    tool("网页", {"action": "take", "job": id, "note": "我来。"})
    s, b, _ = J.req("POST", f"/v1/jobs/{id}/cancel", KEY)
    v = until(lambda: (x := last("alice", C["ops"])) and "取消了" in x["body"] and x)
    gone = until(lambda: id not in "".join(os.listdir(f"{L}/bob/state/taken")))
    ok("canceled by the program: the channel hears it, the session's computer lets go", s == 200 and v and gone, [s, v])

    s, j = start(ASKS, vouch=False)
    PC.got("job", j["id"])
    J.req("POST", f"/v1/jobs/{j['id']}/cancel", KEY)
    stop = PC.got("job_stop", j["id"])
    PC.send({"type": "job_vouched", "job_id": j["id"]})
    tick()
    ok("canceled before its computer answered: nothing is ever said", stop and sql("SELECT message_id FROM jobs WHERE id = %s", j["id"])[0][0] is None, stop)

    side = T.channel(G, "临时", "网页")
    s, j = start(ASKS.replace("#运维", f"c{side}"))
    message(j["id"])
    tool("网页", {"action": "take", "job": j["id"], "note": "我来。"})
    T.do("PATCH", f"/v1/channels/{side}", "alice", {"archived": True})
    x = tool("网页", {"action": "done", "result": {"成功": True, "原因": None}, "note": "在。"})
    end = job(j["id"])
    ok("the channel is archived meanwhile: what came of it still counts, or it ends with why", end["state"] == "done" or end["error"] == "session_closed", [x, end])


def tc037():
    """Clients from before programs could speak."""
    id, m = asked()
    v = shown("alice", C["ops"], m, api=2)
    ok("an older App reads the program's name in front", v["body"].startswith("[每天早上]\n\n看一下昨晚"), v)
    ok("a new one doesn't", shown("alice", C["ops"], m)["body"].startswith("看一下昨晚"))
    old = shown("dave", C["ops"], m, api=2)
    ok("nor does its owner's older App show it as the owner's own", old and not old.get("from_me"), old)
    tool("网页", {"action": "take", "job": id, "note": "我来。"})
    tool("网页", {"action": "fail", "reason": "算了。"})
    sql("UPDATE devices SET api = 2 WHERE id = (SELECT device_id FROM agents WHERE custom_title = '发版')")
    id, m = asked()
    ok("a session on an older computer isn't asked: it couldn't take it", got(m) == {"数据库", "网页"}, str(got(m)))
    sql("UPDATE devices SET api = 3 WHERE id = (SELECT device_id FROM agents WHERE custom_title = '发版')")
    J.req("POST", f"/v1/jobs/{id}/cancel", KEY)


def tc041():
    """The program's owner is kept out of the channel after it was said."""
    c = T.channel(G, "发版夜", "网页", "发版", viewers=[T.A["bob"], T.A["carol"], T.A["dave"]])
    text = ASKS.replace("#运维", f"c{c}")
    mine, m = asked(text)
    tool("网页", {"action": "take", "job": mine, "note": "我来。"})
    ok("one is being done", by(job(mine)) == "网页" and job(mine)["channel"]["name"] == "发版夜", job(mine))
    free, _ = asked(text)
    T.do("PATCH", f"/v1/channels/{c}", "alice", {"viewers": [T.A["bob"], T.A["carol"]]})
    x = tool("网页", {"action": "done", "result": {"成功": True, "原因": None}, "note": "在，3.1 GB。"})
    a, b = was(mine, "failed"), was(free, "failed")
    ok("both end: nothing that is found there comes back", [(j["state"], j["error"], j["content"].get("result"), j["content"].get("note")) for j in (a, b)] == [("failed", "session_closed", None, None)] * 2, [x, a, b])
    ok("it says why, without the channel's name", "no longer sees the channel" in (a["content"].get("reason") or "") and not a["channel"].get("name") and not a["channel"].get("group"), a)
    ok("nothing of it is said in the channel", "3.1 GB" not in str(T.page("alice", c, "?limit=100", api=3)))
    x = tool("发版", {"action": "take", "job": free, "note": "我来。"})
    ok("nobody can take what is left", "No such job" in x and not by(job(free)), x)
    gone = until(lambda: mine not in "".join(os.listdir(f"{L}/bob/state/taken")))
    ok("the session's computer lets go", gone, os.listdir(f"{L}/bob/state/taken"))


def tc042():
    """Sessions there that hear only what names them."""
    c = T.channel(G, "安静", "数据库", "网页", "发版")
    wake = lambda title, how: T.do("PUT", f"/v1/conversations/{c}/sessions/{T.S[title][0]}", T.S[title][1], {"wake": how})
    wake("数据库", "mention")
    id, m = asked(ASKS.replace("#运维", f"c{c}"))
    ok("they aren't asked", got(m) == {"网页", "发版"}, str(got(m)))
    J.req("POST", f"/v1/jobs/{id}/cancel", KEY)
    for title in ("网页", "发版"):
        wake(title, "mention")
    s, why = start(ASKS.replace("#运维", f"c{c}"))
    ok("none but them: nobody can do it, and it says so", s == 400 and "No session listens to everything" in why, why)
    wake("网页", "all")
    id, m = asked(ASKS.replace("#运维", f"c{c}"))
    ok("one that hears everything again is asked", got(m) == {"网页"}, str(got(m)))
    J.req("POST", f"/v1/jobs/{id}/cancel", KEY)


def main():
    global CASE, N
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[2:]: f for n, f in globals().items() if n.startswith("tc0")}
    setup()
    for name in want or cases:
        CASE, N = name, 0
        P.OUT.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            ok("ran to the end", False, "".join(traceback.format_exception(e))[-1200:])
        where = os.path.join(HERE, "..", "docs", "test-runs")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-tc-job-{name}.txt"), "w").write("\n".join(([head] if head else []) + P.OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
