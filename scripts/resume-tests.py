#!/usr/bin/env python3
"""FLOW-RESUME against the local server: the desktop App goes on with closed
sessions in terminal windows, while the phone, another window or an agent
gets in between.

    . crates/scripts/local-env.sh
    python3 crates/scripts/resume-tests.py <RUN-ID> [case ...]

The daemon is the real one, with a home folder of its own, and opens no
window (`IMBO_FAULT_INJECT=no-window`): this script runs the file it wrote in
a terminal of its own, as the terminal App would. The tools are played by one
program, which notes how it was started. All cases share one server and seed;
each writes its lines to docs/test-runs/<run>-resume-<case>.txt; exits 1 when
any step failed. `wait` sits out the two minutes a window has to come; the
others take about half a minute in all.
"""

import datetime
import glob
import importlib.util
import json
import os
import signal
import sqlite3
import subprocess
import sys
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("spawn", os.path.join(HERE, "spawn-tests.py"))
S = importlib.util.module_from_spec(spec)
spec.loader.exec_module(S)
A, J, P, L, OUT, HOME, H, until = S.A, S.J, S.P, S.L, S.OUT, S.HOME, S.H, S.until
CASE, STEP = "", 0
# A folder to go on in, as people name them.
WORK = "my work's 项目"
CLAUDE, CODEX, OPENCODE, AGY = "claude-code", "codex", "opencode", "antigravity"

TOOL = rf'''#!{sys.executable}
import json, os, socket, subprocess, sys, time
name, args, home = os.path.basename(sys.argv[0]), sys.argv[1:], os.environ["HOME"]


def online(id):
    s = socket.socket(socket.AF_UNIX)
    s.connect(os.environ["IMBO_HOME"] + "/daemon.sock")
    s.sendall(json.dumps(dict(op="register", tool="claude-code", session_id=id, pid=os.getpid(), messaging_socket=None,
                              messaging_token=None, config_dir=os.environ.get("CLAUDE_CONFIG_DIR"))).encode() + b"\n")
    s.makefile().readline()
    time.sleep(600)


known = json.load(open(f"{{home}}/agents.json")) if name == "claude" else []
if args[0] == "agents":
    sys.exit(print(json.dumps(known)))
if args[0] == "--online":
    online(args[1])
if args[0] == "--version":
    sys.exit(print("1.6.2" if name == "agy" else "2.1.4"))
env = ("CLAUDE_CONFIG_DIR", "CLAUDE_CODE_SESSION_ID", "CODEX_HOME", "CODEX_THREAD_ID", "OPENCODE_DB", "XDG_DATA_HOME", "PWD", "MINE")
open(f"{{home}}/ran", "a").write(json.dumps(dict(tool=name, args=args, cwd=os.getcwd(), pid=os.getpid(), tty=os.isatty(0),
                                               env={{k: os.environ[k] for k in env if k in os.environ}})) + "\n")
if args[0] == "--bg":
    while os.path.exists(f"{{home}}/slow"):
        time.sleep(0.1)
    p = subprocess.Popen([sys.executable, __file__, "--online", args[2]], start_new_session=True,
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    open(f"{{home}}/online", "a").write(f"{{p.pid}}\n")
    sys.exit(print("backgrounded · " + args[2][:8]))
if name == "claude":
    online(next((a["sessionId"] for a in known if a["id"] == args[1]), args[1]))
time.sleep(600)
'''

# Claude Code as a job needs it: opens new sessions too, and hears what is
# said to them. Goes on with a closed one as itself.
WORKER = S.CLAUDE.replace("    id = str(uuid.uuid4())\n", """    id = args[2] if args[1:2] == ["--resume"] else str(uuid.uuid4())
    open(f"{home}/opened", "a").write(json.dumps(args) + "\\n")
""")

# A window of the terminal App: runs the file, shows what it says, and
# presses Return once told to.
TERMINAL = r"""
import json, os, pty, select, sys
file, out, env = sys.argv[1:]
pid, fd = pty.fork()
if pid == 0:
    os.chdir("/")
    os.execve(file, [file], json.loads(env))
pressed = False
while True:
    if select.select([fd], [], [], 0.05)[0]:
        try:
            said = os.read(fd, 4096)
        except OSError:
            said = b""
        if not said:
            break
        open(out, "ab").write(said)
    if not pressed and os.path.exists(out + ".return"):
        pressed = True
        os.write(fd, b"\n")
code = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
open(out + ".part", "w").write(str(code))
os.rename(out + ".part", out + ".code")
"""


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"resume-{CASE}", STEP, what, bool(good), detail)


class Window:
    def __init__(self, file):
        self.out = f"{L}/{uuid.uuid4()}.window"
        # What the person's own shell has, some of it left from elsewhere.
        env = {"HOME": H, "PATH": "/usr/bin:/bin", "TERM": "xterm", "PWD": "/", "MINE": "kept", "CLAUDE_CODE_SESSION_ID": "stale",
               "CLAUDE_CONFIG_DIR": "/stale", "CODEX_THREAD_ID": "stale", "XDG_DATA_HOME": "/stale"}
        A.apart([sys.executable, "-c", TERMINAL, file, self.out, json.dumps(env)])

    def says(self, words):
        return until(lambda: words in self.text() and self.text())

    def text(self):
        return P.ANSI.sub("", open(self.out).read()) if os.path.exists(self.out) else ""

    def ended(self, secs=0):
        until(lambda: os.path.exists(self.out + ".code"), secs)
        return int(open(self.out + ".code").read()) if os.path.exists(self.out + ".code") else None

    def press_return(self):
        open(self.out + ".return", "w").close()
        return self.ended(5)


def can(*sessions):
    """Why each can't go on; None for those that can."""
    r = A.desktop(op="can_resume", sessions=[{"tool": t, "session_id": i} for t, i in sessions])
    assert r["ok"] and [(c["tool"], c["session_id"]) for c in r["body"]] == list(sessions), r
    return [(c.get("no") or {}).get("reason") for c in r["body"]]


def click(tool, id):
    """The new window's file, or why there is none."""
    before = files()
    r = A.desktop(op="resume", tool=tool, session_id=id)
    new = [f for f in files() if f not in before]
    return new[0] if r["ok"] and len(new) == 1 else (r.get("problem") or {}).get("reason") or (r, new)


def files():
    return glob.glob(f"{HOME}/state/resume/*")


def kept(text):
    """A window's file, which is gone from where it was."""
    file = f"{L}/{uuid.uuid4()}.command"
    open(file, "w").write(text)
    os.chmod(file, 0o700)
    return file


def ran():
    return [json.loads(l) for l in S.lines("ran")]


def ran_with(id, secs=8):
    return until(lambda: next((r for r in ran() if any(id.startswith(a) or a == id for a in r["args"][1:])), None), secs)


def work(name=WORK):
    os.makedirs(f"{H}/{name}", exist_ok=True)
    return os.path.realpath(f"{H}/{name}")


# ---- closed sessions, as their tools have them ----


def claude(folder, mode="plan"):
    """In the default directory; Imbo has never seen it."""
    id = str(uuid.uuid4())
    os.makedirs(f"{H}/.claude/projects/x", exist_ok=True)
    said = [{"type": "summary"}, {"type": "user", "cwd": folder, "permissionMode": mode}]
    open(f"{H}/.claude/projects/x/{id}.jsonl", "w").write("".join(json.dumps(l, ensure_ascii=False) + "\n" for l in said))
    return CLAUDE, id


def codex(folder):
    now = int(time.time() * 1000)
    id = str(uuid.UUID(int=now << 80 | 7 << 76 | uuid.uuid4().int & (1 << 76) - 1 & ~(3 << 62) | 2 << 62))
    day = f"{HOME}/codex-none/sessions/{datetime.date.today():%Y/%m/%d}"
    os.makedirs(day, exist_ok=True)
    meta = {"type": "session_meta", "payload": {"id": id, "cwd": folder}}
    open(f"{day}/rollout-x-{id}.jsonl", "w").write(json.dumps(meta, ensure_ascii=False) + "\n")
    return CODEX, id


def opencode(folder):
    id = f"ses_{uuid.uuid4().hex[:20]}"
    with sqlite3.connect(os.environ["OPENCODE_DB"]) as db:
        db.execute("CREATE TABLE IF NOT EXISTS session_v2 (id TEXT, parent_id TEXT, directory TEXT, time_updated INTEGER)")
        db.execute("INSERT INTO session_v2 VALUES (?, NULL, ?, 1)", (id, folder))
    return OPENCODE, id


def agy(folder):
    id = str(uuid.uuid4())
    with sqlite3.connect(os.environ["ANTIGRAVITY_APP_DATA_DIR"] + "/conversation_summaries.db") as db:
        db.execute("CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT, workspace_uris TEXT)")
        db.execute("INSERT INTO conversation_summaries VALUES (?, ?)", (id, json.dumps([f"file://{folder}"])))
    return AGY, id


def seen(app, folder=WORK):
    """One of Claude Code's the phone knows, closed again."""
    x = A.Session("支付重构")
    x.opened = work(folder)
    x.wrote(type="user", permissionMode="acceptEdits")
    a = until(lambda: next((a for a in S.agents(app) if a["session_id"] == x.id), None))
    x.tool.kill()
    x.tool.wait()
    until(lambda: not S.agent(app, a["id"])["online"], 15)
    return (CLAUDE, x.id), a["id"], x


def write(app, agent, words="在吗"):
    s, b, _ = S.call("POST", f"/v1/agents/{agent}/messages", {"body": words, "client_msg_id": str(uuid.uuid4())}, bearer=app)
    assert s == 201, (s, b)


def wake(app, agent):
    return S.agent(app, agent).get("wake") or {}


# ---- cases ----


def case_tools(app):
    """Each tool's own way, in the folder and with the settings it had."""
    folder = work()
    plain, back = claude(folder), claude(folder)
    json.dump([{"id": "ab12cd34", "sessionId": back[1]}], open(f"{H}/agents.json", "w"))
    four = [plain, codex(folder), opencode(folder), agy(folder)]
    gone = [make(f"{H}/deleted") for make in (claude, codex, opencode, agy)]
    ok("四个工具关着的会话都能接着用", can(*four, back) == [None] * 5, can(*four, back))
    ok("文件夹没了的都不能", can(*gone) == ["folder"] * 4, can(*gone))
    none = [(t, str(uuid.uuid4())) for t in (CLAUDE, CODEX, OPENCODE, AGY)]
    ok("这台电脑上没有记录的都不能", can(*none) == ["record"] * 4, can(*none))
    ok("别的工具、不认识的工具不能", can(("grok", "x"), ("nobody", "x")) == ["tool"] * 2, can(("grok", "x"), ("nobody", "x")))

    windows = {s: click(*s) for s in [*four, back]}
    texts = {s: open(f).read() for s, f in windows.items()}
    ok("点一下就写好一个只有自己能动的文件", all(os.stat(f).st_mode & 0o777 == 0o700 for f in windows.values()), list(windows.values()))
    ok("文件里只有票，没有会话、没有命令", all(id not in t and len(t.splitlines()) == 3 and t.splitlines()[2].startswith("exec ")
                                    and " resume " in t for (_, id), t in texts.items()), texts[plain].splitlines())
    ok("再点一次，不开第二个窗口", [click(*s) for s in windows] == ["opening"] * 5 and len(files()) == 5, len(files()))
    ok("这时候也显示正在开", can(*windows) == ["opening"] * 5, can(*windows))

    shown = [Window(f) for f in windows.values()]
    at = {s: ran_with(s[1]) if s != back else ran_with("ab12cd34") for s in windows}
    ok("五个窗口都跑起来了", all(at.values()), [w.text() for w in shown])
    ok("都在原来的文件夹里，也都在终端里", all(r["cwd"] == r["env"]["PWD"] == folder and r["tty"] for r in at.values()), [r["cwd"] for r in at.values()])
    args = [at[s]["args"] for s in windows]
    ok("命令是各自的", args == [["--resume", plain[1], "--permission-mode", "plan"], ["resume", four[1][1]], ["--session", four[2][1]],
                          ["-r", four[3][1]], ["attach", "ab12cd34"]], args)
    env = [at[s]["env"] for s in windows]
    ok("各自的目录带上了，终端里留着的别的会话的去掉了", env[0].keys() == env[4].keys() == {"PWD", "MINE", "XDG_DATA_HOME"}
       and env[1].get("CODEX_HOME") == os.path.realpath(f"{HOME}/codex-none") and "CODEX_THREAD_ID" not in env[1]
       and env[2].get("OPENCODE_DB") == os.environ["OPENCODE_DB"] and "XDG_DATA_HOME" not in env[2], env)
    ok("人自己的环境变量还在", all(e["MINE"] == "kept" for e in env), "")
    ok("文件跑起来就没了", files() == [], files())
    ok("Claude Code 上线以后，显示已经开着", until(lambda: can(plain, back) == ["online"] * 2), can(plain, back))
    ok("还没上线的，窗口开着就一直占着", can(*four[1:]) == ["opening"] * 3, can(*four[1:]))
    for s in windows:
        os.kill(at[s]["pid"], signal.SIGTERM)
    ok("工具退出以后，又都能接着用", until(lambda: can(*windows) == [None] * 5, 15), can(*windows))


def case_between(app):
    """Someone else gets there first, or tries to."""
    json.dump([], open(f"{H}/agents.json", "w"))
    held, agent, x = seen(app)
    file = click(*held)
    write(app, agent)
    ok("窗口正在开，手机发消息不去叫醒它，说了原因", until(lambda: wake(app, agent).get("state") == "failed")
       and wake(app, agent)["detail"] == "It's being opened in a terminal window.", wake(app, agent))
    ok("后台没有跟着开一个", not ran_with(held[1], 1), ran_with(held[1], 0))
    w = Window(file)
    r = ran_with(held[1])
    ok("窗口照样接上，用的是它登记过的目录和权限", r and r["args"] == ["--resume", held[1], "--permission-mode", "acceptEdits"]
       and r["env"].get("CLAUDE_CONFIG_DIR") == x.config and r["cwd"] == work(), r)
    ok("上线以后手机上看得到", until(lambda: S.agent(app, agent)["online"], 15), S.agent(app, agent).get("wake"))
    os.kill(r["pid"], signal.SIGTERM)
    ok("窗口里的工具一退出，窗口也完了", w.ended(5) == -signal.SIGTERM, w.ended())

    # Opened before the window came with its ticket, in each way.
    (one, _, x1), (two, _, x2), three = seen(app), seen(app), claude(work("deleted soon"))
    windows = [click(*s) for s in (one, two, three)]
    again = open(windows[0]).read()
    x1.tool = subprocess.Popen(["sleep", "600"])
    x2.tool = subprocess.Popen(["sleep", "600"])
    A.KIDS.extend([x1.tool, x2.tool])
    x1.registers()
    x2.state("idle")
    os.rmdir(work("deleted soon"))
    shown = [Window(f) for f in windows]
    why = ["It's open already.", "It's open in a window that isn't connected to Imbo.", "is gone."]
    ok("领票之前在别处接上了，或者文件夹没了：窗口里说明原因", all(w.says(y) for w, y in zip(shown, why)), [w.text() for w in shown])
    ok("一个都没跑", not any(ran_with(s[1], 0) for s in (one, two, three)), "")
    time.sleep(1)
    ok("窗口停着等人看，按回车才关", [w.ended() for w in shown] == [None] * 3 and [w.press_return() for w in shown] == [1] * 3, [w.ended() for w in shown])
    ok("事先问，也是同样的原因", can(one, two, three) == ["online", "window", "folder"], can(one, two, three))
    ok("点了也一样，不开窗口", [click(*s) for s in (one, two, three)] == ["online", "window", "folder"] and files() == [], files())
    w = Window(kept(again))
    ok("用过的票再来一次，不行", w.says("came too late, or a second time") and w.press_return() == 1, w.text())

    open(f"{H}/slow", "w").close()
    slow, agent, _ = seen(app)
    write(app, agent)
    until(lambda: ran_with(slow[1]))
    ok("手机正在叫醒它，点了不开窗口", (can(slow), click(*slow)) == (["waking"], "waking") and files() == [], (can(slow), files()))
    os.remove(f"{H}/slow")
    ok("叫醒了就是开着", until(lambda: can(slow) == ["online"], 15) and ran_with(slow[1])["args"][0] == "--bg", ran_with(slow[1]))


def case_rules(app):
    """Who may, how fast it answers, and a daemon that starts again."""
    folder = work()
    s = claude(folder)
    key = {"tool": s[0], "session_id": s[1]}
    asks = [dict(op="can_resume", sessions=[key]), dict(op="resume", **key), dict(op="take_resume", ticket=str(uuid.uuid4()), pid=1)]
    r = [A.inside(**a) for a in asks]
    ok("工具会话替不了", [(x["ok"], (x.get("problem") or {}).get("status")) for x in r] == [(False, 403)] * 3 and files() == [],
       [(x.get("problem") or {}).get("detail") for x in r])

    for i in range(100):
        os.makedirs(f"{H}/.claude/projects/p{i}", exist_ok=True)
    make = (claude, codex, opencode, agy)
    many = [make[i % 4](folder) for i in range(280)] + [(CLAUDE, str(uuid.uuid4())) for _ in range(20)]
    start = time.time()
    r = can(*many)
    took = time.time() - start
    ok("一次问 300 个会话，一秒以内", r == [None] * 280 + ["record"] * 20 and took < 1, f"{took * 1000:.0f} ms")

    file = click(*s)
    text = open(file).read()
    S.restart()
    ok("后台程序重启以后，没跑的窗口文件收掉了", files() == [], files())
    w = Window(kept(text))
    ok("那扇窗口来晚了，说清楚再停住", w.says("came too late") and w.ended() is None and w.press_return() == 1, w.text())
    ok("会话没被占着，再点就能开", can(s) == [None] and os.path.exists(click(*s)), can(s))


def case_wait(app):
    """Nobody comes with the ticket: the window holds its session for two
    minutes, and the owner's answer to the job in it goes in after that."""
    open(f"{H}/bin/claude", "w").write(WORKER)
    shop, token = os.path.realpath(f"{H}/code/shop"), P.computer_token(HOME)
    _, b, _ = J.req("POST", "/v1/programs", token, {"name": "Monitor", "tool": CLAUDE, "folder": shop})
    json.dump({b["program"]["id"]: {"name": "Monitor", "tool": CLAUDE, "path": shop, "config": f"{H}/.claude"}}, open(f"{HOME}/programs.json", "w"))
    key = b["key"]
    id = J.start(key, "Write the report.")[1]["job"]["id"]
    held = until(lambda: os.path.exists(f"{HOME}/state/jobs/{id}.json") and json.load(open(f"{HOME}/state/jobs/{id}.json")), 20)
    job = (CLAUDE, held["session"])
    actor = ":".join(job)
    asks = {"action": "ask", "about": "send_out", "content": {"question": "Send it?"}}
    until(lambda: J.req("POST", f"/v1/jobs/{id}/report", token, asks, actor)[0] == 200)
    os.makedirs(f"{H}/.claude/projects/x", exist_ok=True)
    open(f"{H}/.claude/projects/x/{job[1]}.jsonl", "w").write(json.dumps({"type": "user", "cwd": shop}) + "\n")
    end = lambda: subprocess.run([f"{H}/bin/claude", "stop", job[1][:8]], env={**os.environ, "HOME": H})
    end()
    other = codex(work())
    ok("活停下来问本人，它的会话关掉以后能接着用", J.job(key, id)["state"] == "waiting" and until(lambda: can(job, other) == [None] * 2, 15),
       (J.job(key, id)["state"], can(job, other)))

    windows = [click(*s) for s in (job, other)]
    since, text = time.time(), open(windows[1]).read()
    s = J.req("POST", f"/v1/programs/jobs/{id}/answer", app, {"n": 1, "allow": True, "content": {}})[0]
    time.sleep(110 - (time.time() - since))
    ok("两扇窗口都没人来，本人的回答到了：快两分钟时会话还占着，回答没送，后台也没开它",
       s == 200 and can(job, other) == ["opening"] * 2 and sorted(files()) == sorted(windows) and S.heard(job[1])[1:] == [] and not S.lines("opened")[1:],
       (s, can(job, other), len(S.heard(job[1])), S.lines("opened")))
    until(lambda: can(other) == [None], 30)
    took = time.time() - since
    ok("满两分钟就放开，窗口文件收掉了", can(other) == [None] and files() == [] and 119 < took < 125, f"{took:.1f} 秒")
    said = until(lambda: S.heard(job[1])[1:], 20) or []
    ok("放开以后后台开了它一次，回答送进去一次", len(said) == 1 and "The owner answered question 1 of your job: yes." in said[0]
       and [json.loads(l)[:3] for l in S.lines("opened")[1:]] == [["--bg", "--resume", job[1]]] and J.job(key, id)["state"] == "working",
       (said, S.lines("opened"), J.job(key, id)["state"]))
    w = Window(kept(text))
    ok("窗口这时才来，说来晚了，会话照样能再接", w.says("came too late") and w.press_return() == 1 and can(other) == [None], w.text())
    J.req("POST", f"/v1/jobs/{id}/report", token, {"action": "done", "content": {"result": "sent"}}, actor)
    end()


def main():
    global CASE, STEP
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for k in ("XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME"):
        os.environ.pop(k, None)
    os.environ.update(IMBO_FAULT_INJECT="no-window", OPENCODE_DB=f"{H}/my db/opencode.db", ANTIGRAVITY_APP_DATA_DIR=f"{H}/agy")
    try:
        app = S.begin(claude=TOOL, codex=TOOL, opencode2=TOOL, agy=TOOL)
        for d in ("my db", "agy"):
            os.makedirs(f"{H}/{d}")
        for name in want or cases:
            CASE, STEP = name, 0
            OUT.clear()
            try:
                cases[name](app)
            except Exception as e:  # noqa: BLE001 - the next case still runs
                line = e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0
                ok("没跑完", False, f"{type(e).__name__}: {e} @ line {line}")
            if os.path.isdir(where):
                head = os.environ.get("RUN_HEADER")
                open(os.path.join(where, f"{run}-resume-{name}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    finally:
        for p in A.KIDS:
            if p.poll() is None:
                p.kill()
        for pid in [r["pid"] for r in ran()] + [int(p) for p in S.lines("online")]:
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
