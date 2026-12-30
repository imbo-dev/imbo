#!/usr/bin/env python3
"""A Codex session goes offline a minute after its last turn when nobody has
it open; what its owner sends from the App opens it again (FLOW-WAKE).

    . crates/scripts/local-env.sh
    python3 crates/scripts/codex-wake-tests.py <RUN-ID> [case ...]

The Codex, the model and the computer are those of codex-message-tests.py,
with Codex's minute set to 8 seconds (40 in `missed`). bob's daemon is kept
from finding Herdr Core, so sessions open in Codex's server and not in this
computer's terminals. Lines go to
docs/test-runs/<run>-codex-wake-<case>.txt; exits 1 when any step failed.
About eight minutes.
"""

import glob
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import time
import tomllib
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", ""), os.path.join(HERE, f"{name}-tests.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


M, A = load("codex-message"), load("ask")
C, P, J, L, OUT, ok, until = M.C, M.P, M.J, M.L, M.OUT, M.ok, M.until
WORK = os.path.realpath(C.WORK)
A.HOME = f"{L}/bob"


def reply(items):
    """The model says ok; to SLOW after 15 seconds."""
    said = [C.text(m) for m in items if m.get("type") == "message" and m.get("role") == "user"]
    if "SLOW" in said[-1]:
        time.sleep(15)
    return None, "ok"


C.reply = reply


# ---- bob's phone and computer ----


class Phone:
    def __init__(self):
        self.auth = {"bearer": P.app_token("bob@imbo.test")}
        self.asked = 0

    def get(self, path):
        return P.call("GET", path, **self.auth)[1]

    def offers(self):
        """Computers the phone can open Codex on."""
        return [d["id"] for d in self.get("/v1/devices")["devices"] for t in d.get("spawn", []) if t["tool"] == "codex"]

    def open(self, words, **where):
        """A new Codex session on bob's computer, opened with `words`."""
        s, b, _ = P.call("POST", f"/v1/devices/{self.offers()[0]}/sessions",
                         {"tool": "codex", "body": words, "client_msg_id": str(uuid.uuid4()), **(where or {"folder": WORK})}, **self.auth)
        assert s == 202, (s, b)
        view = lambda: self.get(f"/v1/spawns/{b['spawn']['id']}")["spawn"]
        until(lambda: view()["state"] != "starting", 50)
        if view()["state"] == "asking":
            r = A.desktop(op="answer_folder", id=b["spawn"]["id"], allow=True)
            assert r["ok"], r
            self.asked += 1
            until(lambda: view()["state"] not in ("starting", "asking"), 50)
        assert view()["state"] == "started", view()
        return Session(self, b["spawn"]["id"])


class Session:
    """A session as the phone sees it."""

    def __init__(self, phone, agent):
        self.phone, self.agent = phone, agent
        self.id = self.view()["session_id"]

    def view(self):
        return next(a for a in self.phone.get("/v1/agents")["agents"] if a["id"] == self.agent)

    def send(self, words):
        s, b, _ = P.call("POST", f"/v1/agents/{self.agent}/messages", {"body": words, "client_msg_id": str(uuid.uuid4())}, **self.phone.auth)
        assert s == 201, (s, b)

    def online(self, secs=40):
        return until(lambda: self.view()["online"], secs)

    def offline(self):
        """Unloaded by Codex, and offline on the phone."""
        return C.asleep(self.id) is not None and until(lambda: not self.view()["online"], 12)

    def failed(self, secs=40):
        """Why the last try to open it failed."""
        until(lambda: (self.view().get("wake") or {}).get("state") == "failed", secs)
        return (self.view().get("wake") or {}).get("detail")


def said():
    """What people said to the sessions, in order, from Codex's own records."""
    out = []
    for f in sorted(glob.glob(f"{L}/codex-home*/*sessions/**/rollout-*.jsonl", recursive=True)):
        for line in open(f):
            m = json.loads(line)
            if m["type"] == "response_item" and m["payload"].get("role") == "user":
                out.append(C.text(m["payload"]))
    return out


def heard(words):
    return sum(words in t for t in said())


def by_title(phone, title):
    return Session(phone, next(a["id"] for a in phone.get("/v1/agents")["agents"] if title in a["title"]))


def restart():
    """bob's daemon again, with no Herdr Core to be found."""
    pid = open(f"{L}/bob/daemon.pid").read()
    subprocess.run(["kill", pid])
    until(lambda: subprocess.run(["kill", "-0", pid], capture_output=True).returncode != 0, 10)
    path = ":".join(d for d in os.environ["PATH"].split(":") if not os.path.exists(f"{d}/hc"))
    os.makedirs(f"{L}/no-hc", exist_ok=True)
    # Only connected ones can be opened.
    open(f"{L}/bob/state/tools", "w").write("codex\n")
    before = connects()
    subprocess.run(["sh", P.ENV, "daemon", "bob"], env={**os.environ, "HOME": f"{L}/no-hc", "PATH": path}, check=True)
    until(lambda: connects() > before, 15)


def connects():
    return open(f"{L}/bob/daemon.log").read().count("connected sessions=")


def wakes(who="server"):
    """How often a session was asked to open."""
    log = P.ANSI.sub("", open(f"{L}/server.log" if who == "server" else f"{L}/{who}/daemon.log").read())
    return len(re.findall(r"\bwake agent(?:_id)?=", log))


def switch(on):
    c, out = P.imbo("bob", "spawn", "on" if on else "off")
    assert c == 0, out


def begin():
    alice = M.begin()
    restart()
    switch(True)
    phone = Phone()
    until(phone.offers, 15)
    return alice, phone


# ---- Cases ----


def case_phone():
    """Opened from the phone, offline a minute later, opened again by what the phone sends."""
    alice, phone = begin()
    s = phone.open("phone-1")
    ok("手机开了 Codex 会话，第一句话送到", until(lambda: heard("phone-1") == 1, 20) is not None, f"{heard('phone-1')} 次")
    ok("没人打开，闲满时间就离线", (t := s.offline()) is not None, f"{t} 秒")
    v = s.view()
    ok("手机上显示能叫醒", v["wakeable"] and not v.get("wake"), f"wakeable={v['wakeable']} wake={v.get('wake')}")

    alice.send(s.id, "contact-1")
    c, out = P.imbo("bob", "send", f"{P.ids()['bob']}/{s.id[-6:]}", "terminal-1")
    ok("联系人和本人的终端各发一条", c == 0, out)
    time.sleep(15)
    v = s.view()
    ok("都没把它叫醒", not v["online"] and not v.get("wake") and wakes() == 0 and not heard("contact-1") and not heard("terminal-1"),
       f"online={v['online']}，叫醒 {wakes()} 次")

    s.send("phone-2")
    s.send("phone-3")
    ok("手机发两条，会话上线", (t := s.online()) is not None, f"{t} 秒")
    words = ["contact-1", "terminal-1", "phone-2", "phone-3"]
    ok("压着的和新发的都送到", (t := until(lambda: all(heard(w) for w in words), 20)) is not None, f"{t} 秒，{[heard(w) for w in words]} 次")
    got = [w for t in said() for w in words if w in t]
    ok("先到的先送", got == words, got)
    ok("只叫醒了一次", wakes() == 1 and wakes("bob") == 1, f"服务端 {wakes()} 次，电脑 {wakes('bob')} 次")
    ok("又闲满时间，照旧离线", (t := s.offline()) is not None and s.view()["wakeable"], f"{t} 秒，wakeable={s.view()['wakeable']}")
    s.send("phone-4")
    ok("再发一条，再叫醒一次", until(lambda: heard("phone-4") == 1, 40) is not None and wakes() == 2, f"收到 {heard('phone-4')} 次，叫醒 {wakes()} 次")
    time.sleep(15)
    ok("每条都只送了一次", [heard(w) for w in [*words, "phone-1", "phone-4"]] == [1] * 6, [heard(w) for w in [*words, "phone-1", "phone-4"]])


def case_off():
    """The switch on the computer decides."""
    _, phone = begin()
    s = phone.open("off-1")
    s.offline()
    switch(False)
    ok("关掉开关，手机上显示叫不醒", until(lambda: not s.view()["wakeable"], 10) is not None, f"wakeable={s.view()['wakeable']}")
    s.send("off-2")
    time.sleep(15)
    v = s.view()
    ok("发消息叫不醒，消息留着", not v["online"] and not v.get("wake") and wakes() == 0 and not heard("off-2"), f"online={v['online']}，叫醒 {wakes()} 次")
    switch(True)
    ok("打开开关，又显示能叫醒", until(lambda: s.view()["wakeable"], 10) is not None, f"wakeable={s.view()['wakeable']}")
    # The switch as the server last heard it: only the computer knows better.
    config = f"{L}/bob/config.toml"
    text = open(config).read()
    open(config, "w").write(re.sub(r"(?m)^spawn_for = .*\n", "", text))
    s.send("off-3")
    ok("服务端还不知道开关已关时，电脑自己不开", (d := s.failed()) == "Opening sessions is off on this computer." and not s.view()["online"], d)
    open(config, "w").write(text)
    s.send("off-4")
    ok("开关开着，叫醒后三条都送到", until(lambda: all(heard(f"off-{n}") for n in (2, 3, 4)), 40) is not None, [heard(f"off-{n}") for n in (2, 3, 4)])


def case_old():
    """A computer whose Imbo came before this: it doesn't name Codex when it connects."""
    M.begin()
    subprocess.run(["kill", open(f"{L}/bob/daemon.pid").read()])
    phone = Phone()
    pc = J.Computer("bob")
    codex = {"tool": "codex", "session_id": str(uuid.uuid4()), "title": "old-codex"}
    spawn = [{"tool": "codex", "name": "Codex"}]
    hello = {"type": "hello", "client_version": "0.2.36", "sessions": [], "spawn": spawn}
    pc.send(hello)
    pc.send({"type": "presence", "sessions": [{**codex, "online": True}]})
    pc.send({"type": "presence", "sessions": [{**codex, "online": False}]})
    until(lambda: any(a["title"] == "old-codex" for a in phone.get("/v1/agents")["agents"]), 10)
    s = by_title(phone, "old-codex")
    ok("老版本电脑开着开关，手机上显示叫不醒", not s.view()["online"] and s.view()["wakeable"] is False, f"wakeable={s.view()['wakeable']}")
    s.send("old-1")
    ok("发消息时服务端不去叫它", pc.got("wake", wait=5) is None and not s.view().get("wake"), s.view().get("wake"))
    pc.send({**hello, "wakes": ["codex"]})
    ok("同一台电脑升级后显示能叫醒", until(lambda: s.view()["wakeable"], 5) is not None, f"wakeable={s.view()['wakeable']}")
    s.send("old-2")
    f = pc.got("wake", wait=5) or {}
    ok("这时服务端让它打开这个会话", f.get("tool") == "codex" and f.get("session_id") == s.id, f)
    pc.leave()
    ok("电脑没连着，显示叫不醒", until(lambda: not s.view()["wakeable"], 10) is not None, f"wakeable={s.view()['wakeable']}")


def case_missed():
    """Sent in the seconds between Codex unloading the session and Imbo seeing it."""
    C.UNLOAD = 42  # Imbo looks every 5 seconds: at a multiple of that it sees it at once
    alice, phone = begin()
    s = phone.open("missed-1")
    C.asleep(s.id, 80)
    alice.send(s.id, "missed-contact")
    ok("刚卸掉时联系人发的不叫醒", until(lambda: not s.view()["online"], 12) is not None and not s.view().get("wake") and wakes() == 0, f"叫醒 {wakes()} 次")
    for n in range(3):  # on a busy computer Imbo may see it first
        s.send(f"missed-2-{n}")
        until(lambda: heard(f"missed-2-{n}"), 40)
        C.asleep(s.id, 80)
        if now := s.view()["online"]:
            break
        until(lambda: not s.view()["online"], 12)
    before = wakes()
    s.send("missed-3")
    ok("刚卸掉、手机上还显示在线时，手机发一条", now, f"online={now}，第 {n + 1} 次赶上")
    ok("会话离线后自己又上线", (t := until(lambda: wakes() == before + 1 and s.view()["online"], 30)) is not None, f"{t} 秒，又叫醒 {wakes() - before} 次")
    ok("这条送到，只送一次", (t := until(lambda: heard("missed-3"), 45)) is not None and heard("missed-3") == 1, f"{t} 秒，{heard('missed-3')} 次")


def case_reasons():
    """What the phone is told when the session can't be opened."""
    _, phone = begin()
    s = phone.open("why-1")
    s.offline()
    os.rename(WORK, WORK + "-away")
    s.send("why-2")
    ok("目录没了", (d := s.failed()) == f"Its folder {WORK} is gone.", d)
    os.rename(WORK + "-away", WORK)

    C.codex("thread/archive", threadId=s.id)
    s.send("why-3")
    ok("目录回来、会话被归档了，照样叫醒，两条都送到", until(lambda: heard("why-2") and heard("why-3"), 40) is not None, f"{heard('why-2')} 次、{heard('why-3')} 次")
    s.offline()

    window = subprocess.Popen(["codex", "exec", "resume", "--skip-git-repo-check", s.id, "SLOW"], cwd=WORK, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env={**os.environ, "CODEX_HOME": C.CODEX})
    time.sleep(5)
    s.send("why-4")
    time.sleep(3)
    ok("开在不经后台服务的窗口里、正忙：算在线，信先不交给它", s.view()["online"] and not heard("why-4"), (s.view()["online"], heard("why-4")))
    window.wait(40)
    until(lambda: not s.view()["online"], 12)
    s.send("why-5")
    ok("那个窗口关了就能叫醒，两条都送到", until(lambda: heard("why-4") and heard("why-5"), 40) is not None, f"{heard('why-4')} 次、{heard('why-5')} 次")
    s.offline()

    stop = lambda: subprocess.run(["codex", "app-server", "daemon", "stop"], capture_output=True, env={**os.environ, "CODEX_HOME": C.CODEX}, timeout=120)
    stop()
    s.send("why-6")
    ok("Codex 的后台服务停了，照样叫醒", until(lambda: heard("why-6"), 40) is not None, f"{heard('why-6')} 次")
    s.offline()

    stop()
    packages = f"{C.CODEX}/packages"  # what the server runs from
    os.rename(packages, packages + "-away")
    open(packages, "w").close()
    s.send("why-7")
    ok("它起不来：写它自己说的原因", (d := s.failed() or "").startswith("Codex's server didn't start: daemon executable not found"), d)
    os.remove(packages)
    os.rename(packages + "-away", packages)
    s.send("why-8")
    ok("又起得来了，照样叫醒，两条都送到", until(lambda: heard("why-7") and heard("why-8"), 40) is not None, f"{heard('why-7')} 次、{heard('why-8')} 次")
    s.offline()

    C.codex("thread/delete", threadId=s.id)
    s.send("why-9")
    ok("会话记录删了", (d := s.failed()) == "No record of this session on this computer.", d)


def case_folder():
    """Opened in a folder Codex doesn't know, and in a new empty one."""
    _, phone = begin()
    config = f"{C.CODEX}/config.toml"
    home = os.path.realpath(f"{L}/no-hc")
    os.makedirs(f"{home}/code/new/inner")
    before = tomllib.load(open(config, "rb"))
    s = phone.open("folder-1", folder="~/code/new")
    ok("没用过的文件夹：电脑上点了允许就开始，第一句话送到", phone.asked == 1 and until(lambda: heard("folder-1"), 20) is not None, f"问了 {phone.asked} 次，收到 {heard('folder-1')} 次")
    after = tomllib.load(open(config, "rb"))
    new = after["projects"].pop(f"{home}/code/new", None)
    ok("Codex 从此信任它，别的设置没动", new == {"trust_level": "trusted"} and after == before, (new, after.keys() ^ before.keys()))
    phone.open("folder-2", folder="~/code/new/inner")
    ok("里面一层不再问，也能开", phone.asked == 1 and until(lambda: heard("folder-2"), 20) is not None, f"问了 {phone.asked} 次，收到 {heard('folder-2')} 次")
    phone.open("folder-3", project=s.view()["project"]["key"])
    ok("按项目开", until(lambda: heard("folder-3"), 20) is not None, "")
    s = phone.open("folder-4", tool="codex")
    made = os.listdir(f"{home}/Imbo")
    ok("不选文件夹，开在新建的空文件夹里，不算项目", phone.asked == 1 and len(made) == 1 and until(lambda: heard("folder-4"), 20) is not None
       and not s.view().get("project"), (made, s.view().get("project")))


def case_end():
    """Ended by its owner from the phone: at once when idle, and in the middle of a turn."""
    _, phone = begin()

    def end(s):
        return P.call("POST", f"/v1/agents/{s.agent}/end", {}, **phone.auth)[:2]
    s = phone.open("end-1")
    until(lambda: heard("end-1") and s.view().get("state") == "idle", 20)
    r = end(s)
    ok("闲着的 Codex：马上结束，手机上显示已关闭", r == (200, {"ended": True}) and not s.view()["online"], (r, s.view()["online"]))
    s.send("end-2")
    ok("再发一条，又把它叫醒，接着原来的聊", until(lambda: heard("end-2") and s.view()["online"], 40) is not None, f"收到 {heard('end-2')} 次")
    until(lambda: s.view().get("state") == "idle", 20)
    s.send("end-3 SLOW")
    until(lambda: heard("end-3") and s.view().get("state") == "busy", 20)
    began = time.time()
    r = end(s)
    ok("正在干活的也马上停下", r == (200, {"ended": True}) and time.time() - began < 8 and not s.view()["online"], (r, round(time.time() - began, 1)))
    time.sleep(16)
    ok("过一会儿也没自己回来", not s.view()["online"], s.view()["online"])
    w = M.Window()
    v = lambda: next((a for a in phone.get("/v1/agents")["agents"] if a["session_id"] == w.session), None)
    until(lambda: v() and v()["online"], 20)
    r = P.call("POST", f"/v1/agents/{v()['id']}/end", {}, **phone.auth)[:2]
    ok("自己开着窗口的，也能结束", r == (200, {"ended": True}) and not v()["online"], (r, v()["online"]))
    w.close()


def case_home():
    """A session in another CODEX_HOME, opened again after the daemon restarted."""
    _, phone = begin()
    other = C.CODEX + "-b"
    os.makedirs(other)
    shutil.copy(f"{C.CODEX}/config.toml", other)
    subprocess.run(["codex", "app-server", "daemon", "start"], capture_output=True, env={**os.environ, "CODEX_HOME": other}, timeout=120)
    first, C.CODEX = C.CODEX, other
    try:
        w = M.Window()
        C.codex("turn/start", threadId=w.session, input=[{"type": "text", "text": "home-1", "text_elements": []}])
        ok("另一个 CODEX_HOME 里开着的会话在线", until(lambda: any(a["session_id"] == w.session for a in phone.get("/v1/agents")["agents"]), 30) is not None, "")
        s = Session(phone, next(a["id"] for a in phone.get("/v1/agents")["agents"] if a["session_id"] == w.session))
        w.close()
        ok("关掉窗口后离线", (t := s.offline()) is not None, f"{t} 秒")
        restart()
        ok("常驻程序重启后，手机上显示能叫醒", until(lambda: s.view()["wakeable"], 10) is not None, f"wakeable={s.view()['wakeable']}")
        s.send("home-2")
        ok("手机发一条，在它自己的 CODEX_HOME 里打开并送到", until(lambda: heard("home-2"), 40) is not None and s.view()["online"],
           f"收到 {heard('home-2')} 次，online={s.view()['online']} {s.view().get('wake') or ''}")
        ok("又闲满时间，照旧离线", (t := s.offline()) is not None, f"{t} 秒")
    finally:
        C.CODEX = first


def main():
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    minute = C.UNLOAD
    for name in want or cases:
        J.CASE, J.STEP, C.UNLOAD = f"codex-wake-{name}", 0, minute
        OUT.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0}")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-codex-wake-{name}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
