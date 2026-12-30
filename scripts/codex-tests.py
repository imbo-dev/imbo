#!/usr/bin/env python3
"""What real Codex windows do with Imbo messages: TC-021, TC-024, TC-062,
TC-066, TC-779 and TC-MODEL-005 (docs/TEST.md), against the local server.

    . crates/scripts/local-env.sh
    python3 crates/scripts/codex-tests.py <RUN-ID> [021 024 062 066 779 model]

The Codex, its settings and the model are those of codex-job-tests.py: a real
Codex under bob's daemon, no sign-in, and a model played by this script. The
windows are tmux windows of their own. Each case writes its lines to
docs/test-runs/<run>-tc-NNN.txt; exits 1 when any step failed. About a
minute.
"""

import glob
import hashlib
import importlib.util
import json
import os
import re
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("codexjobs", os.path.join(HERE, "codex-job-tests.py"))
C = importlib.util.module_from_spec(spec)
spec.loader.exec_module(C)
P, L, CODEX, WORK = C.P, C.L, C.CODEX, C.WORK
OUT, check, imbo = P.OUT, P.check, P.imbo
TMUX = ["tmux", "-L", f"imbo-cx-{P.PORT}"]
RPC = [sys.executable, os.path.join(HERE, "codex-rpc.py")]


# ---- The model

def said(items):
    """What the session was told, in order: (place, words)."""
    return [(i, C.text(m)) for i, m in enumerate(items) if m.get("type") == "message" and m.get("role") == "user"]


def reply(items):
    """Does what the last message asks: ten short commands, a reply, a picture; or says so. SLOW is six seconds later."""
    at, last = said(items)[-1]
    time.sleep(6 * ("SLOW" in last))
    calls = [m for m in items if m.get("type") == "function_call"]
    lines = sum("LINE-" in m.get("arguments", "") for m in calls)
    if any("LINES" in t for _, t in said(items)) and lines < 10:
        return {"tool": "exec_command", "cmd": f"sleep 1; echo LINE-{lines + 1}"}, None
    since = [m for m in items[at:] if m.get("type") == "function_call"]
    to = re.search(r"to set to (?:account ID )?(\S+?)[,;]? ", last)
    word = re.search(r"回复 (PONG-62)", last)
    if word and not since:
        return {"tool": "send", "to": to[1], "body": word[1]}, None
    if "正文写 T66" in last and not since:
        return {"tool": "send", "to": "alice", "body": "T66", "files": [f"{os.path.realpath(WORK)}/pic.png"]}, None
    word = re.search(r"(STEERED-24|IDLE-24)", last)
    return None, word[1] if word else "ok"


C.reply = reply


# ---- Codex

def until(f, limit, every=0.3):
    end = time.time() + limit
    while True:
        v = f()
        if v or time.time() > end:
            return v
        time.sleep(every)


def tmux(*a, **kw):
    return subprocess.run([*TMUX, *a], capture_output=True, text=True, env={**os.environ, "CODEX_HOME": CODEX, "TERM": "xterm-256color"}, **kw).stdout


def screen(all_=False):
    return tmux("capture-pane", "-p", "-J", "-t", "w", *(["-S", "-300"] if all_ else []))


def typed(words):
    tmux("send-keys", "-t", "w", "-l", words)
    until(lambda: words[-8:] in screen(), 5)
    time.sleep(0.4)
    tmux("send-keys", "-t", "w", "Enter")


def opened():
    """A Codex window that has answered once and is online: its session ID."""
    before = len(index(CODEX))
    tmux("new-session", "-d", "-s", "w", "-x", "150", "-y", "50", "-c", WORK, "codex")
    until(lambda: "for shortcuts" in screen(), 20)
    typed("回复 ok")
    until(lambda: re.search(r"^• ok", screen(), re.M), 20)
    s = until(lambda: next((json.loads(x)["id"] for x in index(CODEX)[before:]), None), 10)
    until(lambda: "●" in listed("alice", s[-6:]), 7)
    return s


def closed():
    tmux("kill-session", "-t", "w")


def index(home):
    f = f"{home}/session_index.jsonl"
    return open(f).read().splitlines() if os.path.exists(f) else []


def listed(who, words):
    out = imbo(who, *(["status"] if who == "bob" else ["contact", "list"]))[1]
    return next((x.strip() for x in out.splitlines() if words in x), "")


def turns(session):
    """What Codex recorded of its turns, in order: [[item]]."""
    f = glob.glob(f"{CODEX}/sessions/**/*{session}.jsonl", recursive=True)
    out = []
    for x in map(json.loads, open(f[0]).read().splitlines() if f else []):
        if x["payload"].get("type") == "task_started":
            out.append([])
        elif x["type"] == "response_item" and out:
            out[-1].append(x["payload"])
    return out


# ---- The cases

def tc021():
    s = opened()
    name = next((json.loads(x)["thread_name"] for x in index(CODEX) if s and s in x), "")
    check("021", 1, "it answers, and Codex has a name for it", s and name, (s, name))
    x = until(lambda: (lambda x: x if "●" in x and name in x else "")(listed("alice", s[-6:])), 7) or listed("alice", s[-6:])
    check("021", 2, "alice sees it within 7 s: its name, Codex, online", name in x and "Codex" in x, x)
    closed()


def tc024():
    s = opened()
    typed("LINES 逐行输出")
    x = until(lambda: "LINE-2" in screen(True), 20)
    check("024", 1, "it works line by line", x, "LINE-2")
    c, out = imbo("alice", "send", f"bob/{s[-6:]}", "最后补一行 STEERED-24")
    busy = "LINE-10" not in screen(True)
    check("024", 2, "alice sends while it works", c == 0 and "Sent #" in out and busy, out)
    until(lambda: re.search(r"^• .*STEERED-24", screen(True), re.M), 40)
    until(lambda: turns(s)[-1][-1].get("role") == "assistant", 5)
    t = turns(s)
    users = [C.text(m) for m in t[-1] if m.get("role") == "user"]
    ran = sum(m["type"] == "function_call" for m in t[-1])
    check("024", 3, "it came into the same turn as [from alice · terminal], and the turn ends with it",
          len(users) == 2 and users[1].startswith("[from alice · terminal]") and "[from alice · terminal]" in screen(True) and ran == 10 and C.text(t[-1][-1]) == "STEERED-24",
          (len(users), users[-1][:80], ran, C.text(t[-1][-1])))
    n = len(t)
    imbo("alice", "send", f"bob/{s[-6:]}", "回复 IDLE-24")
    began = time.time()
    x = until(lambda: re.search(r"^• .*IDLE-24", screen(True), re.M), 10)
    check("024", 4, "idle: a new turn within 10 s", x and len(turns(s)) == n + 1, (f"{time.time() - began:.1f} s", n, len(turns(s))))
    closed()


def tc062():
    s = opened()
    c, out = imbo("alice", "send", f"bob/{s[-6:]}", "回复 PONG-62")
    check("062", 1, "alice asks for a reply", c == 0 and "Sent #" in out, out)
    box = until(lambda: (lambda t: t if "PONG-62" in t else "")(imbo("alice", "inbox")[1]), 30)
    t = turns(s)[-1]
    asks = [w for w in ("Allow", "approve", "Would you like") if w in screen(True)]
    check("062", 2, "it calls send and asks nobody", [m["name"] for m in t if m["type"] == "function_call"] == ["send"] and not asks, ([m.get("name") or m["type"] for m in t], asks))
    check("062", 3, "the reply is in alice's inbox, from this session", "bob · 回复 ok" in box, box)
    closed()


def tc066():
    pic = f"{WORK}/pic.png"
    s = opened()
    subprocess.run([sys.executable, f"{HERE}/pasted.py", "png", pic, "400", "300"], check=True, capture_output=True)
    subprocess.run([*TMUX, "load-buffer", "-"], input=pic, text=True)
    tmux("paste-buffer", "-p", "-t", "w")
    x = until(lambda: "[Image #1]" in screen(), 10)
    check("066", 1, "pasted: [Image #1]", x, x)
    typed(" 把这张图用 Imbo 发给 alice,正文写 T66")
    box = until(lambda: (lambda t: t if "T66" in t else "")(imbo("alice", "inbox")[1]), 30)
    until(lambda: turns(s)[-1][-1].get("role") == "assistant", 5)
    t = turns(s)[-1]
    sent = [json.loads(m["arguments"]).get("files") for m in t if m["type"] == "function_call"]
    back = "".join(json.dumps(m["output"], ensure_ascii=False) for m in t if m["type"] == "function_call_output")
    check("066", 2, "it sends the file", sent == [[os.path.realpath(pic)]] and "Sent:" in back and "with 1 file(s)" in back, (sent, back))
    n = re.search(r"imbo get (\d+)", box)
    imbo("alice", "get", n[1] if n else "0")
    f = glob.glob(f"{L}/alice/files/{n[1] if n else 0}/*")
    sha = lambda p: hashlib.sha256(open(p, "rb").read()).hexdigest()
    check("066", 3, "alice gets the same pic.png", "pic.png" in box and f and sha(f[0]) == sha(pic), (box, f))
    closed()


def tc779():
    home, words = f"{L}/cx2", "CX2-779"
    os.makedirs(home)
    open(f"{home}/config.toml", "w").write(f"""[mcp_servers.imbo]
command = "{P.IMBO}"
args = ["mcp"]
env_vars = ["CODEX_HOME"]
default_tools_approval_mode = "approve"
[mcp_servers.imbo.env]
IMBO_HOME = "{L}/bob"
IMBO_HOST = "codex"
""")
    server = subprocess.Popen(["codex", "app-server", "--listen", "unix://"], env={**os.environ, "CODEX_HOME": home}, stdout=open(f"{home}.log", "w"), stderr=subprocess.STDOUT)
    until(lambda: os.path.exists(f"{home}/app-server-control/app-server-control.sock"), 20)
    time.sleep(0.5)
    window = subprocess.Popen([*RPC, "--hold", home, "thread/start", '{"cwd":"/tmp"}'], stdout=subprocess.PIPE, text=True)
    s = json.loads(window.stdout.readline())["result"]["thread"]["id"]

    def tool():
        for x in subprocess.run(["ps", "-axo", "pid=,ppid=,args="], capture_output=True, text=True).stdout.splitlines():
            pid, up, args = x.split(None, 2)
            if args == f"{P.IMBO} mcp" and int(up) == server.pid:
                env = subprocess.run(["ps", "eww", "-o", "command=", "-p", pid], capture_output=True, text=True).stdout
                return f"CODEX_HOME={home}" in env and f"IMBO_HOME={L}/bob" in env
    check("779", 1, "its Imbo runs under it, for its own Codex folder and bob", until(tool, 10), s)
    r = subprocess.run([*RPC, home, "thread/name/set", json.dumps({"threadId": s, "name": words})], capture_output=True, text=True).stdout
    named = until(lambda: any(s in x and words in x for x in index(home)), 5)
    check("779", 2, "named", '"result": {}' in r and named, r.strip())
    x = until(lambda: (lambda x: x if "●" in x else "")(listed("alice", words)), 20)
    check("779", 3, "alice sees it within 20 s", "Codex" in x, x)
    out = imbo("alice", "status")[1]
    check("779", 4, "it is not alice's", "Sessions on this computer" not in out or words not in out, "not listed" if words not in out else out)
    c, out = imbo("alice", "send", f"bob/{s[-6:]}", "PING-779")
    took = lambda: next((x for x in P.ANSI.sub("", open(f"{L}/bob/daemon.log").read()).splitlines() if "delivered into Codex session" in x and s in x), "")
    x = until(took, 10)
    check("779", 5, "it goes in as a new turn", c == 0 and 'how="start"' in x, (out, x))

    def said():
        r = subprocess.run([*RPC, home, "thread/turns/list", json.dumps({"threadId": s, "limit": 1})], capture_output=True, text=True).stdout
        return next((i["content"][0]["text"] for i in json.loads(r)["result"]["data"][0]["items"] if i["type"] == "userMessage"), "")
    first = until(said, 10)  # Codex writes the message down a moment after it takes the turn
    check("779", 6, "the turn starts with who it is from", first.startswith("[from alice") and "PING-779" in first, first[:200])
    server.terminate()
    server.wait()
    x = until(lambda: (lambda x: x if "○" in x else "")(listed("alice", words)), 15)
    check("779", 7, "that Codex ended: offline", x, x or listed("alice", words))
    window.terminate()
    window.wait()


def tcmodel():
    """Its owner has an open window go on with another model (FLOW-MODEL)."""
    me, file = {"bearer": P.app_token("bob@imbo.test")}, f"{CODEX}/config.toml"
    s = opened()
    kept = open(file).read()
    view = lambda: next(a for a in P.call("GET", "/v1/agents", **me)[1]["agents"] if a["session_id"] == s)
    at = f"/v1/agents/{view()['id']}/model"

    def ran_on():
        """(model, how hard it thinks) of each turn, as Codex wrote it down."""
        rows = map(json.loads, open(glob.glob(f"{CODEX}/sessions/**/*{s}.jsonl", recursive=True)[0]))
        return [(x["payload"]["model"], x["payload"].get("effort")) for x in rows if x["type"] == "turn_context"]

    def said(words, wait=25):
        n = len(turns(s))
        typed(words)
        until(lambda: len(turns(s)) > n and turns(s)[-1][-1].get("role") == "assistant", wait)
        return ran_on()[-1]

    def pick(**what):
        return P.call("POST", at, what, **me)[1]
    b = P.call("GET", at + "s", **me)[1]
    of = {m["name"]: m for m in b["models"]}
    check("MODEL-005", 1, "it lists its models, and how hard each can think", len(of) > 2 and all(n.startswith("GPT-") for n in of if n != "fake") and max(len(m.get("efforts", [])) for m in of.values()) > 3, b)
    one, two = [m for m in b["models"] if len(m.get("efforts", [])) > 3][:2]
    got = pick(model=one["id"], effort="high")
    check("MODEL-005", 2, "another one", got.get("done") and got["now"] == {"id": one["id"], "name": one["name"], "effort": "high"}, got)
    check("MODEL-005", 3, "the next turn runs on that", said("回复 ok 一") == (one["id"], "high"), ran_on())
    n = len(turns(s))
    typed("SLOW")
    until(lambda: len(turns(s)) > n, 10)
    time.sleep(1)
    got = pick(model=two["id"], effort="low")
    check("MODEL-005", 4, "in the middle of a turn: it says that comes after it, and shows what was picked", got.get("done") and got.get("later") and until(lambda: view().get("model") == got["now"], 5), (got, view().get("model")))
    until(lambda: turns(s)[-1][-1].get("role") == "assistant", 40)
    check("MODEL-005", 5, "that turn ended as it began", ran_on()[-1] == (one["id"], "high"), ran_on())
    check("MODEL-005", 6, "the next runs on what was picked", said("回复 ok 二") == (two["id"], "low"), ran_on())
    got = pick(model="gpt-none")
    check("MODEL-005", 7, "one it doesn't have is refused", (got.get("done"), got.get("reason")) == (False, "gone"), got)
    check("MODEL-005", 8, "new sessions still open as before", open(file).read() == kept, open(file).read())
    closed()


CASES = [n[2:] for n in globals() if re.fullmatch(r"tc(\d+|model)", n)]


def main():
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    d = os.path.join(HERE, "../../docs/test-runs")
    os.makedirs(d, exist_ok=True)
    C.up()
    for n in want or CASES:
        OUT.clear()
        t0 = time.time()
        try:
            globals()[f"tc{n}"]()
        except Exception as e:  # noqa: BLE001 - the other cases still run
            at = e.__traceback__.tb_next
            check(n, 0, "it broke", False, f"{type(e).__name__}: {e} @ line {at.tb_lineno if at else 0}\n{screen()[-800:]}")
            closed()
        open(f"{d}/{run}-tc-{n}.txt", "w").write("\n".join(OUT) + "\n")
        print(f"     {n}: {time.time() - t0:.0f} s")
    tmux("kill-server")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
