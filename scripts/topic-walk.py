#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""Three real sessions in a channel: `web` is asked to open a topic and bring
`api` in, the two settle it, it closes with what came of it. `design` listens
in the channel and nobody asks it anything.

    . crates/scripts/local-env.sh
    crates/scripts/topic-walk.py claude|codex|codex-fake

claude      Claude Code, signed in with $KEEP_ANTHROPIC_BASE_URL and
            $KEEP_ANTHROPIC_AUTH_TOKEN (local-env.sh clears the names without
            KEEP_), on $CLAUDE_MODEL
codex       Codex, signed in with $CODEX_AUTH, ~/.codex/auth.json when unset,
            on $CODEX_MODEL. The file is linked, not copied: a copy that renews
            itself signs the original out.
codex-fake  Codex on a model with its answers written here: no sign-in, no cost

Prints eight checks, then what each session was told, called and said. A Codex
turn that ends in an error stops it with Codex's own words. Everything is in
$L, deleted at the end; exits 1 when a check failed.
"""

import fcntl
import glob
import http.server
import importlib.util
import json
import os
import pty
import re
import signal
import struct
import subprocess
import sys
import termios
import threading
import time
import uuid

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("channel", os.path.join(HERE, "channel-tests.py"))
T = importlib.util.module_from_spec(spec)
spec.loader.exec_module(T)
P, L = T.P, T.L
HOW = sys.argv[1] if len(sys.argv) > 1 else ""
CODEX = os.environ["CODEX_HOME"]
AUTH = os.path.expanduser(os.environ.get("CODEX_AUTH") or "~/.codex/auth.json")
ASK = "@web 登录失败时页面一律写「网络错误」，其实接口给了原因。你就这条开个话题，把 bob 的 api 会话拉进来，你们两个对清楚每种失败该显示什么字，定下来以后收尾，结论写给没跟着看的人。先只定文案，不改代码。"
FILES = {
    "web/login.tsx": "export async function login(email: string, password: string) {\n  const r = await fetch('/v1/login', { method: 'POST', body: JSON.stringify({ email, password }) })\n  if (!r.ok) throw new Error('网络错误')\n  return r.json()\n}\n",
    "api/login.py": "# POST /v1/login\nREASONS = {\n    'bad-password': (401, '邮箱或密码不对'),\n    'locked': (423, '试错 5 次，锁 15 分钟，返回里带 retry_after_s'),\n    'not-verified': (403, '邮箱还没验证'),\n}\n# 失败时返回 {\"type\": <上面的键>, \"retry_after_s\": <只有 locked 有>}\n",
    "design/README.md": "登录页的视觉稿在这里维护。\n",
}
NAMES = [f.split("/")[0] for f in FILES]
KEPT, LIVE, RESULT = [], {}, []
# What the caller's own agent session and account left here stays out.
ENV = {k: v for k, v in os.environ.items() if k not in ("AI_AGENT", "AGENT", "ZDOTDIR") and not k.startswith(("CLAUDE", "ANTHROPIC", "KEEP_"))}


def check(what, good, got=""):
    RESULT.append(bool(good))
    print(f"{'PASS' if good else 'FAIL'} {what}" + ("" if good else f"\n     {got}"), flush=True)


def text(item):
    c = item.get("content")
    return c if isinstance(c, str) else "".join(p.get("text", "") for p in c or [])


def work(name):
    return os.path.realpath(f"{L}/work/{name}")


def wait(what, f, limit):
    t = time.time()
    while time.time() - t < limit:
        v = f()
        if v:
            print(f"{what}: {time.time() - t:.0f} s", flush=True)
            return v
        if HOW != "claude":
            stop_on_error()
        time.sleep(0.5)
    print(f"{what}: not within {limit} s", flush=True)


# ---- Claude Code

def claude_home():
    d = f"{L}/claude-bob"
    os.makedirs(d, exist_ok=True)
    os.makedirs(f"{L}/home", exist_ok=True)
    # DISABLE_AUTOUPDATER: without it Claude Code installs itself over the one in use.
    ENV.update({"HOME": f"{L}/home", "IMBO_HOME": f"{L}/bob", "CLAUDE_CONFIG_DIR": d, "DISABLE_AUTOUPDATER": "1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
                "TERM": "xterm-256color", **{f"XDG_{n}_HOME": f"{L}/home/{n.lower()}" for n in ("CONFIG", "CACHE", "DATA", "STATE")},
                **{k: os.environ[f"KEEP_{k}"] for k in ("ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN")}})
    json.dump({"hasCompletedOnboarding": True, "theme": "dark", "bypassPermissionsModeAccepted": True, "officialMarketplaceAutoInstallAttempted": True,
               "officialMarketplaceAutoInstalled": True, "projects": {work(n): {"hasTrustDialogAccepted": True, "hasCompletedProjectOnboarding": True} for n in NAMES}},
              open(f"{d}/.claude.json", "w"))
    json.dump({"permissions": {"defaultMode": "bypassPermissions"}, "skipDangerousModePermissionPrompt": True, "disableRemoteControl": True,
               "remoteControlAtStartup": False, "skipWebFetchPreflight": True} | ({"model": os.environ["CLAUDE_MODEL"]} if os.environ.get("CLAUDE_MODEL") else {}),
              open(f"{d}/settings.json", "w"))
    r = subprocess.run([os.environ["I"], "dev", "connect", "claude-code"], env=ENV, capture_output=True, text=True)
    print((r.stdout + r.stderr).strip()[-300:], flush=True)


def claude_session(name):
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(work(name))
        os.execvpe("claude", ["claude", "--name", name, "等 Imbo 的消息，来了照做。现在只回一个「好」。"], ENV)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 180, 0, 0))

    def drain():
        try:
            while os.read(fd, 65536):
                pass
        except OSError:
            pass

    threading.Thread(target=drain, daemon=True).start()
    LIVE[name] = pid


def claude_told(name):
    for f in glob.glob(f"{L}/claude-bob/projects/{re.sub(r'[^A-Za-z0-9]', '-', work(name))}/*.jsonl"):
        for line in open(f):
            if not line.endswith("\n"):
                continue
            x = json.loads(line)
            c = (x.get("message") or {}).get("content")
            if x.get("type") == "user" and isinstance(c, str):
                yield "told", c
            for b in c if isinstance(c, list) else []:
                if b.get("type") == "text":
                    yield ("told" if x["type"] == "user" else "says"), b["text"]
                elif b.get("type") == "tool_use":
                    yield "calls", f"{b['name']} {json.dumps(b['input'], ensure_ascii=False)}"
                elif b.get("type") == "tool_result":
                    r = b.get("content")
                    yield "gets", r if isinstance(r, str) else "".join(p.get("text", "") for p in r or [])


# ---- Codex, and a model for it

def answer(items):
    """What the fake model does about the last Imbo message: a tool call, or words."""
    last = max((i for i, m in enumerate(items) if m.get("type") == "message" and m.get("role") == "user" and "[Imbo message #" in text(m)), default=None)
    if last is None:
        return None, "好"
    t = text(items[last])
    if any(m.get("type") == "function_call_output" for m in items[last:]):
        return None, "ok"
    n, to = int(re.search(r"\[Imbo message #(\d+)\]", t)[1]), re.search(r"with to set to (\S+?),", t)[1]
    if "@web" in t:
        return ("topics", {"action": "open", "message": n, "title": "登录失败的提示文案", "with": ["bob/api"], "body": "有哪几种失败？"}), None
    if t.startswith("[from bob · web @ 发布群 · 登录失败"):
        return ("send", {"to": to, "seen": n, "body": "三种：401、423、403。"}), None
    if t.startswith("[from bob · api @ "):
        return ("topics", {"action": "close", "topic": to, "seen": n, "body": "结论：三种失败各写各的字，代码没改。"}), None
    return None, "这条是给我的消息，和我手上的事无关，不用回。"


class Model(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["content-length"])))
        use, words = answer(req.get("input") or [])
        if use:
            name, space = use[0], None
            for t in req.get("tools", []):
                for u in t.get("tools") or [t]:
                    if (u.get("name") or "").endswith(use[0]) and "imbo" in (t.get("name") or ""):
                        name, space = u["name"], t["name"] if t.get("tools") else None
            item = {"type": "function_call", "id": "fc_" + uuid.uuid4().hex, "call_id": "call_" + uuid.uuid4().hex, "name": name, "arguments": json.dumps(use[1])}
            item |= {"namespace": space} if space else {}
        else:
            item = {"type": "message", "id": "msg_" + uuid.uuid4().hex, "role": "assistant", "content": [{"type": "output_text", "text": words}]}
        rid = "resp_" + uuid.uuid4().hex
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for e in ({"type": "response.created", "response": {"id": rid}}, {"type": "response.output_item.done", "output_index": 0, "item": item},
                  {"type": "response.completed", "response": {"id": rid, "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}):
            self.wfile.write(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n".encode())

    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"models":[],"data":[]}')

    def log_message(self, *a):
        pass


def codex_home():
    os.makedirs(CODEX, exist_ok=True)
    head = 'approval_policy = "never"\nsandbox_mode = "read-only"\n'
    if HOW == "codex-fake":
        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        head = f'model = "fake"\nmodel_provider = "fake"\n{head}\n[model_providers.fake]\nname = "fake"\nbase_url = "http://127.0.0.1:{srv.server_port}/v1"\nwire_api = "responses"\n'
    else:
        if os.environ.get("CODEX_MODEL"):
            head = f'model = "{os.environ["CODEX_MODEL"]}"\n{head}'
        os.symlink(os.path.realpath(AUTH), f"{CODEX}/auth.json")
    open(f"{CODEX}/config.toml", "w").write(head + f"""
[mcp_servers.imbo]
command = "{os.environ['I']}"
args = ["mcp"]
env_vars = ["CODEX_HOME"]
tool_timeout_sec = 600
default_tools_approval_mode = "approve"

[mcp_servers.imbo.env]
IMBO_HOME = "{L}/bob"
IMBO_HOST = "codex"
""" + "".join(f'\n[projects."{work(n)}"]\ntrust_level = "trusted"\n' for n in NAMES))
    keep(["codex", "app-server", "--listen", "unix://"], f"{L}/codex.log")
    if not wait("Codex is up", lambda: os.path.exists(f"{CODEX}/app-server-control/app-server-control.sock"), 30):
        sys.exit(open(f"{L}/codex.log").read()[-2000:])


def keep(cmd, log):
    KEPT.append(subprocess.Popen(cmd, env=ENV, stdout=open(log, "w"), stderr=subprocess.STDOUT, start_new_session=True))


def codex_session(name):
    out = f"{L}/{name}.out"
    keep([sys.executable, f"{HERE}/codex-rpc.py", "--hold", CODEX, "thread/start", json.dumps({"cwd": work(name)})], out)
    t = wait(f"{name} opens", lambda: [json.loads(x) for x in open(out) if x.startswith("{")], 30)
    LIVE[name] = t[0]["result"]["thread"]["id"]
    subprocess.run([sys.executable, f"{HERE}/codex-rpc.py", CODEX, "thread/name/set", json.dumps({"threadId": LIVE[name], "name": name})], capture_output=True, timeout=30, check=True)


def codex_record(name):
    for f in glob.glob(f"{CODEX}/sessions/**/*{LIVE[name]}*.jsonl", recursive=True):
        for line in open(f):
            if line.endswith("\n"):
                x = json.loads(line)
                yield x.get("type"), x.get("payload") or {}


def codex_told(name):
    for kind, b in codex_record(name):
        if kind != "response_item":
            continue
        if b.get("type") == "message" and b.get("role") in ("user", "assistant"):
            yield "told" if b["role"] == "user" else "says", text(b)
        elif b.get("type") in ("function_call", "custom_tool_call"):
            yield "calls", f"{b['name']} {b.get('arguments') or b.get('input')}"
        elif b.get("type") in ("function_call_output", "custom_tool_call_output"):
            o = b.get("output")
            yield "gets", o if isinstance(o, str) else json.dumps(o, ensure_ascii=False)


def stop_on_error():
    for n in LIVE:
        for kind, b in codex_record(n):
            if kind == "event_msg" and b.get("type") == "task_complete" and b.get("error"):
                sys.exit(f"{n}: this turn ended in an error, stopping. Codex says: {json.dumps(b['error'], ensure_ascii=False)}")


# ---- the walk

def main():
    home, session, told = (claude_home, claude_session, claude_told) if HOW == "claude" else (codex_home, codex_session, codex_told)
    renewed = os.path.getmtime(AUTH) if HOW == "codex" else None
    P.up("alice:bob", IMBO_PUSH_LOG_ONLY="1")
    for line in open(f"{L}/ids.tsv"):
        if "\t" in line:
            T.A[line.split("\t")[0]] = int(line.split("\t")[1])
    for w in ("alice", "bob"):
        T.APP[w] = P.app_token(f"{w}@imbo.test")
    for f, s in FILES.items():
        os.makedirs(os.path.dirname(f"{L}/work/{f}"), exist_ok=True)
        open(f"{L}/work/{f}", "w").write(s)
    home()
    for n in NAMES:
        session(n)
    ids = wait("all three are on Imbo", lambda: (lambda r: r if len(r) == 3 else None)(dict((t, str(i)) for t, i in T.sql(
        "SELECT a.title, a.id FROM agents a JOIN devices d ON d.id = a.device_id WHERE a.title = ANY(%s) AND a.online AND d.api = 2", NAMES))), 90)
    if not ids:
        sys.exit(f"{T.sql('SELECT title, tool, online FROM agents')}\n{open(f'{L}/bob/daemon.log').read()[-2000:]}")
    g, _ = T.group("发布群", "bob")
    c = T.channel(g, "登录")
    for n in ("web", "design"):
        T.do("PUT", f"/v1/conversations/{c}/sessions/{ids[n]}", "bob")
    m = T.said("alice", c, ASK)
    t = wait("web opened the topic", lambda: T.sql("SELECT id FROM conversations WHERE root_id = %s", m), 240)
    if t:
        t = t[0][0]
        wait("it closed", lambda: T.chat("alice", t)["state"] == "closed", 480)
        time.sleep(5 if HOW == "codex-fake" else 30)  # design may still answer
        report({i: n for n, i in ids.items()}, c, t, told)
    else:
        check("web opened the topic", False)
    for n in NAMES:
        print(f"\n== {n}")
        for kind, s in told(n):
            if not s.startswith(("<system", "<environment", "<user_", "# AGENTS")):
                print(f"[{kind}] {s[:1500]}")
    if renewed:
        print("\nthe sign-in file", f"was renewed, written back to {AUTH}" if os.path.getmtime(AUTH) != renewed else "was left as it was")


def report(name, c, t, told):
    v = T.chat("alice", t)
    got = lambda q: sorted(n for n, in T.sql("SELECT a.title FROM deliveries d JOIN agents a ON a.id = d.agent_id WHERE d.message_id = %s", q["id"]))
    who = lambda q: name.get(str((q["from"].get("agent") or {}).get("id")), q["from"]["name"])
    said = {w: [q for q in T.page("alice", x, "?limit=100") if not q.get("event")] for w, x in (("topic", t), ("channel", c))}
    for w, ms in said.items():
        print(f"\n== in the {w}")
        for q in ms:
            print(f"#{q['id']} {who(q)} (to {got(q)}{', outcome' if q.get('closes') else ''}): {q['body']}")
    came = {n: [s for k, s in told(n) if k == "told" and "[Imbo message #" in s] for n in NAMES}
    opened = [s for k, s in told("web") if k == "calls" and "topics" in s and re.search(r'action"?: ?"open"', s)]
    print()
    check("web opened it with the topics tool, at the first try", len(opened) == 1, opened)
    check("web and api are in it, nobody else", sorted(name.get(s["id"], s["id"]) for s in v["sessions"]) == ["api", "web"], v["sessions"])
    check("what api got says where: the group and the topic", any(f"bob · web @ 发布群 · {v['title']}" in s for s in came["api"]), came["api"])
    check("api answered in it", any(who(q) == "api" for q in said["topic"]), said["topic"])
    check("what was said in it went to those in it only", all("design" not in got(q) for q in said["topic"]), [got(q) for q in said["topic"]])
    check("web closed it, the outcome is in the channel", v["state"] == "closed" and [who(q) for q in said["channel"] if q.get("closes")] == ["web"], v.get("closed"))
    check("design got the outcome and nothing else", len(came["design"]) == 1 and v["state"] == "closed" and v["closed"]["body"][:20] in came["design"][0], came["design"])
    check("design said nothing", not any(who(q) == "design" for ms in said.values() for q in ms))


if __name__ == "__main__":
    if HOW not in ("claude", "codex", "codex-fake"):
        sys.exit(__doc__)
    try:
        main()
    finally:
        for p in reversed(KEPT):
            if p.poll() is None:
                p.send_signal(signal.SIGTERM)
                try:
                    p.wait(8)
                except subprocess.TimeoutExpired:
                    p.kill()
        for pid in LIVE.values() if HOW == "claude" else ():
            for s in (signal.SIGTERM, signal.SIGKILL):
                try:
                    os.kill(pid, s)
                    time.sleep(1.5)
                    if os.waitpid(pid, os.WNOHANG)[0]:
                        break
                except (ProcessLookupError, ChildProcessError):
                    break
        subprocess.run(["sh", f"{HERE}/local-env.sh", "down"], capture_output=True)
        print(f"\n{sum(RESULT)} passed, {len(RESULT) - sum(RESULT)} failed")
    sys.exit(0 if len(RESULT) == 8 and all(RESULT) else 1)
