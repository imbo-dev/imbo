#!/usr/bin/env python3
"""Jobs in Codex sessions: a whole one (TC-JOB-020), and those Codex itself has
put to sleep, as it unloads a session nobody has open a minute after its last
turn.

    . crates/scripts/local-env.sh
    python3 crates/scripts/codex-job-tests.py <RUN-ID> [case ...]

A real Codex runs under bob's daemon with the test CODEX_HOME and a model
played by this script, so no sign-in is needed or touched. Codex's minute is
set to 8 seconds, and in `days` a session counts as online for 10 seconds
after its last Imbo call instead of 30 minutes. Lines go to
docs/test-runs/<run>-codex-jobs-<case>.txt; exits 1 when any step failed.
About six minutes in all.
"""

import http.server
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("jobs", os.path.join(HERE, "job-tests.py"))
J = importlib.util.module_from_spec(spec)
spec.loader.exec_module(J)
P, L, OUT, ok = J.P, J.L, J.OUT, J.ok
CODEX, WORK = f"{L}/codex-home", f"{L}/work"
UNLOAD = 8
NAP = 100 + int(P.PORT) % 800 / 1000  # a length of its own, to find it by
SCHEMA = {"type": "object", "required": ["n"], "properties": {"n": {"type": "integer"}}}
HEARD = []


# ---- The model ----


def text(m):
    c = m.get("content")
    return c if isinstance(c, str) else "".join(p.get("text", "") for p in c or [])


def reply(items):
    """What the model does next: a call of the job tool, or of the one `tool` names, or words."""
    said = [(i, text(m)) for i, m in enumerate(items) if m.get("type") == "message" and m.get("role") == "user"]
    at, last = next(((i, t) for i, t in reversed(said) if "[Imbo]" in t), (0, ""))
    done = sum(m.get("type") == "function_call_output" for m in items[at:])
    if "MARK" in last and done < 3:
        return ({"action": "done", "result": {"n": 9}} if done == 2 else
                {"tool": "exec_command", "cmd": f"touch {WORK}/mark-{done}.txt", "yield_time_ms": 20000,
                 "sandbox_permissions": "require_escalated", "justification": "Leave a mark"}), None
    if "BAD" in last and done < 2:
        return {"action": "done", "result": {"n": 5 if done else "x"}}, None
    if done:
        return None, "ok"
    HEARD.append(last)
    if "The owner answered" in last:
        return {"action": "done", "result": {"n": 9}}, None
    if "still open" in last:
        return {"action": "fail", "reason": "reminded"}, None
    if x := re.search(r"HAND IN (\d+)", last):
        return {"action": "done", "result": {"n": int(x[1])}}, None
    if "LONG" in last:
        return {"tool": "exec_command", "cmd": f"sleep {NAP}", "yield_time_ms": 60000}, None
    if "ASK" in last:
        return {"action": "ask", "about": "delete", "question": "Delete old.log?"}, None
    return None, "I am done."


class Model(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["content-length"])))
        call, words = reply(req.get("input") or [])
        if call:
            tool = call.pop("tool", "job")
            name, space = next(((u["name"], t.get("name") if t.get("tools") else None)
                                for t in req.get("tools", []) for u in t.get("tools") or [t]
                                if (u.get("name") or "").endswith(tool)), ("missing", None))
            item = {"type": "function_call", "id": "fc_" + uuid.uuid4().hex, "call_id": "call_" + uuid.uuid4().hex,
                    "name": name, "arguments": json.dumps(call), **({"namespace": space} if space else {})}
        else:
            item = {"type": "message", "id": "msg_" + uuid.uuid4().hex, "role": "assistant",
                    "content": [{"type": "output_text", "text": words}]}
        rid = "resp_" + uuid.uuid4().hex
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for e in ({"type": "response.created", "response": {"id": rid}},
                  {"type": "response.output_item.done", "output_index": 0, "item": item},
                  {"type": "response.completed", "response": {"id": rid, "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}):
            self.wfile.write(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n".encode())

    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"models":[],"data":[]}')

    def log_message(self, *_):
        pass


MODEL = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
MODEL.handle_error = lambda *_: None  # a turn that was stopped hangs up
threading.Thread(target=MODEL.serve_forever, daemon=True).start()


# ---- The computer ----


def up(**env):
    """A server, and bob's computer with Codex and one program."""
    P.up("alice:bob", **{"IMBO_WEB_ORIGIN": P.ORIGIN, "IMBO_FAULT_INJECT": "", **env})
    os.makedirs(WORK, exist_ok=True)
    open(f"{CODEX}/config.toml", "w").write(f"""thread_unload_delay_secs = {UNLOAD}
model = "fake"
model_provider = "fake"
approval_policy = "never"
check_for_update_on_startup = false
[model_providers.fake]
name = "fake"
base_url = "http://127.0.0.1:{MODEL.server_port}/v1"
wire_api = "responses"
[projects."{os.path.realpath(WORK)}"]
trust_level = "trusted"
[mcp_servers.imbo]
command = "{P.IMBO}"
args = ["mcp"]
default_tools_approval_mode = "approve"
env_vars = ["CODEX_HOME"]
[mcp_servers.imbo.env]
IMBO_HOST = "codex"
IMBO_HOME = "{L}/bob"
""")
    return add(), P.app_token("bob@imbo.test")


def add():
    """`imbo program add`, which refuses inside an AI session."""
    place = {"name": "Monitor", "tool": "codex", "path": os.path.realpath(WORK), "config": CODEX}
    s, b, _ = J.req("POST", "/v1/programs", P.computer_token(f"{L}/bob"), {"name": place["name"], "tool": place["tool"], "folder": place["path"]})
    assert s == 201, (s, b)
    json.dump({b["program"]["id"]: place}, open(f"{L}/bob/programs.json", "w"))
    return b["key"]


def codex(method, **params):
    r = subprocess.run([sys.executable, os.path.join(HERE, "codex-rpc.py"), CODEX, method, json.dumps(params)],
                       capture_output=True, text=True, timeout=20)
    lines = r.stdout.strip().splitlines()
    return json.loads(lines[-1]) if lines else {}


def held(id):
    return json.load(open(f"{L}/bob/state/jobs/{id}.json"))


def asleep(session, secs=40):
    """Seconds until Codex had unloaded the session; None if it hasn't."""
    began = time.time()
    while time.time() - began < secs:
        if session not in codex("thread/loaded/list").get("result", {}).get("data", [session]):
            return round(time.time() - began, 1)
        time.sleep(0.5)
    return None


def offline(session, secs=60):
    """Whether bob's daemon stopped counting the session as online."""
    end = time.time() + secs
    while time.time() < end:
        log = P.ANSI.sub("", open(f"{L}/bob/daemon.log").read())
        seen = [l for l in log.splitlines() if "presence" in l and session in l]
        if seen and "online=false" in seen[-1]:
            return True
        time.sleep(0.5)
    return False


def ask(key):
    """A job that waits for its owner: (id, session)."""
    id = J.start(key, "ASK", content={"schema": SCHEMA})[1]["job"]["id"]
    j = J.until(key, id, lambda j: j.get("state") == "waiting", 60)
    ok("会话停下来问本人", j["state"] == "waiting", f"{j['state']} {j.get('error') or ''}")
    return id, held(id)["session"]


def say_yes(app, id):
    return J.req("POST", f"/v1/programs/jobs/{id}/answer", app, {"n": 1, "allow": True, "content": {}})[0]


def goes_on(key, id):
    j = J.until(key, id, lambda j: j.get("finished_at"), 30)
    ok("回答送进去了，活接着做完", j["state"] == "done" and j["content"].get("result") == {"n": 9},
       f"{j['state']} {j.get('error') or ''} {j['content'].get('result')}")
    ok("回答只送了一次", sum("The owner answered" in t for t in HEARD) == 1, f"{sum('The owner answered' in t for t in HEARD)} 次")


# ---- Cases ----


def case_work():
    """Handing in, handing in what doesn't fit, a question, and being stopped half way."""
    key, app = up()

    def over(task):
        return J.until(key, J.start(key, task, content={"schema": SCHEMA})[1]["job"]["id"], lambda j: j.get("finished_at"), 60)
    j = over("HAND IN 7")
    ok("交活", (j["state"], j["content"].get("result")) == ("done", {"n": 7}), f"{j['state']} {j.get('error') or ''} {j['content'].get('result')}")
    j = over("BAD")
    ok("格式不对，退回一次再交", (j["state"], j["rejections"], j["content"].get("result")) == ("done", 1, {"n": 5}), f"{j['state']} 退回 {j['rejections']} 次 {j['content'].get('result')}")
    id, _ = ask(key)
    ok("本人回答", (c := say_yes(app, id)) == 200, c)
    goes_on(key, id)
    naps = lambda: subprocess.run(["pgrep", "-f", f"sleep {NAP}"], env=os.environ | {"LC_ALL": "C"}, capture_output=True, text=True).stdout.split()
    id = J.start(key, "LONG", content={"schema": SCHEMA})[1]["job"]["id"]
    end = time.time() + 40
    while not naps() and time.time() < end:
        time.sleep(0.3)
    before = len(naps())
    J.req("POST", f"/v1/jobs/{id}/cancel", key)
    end = time.time() + 15
    while (naps() or os.path.exists(f"{L}/bob/state/jobs/{id}.json")) and time.time() < end:
        time.sleep(0.3)
    ok("做到一半取消，它跑的命令也停了", before and not naps() and J.job(key, id)["state"] == "canceled", f"取消前 {before} 个，取消后 {len(naps())} 个")


def case_minute():
    """The owner answers after Codex has unloaded the session."""
    key, app = up()
    id, s = ask(key)
    ok("Codex 把闲着的会话卸掉了", (t := asleep(s)) is not None, f"{t} 秒")
    ok("本人回答", (c := say_yes(app, id)) == 200, c)
    goes_on(key, id)


def case_days():
    """The owner answers after the session has long stopped counting as online."""
    key, app = up(IMBO_FAULT_INJECT="short-stay")
    id, s = ask(key)
    ok("会话早已不算在线", asleep(s) is not None and offline(s), "")
    time.sleep(20)
    j = J.job(key, id)
    ok("还在等本人，没有算失败", j["state"] == "waiting", f"{j['state']} {j.get('error') or ''}")
    ok("本人回答", (c := say_yes(app, id)) == 200, c)
    goes_on(key, id)


def case_server():
    """Codex's background server was stopped while the job waited."""
    key, app = up()
    id, s = ask(key)
    subprocess.run(["codex", "app-server", "daemon", "stop"], capture_output=True, env={**os.environ, "CODEX_HOME": CODEX}, timeout=30)
    ok("Codex 的后台服务停了", not codex("thread/loaded/list").get("result"), "")
    ok("本人回答", (c := say_yes(app, id)) == 200, c)
    goes_on(key, id)


def case_busy():
    """Codex's server has started and says nothing for the next eight seconds, as on a busy computer: the job opens all the same, in one session."""
    slow, real = f"{L}/slow", shutil.which("codex")
    key, app = up(PATH=f"{slow}:{os.environ['PATH']}")
    os.makedirs(slow)
    open(f"{slow}/codex", "w").write(f"""#!/bin/sh
"{real}" "$@"; rc=$?
if [ "$1 $2 $3" = "app-server daemon start" ] && mkdir "{slow}/once" 2>/dev/null; then
  pid=$(sed 's/[^0-9]*\\([0-9]*\\).*/\\1/;q' "{CODEX}/app-server-daemon/daemon.pid")
  kill -STOP $pid; (sleep 8; kill -CONT $pid) >/dev/null 2>&1 &
fi
exit $rc
""")
    os.chmod(f"{slow}/codex", 0o755)
    id = J.start(key, "HAND IN 7", content={"schema": SCHEMA})[1]["job"]["id"]
    j = J.until(key, id, lambda j: j.get("finished_at"), 60)
    ok("Codex 忙得 8 秒不出声，活照样开、照样交", os.path.exists(f"{slow}/once") and (j["state"], j["content"].get("result")) == ("done", {"n": 7}), f"{j['state']} {j.get('error') or ''} {j['content'].get('reason') or j['content'].get('result')}")
    time.sleep(3)
    n = sum(len((codex("thread/list", archived=a).get("result") or {}).get("data", [])) for a in (False, True))
    ok("只开了一个会话", n == 1, n)


def case_gone():
    """The person archives the session while the job waits."""
    key, app = up()
    id, s = ask(key)
    asleep(s)
    codex("thread/archive", threadId=s)
    began = time.time()
    j = J.until(key, id, lambda j: j.get("finished_at"), 20)
    ok("会话被本人收走，活马上算失败", j.get("error") == "session_closed", f"{j['state']} {j.get('error') or ''} {time.time() - began:.1f}s")


def case_card():
    """Two commands in a row that need a yes, each on a card: the job waits on the card, and only there."""
    key, app = up(IMBO_FAULT_INJECT="someone-here")
    conf = open(f"{CODEX}/config.toml").read().replace('approval_policy = "never"', 'approval_policy = "on-request"\nsandbox_mode = "workspace-write"')
    open(f"{CODEX}/config.toml", "w").write(conf)
    id = J.start(key, "MARK", content={"schema": SCHEMA})[1]["job"]["id"]
    seen = []
    for n in (1, 2):
        j = J.until(key, id, lambda j: j["state"] == "waiting" and j["question"]["n"] == n, 30)
        q = J.req("GET", f"/v1/programs/jobs/{id}", app)[1]["job"]["questions"][-1]
        card = next((a for a in J.req("GET", "/v1/asks", app)[1]["asks"] if a.get("allow") is None and not a.get("ended_at")), {})
        ok(f"第 {n} 条命令：活在等，问题连着那张卡片", j["state"] == "waiting" and q.get("ask_id") == card.get("id") is not None, f"{j['state']} {q}")
        J.req("POST", f"/v1/asks/{card.get('id')}/answer", app, {"allow": n == 1})
        q = J.req("GET", f"/v1/programs/jobs/{id}", app)[1]["job"]["questions"][-1]
        seen.append((q["n"], q.get("allow"), q.get("by")))
    j = J.until(key, id, lambda j: j.get("finished_at"), 30)
    all = J.req("GET", f"/v1/programs/jobs/{id}", app)[1]["job"]["questions"]
    ok("答一张收一问，没有多出来的问题", seen == [(1, True, "app"), (2, False, "app")] and len(all) == 2 and j["state"] == "done", f"{seen} 共 {len(all)} 问 {j['state']}")


def case_reminder():
    """A session that stopped without handing in is reminded, asleep or not."""
    key, app = up()
    id = J.start(key, "FORGET", content={"schema": SCHEMA})[1]["job"]["id"]
    J.until(key, id, lambda j: j.get("state") == "working", 60)
    ok("Codex 把闲着的会话卸掉了", (t := asleep(held(id)["session"])) is not None, f"{t} 秒")
    j = J.until(key, id, lambda j: j.get("finished_at"), 60)
    ok("睡着的会话也催得到", j.get("error") == "gave_up" and j["content"].get("reason") == "reminded", f"{j['state']} {j.get('error') or ''} {j['content'].get('reason')}")


def main():
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for name in want or cases:
        J.CASE, J.STEP = f"codex-{name}", 0
        OUT.clear()
        HEARD.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0}")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-codex-jobs-{name}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
