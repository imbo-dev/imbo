#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""When a computer was last there, what someone I block sees of me
(RULE-013, RULE-018), one removed while it connects, who hears that a
member's role changed, that my own devices hear of my new name, what becomes
of a session nobody opens (FLOW-WAKE), and two computers with one sign-in,
against the local server.

    . crates/scripts/local-env.sh
    crates/scripts/presence-tests.py <RUN-ID> [seen restart removed blocked role me gone unanswered again crowded]

Run it directly so uv supplies psycopg. Each case starts its own server and
seed the way parity-tests.py does and writes its lines to
docs/test-runs/<run>-presence-<case>.txt; exits 1 when any step failed. The
computers are played by this script, but for those of `crowded`. About four
minutes, most of it `unanswered` and `crowded` waiting.
"""

import datetime
import importlib.util
import os
import shutil
import socket
import subprocess
import sys
import threading
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("notice", os.path.join(HERE, "notice-tests.py"))
T = importlib.util.module_from_spec(spec)
spec.loader.exec_module(T)
Q, P, L, A, WEB, req, do, sql = T.Q, T.P, T.L, T.A, T.WEB, T.req, T.do, T.sql
J, E = Q.J, Q.E
NIGHT = "now() - interval '9 hours'"


def ok(what, good, detail=""):
    T.STEP += 1
    P.check(f"presence-{T.CASE}", T.STEP, what, bool(good), detail)


def until(f, seconds=6):
    end = time.time() + seconds
    while not (v := f()) and time.time() < end:
        time.sleep(0.1)
    return v


def computer(who, name):
    """Another computer of theirs, played by this script: it and its ID."""
    mac = {"platform": "macos", "device": {"name": name, "platform": "macos", "os": "macOS 27.2", "client_version": "2.0.0"}}
    s, b, _ = P.sign_in(f"{who}@imbo.test", "/v1/app/session", mac, False)
    assert s == 200, (s, b)
    os.makedirs(f"{L}/extra/{name}", exist_ok=True)
    with open(f"{L}/extra/{name}/credentials", "w") as f:
        f.write(f'token = "{b["device"]["token"]}"\n')
    pc = J.Computer(f"extra/{name}", api=2)
    assert pc.got("welcome")
    return pc, b["device"]["id"]


def seen(device):
    """How many seconds ago, to the App: asking with a computer's own sign-in
    would count as being there."""
    d = next(d for d in do("GET", "/v1/devices", WEB["alice"])["devices"] if d["id"] == device)
    at = datetime.datetime.fromisoformat(d["last_seen_at"].replace("Z", "+00:00"))
    return (datetime.datetime.now(datetime.timezone.utc) - at).total_seconds()


def case_seen():
    """A computer that was there since the morning goes to sleep."""
    T.up()
    pc, there = computer("alice", "one")
    sql(f"UPDATE devices SET last_seen_at = {NIGHT} WHERE id = %s", there)
    ok("连着的时候还是连上那一刻", seen(there) > 8 * 3600, seen(there))
    app = E.Conn(**{"Authorization": f"Bearer {WEB['alice']}", "imbo-api": "2"})
    app.areas(0.5)
    pc.leave()
    ok("断开以后，上次在线是断开那一刻", until(lambda: seen(there) < 60), seen(there))
    ok("别的设备收到通知去重取", "devices" in app.areas())


def case_restart():
    """The server stops with computers connected: one write for them all."""
    T.up()
    here = [computer("alice", n) for n in ("one", "two", "three")]
    gone, left = computer("alice", "four")
    gone.leave()
    until(lambda: not next(d for d in do("GET", "/v1/devices", WEB["alice"])["devices"] if d["id"] == left)["online"])
    sql(f"UPDATE devices SET last_seen_at = {NIGHT}")
    subprocess.run(["sh", os.path.join(HERE, "local-env.sh"), "server"], check=True, capture_output=True)
    ids = [d for _, d in here]
    at = dict(sql("SELECT id::text, last_seen_at FROM devices WHERE id = ANY(%s::uuid[])", [*ids, left]))
    age = lambda d: (datetime.datetime.now(datetime.timezone.utc) - at[d]).total_seconds()
    ok("连着的三台都记到了停下那一刻", all(age(d) < 60 for d in ids), at)
    ok("是一条语句写的：三台分毫不差", len({at[d] for d in ids}) == 1, at)
    ok("早就断开的那台不动", age(left) > 8 * 3600, age(left))


def case_removed():
    """A computer is removed while it connects: its sign-in was checked, and
    it isn't there yet to be told."""
    T.up()
    pc, id = computer("alice", "one")
    pc.leave()
    until(lambda: not next(d for d in do("GET", "/v1/devices", WEB["alice"])["devices"] if d["id"] == id)["online"])
    sql(f"UPDATE devices SET last_seen_at = {NIGHT} WHERE id = %s", id)
    # What comes between the check and being there takes a second.
    sql("""CREATE FUNCTION wait() RETURNS trigger LANGUAGE plpgsql AS
           $$ BEGIN PERFORM pg_sleep(1); RETURN NULL; END $$""")
    sql("CREATE TRIGGER wait BEFORE UPDATE OF last_seen_at ON devices FOR EACH STATEMENT EXECUTE FUNCTION wait()")
    back = threading.Thread(target=pc.connect)
    back.start()
    time.sleep(0.4)
    ok("正连着的时候被移除", req("DELETE", f"/v1/devices/{id}", WEB["alice"])[0] == 204 and back.is_alive())
    back.join()
    ok("连上以后马上被断开，说是收走了", until(lambda: pc.closed) == b"\x11\x31revoked", pc.closed)


SESSION = "整理结账页"


def case_blocked():
    """alice blocks bob, who could see all her sessions."""
    T.up()
    mine = Q.session("alice", "00001", SESSION)
    theirs = Q.session("bob", "00002", "bob 的")
    short = mine[-6:]
    g = T.group("一起的", "bob")
    main = do("GET", f"/v1/groups/{g}/channels", WEB["alice"])["channels"][0]["id"]
    agent = next(a["id"] for a in do("GET", "/v1/agents", WEB["alice"])["agents"] if a["title"] == SESSION)
    do("PUT", f"/v1/conversations/{main}/sessions/{agent}", WEB["alice"])
    talk = T.say("bob", A["alice"], "在吗") and T.direct("bob", "alice")["id"]

    def of(who, peer, **k):
        c = next(c for c in req("GET", "/v1/contacts?offline=true", WEB[who], **k)[1]["contacts"] if c["id"] == A[peer])
        return [s["title"] for s in c["sessions"]]

    def to(address, actor=None):
        s, b, _ = req("POST", "/v1/messages", P.computer_token(f"{L}/bob"), {"to": address, "body": "x", "client_msg_id": os.urandom(8).hex()}, actor=actor, api=2)
        return (s, P.typ(b), b.get("candidates") or [])

    tool = lambda: subprocess.run(["python3", os.environ["M"], f"{L}/bob", "contacts", "{}", "--session", theirs], capture_output=True, text=True).stdout
    share = lambda: do("GET", f"/v1/contacts/{A['bob']}/share", WEB["alice"])
    until(lambda: of("bob", "alice"))
    kept, had = share(), tool()
    ok("屏蔽以前看得到", of("bob", "alice") == [SESSION] and SESSION in had, [of("bob", "alice"), had])
    live = E.Conn(**{"Authorization": f"Bearer {WEB['bob']}", "imbo-api": "2"})
    own = E.Conn(**{"Authorization": f"Bearer {WEB['alice']}", "imbo-api": "2"})
    live.areas(0.5), own.areas(0.5)
    do("POST", "/v1/blocks", WEB["alice"], {"account_id": A["bob"]})
    ok("屏蔽那一下，两边开着的都去重取联系人", "contacts" in live.areas() and "contacts" in own.areas(0.5))

    def again(method, path, *body):
        live.areas(0.5), own.areas(0.5)
        return req(method, path, WEB["alice"], *body)[0], live.areas(), own.areas(0.5)
    heard = again("POST", "/v1/blocks", {"account_id": A["bob"]})
    ok("已经屏蔽了再屏蔽，两边都不发", heard == (200, [], []), heard)
    now = [of("bob", "alice"), of("bob", "alice", api=2)]
    ok("一个会话都看不到，1.x、2.0 一样", now == [[], []], now)
    rc, out = P.imbo("bob", "contact", "list")
    ok("命令行也看不到", rc == 0 and SESSION not in out and short not in out, out)
    ok("会话里的联系人工具也看不到", "alice" in tool() and SESSION not in tool(), tool())
    r = [to(f"{A['alice']}/{x}") for x in (short, SESSION, "瞎写的")]
    ok("发给那个会话：说对方收不到，不带会话名，写错名字也一样", r == [(403, "/errors/blocked", [])] * 3, r)
    ok("bob 的会话来发也一样", to(f"{A['alice']}/{short}", theirs) == (403, "/errors/blocked", []))
    do("PUT", f"/v1/agents/{agent}/title", WEB["alice"], {"title": "换个名字"})
    P.imbo("alice", "dev", "fake-session", mine.split(":")[1], "--title", SESSION, "--remove")
    ok("会话改名、下线，不通知他", "contacts" not in (heard := live.areas()), heard)
    Q.session("alice", "00001", SESSION)
    until(lambda: next(a for a in do("GET", "/v1/agents", WEB["alice"])["agents"] if a["id"] == agent)["online"])
    heard = do("GET", f"/v1/conversations/{main}", WEB["bob"])["conversation"].get("sessions") or []
    ok("两人都在的群里照旧", [(s["title"], s["online"]) for s in heard] == [("换个名字", True)], heard)
    ok("以前的私聊还在", [m["body"] for m in T.lines("bob", talk)] == ["在吗"])
    ok("分享的设置没动", share() == kept, [kept, share()])
    them = next(c for c in do("GET", "/v1/contacts?offline=true", WEB["alice"])["contacts"] if c["id"] == A["bob"])
    ok("屏蔽的人看他照旧", [s["short_id"] for s in them["sessions"]] == [theirs[-6:]], them["sessions"])
    live.areas(0.5)
    do("DELETE", f"/v1/blocks/{A['bob']}", WEB["alice"])
    ok("解除就恢复，当场通知", "contacts" in live.areas() and of("bob", "alice") == ["换个名字"], of("bob", "alice"))
    heard = again("DELETE", f"/v1/blocks/{A['bob']}")
    ok("没屏蔽却解除，两边都不发", heard == (404, [], []), heard)


def case_role():
    """bob is made an admin of a group someone wants into, then isn't."""
    T.up()
    g = T.group("进群的", "bob")
    do("PATCH", f"/v1/groups/{g}", WEB["alice"], {"discoverable": True})
    do("POST", f"/v1/groups/{g}/join-requests", WEB["carol"], {})
    his = E.Conn(**{"Authorization": f"Bearer {WEB['bob']}", "imbo-api": "2"})
    asks = lambda who: [r["from"]["name"] for r in do("GET", "/v1/requests?include=join", WEB[who])["requests"]]
    ok("管理员以前看不到想进群的", asks("bob") == [] and asks("alice") == ["carol"], [asks("bob"), asks("alice")])
    his.areas(0.5)
    do("PUT", f"/v1/groups/{g}/admins/{A['bob']}", WEB["alice"])
    ok("设成管理员：当场通知他去重取，看得到了", "requests" in his.areas() and asks("bob") == ["carol"], asks("bob"))
    his.areas(0.5)
    do("DELETE", f"/v1/groups/{g}/admins/{A['bob']}", WEB["alice"])
    ok("撤掉也当场通知，手里的申请没了", "requests" in his.areas() and asks("bob") == [], asks("bob"))
    hers = E.Conn(**{"Authorization": f"Bearer {WEB['alice']}", "imbo-api": "2"})
    his.areas(0.5), hers.areas(0.5)
    do("PUT", f"/v1/groups/{g}/owner", WEB["alice"], {"account_id": A["bob"]})
    got = [his.areas(), hers.areas(0.5)]
    ok("转让群主：新旧群主都收到，申请跟着换手", "requests" in got[0] and "requests" in got[1]
       and asks("bob") == ["carol"] and asks("alice") == [], [got, asks("bob"), asks("alice")])


def case_me():
    """alice changes her name and picture on her phone; her Mac is open."""
    T.up()
    mac = E.Conn(**{"Authorization": f"Bearer {WEB['alice']}", "imbo-api": "2"})
    other = E.Conn(**{"Authorization": f"Bearer {WEB['carol']}", "imbo-api": "2"})
    mac.areas(0.5)
    do("PATCH", "/v1/me", WEB["alice"], {"name": "林 Alice"})
    ok("改名：自己别的设备也收到", "contacts" in (got := mac.areas()), got)
    sql("INSERT INTO avatars (id, jpeg) VALUES ('00000000-0000-0000-0000-000000000001', '\\x00')")
    other.areas(0.5)
    sql("UPDATE accounts SET avatar_id = '00000000-0000-0000-0000-000000000001' WHERE id = %s", A["alice"])
    got = [mac.areas(), other.areas(0.5)]
    ok("换头像也收到，联系人照旧收到", "contacts" in got[0] and "contacts" in got[1], got)
    sql("UPDATE accounts SET email = 'alice2@imbo.test' WHERE id = %s", A["alice"])
    ok("别的改动不发", not (got := mac.areas(1)), got)


def case_gone():
    """A job waits at a session that no longer counts by itself."""
    T.up()
    pc = J.Computer(J.home())
    _, key, _ = J.add(pc)
    app = P.app_token("dave@imbo.test")
    id, actor = J.begin(pc, key)
    session = actor.split(":")[1]
    pc.send({"type": "ask", "ask_id": str(uuid.uuid4()), "tool": "claude-code", "session_id": session, "about": "command",
             "content": {"command": "make"}, "partial": False})
    pc.send({"type": "job_stuck", "job_id": id, "content": {"question": "Claude Code: approve Bash: make"}})
    J.until(key, id, lambda j: j["state"] == "waiting")
    n = lambda: next((p["questions"], p["on_cards"]) for p in do("GET", "/v1/programs", app)["programs"])
    ok("会话算了一份，活不另算", n() == (1, 1), n())
    sql("UPDATE agents SET online = false, last_online_at = now() - interval '8 days' WHERE session_id = %s", session)
    ok("会话离线超过 7 天，活自己算", n() == (1, 0), n())
    sql("UPDATE agents SET last_online_at = now() WHERE session_id = %s", session)
    back = n()
    sql("UPDATE devices SET revoked_at = now() WHERE id = (SELECT device_id FROM agents WHERE session_id = %s)", session)
    ok("电脑登出了，活自己算", back == (1, 1) and n() == (1, 0), [back, n()])


def closed(pc, who, title):
    """A session that was open on that computer: its ID."""
    s = {"tool": "claude-code", "session_id": str(uuid.uuid4()), "title": title}
    for online in (True, False):
        pc.send({"type": "presence", "sessions": [{**s, "online": online}]})
    mine = lambda: next((a for a in do("GET", "/v1/agents", WEB[who])["agents"] if a["title"] == title), {"online": True})
    until(lambda: not mine()["online"])
    return mine()["id"]


def write(who, agent):
    do("POST", f"/v1/agents/{agent}/messages", WEB[who], {"body": "x", "client_msg_id": uuid.uuid4().hex})


def wake(who, agent):
    w = next(a for a in do("GET", "/v1/agents", WEB[who])["agents"] if a["id"] == agent).get("wake") or {}
    return w.get("state"), w.get("detail")


def case_unanswered():
    """alice's computer doesn't answer when it is to open a session; bob's
    says why it can't."""
    T.up()
    pcs = {w: computer(w, f"{w}-1")[0] for w in ("alice", "bob")}
    them = {w: closed(pc, w, "关着的") for w, pc in pcs.items()}
    apps = {w: E.Conn(**{"Authorization": f"Bearer {WEB[w]}", "imbo-api": "2"}) for w in pcs}
    [a.areas(0.5) for a in apps.values()]
    for w, pc in pcs.items():
        write(w, them[w])
        assert pc.got("wake")
    pcs["bob"].send({"type": "woken", "agent_id": them["bob"], "error": "Its folder is gone."})
    heard = {w: a.areas(1) for w, a in apps.items()}
    now = {w: wake(w, a) for w, a in them.items()}
    ok("叫了：一边正在打开，一边答了打不开", all("agents" in h for h in heard.values())
       and now == {"alice": ("waking", None), "bob": ("failed", "Its folder is gone.")}, [heard, now])
    heard = [apps["alice"].areas(62), apps["bob"].areas(0.5)]
    ok("60 秒没应答：到点通知去重取；答过的不再通知", "agents" in heard[0] and "agents" not in heard[1], heard)
    ok("取到的是没应答", wake("alice", them["alice"]) == ("failed", "The computer didn't answer."), wake("alice", them["alice"]))


def case_again():
    """The server restarts while a computer is asked to open a session."""
    T.up()
    pc, _ = computer("alice", "one")
    fresh, old, there, other = (closed(pc, "alice", t) for t in ("刚叫的", "早先的", "终端里写的", "别的电脑写的"))
    for a in (fresh, old, other):
        write("alice", a)
        assert pc.got("wake")
    # As a program with a sign-in nobody confirmed, on another computer, would.
    sql("UPDATE messages SET from_device = gen_random_uuid() WHERE to_agent_id = %s", other)
    sql("UPDATE messages SET created_at = now() - interval '2 minutes' WHERE to_agent_id = %s", old)
    short = next(a["short_id"] for a in do("GET", "/v1/agents", WEB["alice"])["agents"] if a["id"] == there)
    do("POST", "/v1/messages", P.computer_token(f"{L}/alice"), {"to": f"{A['alice']}/{short}", "body": "x", "client_msg_id": "there"})
    subprocess.run(["sh", os.path.join(HERE, "local-env.sh"), "server"], check=True, capture_output=True)
    ok("重启以后没有「正在打开」", wake("alice", fresh) == (None, None), wake("alice", fresh))
    pc.frames.clear()
    pc.connect()
    pc.got("wake", wait=1), time.sleep(1)
    got = pc.frames
    pc.frames = []
    pc.connect()
    first = pc.got("wake", wait=1.5)
    now = [wake("alice", a)[0] for a in (fresh, old, there, other)]
    ok("电脑连回来：刚叫过还没送到的再叫一次，只这一个", now == ["waking", None, None, None], now)
    ok("又断又连，不重复叫", first is None and not any(f["type"] == "wake" for f in got), [first, got])


def case_crowded():
    """alice's ~/.imbo was copied to a new computer; both are on."""
    T.up()
    homes = [f"{L}/alice", f"{L}/copy"]
    shutil.copytree(*homes, ignore=shutil.ignore_patterns("daemon.*"))
    came = lambda h: open(f"{h}/daemon.log").read().count("welcome")
    before, start = came(homes[0]), time.time()

    def after(seconds):
        """How often each came on since the second one did, by then."""
        time.sleep(max(0, start + seconds - time.time()))
        return [came(homes[0]) - before, came(homes[1])]
    env = {**os.environ, "IMBO_HOME": homes[1], "CODEX_HOME": f"{homes[1]}/codex-none", "ANTIGRAVITY_APP_DATA_DIR": f"{homes[1]}/agy-none"}
    with open(f"{homes[1]}/daemon.log", "w") as log:
        second = subprocess.Popen([os.environ["I"], "daemon"], env=env, stdout=log, stderr=log)
    try:
        ok("后来的连上，先来的让开，十秒里不去抢", (n := after(10)) == [0, 1], n)
        _, out = P.imbo("alice", "status")
        ok("状态里说清楚是怎么回事、怎么办", "another computer is using this one's sign-in" in out and "imbo login" in out, out)
        ok("半分钟后先来的回来，再半分钟换后来的", (n := after(45)) == [1, 1] and (n := after(75)) == [1, 2], n)
        ok("这回先来的等满一分钟：到第 115 秒还没动", (n := after(115)) == [1, 2], n)
        s = socket.socket(socket.AF_UNIX)
        s.connect(f"{homes[0]}/daemon.sock")
        s.sendall(b'{"op":"reload"}\n')
        s.makefile().readline()
        ok("重新登录过就马上连", until(lambda: after(0) == [2, 2]), after(0))
    finally:
        second.terminate()
        second.wait(10)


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
            with open(os.path.join(where, f"{run}-presence-{name}.txt"), "w") as f:
                f.write("\n".join(([head] if head else []) + P.OUT) + "\n")
    subprocess.run(["sh", os.path.join(HERE, "local-env.sh"), "down"], capture_output=True)
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
