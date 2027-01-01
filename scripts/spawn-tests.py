#!/usr/bin/env python3
"""FLOW-FOLDERS, FLOW-SPAWN and FLOW-END against the local server: the owner
looks through a computer's folders, opens a session there, allows a folder
nobody used at the computer, and ends sessions.

    . crates/scripts/local-env.sh
    python3 crates/scripts/spawn-tests.py <RUN-ID> [case ...]

The daemon is the real one, with a home folder of its own and no Herdr Core
to be found, so nothing opens in this computer's terminals. Claude Code is
played by a program of that name: it refuses folders it doesn't trust, runs
sessions in the background, takes messages through their socket and stops
them. Codex's side is in codex-wake-tests.py. Each case starts its own server
and seed and writes its lines to docs/test-runs/<run>-spawn-<case>.txt; exits
1 when any step failed. About four minutes in all; three cases run only when
named, as they wait for real: `limit` ten minutes, `nudge` six, `hour` an hour.
"""

import glob
import hashlib
import http.client
import importlib.util
import json
import os
import re
import signal
import subprocess
import sys
import threading
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name.split("-")[0], os.path.join(HERE, name))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


A, J = load("ask-tests.py"), load("job-tests.py")
P, L, OUT, HOME, until = A.P, A.L, A.OUT, A.HOME, A.until
H = f"{L}/h"
CASE, STEP = "", 0
LONG = ("limit", "nudge", "hour")

CLAUDE = r'''#!/usr/bin/env python3
import glob, json, os, signal, socket, subprocess, sys, threading, time, uuid
home, args, cwd = os.environ["HOME"], sys.argv[1:], os.path.realpath(os.getcwd())
sessions = f"{home}/.claude/sessions"
MODELS = [{"value": value, "resolvedModel": id, "displayName": name, "description": about, "supportedEffortLevels": efforts} for value, id, name, about, efforts in (
    ("default", "claude-opus-5-6", "Default", "Opus 5.6", ["low", "medium", "high", "xhigh", "max"]),
    ("opus", "claude-opus-5-6", "Opus", "Opus 5.6", ["low", "medium", "high", "xhigh", "max"]),
    ("fable", "claude-fable-5-2", "Fable", "Fable 5.2 · Draws from usage credits", ["low", "medium", "high", "xhigh", "max"]),
    ("sonnet", "claude-sonnet-5-6", "Sonnet", "Sonnet 5.6", ["low", "medium", "high"]),
    ("haiku", "claude-haiku-4-5-20251001", "Haiku", "Haiku 4.5", []))]


def tell(**req):
    s = socket.socket(socket.AF_UNIX)
    s.connect(os.environ["IMBO_HOME"] + "/daemon.sock")
    s.sendall(json.dumps(req).encode() + b"\n")
    return s.makefile().readline()


if "-p" in args:
    if os.path.exists(f"{home}/mute"):
        time.sleep(60)
    q = json.loads(sys.stdin.readline())
    models = MODELS if q["request"]["subtype"] == "list_models" else None
    print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": q["request_id"], "response": {"models": models}}}))
elif args[0] == "--bg":
    known = json.load(open(f"{home}/.claude.json"))["projects"]
    if not any(v.get("hasTrustDialogAccepted") and (cwd + "/").startswith(f + "/") for f, v in known.items()):
        sys.exit("Workspace not trusted. Run claude there first.")
    if os.path.exists("broken") or os.path.exists(f"{home}/broken"):
        sys.exit("No room for another session.")
    id = str(uuid.uuid4())
    if not os.path.exists("silent"):
        there = len(glob.glob(f"{sessions}/*.json"))
        subprocess.Popen([sys.executable, __file__, "--session", id, *args[1:]], start_new_session=True,
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        while os.path.exists("late") and len(glob.glob(f"{sessions}/*.json")) == there:
            time.sleep(0.05)
    if os.path.exists("late"):  # up for a while before it says which one it is
        time.sleep(3)
    print(f"backgrounded · {id[:8]}")
elif args[0] in ("--session", "--session-id"):
    # The first in the background, the second in a terminal.
    if os.path.exists("asks"):
        time.sleep(600)
    if os.path.exists("broken"):
        sys.exit(1)
    if os.path.exists("slow"):  # the first to come
        os.remove("slow")
        time.sleep(4)
    id, me = args[1], os.getpid()
    file, path = f"{sessions}/{me}.json", f"{home}/{me}.sock"
    os.makedirs(sessions, exist_ok=True)
    json.dump({"pid": me, "sessionId": id, "name": id[:8] if os.path.exists("unnamed") else os.path.basename(cwd),
               **({} if os.path.exists("quiet") else {"status": "idle", "statusUpdatedAt": int(time.time() * 1000)}),
               **({"jobId": id[:8]} if args[0] == "--session" else {})}, open(file, "w"))

    def leave(*_):
        os.remove(file)
        os._exit(0)
    signal.signal(signal.SIGTERM, leave)
    s = socket.socket(socket.AF_UNIX)
    s.bind(path)
    s.listen()

    def hear():
        while True:
            for line in s.accept()[0].makefile():
                v = json.loads(line)
                if v["type"] == "user":
                    open(f"{home}/heard", "a").write(json.dumps({"id": id, "text": v["message"]["content"]}) + "\n")
    threading.Thread(target=hear, daemon=True).start()
    with_what = dict(zip(args[2::2], args[3::2]))
    on = {"model": with_what.get("--model", "claude-opus-5-6"), "effort": with_what.get("--effort", "high")}

    def attend():
        """Imbo's plugin in the window, with its helper."""
        s = socket.socket(socket.AF_UNIX)
        s.connect(os.environ["IMBO_HOME"] + "/daemon.sock")
        s.sendall(json.dumps({"op": "attend", "tool": "claude-code", "pid": me}).encode() + b"\n")
        for q in map(json.loads, s.makefile()):
            if q["op"] == "leave":
                return
            if q["op"] == "list":
                says = {"offers": MODELS}
            else:
                on.update({k: q[k] for k in on if q.get(k)})
                m = next(m for m in MODELS if on["model"] in (m["value"], m["resolvedModel"]))
                on["model"] = m["resolvedModel"]
                says = on if m["supportedEffortLevels"] else {"model": on["model"]}
            s.sendall(json.dumps({"id": q["id"], **says}).encode() + b"\n")

    def attends():
        while True:
            try:
                attend()
            except OSError:
                pass
            time.sleep(1)
    threading.Thread(target=attends, daemon=True).start()
    while True:
        tell(op="register", tool="claude-code", session_id=id, pid=me, config_dir=None, messaging_socket=path, messaging_token="t")
        time.sleep(15)
elif args[0] == "stop":
    if os.path.exists(f"{home}/stuck"):
        time.sleep(60)
    for f in glob.glob(f"{sessions}/*.json"):
        v = json.load(open(f))
        if v["sessionId"].startswith(args[1]):
            open(f"{home}/stopped", "a").write(v["sessionId"] + "\n")
            os.kill(v["pid"], signal.SIGTERM)
            sys.exit()
    sys.exit("No such session.")
'''

# A tool that takes 13 seconds to tidy up when told to close.
LINGERS = """import os, signal, time
signal.signal(signal.SIGTERM, lambda *_: (time.sleep(13), os._exit(0)))
print("up", flush=True)
time.sleep(600)"""

# Herdr Core: terminals are processes, each with a file about it.
HC = r'''#!/usr/bin/env python3
import json, os, signal, subprocess, sys
at = os.environ["HOME"] + "/terminals"
os.makedirs(at, exist_ok=True)
q = json.loads(sys.stdin.readline())
p, r = q["params"], {}
if q["method"] == "terminal.run":
    r["address"] = f"t{len(os.listdir(at)) + 1}"
    t = subprocess.Popen(p["argv"], cwd=p["cwd"], start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    json.dump({**p, "pid": t.pid}, open(f"{at}/{r['address']}", "w"))
else:
    t = json.load(open(f"{at}/{p['terminal']}"))
    if q["method"] == "terminal.kill":
        json.dump({**t, "killed": True}, open(f"{at}/{p['terminal']}", "w"))
        try:
            os.kill(t["pid"], signal.SIGTERM)
        except ProcessLookupError:
            pass
    elif q["method"] == "terminal.read":
        r["text"] = "╭────╮\n  Do you trust this folder?  \n\n 1. Yes\n"
    else:
        there = subprocess.run(["kill", "-0", str(t["pid"])], capture_output=True).returncode == 0
        r = {"state": "running" if there else "finished", "status": {"state": "blocked" if os.path.exists(t["cwd"] + "/asks") else "idle"}}
print(json.dumps({"id": q["id"], "result": r}), flush=True)
'''


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"spawn-{CASE}", STEP, what, bool(good), detail)


# ---- the computer ----


def folder(path):
    os.makedirs(f"{H}/{path}")
    return f"{H}/{path}"


def begin(on=True, **programs):
    """alice's computer, with these folders; two of them were used before."""
    P.up("alice:bob,alice:carol", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_PUSH_LOG_ONLY="1")
    folder("bin")
    for name, text in {"claude": CLAUDE, **programs}.items():
        open(f"{H}/bin/{name}", "w").write(text)
        os.chmod(f"{H}/bin/{name}", 0o755)
    for f in ("code/shop/src/needle-src", "code/shop/node_modules/needle-mod", "code/blog", "code/new/inner", "code/a/b/Needle-Deep",
              "Library/needle-lib", ".cache/needle-dot", "Paint.app/needle-app", "Documents/needle-doc", "Downloads", "Imbo-notes"):
        folder(f)
    os.makedirs(f"{L}/away/needle-away")
    os.symlink(f"{L}/away", f"{H}/code/away")
    open(f"{H}/code/notes.txt", "w").write("x")
    trusted = {f"{os.path.realpath(H)}/code/{f}": {"hasTrustDialogAccepted": True, "kept": 1} for f in ("shop", "blog")}
    json.dump({"numStartups": 7, "projects": trusted}, open(f"{H}/.claude.json", "w"))
    # Only connected ones can be opened.
    open(f"{HOME}/state/tools", "w").write("claude-code\n" + "codex\n" * ("codex" in programs))
    restart()
    app = P.app_token("alice@imbo.test")
    if on:
        switch(True, app)
    return app


def restart(sig=signal.SIGTERM):
    """alice's daemon again, living in H."""
    pid = int(open(f"{HOME}/daemon.pid").read())
    before = connects()
    os.kill(pid, sig)
    until(lambda: subprocess.run(["kill", "-0", str(pid)], capture_output=True).returncode, 10)
    path = ":".join([f"{H}/bin", *(d for d in os.environ["PATH"].split(":") if not os.path.exists(f"{d}/hc"))])
    subprocess.run(["sh", P.ENV, "daemon", "alice"], env={**os.environ, "HOME": H, "PATH": path}, check=True)
    until(lambda: connects() > before, 15)


def connects():
    return open(f"{HOME}/daemon.log").read().count("connected sessions=")


class Silent(J.Computer):
    """Takes the computer's place without a word."""

    def send(self, f):
        pass


def cut():
    """Its connection is taken by another for a moment: it waits 30 s, then
    connects again."""
    before = connects()
    Silent("alice").leave()
    until(lambda: connects() > before, 45)


def switch(on, app=None):
    r = A.desktop(op="allow_phone", on=on)
    assert r["ok"], r
    if app:
        until(lambda: bool(computer(app).get("spawn")) == on, 15)


def cli(*args, command="spawn", cwd=None):
    """`imbo spawn` in a terminal of alice's own, whatever runs this script."""
    out = f"{L}/{uuid.uuid4()}.txt"
    line = 'cd "$1"; shift; "$@" > "$0.part" 2>&1; echo $? >> "$0.part"; mv "$0.part" "$0"'
    A.apart(["/bin/sh", "-c", line, out, cwd or os.getcwd(), "/usr/bin/env", f"HOME={H}", f"IMBO_HOME={HOME}", f"PATH={H}/bin:{os.environ['PATH']}", P.IMBO, command, *args])
    until(lambda: os.path.exists(out))
    text, code = P.ANSI.sub("", open(out).read()).strip().rsplit("\n", 1)
    return int(code), text


def status():
    return A.local(op="status")["body"]


def waiting():
    """The folder someone here has to allow."""
    return until(lambda: next(iter(status()["folder_asks"]), None))


def lines(name):
    return open(f"{H}/{name}").read().splitlines() if os.path.exists(f"{H}/{name}") else []


def heard(id):
    return [v["text"] for v in map(json.loads, lines("heard")) if v["id"] == id]


# ---- its owner, elsewhere ----


def call(method, path, body=None, bearer=None):
    """As the clients of 2.0 do."""
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
    c.request(method, path, json.dumps(body) if body is not None else None,
              {"content-type": "application/json", "imbo-api": "2", **({"authorization": f"Bearer {bearer}"} if bearer else {})})
    r = c.getresponse()
    raw = r.read()
    return r.status, (json.loads(raw) if raw else None), None


def computer(token, most=15):
    """The one that is there."""
    return until(lambda: next((d for d in call("GET", "/v1/devices", bearer=token)[1]["devices"] if d["online"]), None), most)


def look(token, device=None, **what):
    s, b, _ = call("POST", f"/v1/devices/{device or computer(token)['id']}/folders", what, bearer=token)
    return (s, b) if s != 200 else (s, b["folders"], b)


def names(token, **what):
    r = look(token, **what)
    assert r[0] == 200, r
    return [f["path"] for f in r[1]]


def opens(token, words="hello", device=None, tool="claude-code", **more):
    device = device or computer(token)["id"]
    s, b, _ = call("POST", f"/v1/devices/{device}/sessions",
                     {"tool": tool, "body": words, "client_msg_id": str(uuid.uuid4()), **more}, bearer=token)
    return s, (b.get("spawn") or b)


def upload(token):
    data = b"\x00\x01hello"
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=10)
    c.request("POST", "/v1/files", data, {"authorization": f"Bearer {token}", "content-type": "application/octet-stream",
                                          "imbo-file-name": "a.bin", "imbo-file-sha256": hashlib.sha256(data).hexdigest()})
    f = json.loads(c.getresponse().read())
    return f.get("file", f)["id"]


def spawn(token, id):
    s, b, _ = call("GET", f"/v1/spawns/{id}", bearer=token)
    return b["spawn"] if s == 200 else {"state": s}


def done(token, id, secs=15):
    return until(lambda: (v := spawn(token, id))["state"] not in ("starting", "asking") and v, secs) or spawn(token, id)


def how(v):
    return v["state"], v.get("reason")


def agents(token):
    return call("GET", "/v1/agents", bearer=token)[1]["agents"]


def agent(token, id):
    return next((a for a in agents(token) if a["id"] == id), None) or {}


def said(token, id):
    s, b, _ = call("GET", f"/v1/agents/{id}/messages", bearer=token)
    return b["messages"] if s == 200 else (s, b)


def end(token, id):
    s, b, _ = call("POST", f"/v1/agents/{id}/end", {}, bearer=token)
    return s, b


# ---- cases ----


def case_folders():
    """Which folders there are, and who gets to know."""
    app = begin(on=False)
    s, b = look(app)
    ok("开关关着，手机上看不到文件夹", s == 403 and computer(app).get("spawn", []) == [], (s, b))
    s, b = opens(app, folder="~/code/shop")
    ok("开关关着，也开不了会话", s == 403, (s, b))
    ok("这台电脑上自己看得到", [f["name"] for f in A.desktop(op="folders", path="~/code")["body"]["folders"]] == ["a", "blog", "new", "shop"], "")
    ok("工具会话里打不开开关", (r := A.inside(op="allow_phone", on=True))["ok"] is False and not status()["phone"], r)
    switch(True, app)
    d = computer(app)
    ok("打开以后，设备那一条里有能开的工具，没有文件夹", d["spawn"][0] == {"tool": "claude-code", "name": "Claude Code", "models": True, "bypass": True}, d["spawn"])

    s, f, b = look(app)
    ok("先列个人文件夹：没有隐藏的、资源库和应用程序包", s == 200 and b["at"] == "~"
       and [x["path"] for x in f] == ["~/bin", "~/code", "~/Documents", "~/Downloads", "~/Imbo-notes"], [x["path"] for x in f])
    # Only macOS asks before someone looks into these two; elsewhere they are folders like others.
    asks = sys.platform == "darwin"
    ok("文稿、下载没点开之前，只当它里面有东西", [x["has_more"] for x in f] == [False, True, True, asks, False], [x["has_more"] for x in f])
    s, f, b = look(app, path="~/code")
    by = {x["name"]: x for x in f}
    ok("下一层：用过的标着用过，没有文件，也没有指到外面的链接", list(by) == ["a", "blog", "new", "shop"]
       and [x["used"] for x in f] == [False, True, False, True], [(x["name"], x["used"]) for x in f])
    ok("还有没有下一层", [x["has_more"] for x in f] == [True, False, True, True], [x["has_more"] for x in f])
    ok("用过的文件夹里面的也算用过", all(x["used"] for x in look(app, path="~/code/shop")[1]), "")

    got = names(app, find="")
    ok("不写字的搜索就是用过的", sorted(got) == ["~/code/blog", "~/code/shop"], got)
    got = names(app, find="needle")
    ok("按名字搜：不分大小写，不进依赖目录、资源库、隐藏的和文稿", sorted(got) == ([] if asks else ["~/Documents/needle-doc"]) + ["~/code/a/b/Needle-Deep", "~/code/shop/src/needle-src"], got)
    look(app, path="~/Documents")
    got = names(app, find="needle")
    ok("文稿点开过一次，之后也搜得到", "~/Documents/needle-doc" in got, got)
    ok("搜不到就是空的", names(app, find="没有这个") == [], "")

    for path, what in (("~/code/none", "没有的文件夹"), (f"{L}/away", "个人文件夹外面的"), ("~/code/away", "指到外面的链接"),
                       ("~/code/../../..", "往上翻出去的"), ("/etc", "系统的"),
                       ("~/.cache", "隐藏的"), ("~/.cache/needle-dot", "隐藏的里面"), ("~/Library/needle-lib", "资源库里面")):
        s, b = look(app, path=path)[:2]
        ok(f"{what}看不到", s == 404 and b.get("reason") == "missing", (s, b))
    os.chmod(f"{H}/code/new", 0)
    s, b = look(app, path="~/code/new")[:2]
    os.chmod(f"{H}/code/new", 0o755)
    ok("系统不让看的，说明原因", s == 503 and b.get("reason") == "permission", (s, b))

    bob = P.app_token("bob@imbo.test")
    ok("联系人看不到", look(bob, d["id"])[0] == 404 and opens(bob, device=d["id"])[0] == 404, look(bob, d["id"]))
    mine = P.computer_token(HOME)
    s, b = look(mine, d["id"])
    ok("工具会话和终端用的那个登录看不到，也开不了", s == 403 and opens(mine, device=d["id"])[0] == 403, (s, b))
    log = open(P.LOG).read()
    ok("服务器的日志里没有路径", "code/shop" not in log and "needle" not in log, [l for l in log.splitlines() if "needle" in l][:2])


def case_open():
    """A session opens in a folder used before, or in a new empty one."""
    app = begin()
    key = str(uuid.uuid4())
    s, v = opens(app, "第一句", folder="~/code/shop", client_msg_id=key)
    ok("马上有编号，正在打开", s == 202 and v["state"] == "starting", (s, v))
    ok("同一个请求再发一次，还是那一个", opens(app, "第一句", folder="~/code/shop", client_msg_id=key)[1]["id"] == v["id"], "")
    r = done(app, v["id"])
    a = agent(app, v["id"])
    ok("开好了，会话的编号就是开始给的那个", r["state"] == "started" and a.get("online"), (r, a))
    ok("项目是那个文件夹", (a.get("project") or {}).get("name") == "shop", a.get("project"))
    ok("第一句话是我发的，只有一条", [(m["id"], m["body"]) for m in said(app, v["id"])] == [(r["message_id"], "第一句")], said(app, v["id"]))
    ok("会话收到了这句话", until(lambda: any("第一句" in t for t in heard(a["session_id"]))) and len(heard(a["session_id"])) == 1, heard(a["session_id"]))
    ok("电脑上能接着用它", r.get("attach", "").startswith("claude attach "), r)
    ok("只多了一个会话", len(agents(app)) == 1, len(agents(app)))

    s, v2 = opens(app, "按项目开", project=a["project"]["key"])
    r = done(app, v2["id"])
    ok("按项目也能开，不用知道路径", r["state"] == "started" and agent(app, v2["id"])["project"] == a["project"], r)
    s, v3 = opens(app, "里面一层", folder="~/code/shop/src")
    ok("用过的文件夹里面一层，不用再问", done(app, v3["id"])["state"] == "started", spawn(app, v3["id"]))

    s, v4 = opens(app, "随手问")
    r = done(app, v4["id"])
    made = os.listdir(f"{H}/Imbo")
    a4 = agent(app, v4["id"])
    ok("不选文件夹：在 ~/Imbo 下新建一个空的", r["state"] == "started" and len(made) == 1 and re.fullmatch(r"\d{4}-\d\d-\d\d-\d{4}", made[0]), made)
    ok("它不算项目", not a4.get("project"), a4.get("project"))
    s, v5 = opens(app, "再随手问")
    done(app, v5["id"])
    ok("同一分钟里再来一个，另建一个", len(set(os.listdir(f"{H}/Imbo"))) == 2, os.listdir(f"{H}/Imbo"))
    ok("用过的文件夹里没有这两个", sorted(names(app, find="")) == ["~/code/blog", "~/code/shop", "~/code/shop/src"], names(app, find=""))
    restart()
    until(lambda: not agent(app, v4["id"]).get("project") and agent(app, v4["id"]).get("online"), 20)
    ok("后台程序重启后还是不算项目", not agent(app, v4["id"]).get("project"), agent(app, v4["id"]))

    s, v = opens(app, "看看这个", folder="~/code/blog", files=[upload(app)])
    r = done(app, v["id"])
    ok("第一句话能带文件", r["state"] == "started" and [x["name"] for x in said(app, v["id"])[0]["files"]] == ["a.bin"], r)

    unnamed = f"{H}/code/blog/unnamed"
    open(unnamed, "w").close()
    s, v = opens(app, "登录页改一下，按钮太小", folder="~/code/blog")
    r = done(app, v["id"])
    a = agent(app, v["id"])
    ok("工具还没给它起名，先用第一句话的头一个短句", r["state"] == "started" and a["title"] == "登录页改一下", (r["state"], a.get("title")))
    for f in glob.glob(f"{H}/.claude/sessions/*.json"):
        was = json.load(open(f))
        if was["sessionId"] == a["session_id"]:
            json.dump({**was, "name": "登录页"}, open(f, "w"))
    ok("起了名就换成它的", until(lambda: agent(app, v["id"])["title"] == "登录页", 10), agent(app, v["id"]).get("title"))
    os.remove(unnamed)

    slow = f"{H}/code/shop/slow"
    open(slow, "w").close()
    one = opens(app, "先开的", folder="~/code/shop")[1]["id"]
    until(lambda: not os.path.exists(slow))
    two = opens(app, "后开的", folder="~/code/shop")[1]["id"]
    r2 = done(app, two)
    early = spawn(app, one)["state"]
    r1 = done(app, one)
    ok("同一个文件夹里同时开两个：后开的先好，两句话各进各的", early == "starting" and [how(r1), how(r2)] == [("started", None)] * 2
       and [[m["body"] for m in said(app, i)] for i in (one, two)] == [["先开的"], ["后开的"]], (early, r1, r2))


def case_model():
    """A new session on the model its owner picked (FLOW-MODEL)."""
    app = begin()
    os.makedirs(f"{H}/.claude", exist_ok=True)
    open(f"{H}/.claude/settings.json", "w").write(json.dumps({"model": "opus", "modelSettings": {"claude-sonnet-5-6": {"effortLevel": "low"}}}))
    at = f"/v1/devices/{computer(app)['id']}/models"

    def models(token=app, **what):
        s, b, _ = call("POST", at, {"tool": "claude-code", "folder": "~/code/shop", **what}, bearer=token)
        return s, b
    s, b = models()
    ok("开之前看得到有哪些模型", s == 200 and [m["name"] for m in b["models"]] == ["Opus 5.6", "Fable 5.2", "Sonnet 5.6", "Haiku 4.5"] and "now" not in b, b)
    of = {m["name"].split()[0]: m for m in b["models"]}
    ok("档位、额外付费、在电脑上设过的档位都带着", (of["Opus"].get("effort"), of["Fable"].get("note"), of["Sonnet"].get("effort"), of["Haiku"].get("efforts")) == (None, "credits", "low", None), b["models"])
    bob = P.app_token("bob@imbo.test")
    ok("联系人和电脑上的程序都要不到", (models(bob)[0], models(P.computer_token(HOME))[0]) == (404, 403), "")
    ok("没连上的工具，说没有", models(tool="codex")[0] in (400, 404, 503), models(tool="codex"))

    def opened(words, **pick):
        s, v = opens(app, words, folder="~/code/shop", **pick)
        return (s, v) if s != 202 else done(app, v["id"])

    def shows(id):
        return until(lambda: agent(app, id).get("model"), 5)
    v = opened("带着模型和档位", model=of["Sonnet"]["id"], effort="high")
    ok("两样都选：开起来就在上面", how(v) == ("started", None) and shows(v["id"]) == {"id": "claude-sonnet-5-6", "name": "Sonnet 5.6", "effort": "high"}, (v, shows(v["id"])))
    s, b, _ = call("POST", f"/v1/agents/{v['id']}/model", {"model": of["Fable"]["id"]}, bearer=app)
    ok("开好以后照样能换", s == 200 and b["done"] and b["now"] == {"id": "claude-fable-5-2", "name": "Fable 5.2", "effort": "high"}, b)
    v = opened("只选模型", model=of["Sonnet"]["id"])
    ok("只选模型：思考强度是在电脑上给它设过的", how(v) == ("started", None) and shows(v["id"]) == {"id": "claude-sonnet-5-6", "name": "Sonnet 5.6", "effort": "low"}, (v, shows(v["id"])))
    v = opened("只选不分档的", model=of["Haiku"]["id"])
    ok("只选不分档的模型：没有思考强度", how(v) == ("started", None) and shows(v["id"]) == {"id": "claude-haiku-4-5-20251001", "name": "Haiku 4.5"}, (v, shows(v["id"])))
    v = opened("都不选")
    ok("都不选：跟工具自己的设置", how(v) == ("started", None) and (shows(v["id"]) or {}).get("name") == "Opus 5.6", (v, shows(v["id"])))
    n = len(agents(app))
    for what, pick in (("没有的模型", {"model": "claude-opus-4"}), ("那个模型没有的档位", {"model": of["Sonnet"]["id"], "effort": "max"})):
        ok(f"{what}：说开不了，没有开出别的来", how(v := opened("不该开", **pick)) == ("failed", "model"), v)
    ok("会话没有多出来", len(agents(app)) == n, len(agents(app)))
    for pick in ({"model": "--yolo"}, {"effort": "high"}, {"model": "x" * 201}):
        ok(f"不成样子的不收：{str(pick)[:24]}", opens(app, folder="~/code/shop", **pick)[0] == 400, opens(app, folder="~/code/shop", **pick))

    open(f"{H}/mute", "w").close()
    restart()
    got = []
    listing = threading.Thread(target=lambda: got.append(models()))
    listing.start()
    s, v = opens(app, folder="~/code/shop", model=of["Sonnet"]["id"])
    v = done(app, v["id"], 30)
    ok("挑好以后工具不应声了：没开成，不说成没有这个模型", how(v) == ("failed", "other") and v["detail"] == "The tool didn't answer.", v)
    listing.join()
    ok("这时要清单，说的也是没应答", got[0][0] == 503 and got[0][1].get("reason") == "silent", got[0])
    ok("会话还是没有多出来", len(agents(app)) == n, len(agents(app)))
    os.remove(f"{H}/mute")


def case_bypass():
    """A new session that needn't ask first (FLOW-BYPASS)."""
    # Someone may be at this computer's keyboard, and then it isn't asked in Imbo.
    os.environ["IMBO_FAULT_INJECT"] = "nobody-here"
    app, made = begin(), A.made_here()
    its = next(t for t in computer(app)["spawn"] if t["tool"] == "claude-code")
    ok("电脑上的 Claude Code 说它能这样开", its.get("bypass") is True, its)
    s, b = opens(made, "不该开", folder="~/code/shop", bypass=True)
    ok("电脑自己的登录要不到，也没开出来", s == 403 and P.typ(b) == "/errors/owner-unconfirmed" and not agents(app), (s, b))

    def asks_in(session):
        """What the tool's hook hears when this session is about to run something."""
        out = f"{L}/{uuid.uuid4()}.out"
        pid = next(json.load(open(f))["pid"] for f in glob.glob(f"{H}/.claude/sessions/*.json") if json.load(open(f))["sessionId"] == session)
        q = json.dumps({"hook_event_name": "PermissionRequest", "session_id": session, "transcript_path": f"{H}/none.jsonl", "cwd": f"{H}/code/shop",
                        "tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
        with open(out, "w") as f:
            p = subprocess.Popen([P.IMBO, "hook", "ask"], stdin=subprocess.PIPE, stdout=f, text=True,
                                 env={**os.environ, "HOME": H, "IMBO_HOME": HOME, "CLAUDE_PID": str(pid)})
        A.KIDS.append(p)
        p.stdin.write(q)
        p.stdin.close()
        try:
            p.wait(4)
        except subprocess.TimeoutExpired:
            return "waits"
        return "allow" if '"allow"' in open(out).read() else None
    for what, more in (("勾了", {"bypass": True}), ("没勾", {})):
        s, v = opens(app, what, folder="~/code/shop", **more)
        r = done(app, v["id"])
        a = until(lambda: (a := agent(app, v["id"])) and a.get("bypass") is not None and a, 10)
        ok(f"{what}全部允许的：开好了，写着{'开' if more else '没开'}", how(r) == ("started", None) and a and a["bypass"] is bool(more), (r, a))
        got = asks_in(a["session_id"])
        ok(f"{what}的那个要跑命令：{'不问' if more else '照样问'}", got == ("allow" if more else "waits") and len(A.asks(app)) == (0 if more else 1), got)


def case_unsent():
    """The session opens, but the first message can't go in."""
    app = begin()
    f, key = upload(app), str(uuid.uuid4())
    first = {"words": "看看这个", "folder": "~/code/new", "files": [f], "client_msg_id": key}
    s, v = opens(app, **first)
    waiting()
    J.sql(f"UPDATE files SET created_at = created_at - interval '1 hour' WHERE id = '{f}'")
    A.desktop(op="answer_folder", id=v["id"], allow=True)
    r = done(app, v["id"])
    ok("带着文件等了一小时才有人点允许：文件已经清掉，没开成，写的是第一句话没送进去和为什么", how(r) == ("failed", "unsent")
       and r["detail"] == "A file was uploaded more than an hour ago and has been cleared. Upload it again." and "message_id" not in r, r)
    a = agent(app, v["id"])
    ok("会话开着，列表里看得到，里面一句话都没有", a.get("online") and said(app, v["id"]) == [] and heard(a["session_id"]) == [], (a.get("online"), said(app, v["id"])))
    ok("同一个请求再发一次，还是这一次，不多开一个", opens(app, **first)[1] == r and len(agents(app)) == 1, len(agents(app)))
    s, b, _ = call("POST", f"/v1/agents/{v['id']}/messages", {"body": "看看这个", "files": [upload(app)], "client_msg_id": key}, bearer=app)
    ok("文件重新传，这句话再发给它，就收到了", s == 201 and until(lambda: len(heard(a["session_id"])) == 1) and "看看这个" in heard(a["session_id"])[0], (s, b))


def case_limit():
    """Ten new sessions in ten minutes."""
    app = begin()
    device, got = computer(app)["id"], []
    start = time.time()
    many = [threading.Thread(target=lambda: got.append(opens(app, device=device, folder="~/code/shop"))) for _ in range(14)]
    for t in many:
        t.start()
    for t in many:
        t.join()
    ids, no = [b["id"] for s, b in got if s == 202], [b for s, b in got if s == 429]
    ok("14 个一起来，正好收 10 个", (len(ids), len(no)) == (10, 4), [s for s, _ in got])
    wait = no[0]["retry_after_s"]
    ok("别的被拒，写着 10 分钟里开得太多、多久后再试", all(P.typ(b) == "/errors/rate-limited" and 585 < b["retry_after_s"] <= 600
       and b["detail"] == "Too many new sessions in the last 10 minutes. Try again later." for b in no), no[0])
    ok("收了的都开好，没有多的", [how(done(app, i, 60)) for i in ids] == [("started", None)] * 10 and len(agents(app)) == 10, len(agents(app)))
    time.sleep(start + wait - 10 - time.time())
    s, b = opens(app, folder="~/code/shop")
    ok("差 10 秒满 10 分钟，还是不行", s == 429 and b["retry_after_s"] <= 11, (s, b))
    time.sleep(b["retry_after_s"] + 1)
    s, v = opens(app, folder="~/code/shop")
    ok("到了写着的时间就又能开", s == 202 and done(app, v["id"], 60)["state"] == "started", (s, v))


def case_nudge():
    """A session that stopped with its job open is reminded twice."""
    begin()
    key = re.search(r"imbojob_[\w-]+", cli("add", "Watch", "--tool", "claude-code", command="program", cwd=f"{H}/code/shop")[1])[0]
    id = J.start(key)[1]["job"]["id"]
    J.until(key, id, lambda j: j["state"] == "working", 60)
    file = glob.glob(f"{H}/.claude/sessions/*.json")[0]
    v = json.load(open(file))
    stopped = time.time()

    def nudged(n, secs):
        """Seconds from when it stopped to its nth reminder."""
        got = until(lambda: len(heard(v["sessionId"])) > n and time.time() - stopped, secs)
        return got and round(got), heard(v["sessionId"])[1:]
    took, got = nudged(1, 60)
    ok("会话停了没交，30 秒后催一次", took and 24 < took < 45 and "Your job is still open and your turn has ended." in got[0], (took, got))
    for state in ("busy", "idle"):
        json.dump({**v, "status": state}, open(file + ".new", "w"))
        os.rename(file + ".new", file)
        stopped = time.time()
        time.sleep(7 if state == "busy" else 0)
    took, got = nudged(2, 400)
    ok("它又做了一阵、停下来还没交，再过 5 分钟催第二次，话一样", took and 290 < took < 345 and len(got) == 2 and got[0] == got[1], (took, len(got)))
    time.sleep(60)
    ok("之后不再催，活还在做，等它自己到时限", len(nudged(2, 0)[1]) == 2 and J.job(key, id)["state"] == "working", J.job(key, id)["state"])


def case_job():
    """bob sees all of alice's sessions, but never the one of a program's job:
    not even while the tool has it up and hasn't said yet which one it is."""
    app = begin()
    bob = P.app_token("bob@imbo.test")
    shop = f"{H}/code/shop"
    seen, on = [], [True]

    def look():
        while on[0]:
            b = call("GET", "/v1/contacts", bearer=bob)[1]
            seen.append((time.time(), [x["title"] for c in b["contacts"] for x in c["sessions"]]))
            time.sleep(0.02)
    threading.Thread(target=look, daemon=True).start()
    s, v = opens(app, folder="~/code/blog")
    done(app, v["id"])
    ok("平常开的会话，联系人看得到", until(lambda: seen and seen[-1][1] == ["blog"], 5), seen[-1:])

    code, text = cli("add", "Watch", "--tool", "claude-code", command="program", cwd=shop)
    key = (re.search(r"imbojob_[\w-]+", text) or [""])[0]
    open(f"{shop}/late", "w").close()
    at = time.time()
    s, b, _ = J.start(key)
    up = until(lambda: any(json.load(open(f))["name"] == "shop" for f in glob.glob(f"{H}/.claude/sessions/*.json")), 10)
    was = J.job(key, b["job"]["id"])["state"]
    j = J.until(key, b["job"]["id"], lambda j: j["state"] == "working", 15)
    time.sleep(1)
    on[0] = False
    after = [t for when, t in seen if when > at]
    ok("派活的会话：先上线、过 3 秒才报编号，活照样开始", up and was == "queued" and j["state"] == "working", (code, was, j.get("state"), j.get("error")))
    ok("联系人一次都没看到它", len(after) > 5 and all(t == ["blog"] for t in after), (len(after), [t for t in after if t != ["blog"]][:2]))
    ok("本人看得到", any(a["title"] == "Watch" or a.get("name") == "Watch" for a in agents(app)), [a["title"] for a in agents(app)])


def case_fails():
    """Each way it fails has its own reason."""
    app = begin()
    for more, what in (({"folder": "~/code/none"}, "没有的文件夹"), ({"folder": "~"}, "整个个人文件夹"), ({"folder": "/"}, "整个硬盘"),
                       ({"project": "0" * 16}, "不认识的项目")):
        s, v = opens(app, **more)
        ok(what, s == 202 and how(done(app, v["id"])) == ("failed", "folder"), (s, spawn(app, v.get("id"))))
    s, v = opens(app, folder="~/code/shop", project="x")
    ok("文件夹和项目只能给一个", s == 400, (s, v))
    s, v = opens(app, tool="grok", folder="~/code/shop")
    ok("开不了的工具", s == 400, (s, v))
    s, v = opens(app, words="", folder="~/code/shop")
    ok("没有第一句话", s == 422, (s, v))
    f = upload(app)
    J.sql(f"UPDATE files SET state = 'sent' WHERE id = '{f}'")
    r = [opens(app, folder="~/code/shop", files=[x]) for x in (str(uuid.uuid4()), f)]
    ok("第一句带的文件不是自己传的，或已经发过", all((s, P.typ(b)) == (404, "/errors/not-found") for s, b in r), r)
    J.sql(f"UPDATE files SET state = 'ready', created_at = created_at - interval '1 hour' WHERE id = '{f}'")
    s, v = opens(app, folder="~/code/shop", files=[f])
    ok("文件传了超过一小时", (s, P.typ(v)) == (410, "/errors/file-expired"), (s, v))
    ok("这几样都没去开会话", agents(app) == [], agents(app))

    open(f"{H}/broken", "w").close()
    s, v = opens(app)
    r = done(app, v["id"])
    ok("工具说开不了：把它的话带回来", how(r) == ("failed", "other") and "No room for another session." in r["detail"], r)
    ok("为它新建的空文件夹收回去", os.listdir(f"{H}/Imbo") == [], os.listdir(f"{H}/Imbo"))
    os.remove(f"{H}/broken")

    folder("code/shop/quiet")
    open(f"{H}/code/shop/quiet/silent", "w").close()
    s, v = opens(app, folder="~/code/shop/quiet")
    start = time.time()
    r = done(app, v["id"], 60)
    ok("一直没上线", how(r) == ("failed", "slow") and 40 < time.time() - start < 55, (r, round(time.time() - start)))

    s, v = opens(app, folder="~/code/shop/quiet")
    until(lambda: "wake-" in " ".join(os.listdir(f"{HOME}/state")) or spawn(app, v["id"])["state"] != "starting", 2)
    restart(signal.SIGKILL)
    ok("打开到一半，后台程序没了", how(done(app, v["id"])) == ("failed", "lost"), spawn(app, v["id"]))
    ok("一个会话都没多", agents(app) == [], agents(app))
    s, v = opens(app, folder="~/code/shop")
    ok("之后照样能开", done(app, v["id"])["state"] == "started", spawn(app, v["id"]))

    device = computer(app)["id"]
    os.kill(int(open(f"{HOME}/daemon.pid").read()), signal.SIGTERM)
    until(lambda: not any(d["online"] for d in call("GET", "/v1/devices", bearer=app)[1]["devices"]))
    s, v = opens(app, device=device, folder="~/code/shop")
    ok("电脑不在线", s == 503 and look(app, device)[0] == 503, (s, v))


def case_looks():
    """The desktop App asks how the daemon is all the time."""
    begin()
    looks, on = [], [True]

    def look_on():
        while on:
            try:
                looks.append(status()["pid"] > 0)
            except OSError:
                return looks.append(False)
    eyes = [threading.Thread(target=look_on) for _ in range(6)]
    for t in eyes:
        t.start()
    came = 0
    for n in range(200):
        if False in looks:
            break
        try:
            came += A.local(op="fake_session", tool="claude-code", session_id=f"s{n % 4}", title="shop", remove=n % 8 > 3)["ok"]
        except OSError:
            break
    on.clear()
    for t in eyes:
        t.join()
    ok("会话来来去去的同时一直问状态，后台都答得上", came == 200 and all(looks), (came, len(looks), looks.count(False)))


def case_asks():
    """In a folder nobody used, someone at the computer has to allow it."""
    app = begin()
    s, v = opens(app, "装一下依赖", folder="~/code/new")
    w = waiting()
    ok("电脑上问：哪个文件夹、什么工具、从哪来、第一句话", w == {"id": v["id"], "path": "~/code/new", "tool": "claude-code", "by": "app", "first": "装一下依赖"}, w)
    ok("手机上看到在等电脑上点头", until(lambda: spawn(app, v["id"])["state"] == "asking"), spawn(app, v["id"]))
    ok("这时什么都没开，也没记成用过", agents(app) == [] and "~/code/new" not in names(app, find=""), "")
    r = A.inside(op="answer_folder", id=v["id"], allow=True)
    ok("工具会话里点不了", not r["ok"] and waiting(), r)
    cut()
    ok("断了一下再连上，还在等", spawn(app, v["id"])["state"] == "asking" and waiting(), spawn(app, v["id"]))
    r = A.desktop(op="answer_folder", id=v["id"], allow=True)
    ok("在桌面端点了允许，就开始了", r["ok"] and done(app, v["id"])["state"] == "started", (r, spawn(app, v["id"])))
    a = agent(app, v["id"])
    ok("第一句话送到", until(lambda: len(heard(a["session_id"])) == 1), heard(a["session_id"]))
    kept = json.load(open(f"{H}/.claude.json"))
    new = kept["projects"][f"{os.path.realpath(H)}/code/new"]
    ok("工具从此信任这个文件夹，别的设置没动", new == {"hasTrustDialogAccepted": True} and kept["numStartups"] == 7
       and all(kept["projects"][f"{os.path.realpath(H)}/code/{f}"]["kept"] == 1 for f in ("shop", "blog")), kept)
    s, v = opens(app, folder="~/code/new/inner")
    ok("以后在这里开不再问", done(app, v["id"])["state"] == "started", spawn(app, v["id"]))
    r = A.desktop(op="answer_folder", id=v["id"], allow=True)
    ok("没有在等的，点了说已经不等了", r["problem"]["type"].endswith("request-closed"), r)

    s, v = opens(app, folder="~/code/a")
    w = waiting()
    c, out = cli()
    ok("终端里也看得到在等的", c == 0 and "~/code/a" in out, out)
    c, out = cli("deny")
    ok("在终端里不允许", c == 0 and how(done(app, v["id"])) == ("failed", "denied"), (out, spawn(app, v["id"])))
    s, v = opens(app, folder="~/code/a")
    s, u = opens(app, folder="~/code/a/b")
    until(lambda: len(status()["folder_asks"]) == 2)
    c, out = cli("allow")
    ok("两个在等，要说是哪个", c != 0 and out.count("~/code/a") == 2, out)
    c, out = cli("allow", u["id"].replace("-", "")[24:])
    ok("说了就开那个", c == 0 and done(app, u["id"])["state"] == "started" and spawn(app, v["id"])["state"] == "asking", out)

    s, b, _ = call("DELETE", f"/v1/spawns/{v['id']}", bearer=app)
    ok("手机上取消", s == 200 and how(b["spawn"]) == ("failed", "canceled"), (s, b))
    ok("电脑上那条跟着收走", until(lambda: not status()["folder_asks"]) is True, status()["folder_asks"])
    s, b, _ = call("DELETE", f"/v1/spawns/{u['id']}", bearer=app)
    ok("已经开好的取消不了", s == 200 and b["spawn"]["state"] == "started", (s, b))

    s, v = opens(app, folder="~/code/a")
    waiting()
    switch(False)
    ok("等着的时候把开关关了", how(done(app, v["id"])) == ("failed", "off") and not status()["folder_asks"], spawn(app, v["id"]))
    switch(True, app)
    s, v = opens(app, folder="~/code/a")
    waiting()
    restart()
    ok("等着的时候后台程序重启", how(done(app, v["id"])) == ("failed", "lost") and not status()["folder_asks"], spawn(app, v["id"]))
    s, v = opens(app, folder="~/code/a")
    waiting()
    subprocess.run(["sh", P.ENV, "server"], check=True)
    ok("等着的时候服务器重启，电脑上那条收走", until(lambda: not status()["folder_asks"], 15) is True, status()["folder_asks"])
    ok("手机上查不到它了", spawn(app, v["id"])["state"] == 404, spawn(app, v["id"]))
    ok("从头到尾只开了三个", len(agents(app)) == 3, len(agents(app)))


def case_hour():
    """Nobody at the computer answers for an hour."""
    app = begin()
    start = time.time()
    ids = [opens(app, folder=f)[1]["id"] for f in ("~/code/new", "~/code/a")]
    at = lambda: ([how(spawn(app, i)) for i in ids], len(status()["folder_asks"]))  # noqa: E731
    ok("两个没用过的文件夹，电脑上都在问", until(lambda: at() == ([("asking", None)] * 2, 2)), at())
    time.sleep(start + 3570 - time.time())
    ok("差半分钟满一小时，都还在等", at() == ([("asking", None)] * 2, 2), at())
    until(lambda: at()[1] == 0, 60)
    took = round(time.time() - start)
    ok("满一小时没人点：没开成，写的是没人点，电脑上的两条也收走", at() == ([("failed", "unanswered")] * 2, 0) and 3595 < took < 3615, (at(), took))
    r = A.desktop(op="answer_folder", id=ids[0], allow=True)
    ok("这时再点允许，说已经不等了", r["problem"]["type"].endswith("request-closed"), r)
    ok("一个会话都没开，文件夹也没记成用过", agents(app) == [] and "~/code/new" not in names(app, find=""), agents(app))


def case_here():
    """The desktop App on the same computer needs no switch and no yes."""
    app = begin(on=False)
    before = sum("code=" in l and "alice@imbo.test" in l for l in open(P.LOG))
    call("POST", "/v1/auth/code", {"email": "alice@imbo.test"})
    mac = {"name": "Studio", "platform": "macos-aarch64", "os": "macOS 27.2", "client_version": "2.0.0"}
    s, b, _ = call("POST", "/v1/app/session", {"email": "alice@imbo.test", "code": P.code_of("alice@imbo.test", before), "platform": "macos", "device": mac})
    assert s == 200, (s, b)
    desk, d, n = b["token"], b["device"], connects()
    r = A.desktop(op="sign_in", server=f"http://127.0.0.1:{P.PORT}", token=d["token"], device_id=d["id"], account_id=b["account"]["id"],
                  name=b["account"]["name"], email="alice@imbo.test")
    assert r["ok"], r
    until(lambda: connects() > n and any(x["id"] == d["id"] and x["online"] for x in call("GET", "/v1/devices", bearer=desk)[1]["devices"]), 15)

    def here(words, **more):
        id = str(uuid.uuid4())
        r = A.desktop(op="open_here", client_msg_id=id)
        assert r["ok"], r
        return opens(desk, words, device=d["id"], client_msg_id=id, **more)
    s, v = here("在这台电脑上开", folder="~/code/new")
    r = done(desk, v["id"])
    ok("开关关着、文件夹没用过，在这台电脑上开都不用问", s == 202 and r["state"] == "started" and not status()["folder_asks"], (s, r))
    ok("手机上也看得到它", agent(app, v["id"]).get("online"), agent(app, v["id"]))
    s, v = opens(desk, device=d["id"], folder="~/code/shop")
    ok("没先跟后台程序说的，照样按开关来", how(done(desk, v["id"])) == ("failed", "off"), spawn(desk, v["id"]))
    id = str(uuid.uuid4())
    r = A.inside(op="open_here", client_msg_id=id)
    ok("工具会话冒充不了桌面端", not r["ok"], r)
    s, b = opens(app, device=d["id"], folder="~/code/shop")
    ok("手机还是开不了", s == 403, (s, b))
    switch(True)
    until(lambda: computer(desk).get("spawn"), 15)
    s, v = opens(app, "从手机开", device=d["id"], folder="~/code/a")
    ok("打开开关后，手机开没用过的还是要问", until(lambda: spawn(app, v["id"])["state"] == "asking"), spawn(app, v["id"]))
    A.desktop(op="answer_folder", id=v["id"], allow=False)
    # Asked for between its connecting and its hello, which can't know of it.
    pc = Silent("alice")
    s, v = opens(desk, "刚连上就开", device=d["id"])
    J.Computer.send(pc, {"type": "hello", "client_version": "2.0.0", "sessions": []})
    ok("电脑刚连上、还没报到时开的，不当成丢了", s == 202 and pc.got("spawn") and pc.got("welcome") and how(spawn(desk, v["id"])) == ("starting", None),
       (s, spawn(desk, v["id"])))
    pc.leave()


def case_unconnected():
    """One that isn't connected opens, but never says so: it isn't offered."""
    app = begin()
    names = lambda v: [t["tool"] for t in v]
    offered = lambda: (names(computer(app).get("spawn", [])), names(status()["opens"]))
    ok("接上的，手机上和这台电脑上都能开", offered() == (["claude-code"], ["claude-code"]), offered())
    tools = f"{HOME}/state/tools"
    for text, n in (("", 0), ("claude-code\n", 1)):
        open(tools, "w").write(text)
        A.local(op="tools_changed")
        want = (["claude-code"] * n,) * 2
        ok("断开以后两处都不列" if not n else "再接上，两处又有了", until(lambda: offered() == want, 15), offered())


def case_terminal():
    """With Herdr Core on the computer, sessions open in its terminals."""
    app = begin(hc=HC)

    def terminals():
        return {n: json.load(open(f"{H}/terminals/{n}")) for n in sorted(os.listdir(f"{H}/terminals"))}
    s, v = opens(app, "在终端里", folder="~/code/shop")
    r = done(app, v["id"])
    a = agent(app, v["id"])
    t = terminals()
    ok("开在一个新终端里，会话编号还是开始给的那个", r["state"] == "started" and a.get("online") and len(t) == 1 and t["t1"]["cwd"].endswith("/code/shop"), r)
    ok("第一句话送到", until(lambda: len(heard(a["session_id"])) == 1), heard(a["session_id"]))
    ok("电脑上怎么接着用它", r["attach"] == f"hc attach {t['t1']['name']}", r["attach"])
    restart()
    until(lambda: agent(app, v["id"]).get("online"), 20)
    s, r = end(app, v["id"])
    ok("后台程序重启以后结束它，终端也收走", r == {"ended": True} and terminals()["t1"].get("killed") and not agent(app, v["id"])["online"], r)

    folder("code/shop/q")
    open(f"{H}/code/shop/q/asks", "w").close()
    s, v = opens(app, folder="~/code/shop/q")
    r = done(app, v["id"])
    ok("工具停在一个问题上：把屏幕上的字带回来，终端收走", how(r) == ("failed", "stuck") and r["detail"] == "Do you trust this folder? / 1. Yes" and terminals()["t2"].get("killed"), r)
    folder("code/shop/b")
    open(f"{H}/code/shop/b/broken", "w").close()
    s, v = opens(app, folder="~/code/shop/b")
    ok("工具一打开就退出", how(done(app, v["id"])) == ("failed", "ended"), spawn(app, v["id"]))
    ok("一共只有过一个会话", len(agents(app)) == 1, len(agents(app)))

    m = folder("code/shop/m")
    open(f"{m}/quiet", "w").close()
    s, v = opens(app, folder="~/code/shop/m")
    done(app, v["id"])
    open(f"{m}/asks", "w").close()
    ok("工具自己不说在做什么时，照终端里看到的：停下来等人", until(lambda: agent(app, v["id"]).get("state") == "stuck", 12), agent(app, v["id"]))
    os.remove(f"{m}/asks")
    ok("答完就不等了", until(lambda: not agent(app, v["id"]).get("state"), 12), agent(app, v["id"]))


def case_end():
    """The owner ends sessions from elsewhere."""
    app = begin()
    s, v = opens(app, "一会儿就关", folder="~/code/shop")
    done(app, v["id"])
    sid = agent(app, v["id"])["session_id"]
    bob, mine = P.app_token("bob@imbo.test"), P.computer_token(HOME)
    ok("联系人和工具会话结束不了", end(bob, v["id"])[0] == 404 and end(mine, v["id"])[0] == 403, (end(bob, v["id"]), end(mine, v["id"])))
    open(f"{H}/stuck", "w").close()
    began = time.time()
    s, r = end(app, v["id"])
    took = time.time() - began
    ok("后台开的 10 秒没关掉：没结束，写着为什么，会话还在线", (s, r) == (200, {"ended": False, "reason": "other", "detail": "Claude Code didn't close within 10 seconds."})
       and 10 <= took < 15 and agent(app, v["id"])["online"], (s, r, round(took, 1)))
    os.remove(f"{H}/stuck")
    s, r = end(app, v["id"])
    ok("后台开的 Claude Code：让它自己收掉", (s, r) == (200, {"ended": True}) and lines("stopped") == [sid], (s, r))
    ok("马上就显示已关闭，说过的话还在", not agent(app, v["id"])["online"] and len(said(app, v["id"])) == 1, agent(app, v["id"]))
    ok("已经关了的再结束一次，也算结束", end(app, v["id"]) == (200, {"ended": True}), "")

    x = A.Session("支付重构")
    threading.Thread(target=x.tool.wait).start()
    a = until(lambda: next((a for a in agents(app) if a["session_id"] == x.id), None))
    s, r = end(app, a["id"])
    ok("终端里开着的 Claude Code：它退出了", (s, r) == (200, {"ended": True}) and x.tool.wait(3) == -signal.SIGTERM, (s, r))
    ok("手机上马上显示已关闭", not agent(app, a["id"])["online"], agent(app, a["id"]))

    x = A.Session("收尾慢的", folder="slow")
    x.tool.kill()
    x.tool.wait()
    x.tool = subprocess.Popen([sys.executable, "-c", LINGERS], cwd=x.folder, stdout=subprocess.PIPE)
    A.KIDS.append(x.tool)
    x.tool.stdout.readline()
    threading.Thread(target=x.tool.wait).start()
    x.state("busy")
    x.registers()
    a = until(lambda: next((a for a in agents(app) if a["session_id"] == x.id and a["online"]), None))
    began = time.time()
    s, r = end(app, a["id"])
    took = time.time() - began
    ok("终端里的 10 秒没关掉：没结束，写着为什么，会话还在线", (s, r) == (200, {"ended": False, "reason": "other", "detail": "Claude Code didn't close within 10 seconds."})
       and 10 <= took < 15 and agent(app, a["id"])["online"], (s, r, round(took, 1)))
    ok("过几秒它真的退出了，手机上跟着变成已关闭", x.tool.wait(10) == 0 and until(lambda: not agent(app, a["id"])["online"], 10), agent(app, a["id"]))
    ok("这时再结束一次，算结束了", end(app, a["id"]) == (200, {"ended": True}), "")

    other = str(uuid.uuid4())
    A.local(op="fake_session", tool="grok", session_id=other, title="别的工具")
    a = until(lambda: next((a for a in agents(app) if a["session_id"] == other), None))
    ok("关不了的工具，说要到电脑上关", end(app, a["id"]) == (200, {"ended": False, "reason": "by_hand"}) and agent(app, a["id"])["online"], end(app, a["id"]))

    y = A.Session("别的窗口", folder="other")
    a = until(lambda: next((a for a in agents(app) if a["session_id"] == y.id), None))
    y.id = str(uuid.uuid4())
    y.state("idle")
    s, r = end(app, a["id"])
    ok("那个窗口已经换了会话，不去动它", y.tool.poll() is None and s == 200, (s, r))
    pid = int(open(f"{HOME}/daemon.pid").read())
    os.kill(pid, signal.SIGTERM)
    ok("电脑不在线", until(lambda: end(app, a["id"])[1].get("reason") == "offline"), end(app, a["id"]))


def main():
    global CASE, STEP
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for name in want or [n for n in cases if n not in LONG]:
        CASE, STEP = name, 0
        OUT.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            line = e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {line}")
        for p in A.KIDS:
            if p.poll() is None:
                p.kill()
        A.KIDS.clear()
        for f in glob.glob(f"{H}/.claude/sessions/*.json"):
            os.kill(json.load(open(f))["pid"], signal.SIGTERM)
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-spawn-{name}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
