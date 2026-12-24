#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""One's own sessions on all one's computers, from the `sessions` tool and
`imbo session`: listed, written to at the address listed (RULE-011) and
renamed (API-073), against the local server.

    . crates/scripts/local-env.sh
    crates/scripts/sessions-tests.py <RUN-ID> [list rename names many old]

Run it directly so uv supplies psycopg. Each case starts its own server and
seed the way parity-tests.py does and writes its lines to
docs/test-runs/<run>-sessions-<case>.txt; exits 1 when any step failed.
alice's second computer is played by presence-tests.py, but in `old`, where
it runs the imbo 0.2.36 named in OLD_IMBO. About a minute.
"""

import importlib.util
import json
import os
import re
import subprocess
import sys
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("presence", os.path.join(HERE, "presence-tests.py"))
W = importlib.util.module_from_spec(spec)
spec.loader.exec_module(W)
T, computer, until = W.T, W.computer, W.until
Q, P, L, A, WEB, req, do = T.Q, T.P, T.L, T.A, T.WEB, T.req, T.do
SITE = {"key": "site-key", "name": "site"}


def ok(what, good, detail=""):
    T.STEP += 1
    P.check(f"sessions-{T.CASE}", T.STEP, what, bool(good), detail)


def tool(home, actor, name, args, exe=None):
    """What a tool of `imbo mcp` returns to that session."""
    env = {**os.environ, "IMBO": exe or os.environ["IMBO"]}
    r = subprocess.run(["python3", os.environ["M"], f"{L}/{home}", name, json.dumps(args), "--session", actor],
                       capture_output=True, text=True, env=env)
    return (r.stdout + r.stderr).strip()


def api(who, short):
    """One of their sessions, to their App."""
    return next((a for a in do("GET", "/v1/agents", WEB[who])["agents"] if a["short_id"] == short), {})


def opens(pc, who, title, short=None, online=True, **more):
    """A session on a computer this script plays: its actor and short ID."""
    id = str(uuid.uuid4())
    id = id[:-6] + short if short else id
    pc.send({"type": "presence", "sessions": [{"tool": "claude-code", "session_id": id, "title": title, "online": online, **more}]})
    assert until(lambda: api(who, id[-6:]).get("online") is online)
    return f"claude-code:{id}", id[-6:]


def rows(text):
    """The sessions in what the tool returned: address -> the rest."""
    return dict(m.groups() for m in re.finditer(r"^- (\S+/\w{6}) (.*)$", text, re.M))


def to(who, address, body="x", actor=None):
    s, b, _ = req("POST", "/v1/messages", P.computer_token(f"{L}/{who}"),
                  {"to": address, "body": body, "client_msg_id": uuid.uuid4().hex}, actor=actor, api=2)
    return s, P.typ(b), b.get("detail")


def got(who, actor, body):
    return body in tool(who, actor, "inbox", {})


def case_list():
    """alice's sessions, two here and one on another computer."""
    T.up()
    pay, login = Q.session("alice", "00001", "整理结账页"), Q.session("alice", "00002", "修登录")
    pc, _ = computer("alice", "书房")
    site, there = opens(pc, "alice", "做官网", project=SITE)
    Q.session("bob", "00003", "bob 的")
    a, b = pay[-6:], login[-6:]
    text = tool("alice", pay, "sessions", {"action": "list"})
    own = rows(text)
    ok("三个都在，自己排第一，写着 this session", list(own)[0] == f"alice/{a}" and set(own) == {f"alice/{x}" for x in (a, b, there)}
       and own[f"alice/{a}"].endswith("this session") and text.count("this session") == 1, text)
    ok("别的电脑上的写着哪台、哪个文件夹、在线", own[f"alice/{there}"] == "做官网 [claude-code] 书房 · site · online", own)
    ok("没有别人的会话", "bob" not in text, text)

    address = next(x for x, rest in own.items() if "官网" in rest)
    sent = tool("alice", pay, "send", {"to": address, "body": "官网的按钮改好了吗？"})
    f = pc.got("deliver") or {}
    ok("照列出来的地址发，另一台电脑收到", "Sent" in sent and f.get("session_id") == site.split(":")[1]
       and f["message"]["body"] == "官网的按钮改好了吗？", [sent, f])
    sent = tool("alice", pay, "send", {"to": f"alice/{b}", "body": "登录好了吗？"})
    ok("同一台电脑上的也收到", got("alice", login, "登录好了吗？"), sent)

    find = lambda w: list(rows(tool("alice", pay, "sessions", {"action": "list", "find": w})))
    ok("按会话名、电脑、文件夹、短号都找得到，不分大小写", [find(w) for w in ("官网", "书房", "SITE", there.upper(), "claude 官网")] == [[address]] * 5,
       [find(w) for w in ("官网", "书房", "SITE", there.upper(), "claude 官网")])
    none = tool("alice", pay, "sessions", {"action": "list", "find": "没有的"})
    ok("找不到时说没有，不回空", none == 'No session with "没有的" was online in the last 7 days.', none)

    rc, out = P.imbo("alice", "session")
    ok("命令行列同样三个，在终端里没有「这个会话」", rc == 0 and all(f"alice/{x}" in out for x in (a, b, there)) and "this session" not in out, out)
    rc, out = P.imbo("alice", "session", "list", "书房")
    ok("命令行也能找", rc == 0 and f"alice/{there}" in out and f"alice/{a}" not in out, out)
    env = {"CLAUDE_CODE_SESSION_ID": pay.split(":")[1], "CLAUDECODE": "1"}
    rc, out = P.imbo("alice", "session", env=env)
    ok("在会话里跑，自己排第一", rc == 0 and f"alice/{a}" in out.splitlines()[0] and "this session" in out.splitlines()[0], out)

    text = tool("alice", pay, "contacts", {})
    ok("contacts 说自己的去哪看", "bob" in text and "Your user's own sessions: the sessions tool." in text, text)
    text = tool("alice", pay, "send", {"to": "做官网的", "body": "x"})
    ok("收件人写错，两个工具都指到", "Imbo error" in text and "The contacts tool lists" in text and "the sessions tool your user's own" in text, text)
    text = tool("carol", Q.session("carol", "00004", "carol 的"), "sessions", {"action": "list"})
    ok("只有自己一个时写清楚", len(rows(text)) == 1 and text.endswith("No other session was online in the last 7 days."), text)


def case_rename():
    """Renamed by the tool and in a terminal; the App is open."""
    T.up()
    here = Q.session("alice", "00001", "整理结账页")
    pc, _ = computer("alice", "书房")
    site, there = opens(pc, "alice", "做官网", project=SITE)
    his = Q.session("bob", "00003", "bob 的")
    a, b = here[-6:], his[-6:]
    names = lambda s: (api("alice", s)["title"], api("alice", s)["tool_title"])
    app = E(WEB["alice"])
    app.areas(0.5)

    rename = lambda **k: tool("alice", here, "sessions", {"action": "rename", **k})
    text = rename(session=there, name="  落地页 ")
    ok("改别的电脑上的：回话写新名字，App 的接口立刻是新名字", text == f"{there} is called 落地页 now." and names(there) == ("落地页", "做官网"), [text, names(there)])
    # The tool's own process comes and goes, which the App hears of too.
    app.areas(1)
    s, _, _ = req("PUT", f"/v1/agents/{api('alice', there)['id']}/title", P.computer_token(f"{L}/alice"), {"title": "落地页 2"}, api=2)
    ok("改名本身就通知开着的 App", s == 200 and "agents" in (heard := app.areas()), heard)
    rename(session=there, name="落地页")
    pc.send({"type": "presence", "sessions": [{"tool": "claude-code", "session_id": site.split(":")[1], "title": "做官网 2", "online": True}]})
    ok("工具再报自己的标题，盖不掉", until(lambda: names(there)[1] == "做官网 2") and names(there) == ("落地页", "做官网 2"), names(there))
    ok("按新名字发得到", "Sent" in tool("alice", here, "send", {"to": "alice/落地页", "body": "新名字"}) and pc.got("deliver"))

    text = rename(name="结账页")
    _, out = P.imbo("alice", "status")
    ok("不写 session 就是自己，imbo status 也是新名字", text == f"{a} is called 结账页 now." and names(a)[0] == "结账页" and "结账页" in out, [text, out])
    text = rename(session=there, name="")
    ok("给空的就换回工具自己的标题", text == f"{there} has its tool's own title again: 做官网 2" and names(there) == ("做官网 2",) * 2, [text, names(there)])
    text = rename(session=there, name="长" * 201)
    ok("201 个字不行，名字没动", "at most 200 characters" in text and names(there)[0] == "做官网 2", text)
    ok("没给名字时说缺什么", rename() == "Imbo error (Invalid request): Missing argument name.", rename())

    rc, out = P.imbo("alice", "session", "rename", "做官网 2", "官网")
    ok("命令行按名字改", rc == 0 and f"{there} is called 官网 now" in out and names(there)[0] == "官网", out)
    rc, out = P.imbo("alice", "session", "rename", "this", "x")
    ok("终端里写 this 不行", rc != 0 and "this isn't one" in out and names(a)[0] == "结账页", out)

    text = rename(session=b, name="x")
    ok("别人的会话，工具说没有", f'None of your sessions is called "{b}".' in text, text)
    put = lambda who, id: req("PUT", f"/v1/agents/{id}/title", P.computer_token(f"{L}/{who}"), {"title": "x"}, api=2)[0]
    P.imbo("alice", "send", str(A["alice"]), "x")
    box = T.sql("SELECT id::text FROM agents WHERE account_id = %s AND tool = 'terminal'", A["alice"])[0][0]
    ids = [("alice", api("bob", b)["id"]), ("bob", api("alice", a)["id"]), ("alice", box), ("alice", str(uuid.uuid4()))]
    ok("直接调接口：别人的、收件箱、没有的都是 404", [put(*x) for x in ids] == [404] * 4 and api("bob", b)["title"] == "bob 的" and names(a)[0] == "结账页",
       [put(*x) for x in ids])


def case_names():
    """bob takes alice's name, and has a session with a short ID of hers."""
    T.up()
    mine, me = Q.session("alice", "00001", "整理结账页"), Q.session("alice", "00002", "修登录")
    pc, _ = computer("bob", "bob 的电脑")
    _, same = opens(pc, "bob", "整理结账页", short=mine[-6:])
    _, his = opens(pc, "bob", "bob 的")

    r = to("alice", "alice/整理结账页", "按名字")
    ok("没有同名的联系人：写自己的名字加会话名，到自己的会话", r[0] == 201 and got("alice", mine, "按名字"), r)
    r = to("alice", f"ALICE/{mine[-6:]}", "大写")
    ok("名字不分大小写", r[0] == 201 and got("alice", mine, "大写"), r)
    r = to("alice", f"alice/{me[-6:]}", actor=me)
    ok("会话发给自己还是不行", r[0] == 400 and "can't message itself" in r[2], r)
    r = to("alice", "alice/没有的")
    ok("自己没有这个会话，说没有", r[0] == 404 and r[1] == "/errors/session-not-found", r)
    r = to("alice", "alice")
    ok("只写自己的名字，照旧不算", r[0] == 404 and r[1] == "/errors/recipient-not-found", r)
    r = to("carol", f"alice/{mine[-6:]}")
    ok("carol 写 alice，还是联系人 alice 的", r[0] == 201, r)

    do("PATCH", "/v1/me", WEB["bob"], {"name": "alice"})
    pc.frames.clear()
    r = to("alice", f"alice/{same}", "别被抢走")
    ok("bob 改成同名、又有同短号的会话：还是到自己的", r[0] == 201 and got("alice", mine, "别被抢走") and not pc.got("deliver", wait=1), r)
    text = tool("alice", me, "sessions", {"action": "list"})
    r = tool("alice", me, "send", {"to": next(x for x, t in rows(text).items() if "整理" in t), "body": "照列的发"})
    ok("照列出来的地址发，也到自己的", "Sent" in r and got("alice", mine, "照列的发") and not pc.got("deliver", wait=1), r)
    r = to("alice", f"alice/{his}", "给 bob")
    ok("不是自己的短号，到同名的联系人", r[0] == 201 and (pc.got("deliver") or {}).get("session_id", "")[-6:] == his, r)
    r = to("alice", "alice/修登录")
    ok("有同名的联系人时，自己的会话不能只写会话名", r[0] == 404 and r[1] == "/errors/session-not-found", r)
    r = to("alice", f"{A['alice']}/修登录", "按账号")
    ok("写自己的账号 ID，照旧", r[0] == 201 and got("alice", me, "按账号"), r)


def case_many():
    """alice closed 25 sessions."""
    T.up()
    here = Q.session("alice", "00001", "在用的")
    pc, _ = computer("alice", "书房")
    old = [{"tool": "codex", "session_id": str(uuid.uuid4()), "title": f"旧的第{n}个"} for n in range(25)]
    for online in (True, False):
        pc.send({"type": "presence", "sessions": [{**s, "online": online} for s in old]})
        until(lambda: sum(a["online"] is online for a in do("GET", "/v1/agents", WEB["alice"])["agents"] if a["tool"] == "codex") == 25)
    text = tool("alice", here, "sessions", {"action": "list"})
    ok("不在线的列 20 个，写还有几个", len(rows(text)) == 21 and text.endswith("5 more offline; narrow them down with find.")
       and text.count("offline, seen") == 20, text)
    text = tool("alice", here, "sessions", {"action": "list", "find": "第24个"})
    ok("没列出来的，按名字找得到", len(rows(text)) == 1 and "旧的第24个" in text, text)


def case_old():
    """alice's other computer is still on 0.2.36."""
    exe = os.environ.get("OLD_IMBO") or sys.exit("OLD_IMBO: an imbo 0.2.36")
    T.up()
    here = Q.session("alice", "00001", "新电脑的")
    pc, _ = computer("alice", "旧电脑")
    pc.leave()
    home = f"{L}/extra/旧电脑"
    kept = open(f"{L}/alice/credentials").read()
    with open(f"{home}/credentials", "w") as f:
        f.write(re.sub(r'(?m)^token = .*', f'token = "{pc.token}"', kept))
    env = {**os.environ, "IMBO_HOME": home, "CODEX_HOME": f"{home}/codex-none", "ANTIGRAVITY_APP_DATA_DIR": f"{home}/agy-none"}
    run = lambda *a: subprocess.run([exe, *a], capture_output=True, text=True, env=env)
    with open(f"{home}/daemon.log", "w") as log:
        daemon = subprocess.Popen([exe, "daemon"], env=env, stdout=log, stderr=log)
    try:
        until(lambda: "welcome" in open(f"{home}/daemon.log").read(), 15)
        id = "66666666-aaaa-bbbb-cccc-000000700007"
        run("dev", "fake-session", id, "--title", "旧电脑的")
        old, there = f"claude-code:{id}", id[-6:]
        until(lambda: api("alice", there).get("online"))
        text = tool("alice", here, "sessions", {"action": "list"})
        ok("旧电脑上的会话列得出", "旧电脑的" in rows(text).get(f"alice/{there}", "") and "旧电脑 · " in text, text)
        sent = tool("alice", here, "send", {"to": f"alice/{there}", "body": "给旧电脑"})
        back = lambda: tool("extra/旧电脑", old, "inbox", {}, exe)
        ok("照地址发，旧电脑收到", "Sent" in sent and until(lambda: "给旧电脑" in back()), sent)
        for n, address in enumerate((f"{A['alice']}/{here[-6:]}", f"alice/{here[-6:]}")):
            sent = tool("extra/旧电脑", old, "send", {"to": address, "body": f"旧电脑回 {n}"}, exe)
            ok(f"旧电脑发给 {address.split('/')[0]}/…，送到", "Sent" in sent and got("alice", here, f"旧电脑回 {n}"), sent)
        text = tool("alice", here, "sessions", {"action": "rename", "session": there, "name": "改过的"})
        ok("改得了它的会话名", "is called 改过的 now" in text and api("alice", there)["title"] == "改过的", text)
        run("dev", "fake-session", id, "--title", "旧电脑又报")
        ok("旧电脑再报标题，盖不掉", until(lambda: api("alice", there)["tool_title"] == "旧电脑又报") and api("alice", there)["title"] == "改过的", api("alice", there))
        text = tool("extra/旧电脑", old, "contacts", {}, exe)
        ok("旧电脑的联系人工具照旧", "bob" in text and "carol" in text, text)
        log = open(f"{home}/daemon.log").read()
        ok("旧电脑没断过、没报错", log.count("welcome") == 1 and not re.search(r"\bERROR\b|panicked", log), log[-600:])
    finally:
        daemon.terminate()
        daemon.wait(10)


def E(token):
    return Q.E.Conn(**{"Authorization": f"Bearer {token}", "imbo-api": "2"})


def main():
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for name in want or cases:
        T.CASE, T.STEP = name, 0
        P.OUT.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            tb = e.__traceback__
            while tb.tb_next and tb.tb_next.tb_frame.f_code.co_filename == __file__:
                tb = tb.tb_next
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {tb.tb_lineno}")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            with open(os.path.join(where, f"{run}-sessions-{name}.txt"), "w") as f:
                f.write("\n".join(([head] if head else []) + P.OUT) + "\n")
    subprocess.run(["sh", os.path.join(HERE, "local-env.sh"), "down"], capture_output=True)
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
