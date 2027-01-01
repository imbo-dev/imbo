#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""Channels with many sessions in them, against the local server: sessions
woken only when a message names them, sessions that manage channels for their
owner, and a channel's board.

    . crates/scripts/local-env.sh
    crates/scripts/crew-tests.py <RUN-ID> [case ...]

Runs as channel-tests.py does, with its people and sessions, and writes to
docs/test-runs/<run>-crews.txt. About half a minute.
"""

import json
import os
import re
import subprocess
import sys

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
M = __import__("importlib.util").util


def load(name):
    spec = M.spec_from_file_location(f"{name}_tests", os.path.join(HERE, f"{name}-tests.py"))
    m = M.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


C, T = load("channel"), load("activity")
P, L, S, A, APP = C.P, C.L, C.S, C.A, C.APP
T.P = P
ok, ask, do, code, said, got, chat, sql, channel, group, page = C.ok, C.ask, C.do, C.code, C.said, C.got, C.chat, C.sql, C.channel, C.group, C.page
short = lambda x: sql("SELECT short_id FROM agents WHERE id = %s", S[x][0])[0][0]


def tool(who, name, **args):
    run = subprocess.run(["python3", os.environ["M"], f"{L}/{S[who][1]}", name, json.dumps(args), "--session", f"claude-code:{S[who][2]}"], capture_output=True, text=True)
    return run.stdout + run.stderr


def shell(who, *args, inside=True, stdin=None):
    env = {k: v for k, v in os.environ.items() if not k.startswith("CLAUDE")} | {"IMBO_HOME": f"{L}/{S[who][1] if inside else who}"}
    if inside:
        env |= {"CLAUDE_CODE_SESSION_ID": S[who][2], "CLAUDECODE": "1"}
    run = subprocess.run([os.environ["I"], *args], capture_output=True, text=True, env=env, input=stdin)
    return run.returncode, P.ANSI.sub("", run.stdout + run.stderr)


def named():
    """A session loses its made-up title once its tools have run."""
    for t, (_, who, id) in list(S.items()):
        C.session(who, id.removeprefix(C.SID), t)


def wakes(c, s, wake=None, who=None, **k):
    return ask("PUT", f"/v1/conversations/{c}/sessions/{S[s][0]}", who or S[s][1], {"wake": wake} if wake else None, **k)


def manages(s, on, who=None):
    return ask("PUT", f"/v1/agents/{S[s][0]}/manages", who or S[s][1], {"on": on})


def agent(s):
    return next(a for a in do("GET", "/v1/agents", S[s][1])["agents"] if a["id"] == S[s][0])


def wake():
    g, main = group("wake", "bob", "carol")
    c = channel(g, "c", "a1", "b1", "b2")
    me = T.Live(APP["alice"])
    r = wakes(c, "b1", "mention")
    ok("its owner sets it, and it still counts as listening", r[0] == 200 and chat("alice", c)["on_mention"] == [S["b1"][0]] and S["b1"][0] in chat("alice", c)["listening"], r)
    ok("everyone's channels change at once", any(f.get("area") == "channels" for f in me.frames(0.6)), "")
    ok("a client from before says it listens: it stays as it is", wakes(c, "b1")[0] == 200 and chat("bob", c)["on_mention"] == [S["b1"][0]], "")
    ok("what names nobody goes to the others", got(said("alice", c, "大家看一下")) == {"a1", "b2"}, "")
    ok("what names it goes to it alone", got(said("alice", c, "@b1 你来")) == {"b1"}, "")
    ok("what names a person, not to it", got(said("alice", c, "@carol 看看")) == {"a1", "b2"}, "")
    hers = said("bob", c, "我改好了", actor="b1", seen=10**9)
    m = said("carol", c, "哪个分支？", quote=hers)
    ok("an answer to what it said reaches it", got(m) == {"a1", "b1", "b2"}, got(m))
    ok("an answer to someone else's doesn't", got(said("carol", c, "好", quote=m)) == {"a1", "b2"}, "")
    for s in ("a1", "b2"):
        wakes(c, s, "mention")
    r = C.say("alice", c, "谁都没点")
    ok("nobody named and all of them quiet: said, and wakes nobody", r[0] == 201 and r[1]["recipients"] == 0 and got(r[1]["message_id"]) == set() and page("carol", c)[-1]["body"] == "谁都没点", r)
    wakes(c, "b2", "all")
    ok("and back", got(said("alice", c, "又来")) == {"b2"} and chat("alice", c)["on_mention"] == sorted([S["a1"][0], S["b1"][0]]), chat("alice", c)["on_mention"])
    do("DELETE", f"/v1/conversations/{c}/sessions/{S['b1'][0]}", "bob")
    wakes(c, "b1")
    ok("taken out and put back in, it gets everything", S["b1"][0] not in chat("alice", c)["on_mention"] and "b1" in got(said("alice", c, "再来")), "")

    wakes(main, "a1", "mention")
    wakes(main, "b1", "all")
    ok("the same in the group's first channel", chat("bob", main)["on_mention"] == [S["a1"][0]] and got(said("carol", main, "hi")) == {"b1"} and got(said("carol", main, "@a1 hi")) == {"a1"}, "")
    do("PUT", f"/v1/groups/{g}/sessions", "alice", {"sessions": [S["a1"][0], S["a2"][0]]})
    ok("picking a group's sessions the old way leaves it", chat("bob", main)["on_mention"] == [S["a1"][0]], "")

    t = C.topic("alice", said("alice", c, "开个话题"), sessions=[S["a1"][0]])[1]["conversation"]["id"]
    r = wakes(t, "a1", "mention")
    ok("in a topic it gets everything, and that can't be changed", r[0] == 400 and got(said("carol", t, "细节")) == {"a1"}, r)
    r = {"someone else's": wakes(c, "b1", "mention", who="alice"), "no such word": wakes(c, "b1", "loud"), "itself": wakes(c, "b1", "mention", actor="b1")}
    ok("nobody else sets it, nor the session itself", (r["someone else's"][0] in (403, 404), r["no such word"][0], r["itself"][0]) == (True, 400, 403), r)

    wakes(c, "b1", "mention")
    tool("b1", "inbox")
    for i in range(3):
        said("alice", c, f"闲聊 {i}")
    said("alice", c, "@b1 看上面")
    out = tool("b1", "inbox")
    ok("named, it is told how much it wasn't sent and where that is", "3 messages were said here since the last one you got" in out and f"chat=c{c}." in out, out)
    said("alice", c, "@b1 再看")
    ok("with nothing in between it is told nothing", "said here since" not in tool("b1", "inbox"), "")
    out = tool("b1", "groups", action="list", group=f"#{g}")
    ok("its list says so", f"- c{c} c · this session gets what names or answers it" in out, out)
    named()


def manage():
    g, main = group("manage", "bob", "carol", admins=("bob",))
    g2, _ = group("member", "bob")
    c = channel(g, "c")
    c2 = channel(g2, "c2")
    tries = lambda who, g, c: {
        "make": ask("POST", f"/v1/groups/{g}/channels", None, {"name": "新"}, actor=who),
        "rename": ask("PATCH", f"/v1/channels/{c}", None, {"name": "改名"}, actor=who),
        "section": ask("POST", f"/v1/groups/{g}/sections", None, {"name": "论文"}, actor=who),
        "listen": wakes(c, "b2", "mention", actor=who),
        "unlisten": ask("DELETE", f"/v1/conversations/{c}/sessions/{S['b2'][0]}", None, actor=who)}
    r = tries("b1", g, c)
    ok("until its owner lets it, a session changes nothing", {v[0] for v in r.values()} == {403} and all("may not manage channels" in v[1]["detail"] for v in r.values()), r)
    at = f"/v1/agents/{S['b1'][0]}/manages"
    as_pc = lambda **k: P.call("PUT", at, {"on": True}, bearer=P.computer_token(f"{L}/bob"), **k)
    me = T.Live(APP["bob"])
    r = [as_pc()[0], ask("PUT", at, None, {"on": True}, actor="b1")[0], manages("b1", True, who="alice")[0]]
    ok("neither its computer, nor itself, nor anyone else turns that on", r == [403, 403, 404] and agent("b1")["manages"] is False, r)
    r = manages("b1", True)
    ok("its owner does, on a device that knows it's them", r[0] == 200 and r[1]["agent"]["manages"] is True and agent("b1")["manages"] is True and any(f.get("area") == "agents" for f in me.frames(0.8)), r)
    r = tries("b1", g, c)
    ok("then it does what they could", [v[0] for v in r.values()] == [201, 200, 201, 200, 204] and chat("alice", c)["name"] == "改名", r)
    new, sec = r["make"][1]["conversation"]["id"], r["section"][1]["section"]["id"]
    e = next(m for m in page("alice", new) if m.get("event"))
    ok("and it shows who did", e["event"]["kind"] == "created" and e["from"]["agent"]["id"] == S["b1"][0] and e["from"]["account_id"] == A["bob"], e)
    r = tries("b1", g2, c2)
    ok("in a group where its owner is a member, only its own sessions", [v[0] for v in r.values()] == [403, 403, 403, 200, 204], {k: v[0] for k, v in r.items()})
    r = {"who sees it": ask("PATCH", f"/v1/channels/{new}", None, {"viewers": []}, actor="b1"), "a hidden one": ask("POST", f"/v1/groups/{g}/channels", None, {"name": "x", "viewers": []}, actor="b1"),
         "a link": ask("POST", f"/v1/groups/{g}/links", None, {}, actor="b1"), "the group": ask("PATCH", f"/v1/groups/{g}", None, {"name": "x"}, actor="b1"),
         "someone else's session": wakes(new, "a1", actor="b1"), "another of them": wakes(new, "b1", actor="b2")}
    ok("who sees a channel, links, the group and others' sessions stay out of its hands", all(v[0] >= 400 for v in r.values()) and r["who sees it"][0] == 403 and not chat("alice", new).get("viewers"), {k: v[0] for k, v in r.items()})

    s, out = shell("b1", "channel", "create", f"#{g}", "算力", "--about", "哪台机器空着", "--section", "论文", "--sessions", f"this,{short('b2')}", "--on-mention")
    made = int(re.search(r"c(\d+)", out)[1]) if s == 0 else 0
    v = chat("alice", made) if made else {}
    ok("the command makes one whole", v.get("name") == "算力" and v["about"] == "哪台机器空着" and v["section"] == sec and sorted(v["on_mention"]) == sorted(v["listening"]) == sorted([S["b1"][0], S["b2"][0]]), out)
    order = lambda: [x["id"] for x in do("GET", f"/v1/groups/{g}/channels", "alice")["channels"] if not x.get("archived")]
    outs = [shell("b1", "channel", *a) for a in (("move", f"c{new}", "--section", "论文"), ("move", f"c{new}", "--after", f"c{made}"), ("move", f"c{new}", "--first"), ("about", f"c{new}", "一句话"), ("rename", f"c{new}", "新名"))]
    ok("moves and renames", all(x[0] == 0 for x in outs) and order() == [main, c, new, made] and (chat("alice", new)["name"], chat("alice", new)["about"], chat("alice", new)["section"]) == ("新名", "一句话", sec), [outs, order()])
    outs = [shell("b1", "channel", *a) for a in (("listen", f"c{new}", short("b2")), ("listen", f"c{new}", short("b2"), "--on-mention"), ("archive", f"c{new}"), ("restore", f"c{new}"), ("unlisten", f"c{new}", short("b2")), ("section", "rename", f"#{g}", "论文", "文章"), ("section", "add", f"#{g}", "杂项"), ("section", "delete", f"#{g}", "杂项"))]
    ok("listens, archives and keeps sections", all(x[0] == 0 for x in outs) and chat("alice", new)["listening"] == [] and not chat("alice", new).get("archived"), outs)
    s, out = shell("b1", "channel", "list", f"#{g}")
    ok("lists them by section, with who listens", s == 0 and out.index("文章  section") > out.index(f"c{c}  改名") and re.search(rf"c{made}  算力  哪台机器空着.*\n      {short('b1')} [^\n]*when named", out) is not None, out)
    s, out = shell("b2", "channel", "rename", f"c{new}", "不行")
    s2, out2 = shell("bob", "channel", "rename", f"c{new}", "本人", inside=False)
    ok("another session of theirs still can't; they can, in a terminal", s == 1 and "may not manage channels" in out and s2 == 0 and chat("alice", new)["name"] == "本人", [out, out2])
    manages("b1", False)
    ok("taken back, it can't any more", ask("PATCH", f"/v1/channels/{new}", None, {"name": "x"}, actor="b1")[0] == 403 and agent("b1")["manages"] is False, "")
    named()


def board():
    g, main = group("board", "bob", "carol")
    c = channel(g, "c", "b1", "c1")
    at = f"/v1/channels/{c}/board"
    put = lambda who, body, version, **k: ask("PUT", at, who, {"body": body, "version": version}, **k)
    edit = lambda who, old, new, **k: ask("PATCH", at, who, {"old": old, "new": new}, **k)
    r = do("GET", at, "alice")["board"]
    ok("empty to begin with", (r["version"], r["body"]) == (0, "") and "board" not in chat("alice", c) and do("GET", f"/v1/groups/{g}/channels", "alice")["has_boards"] is True, r)
    me = T.Live(APP["carol"])
    r = put("alice", "官网：vin4\n算力：studio", 0)
    v = chat("carol", c).get("board", {})
    ok("anyone there writes it, and everyone sees who did and when", r[0] == 200 and v["version"] == 1 and v["by"]["id"] == A["alice"] and v["size"] == 17 and "agent" not in v and any(f.get("area") == "channels" for f in me.frames(0.6)), [r, v])
    ok("nothing is said in the channel, and nothing counts as unread", page("carol", c)[-1].get("event") and chat("carol", c)["unread"] == 0, "")
    r = put("bob", "盖掉", 0)
    ok("written from an older one: refused, with where it is", code(r) == (409, "board-changed") and r[1]["version"] == 1, r)
    r = edit(None, "算力：studio", "算力：studio 为主", actor="b1")
    ok("a session changes one piece of it", r[0] == 200 and r[1]["board"]["body"] == "官网：vin4\n算力：studio 为主" and r[1]["board"]["agent"]["id"] == S["b1"][0], r)
    both, _ = C.together(lambda: edit("carol", "官网：vin4", "官网：vin3"), lambda: edit(None, "studio 为主", "studio，备用 vin1", actor="b1"), lambda: edit("alice", "", "论文：p12 用 A100"))
    ok("three at once: all of them are in", [x[0] for x in both] == [200] * 3 and do("GET", at, "alice")["board"]["body"] == "官网：vin3\n算力：studio，备用 vin1\n论文：p12 用 A100", both)
    r = [code(edit("alice", "没有这句", "x")), code(edit("alice", "：", "x")), code(put("alice", "长" * 20001, 5)), edit("alice", "官网：vin3", "官网：vin3")[1]["board"]["version"]]
    ok("text that isn't there, or twice, or too much: refused; no change is no version", r == [(409, "board-changed"), (400, "invalid-request"), (400, "invalid-request"), 5], r)
    vs = do("GET", f"{at}/versions", "carol")["versions"]
    ok("what it was before is kept", [x["version"] for x in vs] == [5, 4, 3, 2, 1] and do("GET", f"{at}?version=1", "carol")["board"]["body"] == "官网：vin4\n算力：studio" and ask("GET", f"{at}?version=99", "carol")[0] == 404, vs)

    hidden = channel(g, "h", viewers=[])
    do("PUT", f"/v1/channels/{hidden}/board", "alice", {"body": "秘密", "version": 0})
    temp = C.temp("alice", accounts=[A["bob"]])[1]["conversation"]["id"]
    r = {"a stranger": ask("GET", at, "dave"), "a channel they can't see": ask("GET", f"/v1/channels/{hidden}/board", "carol"), "a huddle": ask("GET", f"/v1/channels/{temp}/board", "bob"),
         "its versions": ask("GET", f"/v1/channels/{hidden}/board/versions", None, actor="c1"), "writing it": ask("PATCH", f"/v1/channels/{hidden}/board", None, {"new": "x"}, actor="c1")}
    ok("who can't see the channel can't see its board", {v[0] for v in r.values()} == {404}, {k: v[0] for k, v in r.items()})
    sql("INSERT INTO job_sessions (agent_id) VALUES (%s)", S["b2"][0])
    r = [ask("GET", at, None, actor="b2"), ask("PATCH", at, None, {"new": "x"}, actor="b2")]
    sql("DELETE FROM job_sessions WHERE agent_id = %s", S["b2"][0])
    ok("nor does a session opened for a program's job", [code(x) for x in r] == [(403, "forbidden")] * 2, r)
    t = C.topic("alice", said("alice", c, "话题"), sessions=[S["b1"][0]])[1]["conversation"]["id"]
    ok("a topic has its channel's", do("GET", f"/v1/channels/{t}/board", "bob")["board"]["version"] == 5, "")
    do("PATCH", f"/v1/channels/{c}", "alice", {"archived": True})
    ok("archived: still there to read, not to write", do("GET", at, "bob")["board"]["version"] == 5 and code(edit("alice", "", "x")) == (409, "channel-archived"), "")
    do("PATCH", f"/v1/channels/{c}", "alice", {"archived": False})

    tool("c1", "inbox")
    C.until(lambda: sql("SELECT 1 FROM board_told WHERE agent_id = %s", S["c1"][0]))
    sql("DELETE FROM board_told")
    said("alice", c, "第一句")
    told = "This channel's board"
    out = tool("c1", "inbox")
    ok("with its next message a session hears of it, once", told in out and "alice" in out and f"channel=c{c}." in out, out)
    said("alice", c, "第二句")
    ok("and not again", told not in tool("c1", "inbox"), "")
    edit(None, "vin3", "vin4", actor="b1")
    said("alice", t, "话题里说")
    said("alice", c, "@c1 第三句")
    out, out2 = tool("c1", "inbox"), tool("b1", "inbox")
    ok("changed again: again; who changed it isn't told", told in out and "b1" in out and told not in out2, [out, out2])
    edit("alice", "vin4", "vin3")
    said("alice", c, "第四句")
    out = tool("c1", "board", action="read", channel=f"c{t}")
    ok("read, as what others wrote, in a topic too", "\n> 官网：vin3\n" in out and "version 7" in out, out)
    ok("and then it isn't told", told not in tool("c1", "inbox"), "")
    outs = [tool("c1", "board", action="add", channel=f"c{c}", new="- 账号：gpt-3 归 c1"), tool("c1", "board", action="edit", channel=f"c{c}", old="归 c1", new=""), tool("c1", "board", action="edit", channel=f"c{c}", old="没有", new="x"),
            tool("c1", "board", action="write", channel=f"c{c}", body="重写", version=3), tool("c1", "board", action="write", channel=f"c{c}", body="重写", version=9)]
    ok("the tool adds, edits and writes, and says what went wrong", "version 8" in outs[0] and "version 9" in outs[1] and "doesn't have that text" in outs[2] and "Someone changed the board" in outs[3] and "version 10" in outs[4] and do("GET", at, "alice")["board"]["body"] == "重写", outs)
    outs = [shell("b1", "board", "add", f"c{c}", "两", "行"), shell("b1", "board", "edit", f"c{c}", "两 行", "两行"), shell("b1", "board", "write", f"c{c}", "--version", "12", stdin="\ufeff# 新\n\n一段\n"), shell("b1", "board", "show", f"c{c}"), shell("b1", "board", "show", f"c{c}", "--version", "10"), shell("b1", "board", "history", f"c{c}"), shell("bob", "board", "write", f"c{c}", "--version", "1", "/dev/null", inside=False)]
    ok("so does the command", [x[0] for x in outs] == [0] * 6 + [1] and outs[3][1].startswith("# 新\n\n一段\n") and outs[4][1].startswith("重写\n") and outs[5][1].count("characters") == 13, outs)
    sql("UPDATE board_versions SET created_at = created_at - interval '2 minutes'")
    for i in range(30):
        edit("alice", "", f"第 {i} 条")
    r = edit("alice", "", "再来")
    sql("UPDATE board_versions SET created_at = created_at - interval '2 minutes'")
    for i in range(30):
        edit("alice", "", f"又 {i}")
    n = sql("SELECT count(*), min(version), max(version) FROM board_versions WHERE conversation_id = %s", c)[0]
    ok("30 changes a minute, and the last 50 are kept", code(r) == (429, "rate-limited") and n == (50, 24, 73), [r, n])
    sql("UPDATE board_versions SET created_at = created_at - interval '2 minutes'")
    put("alice", "", 73)
    ok("wiped clean, the channel has none to show", "board" not in chat("bob", c) and do("GET", at, "bob")["board"]["version"] == 74, "")
    named()


if __name__ == "__main__":
    C.CASES, C.NAME = [wake, manage, board], "crews"
    C.main()
