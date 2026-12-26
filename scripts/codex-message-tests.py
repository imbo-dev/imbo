#!/usr/bin/env python3
"""Messages to a Codex session whose window was closed: Codex unloads it a
minute later, and from then on it is offline and its messages wait.

    . crates/scripts/local-env.sh
    python3 crates/scripts/codex-message-tests.py <RUN-ID> [case ...]

The Codex, the model and the computer are those of codex-job-tests.py, with
Codex's minute set to 8 seconds. An open window is a client that stays
connected to the session; `window` opens real ones in tmux and waits the real
minute. Lines go to docs/test-runs/<run>-codex-messages-<case>.txt; exits 1
when any step failed. About four minutes.
"""

import glob
import importlib.util
import json
import os
import re
import sqlite3
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("codexjobs", os.path.join(HERE, "codex-job-tests.py"))
C = importlib.util.module_from_spec(spec)
spec.loader.exec_module(C)
P, J, L, OUT, ok = C.P, C.J, C.L, C.OUT, C.ok
RPC = [sys.executable, os.path.join(HERE, "codex-rpc.py")]


def reply(items):
    """The model: calls Imbo when told CALL, takes 12 seconds over SLOW and
    answers anything else."""
    last = next((C.text(m) for m in reversed(items) if m.get("type") == "message" and m.get("role") == "user"), "")
    if "CALL" in last and items[-1].get("type") != "function_call_output":
        return {"action": "done", "result": {}}, None
    C.HEARD.append(last)
    if "SLOW" in last:
        time.sleep(12)
    return None, "ok"


C.reply = reply


def until(cond, secs, every=0.3):
    began = time.time()
    while time.time() - began < secs:
        if cond():
            return round(time.time() - began, 1)
        time.sleep(every)
    return None


class Window:
    """A Codex window: open on a new session, or on `session`."""

    def __init__(self, session=None):
        call = ["thread/resume", {"threadId": session}] if session else ["thread/start", {"cwd": os.path.realpath(C.WORK)}]
        self.p = subprocess.Popen([*RPC, "--hold", C.CODEX, call[0], json.dumps(call[1])], stdout=subprocess.PIPE, text=True)
        self.session = json.loads(self.p.stdout.readline())["result"]["thread"]["id"]

    def close(self):
        self.p.terminate()
        self.p.wait()


class Alice:
    """What bob's contact sees and does."""

    def __init__(self):
        self.token = P.app_token("alice@imbo.test")

    def online(self, session):
        _, b, _ = P.call("GET", "/v1/contacts?offline=true", bearer=self.token)
        return next((a["online"] for c in b["contacts"] for a in c["sessions"] if a["short_id"] == session[-6:]), None)

    def send(self, session, words):
        _, out = P.imbo("alice", "send", f"bob/{session[-6:]}", words)
        m = re.search(r"Sent #(\d+)", out)
        return int(m.group(1)) if m else None

    def arrived(self, id):
        """Whether the message shows as taken by the session."""
        _, b, _ = P.call("GET", "/v1/conversations", bearer=self.token)
        chat = next(c["id"] for c in b["conversations"] if (c.get("peer") or {}).get("name") == "bob")
        _, b, _ = P.call("GET", f"/v1/conversations/{chat}/messages", bearer=self.token)
        return next(m["receipts"]["read"] == m["receipts"]["total"] for m in b["messages"] if m["id"] == id)


def heard(words):
    return sum(words in t for t in C.HEARD)


def queued(session):
    """Messages in Codex's own queue, seen only when someone opens the session."""
    db = f"{C.CODEX}/queue_1.sqlite"
    if not os.path.exists(db):
        return 0
    return sqlite3.connect(db).execute("SELECT count(*) FROM queued_items WHERE thread_id = ?", (session,)).fetchone()[0]


def begin():
    C.up()
    subprocess.run(["codex", "app-server", "daemon", "start"], capture_output=True, env={**os.environ, "CODEX_HOME": C.CODEX}, timeout=120)
    return Alice()


def tmux(*a):
    env = {**os.environ, "CODEX_HOME": C.CODEX, "TERM": "xterm-256color"}
    return subprocess.run(["tmux", "-L", f"imbo-cxm-{P.PORT}", *a], capture_output=True, text=True, env=env).stdout


def say(session, words):
    """The person types into the session, and its answer ends."""
    C.codex("turn/start", threadId=session, input=[{"type": "text", "text": words, "text_elements": []}])
    return until(lambda: heard(words), 30)


def window(*args):
    """A window without Codex's background server, ready to type in."""
    tmux("new-session", "-d", "-s", "w", "-x", "150", "-y", "50", "-c", C.WORK, "codex", *args, "--no-daemon")
    return until(lambda: "for shortcuts" in tmux("capture-pane", "-p", "-t", "w"), 30)


def typed(words):
    """Type into it, until the model has heard it."""
    tmux("send-keys", "-t", "w", "-l", words)
    time.sleep(0.6)
    tmux("send-keys", "-t", "w", "Enter")
    until(lambda: heard(words), 30)


def newest():
    """The session last written to."""
    record = max(glob.glob(f"{C.CODEX}/sessions/**/*.jsonl", recursive=True), key=os.path.getmtime)
    return re.search(r"([0-9a-f-]{36})\.jsonl$", record)[1]


# ---- Cases ----


def case_closed():
    """The window is closed; the session had used Imbo a moment before."""
    alice = begin()
    w = Window()
    s = w.session
    say(s, "CALL")
    ok("会话用过 Imbo，对方看到在线", until(lambda: alice.online(s), 15) is not None, alice.online(s))
    time.sleep(C.UNLOAD + 6)
    ok("窗口开着闲了 14 秒，还是在线", alice.online(s) is True, alice.online(s))
    m = alice.send(s, "open-1")
    took = until(lambda: alice.arrived(m) and heard("open-1"), 10)
    ok("这时发的消息马上送到", took is not None and heard("open-1") == 1, f"{took} 秒，会话收到 {heard('open-1')} 次")

    w.close()
    ok("关掉窗口，Codex 把会话卸掉", (t := C.asleep(s)) is not None, f"{t} 秒")
    now = alice.send(s, "closed-1")
    ok("对方看到离线", (t := until(lambda: alice.online(s) is False, 12)) is not None, f"{t} 秒")
    later = alice.send(s, "closed-2")
    time.sleep(12)
    ok("刚卸掉时发的、离线后发的，都显示还没送到", not alice.arrived(now) and not alice.arrived(later), f"{alice.arrived(now)} {alice.arrived(later)}")
    ok("没有压进 Codex 自己的排队表，会话也没收到", queued(s) == 0 and not heard("closed-"), f"排队 {queued(s)} 条，收到 {heard('closed-')} 次")

    w = Window(s)
    # One sent before Imbo noticed was returned once, and is pushed again
    # 30 seconds after that; later ones don't overtake it.
    took = until(lambda: alice.arrived(now) and alice.arrived(later), 40)
    ok("重新打开后两条都送到", took is not None, f"{took} 秒")
    time.sleep(15)
    ok("各只送了一次", heard("closed-1") == 1 and heard("closed-2") == 1, f"{heard('closed-1')} 次、{heard('closed-2')} 次")
    ok("对方看到又在线了", alice.online(s) is True, alice.online(s))
    w.close()


def case_alone():
    """A window without Codex's background server, as Codex's App is: online
    while it is open, used Imbo or not, and offline when it closes. A
    `codex exec` run ends the same way."""
    alice = begin()
    ok("开一个不经后台服务的窗口", window() is not None)
    typed("hello-1")
    s = newest()
    t = until(lambda: alice.online(s), 15)
    ok("说过一句、没用过 Imbo，对方看到在线", t is not None, f"{t} 秒")
    alice.send(s, "alone-1")
    t = until(lambda: heard("alone-1"), 20)
    ok("发给它的消息进了会话", t is not None and heard("alone-1") == 1, f"{t} 秒，{heard('alone-1')} 次")
    time.sleep(C.UNLOAD + 6)
    ok("窗口开着闲了 14 秒，还是在线", alice.online(s) is True, alice.online(s))
    tmux("kill-session", "-t", "w")
    t = until(lambda: alice.online(s) is False, 12)
    ok("关掉窗口，对方看到离线", t is not None, f"{t} 秒")
    m = alice.send(s, "alone-2")
    time.sleep(8)
    ok("之后发的留在服务器，没压进 Codex 的排队表", queued(s) == 0 and not alice.arrived(m), f"排队 {queued(s)} 条")

    # The daemon looks for open sessions every 5 seconds; a shorter run is over before that.
    r = subprocess.run(["codex", "exec", "--skip-git-repo-check", "SLOW CALL"], capture_output=True, text=True, cwd=C.WORK,
                       env={**os.environ, "CODEX_HOME": C.CODEX}, stdin=subprocess.DEVNULL, timeout=60)
    s = re.search(r"session id: (\S+)", r.stdout + r.stderr).group(1)
    t = until(lambda: alice.online(s) is False, 15)
    ok("codex exec 用过 Imbo，跑完也离线", t is not None, f"{t} 秒，{alice.online(s)}")


def case_busy():
    """A message comes while a session without the background server works:
    Codex would only show it after the turn, and never when it is over with
    that turn."""
    alice = begin()
    env = {**os.environ, "CODEX_HOME": C.CODEX}
    window()
    typed("hello-1")
    s = newest()
    until(lambda: alice.online(s), 15)
    tmux("kill-session", "-t", "w")
    until(lambda: alice.online(s) is False, 12)
    run = subprocess.Popen(["codex", "exec", "resume", "--skip-git-repo-check", s, "SLOW-1"], cwd=C.WORK, stdin=subprocess.DEVNULL,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    until(lambda: heard("SLOW-1"), 15)
    kept = lambda m, words: heard(words) == 0 and queued(s) == 0 and not alice.arrived(m)
    how = lambda m, words: f"会话收到 {heard(words)} 次，排队 {queued(s)} 条，显示送达 {alice.arrived(m)}"
    m = alice.send(s, "busy-1")
    time.sleep(6)
    ok("exec 在跑：来信先不交给它", kept(m, "busy-1"), how(m, "busy-1"))
    run.wait(60)
    t = until(lambda: alice.online(s) is False, 12)
    ok("它跑完退了：离线，信还在服务器，没丢", t is not None and kept(m, "busy-1"), f"{t} 秒，{how(m, 'busy-1')}")
    window("resume", s)
    typed("hello-2")
    t = until(lambda: alice.arrived(m) and heard("busy-1"), 45)
    ok("在窗口里打开它，信送到了", t is not None and heard("busy-1") == 1, f"{t} 秒，{how(m, 'busy-1')}")

    typed("SLOW-3")
    m = alice.send(s, "busy-3")
    time.sleep(5)
    ok("窗口正忙：还在线，来信先不交给它", alice.online(s) is True and kept(m, "busy-3"), how(m, "busy-3"))
    t = until(lambda: alice.arrived(m) and heard("busy-3"), 20)
    ok("这一轮做完就送到", t is not None and heard("busy-3") == 1, f"{t} 秒，{how(m, 'busy-3')}")

    typed("SLOW-4")
    m = alice.send(s, "busy-4")
    time.sleep(2)
    tmux("kill-session", "-t", "w")
    t = until(lambda: alice.online(s) is False, 12)
    ok("忙着时关掉窗口：离线，信还在服务器", t is not None and kept(m, "busy-4"), f"{t} 秒，{how(m, 'busy-4')}")
    window("resume", s)
    t = until(lambda: alice.arrived(m) and heard("busy-4"), 45)
    ok("再打开，上次没做完的那轮不算忙，信送到了", t is not None and heard("busy-4") == 1, f"{t} 秒，{how(m, 'busy-4')}")
    tmux("kill-session", "-t", "w")


def case_window():
    """The same with Codex as it comes: a real window, closed, and a real minute."""
    spec = importlib.util.spec_from_file_location("codextests", os.path.join(HERE, "codex-tests.py"))
    X = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(X)
    C.up()
    config = f"{C.CODEX}/config.toml"
    kept = [x for x in open(config) if not x.startswith("thread_unload_delay_secs")]
    open(config, "w").writelines(kept)
    subprocess.run(["codex", "app-server", "daemon", "start"], capture_output=True, env={**os.environ, "CODEX_HOME": C.CODEX}, timeout=30)
    alice = Alice()
    s = X.opened()
    X.typed("CALL")
    ok("真的窗口，会话用过 Imbo，对方看到在线", until(lambda: alice.online(s), 15) is not None, alice.online(s))
    time.sleep(70)
    m = alice.send(s, "open-1")
    took = until(lambda: alice.arrived(m) and "open-1" in X.screen() and heard("open-1"), 10)
    ok("窗口开着闲了 70 秒，还在线，发的消息出现在窗口里", alice.online(s) is True and took is not None and heard("open-1") == 1, f"{alice.online(s)} {took} 秒")
    time.sleep(5)
    X.closed()
    began = time.time()
    time.sleep(40)
    still = alice.online(s)
    gone = until(lambda: alice.online(s) is False, 50) is not None and round(time.time() - began)
    ok("关掉窗口，满一分钟才离线", still is True and gone and 55 <= gone <= 80, f"40 秒时 {still}，{gone} 秒时离线")
    m = alice.send(s, "closed-1")
    time.sleep(15)
    ok("离线后发的先等着", not alice.arrived(m) and not heard("closed-1") and queued(s) == 0, f"{alice.arrived(m)} {heard('closed-1')} 次")
    X.tmux("new-session", "-d", "-s", "w", "-x", "150", "-y", "50", "-c", C.WORK, f"codex resume {s}")
    took = until(lambda: alice.arrived(m) and "closed-1" in X.screen() and heard("closed-1"), 40)
    ok("在窗口里接着开这个会话，消息送到，只送一次", took is not None and heard("closed-1") == 1 and alice.online(s) is True, f"{took} 秒，{heard('closed-1')} 次，在线 {alice.online(s)}")
    X.closed()


def main():
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for name in want or cases:
        J.CASE, J.STEP = f"codex-{name}", 0
        OUT.clear()
        C.HEARD.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            tmux("kill-server")
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0}")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-codex-messages-{name}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
