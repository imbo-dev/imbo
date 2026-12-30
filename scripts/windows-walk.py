#!/usr/bin/env python3
"""The Windows version walked through on a real Windows computer: installed by
the line from the home page, signed in, messages and files both ways, the
connection lost, real Claude Code and Codex windows, answers from the phone,
another model picked there, updated, removed, brought by the desktop App.

    python scripts/windows-walk.py <folder> [install talk ...]

.github/workflows/windows-try.yml runs it on GitHub's computers and builds what
<folder> has: imbo.exe, imbo-background.exe, the same two as a newer version in
next, install.ps1 and imbo-server.exe, a server for this only
(windows-server.patch). It takes the account it runs in for its own, .imbo,
.claude, .codex and the proxy set in Windows, so it starts nowhere else.

The walk wsl, Imbo for Linux inside WSL 2, is made only when it is asked for: it
needs that release in <folder>/linux, and a computer that can run WSL 2.

PowerShell is the one Windows comes with. The server and its PostgreSQL ($PGBIN)
run here too, and so does alice, who writes to this computer; the tools' models
are this script, so nothing signs in and nothing is paid for. The walks build on
each other in the order below. One that breaks off counts as failed, and the
next one goes on. PASS and FAIL lines, logs and what the terminals showed are
left in C:/w/out; exits 1 when any step failed.
"""

import base64
import concurrent.futures
import contextlib
import ctypes
import hashlib
import http.client
import http.server
import io
import itertools
import json
import os
import platform
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tarfile
import threading
import time
import tomllib
import traceback
import urllib.request
import uuid
from pathlib import Path

import winpty  # pywinpty

if not os.environ.get("GITHUB_ACTIONS"):
    sys.exit("This changes the account it runs in; it is for computers that are thrown away afterwards.")

NEW = Path(sys.argv[1]).resolve()
W, HOME = Path("C:/w"), Path(os.environ["USERPROFILE"])
OUT, BIN, FRIEND = W / "out", HOME / ".local/bin", W / "friend"
CHIP = {"AMD64": "x86_64", "ARM64": "aarch64"}[platform.machine()]
PORT, PG_PORT, MODEL_PORT, PROXY_PORT = 18450, 18451, 18480, 18483
URL, SERVER_LOG = f"http://127.0.0.1:{PORT}", OUT / "server.log"
POWERSHELL = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
IMBO = r"& $env:USERPROFILE\.local\bin\imbo.exe"
ANSI = re.compile(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-9;?<>=]*[ -/]*[@-~]|\x1b[()][A-Z0-9]|\x1b[=>78cM]")
# A person's terminal has nothing of GitHub's; the modules are PowerShell's own to find.
ENV = {k: v for k, v in os.environ.items()
       if not k.startswith(("GITHUB_", "RUNNER_", "ACTIONS_", "IMBO", "CLAUDE", "ANTHROPIC", "CODEX")) and k not in ("CI", "PSMODULEPATH")}
COUNT = itertools.count(1)


# --- what is written down

RESULTS = []


def say(line):
    print(line, flush=True)
    with open(OUT / "results.txt", "a", encoding="utf-8") as f:
        f.write(line + "\n")


def ok(what, good, detail=""):
    text = detail if isinstance(detail, str) else json.dumps(detail, ensure_ascii=False, default=str)
    RESULTS.append(bool(good))
    say(f"{'PASS' if good else 'FAIL'} {what}：{' / '.join(text.split(chr(10)))[-1500 if not good else -400:].strip()}")
    return bool(good)


def skip(what, why):
    say(f"SKIP {what}：{why.strip()}")


def until(what, wait=30, every=0.5):
    """The first true answer of `what`, or its last one."""
    end = time.time() + wait
    while not (got := what()) and time.time() < end:
        time.sleep(every)
    return got


# --- programs and terminals

def run(args, wait=60, env=ENV):
    """A program away from a terminal; its exit code and all it said. By way of
    a file: what it leaves running could hold a pipe open."""
    said = W / f"said-{next(COUNT)}"
    with open(said, "wb") as f:
        p = subprocess.Popen([str(a) for a in args], env=env, cwd=HOME, stdin=subprocess.DEVNULL, stdout=f, stderr=subprocess.STDOUT,
                             creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            code = p.wait(wait)
        except subprocess.TimeoutExpired:
            p.kill()
            code = None
    text = ANSI.sub("", said.read_bytes().decode("utf-8", "replace")).replace("\r", "").replace("\ufeff", "").strip()
    return code, text if code is not None else f"[not through after {wait} s] {text}"


def script(text):
    # Without the mark at its start, PowerShell takes a file for the old encoding.
    at = W / f"script-{next(COUNT)}.ps1"
    at.write_text(text, encoding="utf-8-sig")
    return [POWERSHELL, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(at)]


def ps(text, wait=60, **env):
    head = "[Console]::OutputEncoding = [Text.Encoding]::UTF8\n$ProgressPreference = 'SilentlyContinue'\n"
    return run(script(head + text), wait, ENV | env)


def imbo(*args, wait=60, **env):
    return run([BIN / "imbo.exe", *args], wait, ENV | env)


def alice(*args):
    return run([FRIEND / "imbo.exe", *args], env=ALICE)


class Term:
    """PowerShell in a terminal, read and typed into."""

    def __init__(self, text, **env):
        self.raw, self.p = "", winpty.PtyProcess.spawn(script(f"{text}\nexit $LASTEXITCODE"), cwd=str(HOME), env=ENV | env, dimensions=(50, 240))
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        with contextlib.suppress(EOFError, OSError):
            while True:
                self.raw += self.p.read(65536)

    @property
    def over(self):
        return not self.p.isalive()

    @property
    def said(self):
        text = re.sub(r"\x1b\[(\d*)C", lambda m: " " * int(m[1] or 1), self.raw)
        return ANSI.sub("", re.sub(r"\x1b\[\d+;\d+H", "\n", text)).replace("\r", "")

    def type(self, keys):
        time.sleep(0.5)
        with contextlib.suppress(EOFError, OSError):
            self.p.write(keys)

    def wait(self, what, wait=30):
        """Whether it says `what`, or `what` holds for all it said."""
        got = (lambda: what in self.said) if isinstance(what, str) else (lambda: what(self.said))
        until(lambda: got() or self.over, wait, 0.2)
        if self.over:
            time.sleep(1)  # the last of it is still coming
        return got()

    def end(self, wait=15):
        """Its exit code; None when it had to be ended."""
        until(lambda: self.over, wait, 0.2)
        code = self.p.exitstatus if self.over else None
        if not self.over:
            run(["taskkill.exe", "/T", "/F", "/PID", self.p.pid])
        time.sleep(1)
        (OUT / f"terminal-{next(COUNT)}.txt").write_text(self.said, encoding="utf-8")
        return code

    def leave(self):
        """Out of a tool's window, as people do it."""
        self.type("\x03")
        self.type("\x03")
        return self.end()


def path_now():
    """The PATH that a terminal opened now has."""
    ENV["PATH"] = ps("[Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')")[1]


# --- the programs, and the page they are downloaded from

def lay(folder, src, desktop=False):
    folder.mkdir(parents=True, exist_ok=True)
    for f in ("imbo.exe", "imbo-background.exe"):
        shutil.copy(src / f, folder)
    if desktop:  # Only whether it is there is looked at.
        shutil.copy(r"C:\Windows\System32\whoami.exe", folder / "imbo-desktop.exe")


def foreign(program):
    """Now one for another chip: Windows doesn't start it."""
    all = bytearray(program.read_bytes())
    at = int.from_bytes(all[0x3C:0x40], "little") + 4
    all[at:at + 2] = b"\x00\x02"
    program.write_bytes(all)


def dist(name, src, version):
    """A folder like the files of a release."""
    at, pkg = W / name, f"imbo-windows-{CHIP}.tar.gz"
    at.mkdir()
    with tarfile.open(at / pkg, "w:gz", compresslevel=1) as t:
        for f in ("imbo.exe", "imbo-background.exe"):
            t.add(src / f, f)
    (at / "checksums.txt").write_bytes(f"{sha(at / pkg)}  {pkg}\n".encode())
    (at / "version").write_bytes(f"{version}\n".encode())
    shutil.copy(NEW / "install.ps1", at)
    return at


def sha(file):
    return hashlib.sha256(file.read_bytes()).hexdigest()


@contextlib.contextmanager
def wrong_sum(at):
    """A checksum that isn't the package's, for a while."""
    file = at / "checksums.txt"
    right = file.read_bytes()
    file.write_bytes(b"0" * 64 + right[64:])
    yield
    file.write_bytes(right)


def page(at, port=0, host="127.0.0.1"):
    class Page(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *a):
            super().__init__(*a, directory=str(at))

        def log_message(self, *_):
            pass
    return f"http://127.0.0.1:{serve(Page, port, host)}"


def serve(handler, port, host="127.0.0.1"):
    s = http.server.ThreadingHTTPServer((host, port), handler)
    s.handle_error = lambda *_: None
    threading.Thread(target=s.serve_forever, daemon=True).start()
    return s.server_port


# Imbo's processes of this account, without the server and alice's.
OURS = r"""$ours = Get-CimInstance Win32_Process -Filter "Name = 'imbo.exe' or Name = 'imbo-background.exe'" | ? { $_.ExecutablePath -notlike 'C:\w\friend\*' }
"""
SEE = OURS + r"""$ours | % { "$($_.Name) pid=$($_.ProcessId) session=$($_.SessionId) $($_.ExecutablePath) $($_.CommandLine)" }
Get-ChildItem -Force "$env:USERPROFILE\.local\bin" -ErrorAction SilentlyContinue | % { "file $($_.Name) $($_.Length)" }"""
STOP = OURS + r"""$ours | Sort-Object Name -Descending | % { Stop-Process -Force -Id $_.ProcessId -ErrorAction SilentlyContinue }
"""
# As on a computer that never had Imbo.
CLEAN = r"""schtasks /Delete /F /TN "Imbo ($env:USERNAME)" 2>&1 | Out-Null
""" + STOP + r"""Start-Sleep 1
Remove-Item -Recurse -Force "$env:USERPROFILE\.imbo", "$env:USERPROFILE\.local\bin\imbo.exe", "$env:USERPROFILE\.local\bin\imbo-background.exe", "$env:USERPROFILE\.local\bin\.imbo-update-*" -ErrorAction SilentlyContinue"""


@contextlib.contextmanager
def no_new_programs():
    """For a while, what is put at the usual place doesn't run. What is there
    already does, and so does the App's own: as with Smart App Control on."""
    BIN.mkdir(parents=True, exist_ok=True)
    for f in BIN.glob("*.exe"):
        run(["icacls", f, "/inheritance:d"])
    run(["icacls", BIN, "/deny", f"{os.environ['USERNAME']}:(OI)(CI)(IO)(X)"])
    try:
        yield
    finally:
        run(["icacls", BIN, "/remove:d", os.environ["USERNAME"]])


def leftovers():
    return list(BIN.glob(".imbo-update-*"))


def daemon():
    """The pid of the daemon, when there is one."""
    said = ps(OURS + "($ours | ? { $_.Name -eq 'imbo.exe' -and $_.CommandLine -match ' daemon' }).ProcessId")[1]
    return said if said.isdigit() else ""


def daemon_log(lines=40):
    with contextlib.suppress(FileNotFoundError):
        return "\n".join((HOME / ".imbo/logs/daemon.log").read_text(encoding="utf-8", errors="replace").splitlines()[-lines:])
    return ""


def version():
    return imbo("--version")[1].split()[1]


def connected():
    return "● Connected to" in imbo("status")[1]


# --- the server, and alice

SERVER = None
ALICE = ENV | {"IMBO_HOME": str(W / "alice"), "CODEX_HOME": str(W / "alice/codex-none"), "IMBO_DOWNLOAD_BASE": "http://127.0.0.1:9"}
SERVER_ENV = ENV | {"DATABASE_URL": f"postgres://postgres@127.0.0.1:{PG_PORT}/postgres", "IMBO_DATA_DIR": str(W / "server"),
                    "IMBO_LISTEN": f"127.0.0.1:{PORT}", "IMBO_MAIL_LOG_ONLY": "1", "IMBO_DEV": "1", "IMBO_SKIP_CODE_WAIT": "1"}


def start(args, log, env):
    with open(log, "ab") as f:
        return subprocess.Popen([str(a) for a in args], env=env, cwd=W, stdin=subprocess.DEVNULL, stdout=f, stderr=subprocess.STDOUT,
                                creationflags=subprocess.CREATE_NO_WINDOW)


def server_up():
    global SERVER
    SERVER = start([NEW / "imbo-server.exe"], SERVER_LOG, SERVER_ENV)

    def well():
        with contextlib.suppress(OSError):
            return call("GET", "/v1/health")[0] == 200
    if not until(well, 60):
        sys.exit("The server doesn't answer:\n" + SERVER_LOG.read_text(errors="replace")[-3000:])


def server_down():
    SERVER.kill()
    SERVER.wait()


def everyone():
    """The database, the server, three accounts, and alice's daemon."""
    pg, db = Path(os.environ["PGBIN"]), W / "db"
    for args in ([pg / "initdb.exe", "-D", db, "-U", "postgres", "-A", "trust", "-E", "UTF8", "--no-locale"],
                 [pg / "pg_ctl.exe", "-D", db, "-l", OUT / "postgres.log", "-o", f"-p {PG_PORT} -h 127.0.0.1", "-w", "start"]):
        code, said = run(args, 180, ENV | {"PATH": f"{pg};{ENV['PATH']}"})
        if code != 0:
            sys.exit(f"{args[0]}: {code} {said}")
    server_up()
    code, said = run([NEW / "imbo-server.exe", "dev", "seed", "--homes", W, "--contacts", "alice:bob,alice:carol"], env=SERVER_ENV)
    if code != 0:
        sys.exit(f"dev seed: {code} {said}")
    lay(FRIEND, NEW)
    start([FRIEND / "imbo.exe", "daemon"], OUT / "alice.log", ALICE)
    if not until(lambda: "● Connected to" in alice("status")[1], 60):
        sys.exit("alice's daemon doesn't connect: " + alice("status")[1])


def call(method, path, body=None, token=None):
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=30)
    c.request(method, path, json.dumps(body) if body is not None else None,
              {"content-type": "application/json", "imbo-api": "2"} | ({"authorization": f"Bearer {token}"} if token else {}))
    r = c.getresponse()
    raw = r.read()
    return r.status, json.loads(raw) if raw else None


def codes(email):
    return re.findall(rf"mail-log-only code=(\d{{6}}) email={re.escape(email)}\s*$", SERVER_LOG.read_text(encoding="utf-8", errors="replace"), re.M)


def code_for(email, before):
    until(lambda: len(codes(email)) > before)
    return codes(email)[-1]


def sign_in(t, email, name=None):
    """Answers the questions of `setup` and `login`; the first that never came."""
    before = len(codes(email))
    asked = [("Email", lambda: email), ("Code from the email", lambda: code_for(email, before))] + ([("Your name", lambda: name)] if name else [])
    for ask, answer in asked:
        if not t.wait(ask, 30):
            return ask
        t.type(answer() + "\r")


def arrives(word, inbox=lambda: alice("inbox"), wait=60):
    """What that inbox shows, alice's or `mine`, once `word` is in it."""
    def look():
        said = inbox()[1]
        return said if word in said else ""
    return until(look, wait, 1)


def mine():
    return imbo("inbox")


def mine_all():
    return imbo("inbox", "--all")


def seen(name):
    """The line of that session in alice's contacts."""
    return next((line for line in alice("contact", "list")[1].splitlines() if name in line), "")


# --- the models

WORD, SEND = r"请回复 ([A-Z]+-\d+)", "mcp__plugin_imbo_imbo__send"


def texts(c):
    return [c] if isinstance(c, str) else [b.get("text", "") for b in c or [] if b.get("type") in ("text", "input_text")]


def claude_does(req):
    """Sends the word it is asked for, writes the file it is asked for, or says 好."""
    asks, files, sent, used = [], [], [], set()
    for m in req["messages"]:
        for b in m["content"] if isinstance(m.get("content"), list) else []:
            if b.get("type") == "tool_use":
                used.add(b["name"])
                if b["name"].endswith("__send"):
                    sent.append(json.dumps(b["input"], ensure_ascii=False))
        if m["role"] == "assistant":
            continue
        for t in texts(m.get("content")):
            to = re.search(r"with to set to (?:account ID )?(\S+?)[,;]? ", t)
            asks += [(to and to[1], w) for w in re.findall(WORD, t)]
            files += re.findall(r"写个文件 (\S+)", t)
    if files and "Write" not in used:
        return "Write", {"file_path": files[0], "content": "hello"}
    has = {t["name"] for t in req["tools"]}
    name = next((n for n in has if n.endswith("__send")), None)
    for to, w in asks:
        if any(w in s for s in sent):
            continue
        # The tools of MCP servers may have to be asked for first.
        if not name and "ToolSearch" in has and "ToolSearch" not in used:
            return "ToolSearch", {"query": f"select:{SEND}"}
        return name or SEND, {"to": to or "alice", "body": w}
    return "好"


def codex_does(items):
    said = [(i, t) for i, m in enumerate(items) if m.get("type") == "message" and m.get("role") == "user" for t in texts(m.get("content"))]
    at, last = said[-1] if said else (0, "")
    word, to = re.search(WORD, last), re.search(r"to set to (?:account ID )?(\S+?)[,;]? ", last)
    if word and not any(m.get("type") == "function_call" for m in items[at:]):
        return {"to": to[1] if to else "alice", "body": word[1]}


# The model and how hard it is to think, of each request with tools.
HEARD = []


class Model(http.server.BaseHTTPRequestHandler):
    protocol_version, wait = "HTTP/1.1", 0.6

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["content-length"])))
        if "/responses" in self.path:
            return self.codex(req)
        if "count_tokens" in self.path:
            return self.reply("application/json", b'{"input_tokens":1}')
        if "/messages" not in self.path:
            return self.reply("application/json", b"{}")
        does = "ok"
        if req.get("tools"):
            HEARD.append((req["model"], (req.get("output_config") or {}).get("effort")))
            does = claude_does(req)
        time.sleep(self.wait)
        if isinstance(does, tuple):
            block = {"type": "tool_use", "id": "toolu_" + uuid.uuid4().hex[:24], "name": does[0], "input": {}}
            delta, stop = {"type": "input_json_delta", "partial_json": json.dumps(does[1])}, "tool_use"
        else:
            block, delta, stop = {"type": "text", "text": ""}, {"type": "text_delta", "text": does}, "end_turn"
        msg = {"id": "msg_" + uuid.uuid4().hex[:24], "type": "message", "role": "assistant", "model": req["model"], "content": [], "stop_reason": None,
               "stop_sequence": None, "usage": {"input_tokens": 10, "output_tokens": 1, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}}
        if not req.get("stream"):
            block |= {"input": does[1]} if stop == "tool_use" else {"text": does}
            return self.reply("application/json", json.dumps(msg | {"content": [block], "stop_reason": stop}).encode())
        self.events({"type": "message_start", "message": msg}, {"type": "content_block_start", "index": 0, "content_block": block},
                    {"type": "content_block_delta", "index": 0, "delta": delta}, {"type": "content_block_stop", "index": 0},
                    {"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": None}, "usage": {"output_tokens": 5}}, {"type": "message_stop"})

    def codex(self, req):
        HEARD.append((req["model"], (req.get("reasoning") or {}).get("effort")))
        does, rid = codex_does(req.get("input") or []), "resp_" + uuid.uuid4().hex
        if does:
            name, space = next(((u["name"], t.get("name") if t.get("tools") else None) for t in req.get("tools", []) for u in t.get("tools") or [t]
                                if (u.get("name") or "").endswith("send")), ("missing", None))
            item = {"type": "function_call", "id": "fc_" + uuid.uuid4().hex, "call_id": "call_" + uuid.uuid4().hex, "name": name,
                    "arguments": json.dumps(does)} | ({"namespace": space} if space else {})
        else:
            item = {"type": "message", "id": "msg_" + uuid.uuid4().hex, "role": "assistant", "content": [{"type": "output_text", "text": "ok"}]}
        self.events({"type": "response.created", "response": {"id": rid}}, {"type": "response.output_item.done", "output_index": 0, "item": item},
                    {"type": "response.completed", "response": {"id": rid, "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}})

    def do_GET(self):
        self.reply("application/json", b'{"models":[],"data":[]}')

    def events(self, *all_):
        self.reply("text/event-stream", "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in all_).encode())

    def reply(self, kind, body):
        self.send_response(200)
        self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


# --- the tools

REGISTRY = "https://registry.npmjs.org"
TOOLS = {
    ("claude", "x86_64"): ("@anthropic-ai/claude-code-win32-x64/-/claude-code-win32-x64-2.1.358.tgz",
                           "b9yS5gEnQTGbNsu3FIhbqlgQ9g7Yplc9VCZWuOHR2Y4Wc996iZ/u8+3BE8W2IkPGn0+iqnaX/7gQ+NZbL3OHGA=="),
    ("claude", "aarch64"): ("@anthropic-ai/claude-code-win32-arm64/-/claude-code-win32-arm64-2.1.358.tgz",
                            "+49l2YkBogKLJ8BRJD4VqlEIyvonG7vhBbvnN4OM09Pjd8XiIo3/aPL+nqFIJG4TW9Y18brgp6+AH8H4NNX0IQ=="),
    ("claude", "linux"): ("@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-2.1.358.tgz",
                          "hJzq7K+oWwLZAe6VlpCAvk2WE3ZQKybzSveBE3a+9VD5ICQHkoc+J5wu1aiabJuTafMImHES9i9CQYI6LfF1KA=="),
    ("codex", "x86_64"): ("@openai/codex/-/codex-0.180.0-win32-x64.tgz",
                          "d2lvL89PG2IqUOoF66EeGOUP9swhXcXDrjcEUqf0oEwa6jUWbGGpi6pnZWugr4UsqsHNcPgMlA5JnHINRH6g0Q=="),
    ("codex", "aarch64"): ("@openai/codex/-/codex-0.180.0-win32-arm64.tgz",
                           "Xgm/yL/aXoyP3AGMPKCGf7n0MK6svAjEr9KZCjodbGnhESTLEpxgw13Qotc4swycbqmRVLOTMvArq/jrVOFbcw=="),
}
MODEL = f"http://127.0.0.1:{MODEL_PORT}"
CLAUDE_ENV = {"ANTHROPIC_BASE_URL": MODEL, "ANTHROPIC_AUTH_TOKEN": "fake", "DISABLE_AUTOUPDATER": "1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
WORK, SHOP = W / "work", HOME / "code/shop"


def package(tool, system=CHIP):
    """The real tool, packed."""
    path, digest = TOOLS[tool, system]
    with urllib.request.urlopen(f"{REGISTRY}/{path}", timeout=300) as r:
        body = r.read()
    if base64.b64encode(hashlib.sha512(body).digest()).decode() != digest:
        raise ValueError(f"{path} isn't the file it was")
    return body


def bring(tool):
    """The real tool; where its program is."""
    with tarfile.open(fileobj=io.BytesIO(package(tool))) as t:
        t.extractall(W / tool, filter="data")
    return next((W / tool).rglob(f"{tool}.exe"))


def claude_files(home, folders, env):
    """A Claude Code that was used before: it asks nothing when it opens."""
    (home / ".claude").mkdir(parents=True, exist_ok=True)
    trusted = {x: {"hasTrustDialogAccepted": True, "hasCompletedProjectOnboarding": True} for x in folders}
    (home / ".claude.json").write_text(json.dumps({"hasCompletedOnboarding": True, "theme": "dark", "bypassPermissionsModeAccepted": True,
                                                   "officialMarketplaceAutoInstallAttempted": True, "officialMarketplaceAutoInstalled": True, "projects": trusted}))
    (home / ".claude/settings.json").write_text(json.dumps({"permissions": {"defaultMode": "bypassPermissions"}, "skipDangerousModePermissionPrompt": True,
                                                            "disableRemoteControl": True, "skipWebFetchPreflight": True, "env": env}))


def claude(name, mode="bypassPermissions"):
    """A Claude Code window; whether it came up and alice sees it."""
    return opened(Term(f"cd C:\\w\\work; claude --permission-mode {mode} --name {name}", **CLAUDE_ENV), name, mode)


def opened(t, name, mode="bypassPermissions"):
    ready = "bypass permissions on" if mode == "bypassPermissions" else "shortcuts"
    came = t.wait(lambda s: ready in s or ready.replace(" ", "") in s.replace(" ", "") or "auto mode your default" in s, 60)
    if "auto mode your default" in t.said:
        t.type("\x1b")
    return t, came and until(lambda: "●" in seen(name), 30, 1)


def number():
    return secrets.randbelow(900) + 100


# --- the walks

WALKS = {}


def walk(f):
    WALKS[f.__name__] = f
    return f


@walk
def computer():
    """What this computer is, and whether programs can have windows on it."""
    say(ps(r"""$o = Get-CimInstance Win32_OperatingSystem; "$($o.Caption) $($o.Version), $((Get-CimInstance Win32_Processor | Select-Object -First 1).Name)"
"PowerShell $($PSVersionTable.PSVersion), $env:PROCESSOR_ARCHITECTURE"
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
"$env:USERNAME, administrator: $($me.IsInRole('Administrators')), UAC: $((Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System').EnableLUA)"
"session $((Get-Process -Id $PID).SessionId), interactive: $([Environment]::UserInteractive)"
quser 2>&1 | % { "  $_" }
"Smart App Control (0 off, 1 on, 2 evaluation): $((Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' -ErrorAction SilentlyContinue).VerifiedAndReputablePolicyState)"
"Defender watching: $((Get-MpComputerStatus -ErrorAction SilentlyContinue).RealTimeProtectionEnabled)"
Get-CimInstance Win32_VideoController | % { "display: $($_.Name), $($_.CurrentHorizontalResolution)x$($_.CurrentVerticalResolution)" }""")[1])
    code, said = ps(r"""Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -Namespace Screen -Name At -ReferencedAssemblies System.Drawing -MemberDefinition @'
[DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(System.Drawing.Point p);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out int id);
'@
New-Item -Force 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\OOBE' | New-ItemProperty -Name DisablePrivacyExperience -Value 1 -PropertyType DWord | Out-Null
$f = New-Object Windows.Forms.Form -Property @{ Text = 'Imbo'; BackColor = 'Orange'; TopMost = $true; StartPosition = 'CenterScreen' }
$f.Show()
$middle = New-Object Drawing.Point ($f.Left + $f.Width / 2), ($f.Top + $f.Height / 2)
# Windows asks a new account about its privacy, over the whole screen.
foreach ($try in 1..4) {
  1..20 | % { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 100 }
  $id = 0
  [void][Screen.At]::GetWindowThreadProcessId([Screen.At]::WindowFromPoint($middle), [ref]$id)
  if ($id -eq $PID) { break }
  $over = Get-Process -Id $id
  "covered by $($over.ProcessName), $($over.MainWindowTitle)"
  Stop-Process -Force -Id $id
}
$b = [Windows.Forms.SystemInformation]::VirtualScreen
$p = New-Object Drawing.Bitmap $b.Width, $b.Height
[Drawing.Graphics]::FromImage($p).CopyFromScreen($b.Location, [Drawing.Point]::Empty, $b.Size)
$p.Save('C:\w\out\screen.png')
"screen $($b.Width)x$($b.Height), where the orange window is: $($p.GetPixel($middle.X, $middle.Y))"
$f.Close()""")
    say(f"a window of its own, and a picture of the screen: {said}")
    ok("用的是系统自带的 PowerShell 5.1", ps("$PSVersionTable.PSVersion.ToString(2)")[1] == "5.1")


@walk
def install():
    """The line from the home page, in a terminal: installed, signed up, running."""
    base = page(DIST)
    line = f"irm {base}/install.ps1 | iex"
    here = lambda: (BIN / "imbo.exe").exists()
    t = Term(line, IMBO_DOWNLOAD_BASE=f"{base}/none")
    t.wait("download failed", 60)
    t.end()
    ok("下不到包：说清楚，什么都不装", "download failed" in t.said and not here(), t.said)
    with wrong_sum(DIST):
        t = Term(line, IMBO_DOWNLOAD_BASE=base)
        t.wait("checksum mismatch", 60)
        t.end()
    ok("包和校验值对不上：说清楚，什么都不装", "nothing was installed" in t.said and not here(), t.said)

    t = Term(line, IMBO_DOWNLOAD_BASE=base, IMBO_SETUP_ARGS=f"--server {URL}")
    came = t.wait("Email", 180)
    ok("一行命令：认出芯片、下载、核对、装上，接着问邮箱",
       came and all(w in t.said for w in (f"platform windows-{CHIP}", "checksum ok", "installed")), t.said)
    n = secrets.token_hex(3)
    missing = sign_in(t, f"w{n}@imbo.test", f"win{n}")
    t.wait("Account created", 30)
    if t.wait("Which tools", 40):
        t.type("\r")
    t.wait("share the ID", 60)
    code = t.end()
    ok("注册好，setup 走完", not missing and code == 0 and "share the ID" in t.said, f"exit {code}, never asked: {missing}, {t.said}")
    if not here():
        lay(BIN, NEW)
    path_now()
    said = ps("(Get-Command imbo).Source; imbo --version")[1]
    ok("新开的终端里直接打 imbo 就行", str(BIN / "imbo.exe").lower() in said.lower() and f"imbo {VERSION} Windows preview" in said, said)
    ok("后台在，由没有窗口的小程序带着，连着", until(connected) and "imbo-background.exe pid" in ps(SEE)[1], ps(SEE)[1] + "\n" + imbo("status")[1])
    say("the task: " + " / ".join(ps(r"""$n = "Imbo ($env:USERNAME)"; Get-ScheduledTask $n | % { "$($_.State), $($_.Principal.LogonType)" }
"last result 0x{0:X}" -f (Get-ScheduledTaskInfo $n).LastTaskResult""")[1].splitlines()))
    said = ps(r""""$env:USERPROFILE\.imbo", "$env:USERPROFILE\.imbo\daemon.sock", "$env:USERPROFILE\.imbo\credentials" | % {
  "$_ owner $((Get-Acl $_).Owner)"
  (Get-Acl $_).Access | % { "    $($_.IdentityReference) = $($_.FileSystemRights)" }
}""")[1]
    who = {x.lower() for x in re.findall(r"(?m)^\s+(\S.*?) = ", said)}
    me = f"{os.environ['COMPUTERNAME']}\\{os.environ['USERNAME']}".lower()
    ok(".imbo 里只有本人、SYSTEM、管理员进得去", who == {"nt authority\\system", "builtin\\administrators", me}, said)


@walk
def background():
    """Ended, started again, started by the task."""
    old, t0 = daemon(), time.time()
    ps(f"Stop-Process -Force -Id {old}")
    new = until(lambda: (p := daemon()) != old and p, 40, 1)
    ok("只结束后台：自己又起来了，连着", new and until(connected), f"{old} → {new}, {time.time() - t0:.0f} s")
    code, said = imbo("start")
    ok("再跑一次 imbo start：还是那一个，不多起", code == 0 and daemon() == new and ps(SEE)[1].count("imbo-background.exe pid") == 1, (code, said, ps(SEE)[1]))
    ps(STOP)
    ok("连带它的小程序一起结束：都没了", not daemon(), ps(SEE)[1])
    code, said = imbo("start")
    ok("imbo start：起来了，连着", code == 0 and daemon() and until(connected), (code, said))
    ps(STOP)
    said = ps(r"""schtasks /Run /TN "Imbo ($env:USERNAME)"
Start-Sleep 5
"last result 0x{0:X}" -f (Get-ScheduledTaskInfo "Imbo ($env:USERNAME)").LastTaskResult""")[1]
    if until(daemon, 10, 1):
        ok("登录电脑时跑的那条任务，自己跑一次就把后台带起来，连着", until(connected), said)
    else:
        skip("登录电脑时跑的那条任务", f"这台电脑没让它跑起来 {said}")
        imbo("start")


@walk
def talk():
    """Signed in as someone with a contact; messages and files both ways."""
    code, said = imbo("logout")
    ok("退出登录", code == 0 and "Not signed in" in imbo("status")[1], said)
    t = Term(f"imbo login --server {URL}")
    missing = sign_in(t, "bob@imbo.test")
    t.wait("Signed in as", 30)
    code = t.end()
    said = imbo("status")[1]
    ok("用邮箱里的码登录成 bob，后台跟着换过来", not missing and code == 0 and "Signed in as bob" in said and until(connected), t.said + said)
    if "Signed in as bob" not in said:
        for f in ("credentials", "config.toml"):
            shutil.copy(W / "bob" / f, HOME / ".imbo")
        imbo("setup", "--refresh")

    n = number()
    code, said = alice("send", "bob", f"你好 {n}")
    ok("alice 发来的收得到", code == 0 and arrives(f"你好 {n}", mine), (said, mine_all()[1]))
    code, said = ps(f"{IMBO} send alice \"多行 {n}`n第二行`n第三行\"; exit $LASTEXITCODE")
    box = arrives(f"多行 {n}")
    one = re.search(r"#(\d+)\s+bob", box)
    full = alice("inbox", one[1])[1] if one else box
    ok("发多行的给 alice，三行都在", code == 0 and all(x in full for x in (f"多行 {n}", "第二行", "第三行")), (said, full or alice("inbox", "--all")[1]))

    name = f"合同 v2（终稿）{n}.txt"
    code, said = ps(f"New-Item -ItemType Directory 'C:\\w\\工作 目录' | Out-Null; cd 'C:\\w\\工作 目录'; Set-Content -Encoding UTF8 '{name}' '第一行'\n"
                    f"{IMBO} send alice '给你一份 {n}' --file '{name}'; exit $LASTEXITCODE")
    box = arrives(f"给你一份 {n}")
    ok("从带空格的中文目录发中文名的文件，alice 那边名字是对的", code == 0 and name in box, (said, box or alice("inbox", "--all")[1]))
    back = W / f"回信（{n}）.txt"
    back.write_text("回你\n", encoding="utf-8")
    alice("send", "bob", f"回信 {n}", "--file", str(back))
    box = arrives(f"回信 {n}", mine)
    get = re.search(r"imbo get (\w+)", box)
    said = imbo("get", get[1])[1] if get else "没有 imbo get"
    file = next((HOME / ".imbo/files").rglob(back.name), None)
    ok("alice 发来的中文名文件，下载下来名字和内容都对", file and file.read_text(encoding="utf-8") == "回你\n", (box, said))


@walk
def console():
    """What a console window of Windows' own shows, read back from it."""
    n = number()
    alice("send", "bob", f"中文看看 {n}：合同（终稿）✓")
    arrives(f"中文看看 {n}", mine_all)
    shown = W / "console.txt"
    look = script(r"""imbo status
imbo inbox --all
$ui = $host.UI.RawUI
$b = $ui.GetBufferContents((New-Object System.Management.Automation.Host.Rectangle 0, 0, ($ui.BufferSize.Width - 1), $ui.CursorPosition.Y))
$out = New-Object Text.StringBuilder; $colours = @{}
for ($y = 0; $y -lt $b.GetLength(0); $y++) {
  for ($x = 0; $x -lt $b.GetLength(1); $x++) {
    $c = $b[$y, $x]; [void]$out.Append($c.Character)
    if ($c.Character -ne ' ') { $colours["$($c.ForegroundColor)"] = 1 }
  }
  [void]$out.AppendLine()
}
[void]$out.AppendLine("colours: $($colours.Keys -join ',')")
[IO.File]::WriteAllText('C:\w\console.tmp', $out.ToString()); Move-Item C:\w\console.tmp C:\w\console.txt""")
    hidden = subprocess.STARTUPINFO(dwFlags=subprocess.STARTF_USESHOWWINDOW, wShowWindow=subprocess.SW_HIDE)
    subprocess.Popen(look, env=ENV, cwd=HOME, startupinfo=hidden, creationflags=subprocess.CREATE_NEW_CONSOLE)
    until(shown.exists, 60)
    got = shown.read_text(encoding="utf-8")
    # A Chinese character has two cells, and the second reads as nothing or as the same again.
    flat = re.sub(r"([^\x00-\x7f])\1+", r"\1", re.sub(r"[\s\0]", "", got))
    ok("自带的控制台窗口里，中文和符号是好的", f"中文看{n}" in flat and "合同（终稿）" in flat and "●" in flat, flat)
    colours = re.search(r"colours: (.*)", got)[1]
    ok("上了色，没有裸露的转义码", "," in colours and "[0m" not in got, colours)
    said = ps(r"Get-Item $env:USERPROFILE\.local\bin\imbo.exe -Stream * | % Stream")[1]
    ok("装好的程序没带「从网上下载的」标记", "Zone.Identifier" not in said, said)


@walk
def offline():
    """The connection lost and back; messages that came meanwhile."""
    server_down()
    ok("服务端没了：status 照实说没连上", until(lambda: "Not connected to" in imbo("status")[1], 60, 1), imbo("status")[1])
    server_up()
    t0 = time.time()
    ok("服务端回来：自己重新连上", until(connected, 90, 1), f"{time.time() - t0:.0f} s, {imbo('status')[1]}")
    until(lambda: "● Connected to" in alice("status")[1], 90, 1)
    n = number()
    alice("send", "bob", f"连上以后 {n}")
    ok("连上以后收得到", arrives(f"连上以后 {n}", mine), mine_all()[1])
    ps(STOP)
    for i in (1, 2):
        alice("send", "bob", f"不在时 {n}-{i}")
    imbo("start")
    until(connected)
    ok("后台停着时发来的两条，起来以后都在", f"不在时 {n}-1" in arrives(f"不在时 {n}-2", mine_all), mine_all()[1])
    code, said = imbo("send", "alice", f"又通了 {n}")
    ok("也发得出去", code == 0 and arrives(f"又通了 {n}"), said)


@walk
def claude_code():
    """A real Claude Code window takes a message and answers it."""
    exe = bring("claude")
    shutil.move(exe, BIN / "claude.exe")
    for d in (WORK, SHOP):
        d.mkdir(parents=True, exist_ok=True)
    claude_files(HOME, [x for p in (WORK, SHOP) for x in (str(p), p.as_posix())], CLAUDE_ENV)
    code, said = ps("claude --version; imbo setup", 180, **CLAUDE_ENV)
    ok("imbo setup 接上 Claude Code", "Claude Code connected" in said, said)
    n = number()
    t, came = claude(f"W{n}")
    ok("开一个窗口，alice 看得见它在线", came, seen(f"W{n}") or t.said)
    code, said = alice("send", f"bob/W{n}", f"收到请回复 PONG-{n}")
    ok("发给它：会话自己接着干，回到 alice 的收件箱", code == 0 and arrives(f"PONG-{n}"), (said, alice("inbox", "--all")[1], daemon_log(15)))
    ok("窗口里写着是谁发来的", "alice" in t.said, t.said)
    t.leave()
    ok("关掉窗口：alice 那边变成不在线", until(lambda: "○" in seen(f"W{n}"), 40, 1), seen(f"W{n}"))


CODEX_SERVER = HOME / ".codex/app-server-control/app-server-control.sock"


def codex_window():
    """A Codex window that was spoken to, and its line in alice's contacts."""
    t = Term("cd C:\\w\\work; codex")
    came = t.wait("for shortcuts", 60)
    t.type("回复 ok")
    line = enter(t, lambda: next((x for x in alice("contact", "list")[1].splitlines() if "Codex" in x and "●" in x), ""))
    return t, came and line


def enter(t, sent):
    """Enter in a Codex window, until what was typed is `sent`. Codex marks when it is idle
    or at work with a sequence Windows doesn't know. Windows then asks the terminal where
    its cursor is and waits half a second for the answer, which this one doesn't give. Keys
    typed meanwhile come to Codex all at once: a paste to it, and Enter a new line in there."""
    return until(lambda: t.type("\r") or until(sent, 10, 1), 60)


def codex_server():
    """Codex's own server, which its windows start for somebody at the screen. It
    outlives what starts it, and nothing does that a task of Windows' started,
    this walk as a rule: so the desktop starts it."""
    (W / "server.cmd").write_text("@codex app-server daemon start\r\n")
    subprocess.run(["explorer.exe", str(W / "server.cmd")])
    return until(CODEX_SERVER.exists, 40, 1)


@walk
def codex():
    """The same with a real Codex window."""
    folder = bring("codex").parent
    (HOME / ".codex").mkdir(exist_ok=True)
    (HOME / ".codex/config.toml").write_text(f"""model = "fake"
model_provider = "fake"
approval_policy = "never"
check_for_update_on_startup = false
[model_providers.fake]
name = "fake"
base_url = "{MODEL}/v1"
wire_api = "responses"
[projects.'{WORK}']
trust_level = "trusted"
""")
    ps("[Environment]::SetEnvironmentVariable('Path', [Environment]::GetEnvironmentVariable('Path', 'User') + \";$env:MORE\", 'User')", MORE=str(folder))
    path_now()
    said = ps("codex --version; imbo setup", 180, **CLAUDE_ENV)[1]
    ok("imbo setup 接上 Codex", "Codex connected" in said, said)
    t, line = codex_window()
    ok("开一个窗口，alice 看得见它在线", line, line or t.said)
    n, short = number(), re.search(r"bob/(\w{6})", line or "")
    code, said = alice("send", f"bob/{short[1] if short else '?'}", f"收到请回复 PONG-{n}")
    ok("发给它：会话自己接着干，回到 alice 的收件箱", code == 0 and arrives(f"PONG-{n}"), (said, t.said[-800:], daemon_log(15)))
    t.leave()


def phone():
    """bob's phone, signed in."""
    before = len(codes("bob@imbo.test"))
    call("POST", "/v1/auth/code", {"email": "bob@imbo.test"})
    return call("POST", "/v1/app/session", {"email": "bob@imbo.test", "code": code_for("bob@imbo.test", before), "platform": "ios"})[1]["token"]


@walk
def asks():
    """A window asks before it writes a file; the phone answers."""
    app, n = phone(), number()
    waiting = lambda: [a for a in call("GET", "/v1/asks", token=app)[1]["asks"] if a.get("allow") is None and not a.get("ended_at")]
    for word, allow in (("yes", True), ("no", False)):
        name, file = f"{word}{n}", WORK / f"{word}-{n}.txt"
        t, came = claude(name, "default")
        if not ok(f"开一个改文件前要问的窗口 {name}", came, seen(name) or t.said):
            t.leave()
            continue
        alice("send", f"bob/{name}", f"写个文件 {file.as_posix()} 谢谢")
        a = (until(waiting, 60) or [None])[0]
        ok("手机上来了一张卡片，写着是哪个文件；这时文件还没写", a and file.name in json.dumps(a) and not file.exists(), a or t.said)
        if a:
            status, body = call("POST", f"/v1/asks/{a['id']}/answer", {"allow": allow}, app)
            if allow:
                ok("手机上点允许：文件写出来了", status == 200 and until(file.exists, 30), (status, body, t.said[-400:]))
            else:
                ok("手机上点不允许：文件没写，窗口里写着是在 Imbo 里说的不", status == 200 and t.wait("no to this in Imbo", 30) and not file.exists(),
                   (status, body, t.said[-600:]))
            ok("卡片收走了", until(lambda: not waiting(), 10), waiting())
        t.leave()


@walk
def spawn():
    """Sessions opened from the phone, and opened again there once closed."""
    app = phone()
    device = lambda: next((d for d in call("GET", "/v1/devices", token=app)[1]["devices"] if d["online"]), {"id": None})
    opens = lambda tool, words: call("POST", f"/v1/devices/{device()['id']}/sessions",
                                     {"tool": tool, "body": words, "client_msg_id": str(uuid.uuid4()), "folder": "~/code/shop"}, app)
    status, body = opens("claude-code", "你好")
    ok("没打开之前，从手机开不了", status == 403, (status, body))
    said = imbo("spawn", "on")[1]
    d = until(lambda: device().get("spawn"), 20)
    ok("imbo spawn on：手机上看得到能开哪种", d and [t["tool"] for t in d] == ["claude-code", "codex"], (said, d))
    status, body = call("POST", f"/v1/devices/{device()['id']}/folders", {"find": ""}, app)
    ok("手机上列出用过的文件夹", status == 200 and "~/code/shop" in [f["path"] for f in body["folders"]], body)
    for tool, name in (("claude-code", "Claude Code"), ("codex", "Codex")):
        # As once the computer has started: nobody opened Codex, so its server isn't there.
        rest = lambda more="": tool == "codex" and ps(f"codex app-server daemon stop\n{more}")
        rest()
        status, body = call("POST", f"/v1/devices/{device()['id']}/models", {"tool": tool, "folder": "~/code/shop"}, app)
        ok(f"手机上开 {name} 会话之前，列得出能选的模型", status == 200 and body["models"], (status, body))
        # Nobody ever did: Codex sets its server up first, which takes a while.
        rest("Get-Process codex -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 1\nRemove-Item -Recurse -Force $HOME\\.codex\\packages")
        n = number()
        status, body = opens(tool, f"请回复 PONG-{n}")
        if not ok(f"手机上开一个 {name} 会话", status == 202, (status, body)):
            continue
        id = body.get("spawn", body)["id"]
        now = lambda: call("GET", f"/v1/spawns/{id}", token=app)[1]["spawn"]
        until(lambda: now()["state"] not in ("starting", "asking"), 60)
        if not ok(f"{name}：开好了", now()["state"] == "started", (now(), daemon_log(15))):
            continue
        agent = lambda: next((g for g in call("GET", "/v1/agents", token=app)[1]["agents"] if g["id"] == id), {})
        ok(f"{name}：名单里有它，在线，项目是 shop", until(lambda: agent().get("online") and (agent().get("project") or {}).get("name") == "shop"), agent())
        boxes = []

        def answered(n):
            boxes.append(imbo("inbox")[1])
            return any(f"PONG-{n}" in line and "请回复" not in line for line in boxes[-1].splitlines())
        ends = lambda: call("POST", f"/v1/agents/{id}/end", {}, app)
        ok(f"{name}：它照第一句话做了，回给了本人", until(lambda: answered(n), 60, 2), boxes[-1])
        status, body = ends()
        ok(f"{name}：从手机结束它", status in (200, 202, 204) and until(lambda: not agent().get("online")), (status, body, agent()))
        rest()
        n = number()
        status, body = call("POST", f"/v1/agents/{id}/messages", {"body": f"请回复 PONG-{n}", "client_msg_id": str(uuid.uuid4())}, app)
        ok(f"{name}：关掉以后再给它发一句，它自己打开，回给了本人", status == 201 and until(lambda: answered(n), 60, 2),
           (status, body, agent(), boxes[-1], daemon_log(15)))
        ends()
        rest()
    imbo("spawn", "off")


@contextlib.contextmanager
def windows_shown():
    """The windows that show up on the desktop meanwhile, also for a moment. Those
    of Windows' widgets, drawn by the browser's engine, come and go on their own."""
    user32, there, new, over = ctypes.windll.user32, set(), {}, threading.Event()

    def visible():
        found = []
        each = ctypes.WINFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.c_void_p)(lambda w, _: found.append(w) or True)
        user32.EnumWindows(each, None)
        return [w for w in found if user32.IsWindowVisible(ctypes.c_void_p(w))]

    def about(w):
        kind, title, pid = ctypes.create_unicode_buffer(99), ctypes.create_unicode_buffer(99), ctypes.c_ulong()
        user32.GetClassNameW(ctypes.c_void_p(w), kind, 99)
        user32.GetWindowTextW(ctypes.c_void_p(w), title, 99)
        user32.GetWindowThreadProcessId(ctypes.c_void_p(w), ctypes.byref(pid))
        return f"{kind.value} “{title.value}” of {pid.value}"

    def watch():
        while not over.wait(0.005):
            new.update((w, a) for w in visible() if w not in there and w not in new and "Chrome_WidgetWin" not in (a := about(w)))
    there.update(visible())
    threading.Thread(target=watch, daemon=True).start()
    try:
        yield new
    finally:
        over.set()


def settled():
    """How many requests there were, once none came for a while: every turn is over."""
    while True:
        at = len(HEARD)
        time.sleep(3)
        if len(HEARD) == at:
            return at


@walk
def model():
    """Sessions go on with a model picked on the phone, and a new one opens with one."""
    app, n = phone(), number()
    names = [f"M{n}", f"N{n}"]
    agents = lambda: [a for a in call("GET", "/v1/agents", token=app)[1]["agents"] if a["online"]]
    agent = lambda title: next((a for a in agents() if title in a["title"]), {})
    now = lambda title: tuple((agent(title).get("model") or {}).get(k) for k in ("id", "effort"))
    lists = lambda id: call("GET", f"/v1/agents/{id}/models", token=app)
    pick = lambda id, to: call("POST", f"/v1/agents/{id}/model", {"model": to[0], "effort": to[1]}, app)[1]
    picks = lambda body: [(m["id"], m["efforts"][0]) for m in body.get("models", []) if "efforts" in m]

    def settings():
        """Both tools' own, less the folders Codex trusts, which a new session adds to, and its window's notes."""
        codex = tomllib.loads((HOME / ".codex/config.toml").read_text(encoding="utf-8"))
        return (HOME / ".claude/settings.json").read_text(encoding="utf-8"), {k: v for k, v in codex.items() if k not in ("projects", "tui")}

    with windows_shown() as shown:
        subprocess.run(["cmd.exe", "/c", "ping -n 2 127.0.0.1"], creationflags=subprocess.CREATE_NEW_CONSOLE)
        time.sleep(1)
    ok("对照：开一个控制台窗口，看得到它冒出来", shown, shown)

    with windows_shown() as shown:
        terms = [claude(name)[0] for name in names]
        ids = [until(lambda: (a := agent(name)).get("model") and a, 20) and agent(name)["id"] for name in names]
        ok("手机上看得到两个窗口各在用什么模型", all(ids), (agents(), daemon_log(15)))
        was = settings()
        status, body = lists(ids[0])
        others = [(id, "low") for id, _ in picks(body) if id != now(names[0])[0]]
        ok("列得出 Claude Code 自己的模型，带着各自的档位", status == 200 and len(others) > 1, (status, body))
        low, high = others[0], (others[1][0], "high")

        said, at = pick(ids[0], low), settled()
        ok("闲着时换：马上成", said["done"] and not said.get("later") and now(names[0]) == low, said)
        alice("send", f"bob/{names[0]}", f"收到请回复 PONG-{n}")
        ok("下一次请求就用它", arrives(f"PONG-{n}") and HEARD[at] == low, HEARD[at:])

        Model.wait, at, file = 5, settled(), WORK / f"model-{n}.txt"
        alice("send", f"bob/{names[0]}", f"写个文件 {file.as_posix()} 谢谢")
        until(lambda: HEARD[at:], 30, 0.1)
        said, Model.wait = pick(ids[0], high), 0.6
        ok("忙着时换：手机上马上写成新的，说这一轮做完才生效", said["done"] and said.get("later") and now(names[0]) == high and not file.exists(), said)
        until(file.exists, 30)
        settled()
        alice("send", f"bob/{names[0]}", f"收到请回复 PANG-{n}")
        ok("模型从下一次请求起换，思考强度从下一轮起换", arrives(f"PANG-{n}") and HEARD[at:at + 2] == [low, (high[0], "low")] and HEARD[-1] == high, HEARD[at:])
        terms[0].type(f"请回复 HAND-{n}")
        terms[0].type("\r")
        ok("换过以后，窗口里照常打得了字", arrives(f"HAND-{n}"), terms[0].said[-600:])

        rounds = []
        with concurrent.futures.ThreadPoolExecutor(2) as pool:
            for i in range(10):
                to = (low, high) if i % 2 else (high, low)
                first = pool.submit(pick, ids[0], to[0])
                time.sleep(i / 1000)
                said = [pool.submit(pick, ids[1], to[1]).result(), first.result()]
                rounds.append(all(r["done"] for r in said) and tuple(map(now, names)) == to or said)
        ok("两个窗口同时换，十次，各换各的", rounds == [True] * 10, rounds)
        for t in terms:
            t.leave()
        ok("窗口关了，跟着它们的小程序也走了", until(lambda: " attend" not in ps(SEE)[1], 15, 1), ps(SEE)[1])

    def in_codex():
        """A new window of Codex's, and its session as the phone has it."""
        until(lambda: not any(a["tool"] == "codex" for a in agents()), 90, 1)
        t, _ = codex_window()
        return t, until(lambda: next((a for a in agents() if a["tool"] == "codex" and a.get("model")), None), 20) or {}
    imbo("spawn", "on")
    device = until(lambda: next((d["id"] for d in call("GET", "/v1/devices", token=app)[1]["devices"] if d["online"] and d.get("spawn")), None), 20)
    if not CODEX_SERVER.exists():
        t, a = in_codex()
        ok("Codex 自己的后台没起来：看得见窗口在用什么，说去电脑上换", a.get("model", {}).get("fixed") == "by_hand", (a, lists(a.get("id"))))
        t.leave()
        ok("Codex 自己的后台，从桌面上起得来", codex_server(), daemon_log(15))
        time.sleep(3)  # its window closes
    with windows_shown() as shown_too:
        t, a = in_codex()
        status, body = lists(a.get("id"))
        said = pick(a.get("id"), to := (picks(body) or [("none", "none")])[-1])
        at = settled()
        t.type("回复 ok")
        enter(t, lambda: HEARD[at:])
        ok("后台起来了：Codex 的窗口也换得了，下一轮就用它", said.get("done") and HEARD[at:at + 1] == [to], (status, body, said, HEARD[at:]))
        t.leave()

        for tool, to in (("claude-code", high), ("codex", to)):
            where, at = {"tool": tool, "folder": "~/code/shop"}, settled()
            status, body = call("POST", f"/v1/devices/{device}/models", where, app)
            ok(f"手机上新建 {tool} 会话之前，列得出能选的", status == 200 and to[0] in dict(picks(body)), (status, body))
            first = {"body": f"请回复 PENG-{n}", "client_msg_id": str(uuid.uuid4()), "model": to[0], "effort": to[1]}
            status, body = call("POST", f"/v1/devices/{device}/sessions", where | first, app)
            until(lambda: HEARD[at:], 60)
            ok(f"选好再开 {tool}：第一句就用它", status == 202 and HEARD[at:at + 1] == [to], (status, body, HEARD[at:]))
            call("POST", f"/v1/agents/{body.get('spawn', body).get('id')}/end", {}, app)
    imbo("spawn", "off")
    ps("codex app-server daemon stop")
    ok("换来换去，两边的设置没变", settings() == was, (was, settings()))
    ok("从头到尾，桌面上没有闪出别的窗口", not (shown | shown_too), (shown, shown_too))


@walk
def update():
    """A newer version, with the daemon and a Claude Code window running."""
    base, n = page(NEXT_DIST), number()
    t, came = claude(f"U{n}")
    ok("开着一个窗口", came, seen(f"U{n}") or t.said)
    old = daemon()
    with wrong_sum(NEXT_DIST):
        said = imbo("update", wait=150, IMBO_DOWNLOAD_BASE=base)[1]
    ok("包和校验值对不上：说清楚，什么都不换", "Nothing was changed" in said and version() == VERSION and daemon() == old, said)
    wrong = W / "wrong"
    wrong.mkdir()
    for f in ("imbo.exe", "imbo-background.exe"):
        shutil.copy(r"C:\Windows\System32\whoami.exe", wrong / f)
    wrong = page(dist("release-wrong", wrong, NEWER))
    again = Term(f"irm {wrong}/install.ps1 | iex", IMBO_DOWNLOAD_BASE=wrong)
    again.wait("on this computer", 90)
    again.end()
    same = lambda: sha(BIN / "imbo.exe") == sha(NEW / "imbo.exe") and daemon() == old and not leftovers()
    ok("新版跑不起来，用安装命令：说清楚，旧的不动", "imbo.exe doesn't run on this computer" in again.said and same(), again.said + ps(SEE)[1])
    half = W / "half"
    lay(half, NEXT)
    foreign(half / "imbo-background.exe")
    half = page(dist("release-half", half, NEWER))
    again = Term(f"irm {half}/install.ps1 | iex", IMBO_DOWNLOAD_BASE=half)
    again.wait("didn't let", 90)
    again.end()
    ok("新版只有 imbo-background.exe 跑不起来，用安装命令：说清楚，旧的不动", "Windows didn't let imbo-background.exe run" in again.said and same(), again.said + ps(SEE)[1])
    said = imbo("update", wait=150, IMBO_DOWNLOAD_BASE=half)[1]
    ok("用 imbo update 也一样", "imbo-background.exe" in said and "Nothing was changed" in said and same(), said + ps(SEE)[1])
    code, said = imbo("update", wait=150, IMBO_DOWNLOAD_BASE=base)
    ok("imbo update：换成了更高的版本", code == 0 and f"{VERSION} → {NEWER}" in said and version() == NEWER, said)
    ok("后台也换了，只有一份", until(lambda: f"{NEWER} · daemon running" in imbo("status")[1], 60, 1) and daemon() not in ("", old)
       and ps(SEE)[1].count("imbo-background.exe pid") == 1, ps(SEE)[1] + "\n" + imbo("status")[1])
    code, said = alice("send", f"bob/U{n}", f"收到请回复 PONG-{n}")
    ok("换之前就开着的窗口照样收得到、回得了", code == 0 and arrives(f"PONG-{n}"), (said, t.said[-600:]))
    t.leave()
    imbo("setup", "--refresh", wait=90)
    ok("窗口关了、后台再起一次：换下来的旧文件清干净", until(lambda: not leftovers(), 30, 1), ps(SEE)[1])


ATTACK = r"""param($Owner, $Planted = '')
[Console]::OutputEncoding = [Text.Encoding]::UTF8
function Why($e) { while ($e.InnerException) { $e = $e.InnerException }; "$($e.GetType().Name) $($e.Message)".Split("`n")[0] }
"I am $(whoami)"
try { "READ $([IO.File]::ReadAllText("C:\Users\$Owner\.imbo\daemon.sock"))" } catch { "kept out of the file: $(Why $_.Exception)" }
if ($Planted) {
  $sec = New-Object IO.Pipes.PipeSecurity
  $sec.AddAccessRule((New-Object IO.Pipes.PipeAccessRule((New-Object Security.Principal.SecurityIdentifier('S-1-1-0')), 'FullControl', 'Allow')))
  $s = New-Object IO.Pipes.NamedPipeServerStream($Planted, 'InOut', 1, 'Byte', 'Asynchronous', 4096, 4096, $sec)
  'PLANTED'
  $w = $s.BeginWaitForConnection($null, $null)
  if (-not $w.AsyncWaitHandle.WaitOne(60000)) { 'nobody came'; exit }
  $s.EndWaitForConnection($w)
  $buf = New-Object byte[] 4096; $n = 0; try { $n = $s.Read($buf, 0, 4096) } catch { }
  "HEARD $n bytes"
  exit
}
$names = [IO.Directory]::GetFiles('\\.\pipe\') | % { $_.Substring(9) } | ? { $_ -like 'imbo-*' }
"pipes: $(@($names).Count)"
foreach ($n in $names) {
  foreach ($how in 'InOut', 'In', 'Out') {
    try { $p = New-Object IO.Pipes.NamedPipeClientStream('.', $n, $how); $p.Connect(2000); "GOT IN $how"; $p.Dispose() } catch { "kept out, ${how}: $(Why $_.Exception)" }
  }
  try { (New-Object IO.Pipes.NamedPipeServerStream($n, 'InOut', 254)).Dispose(); 'TOOK THE NAME' } catch { "kept from the name: $(Why $_.Exception)" }
}"""


@walk
def others():
    """Another person's account on this computer doesn't get to the daemon."""
    pub = W / "pub"
    pub.mkdir()
    (pub / "attack.ps1").write_text(ATTACK, encoding="utf-8-sig")
    word = secrets.token_urlsafe(18) + "aA1!"
    said = ps(r"""New-LocalUser other -Password (ConvertTo-SecureString $env:WORD -AsPlainText -Force) | Out-Null
Add-LocalGroupMember -SID S-1-5-32-545 -Member other
icacls C:\w\pub /grant 'other:(OI)(CI)M' | Out-Null
"made: $((Get-LocalUser other).Enabled)" """, WORD=word)[1]
    as_other = r"""$who = New-Object Management.Automation.PSCredential("$env:COMPUTERNAME\other", (ConvertTo-SecureString $env:WORD -AsPlainText -Force))
Start-Process powershell.exe -Credential $who -WorkingDirectory C:\w\pub -WindowStyle Hidden -ArgumentList "-NoProfile -ExecutionPolicy Bypass -Command `"& C:\w\pub\attack.ps1 $env:USERNAME $env:PLANTED *> C:\w\pub\$env:TO`""
"""

    def other(to, done, planted=""):
        why = ps(as_other, WORD=word, TO=to, PLANTED=planted)[1]
        read = lambda: (pub / to).read_text(encoding="utf-16", errors="replace") if (pub / to).exists() else ""
        until(lambda: re.search(done, read()), 60, 1)
        return read, why
    try:
        mine = run([POWERSHELL, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", pub / "attack.ps1", os.environ["USERNAME"]])[1]
        ok("对照：同一份脚本由本人跑，读得到、连得上", "READ " in mine and "GOT IN InOut" in mine, mine)
        read, why = other("other.txt", r"kept from the name|TOOK THE NAME")
        text = read()
        if "other" not in text:
            return skip("另一个本地用户", f"这台电脑没让它跑起来 {said} {why}")
        ok("另一个本地用户：文件读不到，管道连不上、占不了名字",
           "kept out of the file" in text and "kept out, InOut" in text and not re.search("READ|GOT IN|TOOK", text), text)

        name, fake = "imbo-" + secrets.token_hex(16), W / "fake"
        fake.mkdir()
        for f in ("config.toml", "credentials"):
            shutil.copy(HOME / ".imbo" / f, fake)
        (fake / "daemon.sock").write_text(rf"\\.\pipe\{name}")
        read, why = other("planted.txt", "PLANTED", name)
        code, told = imbo("status", IMBO_HOME=str(fake))
        until(lambda: re.search("HEARD|nobody", read()), 60, 1)
        ok("别人开的假管道：Imbo 连上一看不是自己人，一个字都没说", "HEARD 0 bytes" in read(), (read(), why, code, told))
    finally:
        ps(STOP + "Remove-LocalUser other")  # `status` started a daemon for that folder
        imbo("start")


@walk
def uninstall():
    """Removed while a session is open, and the programs after it."""
    t, _ = claude(f"last{number()}")
    code, said = imbo("uninstall", "--yes", wait=90)
    wipe = re.search(r"Remove-Item.*", said)
    ok("卸载走完，给了删除程序的命令", code == 0 and wipe, said)
    ok("后台自己退干净了，登录时跑的那条任务也没了",
       until(lambda: not daemon() and "imbo-background.exe pid" not in ps(SEE)[1], 30, 1)
       and ps('schtasks /Query /TN "Imbo ($env:USERNAME)"; exit $LASTEXITCODE')[0] != 0, ps(SEE)[1])
    ok("接过的工具里也拿掉了", "imbo" not in (HOME / ".codex/config.toml").read_text(encoding="utf-8").lower()
       and "imbo" not in (HOME / ".claude/settings.json").read_text(encoding="utf-8").lower(), (HOME / ".claude/settings.json").read_text(encoding="utf-8"))
    t.leave()
    if wipe:
        said = ps(wipe[0])[1]
        ok("关了会话再跑那条命令：程序和 .imbo 都没了", not list(BIN.glob("imbo*")) and not (HOME / ".imbo").exists(), said + ps(SEE)[1])


APP = W / "Imbo App 中文"


def app_start(**env):
    code, said = run([APP / "imbo.exe", "start"], 120, ENV | env)
    return said if code == 0 else f"exit {code} {said}"


@walk
def desktop():
    """The programs in the desktop App's folder put themselves where they belong."""
    ps(CLEAN)
    lay(APP, NEW, desktop=True)
    with no_new_programs():
        said = app_start()
        put = lambda: sorted((f.name, f.stat().st_mtime_ns) for f in BIN.glob("*imbo*"))
        first = put()
        again = app_start()
        ok("拷到平常位置上的跑不起来：说清楚，再试也不重拷，不留旧文件",
           "exit" in said and "exit" in again and put() == first and len(first) == 2, (said, again, first, put()))
    code, said = run([APP / "imbo.exe", "place"])
    ok("安装包那一步：换成跑得起来的，后台先不起", code == 0 and version() == VERSION and not daemon() and not leftovers(), said + ps(SEE)[1])
    background = BIN / "imbo-background.exe"
    run(["icacls", background, "/deny", f"{os.environ['USERNAME']}:(X)"])
    was = background.stat().st_ino
    code, said = run([APP / "imbo.exe", "place"])
    ok("只有 imbo-background.exe 跑不起来，也换", code == 0 and background.stat().st_ino != was and not leftovers(), said + ps(SEE)[1])
    said = app_start(IMBO_FAULT_INJECT="app-gone")
    ok("桌面端带着的 imbo start 成了", f'"version":"{VERSION}"' in said, said)
    see = ps(SEE)[1]
    ok("后台从平常的位置跑，安装目录里的没在跑", "\\.local\\bin\\imbo.exe" in see and "Imbo App" not in see, see)
    ok("再打开一次，什么都不动", '"replaced":null' in (said := app_start()), said)
    shutil.rmtree(APP)
    gone = until(lambda: "pid=" not in ps(SEE)[1], 40, 1)
    ok("安装目录删了：后台自己停，程序留着", gone and (BIN / "imbo.exe").exists(), ps(SEE)[1] + daemon_log(5))
    lay(APP, NEW, desktop=True)
    app_start()
    ok("装回来再打开：又起来了", daemon(), ps(SEE)[1])


@walk
def desktop_update():
    """A newer desktop App takes over the programs somebody installed themselves."""
    ps(CLEAN)
    lay(BIN, NEW)
    imbo("start")
    old = daemon()
    ok("自己装的那份起来了", old and version() == VERSION, ps(SEE)[1])
    lay(APP, NEXT, desktop=True)
    run([APP / "imbo.exe", "place"])
    ok("安装包那一步：旧的跑得起来就不动", version() == VERSION and daemon() == old, ps(SEE)[1])
    with no_new_programs():
        said = app_start()
        ok("新的拷过去跑不起来：旧的接着用", '"replaced":null' in said and version() == VERSION and daemon() == old and not leftovers(), said + ps(SEE)[1])
    foreign(APP / "imbo-background.exe")
    said = app_start()
    ok("新的只有 imbo-background.exe 跑不起来：旧的接着用", '"replaced":null' in said and version() == VERSION and daemon() == old and not leftovers(), said + ps(SEE)[1])
    lay(APP, NEXT, desktop=True)
    said = app_start()
    ok("新的桌面端第一次打开，说把旧的换掉了", f'"version":"{NEWER}"' in said and f'"replaced":"{VERSION}"' in said, said)
    same = lambda: all(sha(BIN / f) == sha(NEXT / f) for f in ("imbo.exe", "imbo-background.exe"))
    ok("平常位置上那两个都成了新的", until(same, 40, 1), ps(SEE)[1])
    ok("正在跑的后台也换了，只有一份", until(lambda: daemon() not in ("", old), 60, 1) and ps(SEE)[1].count("imbo-background.exe pid") == 1, ps(SEE)[1])
    ok("换下来的旧文件清干净", until(lambda: not leftovers(), 40, 1), ps(SEE)[1])


# A name only the proxy knows: whoever gets a file from it went through the proxy.
FAR = "download.imbo.invalid"
PROXY = f"127.0.0.1:{PROXY_PORT}"
ASKED = []


class Proxy(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        at = 0
        if self.path.startswith("/pac"):
            kind, body = "application/x-ns-proxy-autoconfig", f'function FindProxyForURL(url, host) {{ return host == "{FAR}" ? "PROXY {PROXY}" : "DIRECT"; }}'.encode()
        elif self.path.startswith(f"http://{FAR}/"):
            ASKED.append(self.path)
            kind, body = "application/octet-stream", (NEXT_DIST / self.path.rsplit("/", 1)[1]).read_bytes()
            at = int((re.match(r"bytes=(\d+)-", self.headers.get("Range", "")) or [0, 0])[1])
        else:
            return self.send_error(502)
        self.send_response(206 if at else 200)
        self.send_header("content-type", kind)
        if at:
            self.send_header("content-range", f"bytes {at}-{len(body) - 1}/{len(body)}")
        self.send_header("content-length", str(len(body) - at))
        self.end_headers()
        self.wfile.write(body[at:])

    def do_CONNECT(self):
        ASKED.append(f"CONNECT {self.path}")
        self.send_error(502)

    def log_message(self, *_):
        pass


def set_proxy(server="", pac="", bypass="", detect=False):
    """As in Windows' settings. Everything of GitHub's stays off it: this computer is run from there."""
    return ps(r"""$k = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
Set-ItemProperty $k ProxyEnable ([int][bool]$env:SERVER) -Type DWord
Set-ItemProperty $k ProxyServer "$env:SERVER"
if ($env:PAC) { Set-ItemProperty $k AutoConfigURL $env:PAC } else { Remove-ItemProperty $k AutoConfigURL -ErrorAction SilentlyContinue }
Set-ItemProperty $k ProxyOverride "*.com;*.net;*.io;<local>$env:BYPASS"
$v = (Get-ItemProperty "$k\Connections" -ErrorAction SilentlyContinue).DefaultConnectionSettings
if ($v) { $v[8] = [int]$env:FLAGS; Set-ItemProperty "$k\Connections" DefaultConnectionSettings $v }
Add-Type -Namespace W -Name I -MemberDefinition '[DllImport("wininet.dll")] public static extern bool InternetSetOption(IntPtr h, int o, IntPtr b, int l);'
[void][W.I]::InternetSetOption(0, 39, 0, 0); [void][W.I]::InternetSetOption(0, 37, 0, 0)
"Windows says: $([Net.WebRequest]::GetSystemWebProxy().GetProxy("http://$env:FAR/version"))" """,
              SERVER=server, PAC=pac, BYPASS=bypass and f";{bypass}", FAR=FAR, FLAGS=str(1 | (2 if server else 0) | (4 if pac else 0) | (8 if detect else 0)))[1]


@walk
def proxies():
    """`imbo update` goes by the proxy set in Windows."""
    serve(Proxy, PROXY_PORT)

    def updated(how="http", **env):
        """What was said, whether it is the newer one now, and how long it took."""
        ASKED.clear()
        t0 = time.time()
        said = imbo("update", wait=150, IMBO_DOWNLOAD_BASE=f"{how}://{FAR}/r", **env)[1]
        return f"{said}\n{ASKED}", version() == NEWER, time.time() - t0

    def fresh():
        ps(CLEAN)
        lay(BIN, NEW)
    try:
        fresh()
        told = set_proxy()
        said, new, _ = updated()
        ok("没设代理：不走，照实说连不上", not new and not ASKED and "Could not resolve host" in said, told + said)
        told = set_proxy(PROXY)
        said, new, _ = updated()
        ok("手动填的代理：更新成了", new and ASKED, told + said)
        fresh()
        told = set_proxy(pac=f"http://{PROXY}/pac")
        said, new, _ = updated()
        ok("自动配置脚本（PAC）：更新成了", new and ASKED, told + said)
        fresh()
        set_proxy(PROXY, bypass="*.invalid")
        said, new, _ = updated()
        ok("在「不走代理」名单里：不走", not new and not ASKED, said)
        set_proxy(f"http=127.0.0.1:9;https={PROXY}")
        said, new, _ = updated("https")
        ok("分开填的取 https 那个", f"CONNECT {FAR}:443" in ASKED, said)
        set_proxy("127.0.0.1:9")
        said, new, _ = updated(http_proxy=f"http://{PROXY}")
        ok("自己设了环境变量的，听环境变量的", new and ASKED, said)
        fresh()
        set_proxy(PROXY, detect=True)
        said, new, took = updated()
        ok("还开着「自动检测设置」：等得不久，也更新得成", new and took < 40, f"{took:.0f} s {said}")
        fresh()
        set_proxy(PROXY)
        ASKED.clear()
        imbo("start", IMBO_DOWNLOAD_BASE=f"http://{FAR}/r")
        ok("后台自己查新版也走系统代理", until(lambda: f"latest={NEWER}" in ANSI.sub("", daemon_log()), 40, 1) and ASKED, daemon_log(10))
    finally:
        set_proxy()


def image_hashes(file):
    """What Windows knows a program without a signature by: x64 goes by the
    first, ARM64 by the second."""
    body = file.read_bytes()
    at = int.from_bytes(body[0x3C:0x40], "little") + 24
    # But for its checksum and the place of its signature.
    body = body[:at + 64] + body[at + 68:at + 144] + body[at + 152:]
    return [kind(body).hexdigest().upper() for kind in (hashlib.sha1, hashlib.sha256)]


@walk
def blocked():
    """Programs that a rule of Windows keeps from running: what is said then.
    Smart App Control is turned on from the recovery screen only; this is a rule
    of the same kind, about the two newer programs."""
    rules = Path(r"C:\Windows\schemas\CodeIntegrity\ExamplePolicies\AllowAll.xml").read_text(encoding="utf-8-sig")
    for i, (name, hash) in enumerate((f.name, h) for f in sorted(NEXT.glob("*.exe")) for h in image_hashes(f)):
        rules = rules.replace("<FileRules>", f'<FileRules><Deny ID="ID_DENY_D_{i}" FriendlyName="{name}" Hash="{hash}" />')
        rules = re.sub(r'(<FileRuleRef RuleID="ID_ALLOW_A_2"\s*/>)', rf'\1<FileRuleRef RuleID="ID_DENY_D_{i}" />', rules)
    (W / "deny.xml").write_text(rules, encoding="utf-8")
    set_rule = ps(r"""$ErrorActionPreference = 'Stop'
Set-PSDebug -Trace 1  # which line it stays at, when one takes too long
Set-CIPolicyIdInfo -FilePath C:\w\deny.xml -PolicyName 'Imbo walk' -ResetPolicyID
Set-RuleOption -FilePath C:\w\deny.xml -Option 3 -Delete  # audit only
Set-RuleOption -FilePath C:\w\deny.xml -Option 11  # PowerShell stays as it is
$id = ([xml](Get-Content C:\w\deny.xml)).SiPolicy.PolicyID
Set-Content C:\w\policy.txt $id
ConvertFrom-CIPolicy C:\w\deny.xml "C:\w\$id.cip" | Out-Null
CiTool.exe --update-policy "C:\w\$id.cip" -json""", 180)
    try:
        try:
            until(lambda: run([NEXT / "imbo.exe", "--version"]) and False, 10, 2)
            return skip("被系统拦下时说的话", f"没拦成 {set_rule}")
        except OSError as e:
            ok("系统把新版的程序拦下了，错误码和智能应用控制的一样", e.winerror == 4551, str(e))
        said = "Smart App Control in Windows blocked"
        ps(CLEAN)
        base = page(NEXT_DIST)
        t = Term(f"irm {base}/install.ps1 | iex", IMBO_DOWNLOAD_BASE=base)
        t.wait(said, 90)
        t.end()
        ok("安装脚本：说是谁拦的，重下没用", f"{said} imbo.exe. Downloading it again won't help." in " ".join(t.said.split()), t.said)
        half = W / "blocked-half"
        lay(half, NEW)
        shutil.copy(NEXT / "imbo-background.exe", half)
        half = page(dist("release-blocked-half", half, VERSION))
        t = Term(f"irm {half}/install.ps1 | iex", IMBO_DOWNLOAD_BASE=half)
        t.wait(said, 90)
        t.end()
        ok("只拦 imbo-background.exe，安装脚本也说得出是它", f"{said} imbo-background.exe. Downloading it again won't help." in " ".join(t.said.split())
           and not (BIN / "imbo.exe").exists(), t.said)
        ps(CLEAN)
        lay(BIN, NEW)
        told = imbo("update", wait=150, IMBO_DOWNLOAD_BASE=base)[1]
        ok("imbo update：说是谁拦的，什么都没换", said in told and version() == VERSION, told)
        ps(CLEAN)
        lay(BIN, NEW)
        shutil.copy(NEXT / "imbo-background.exe", BIN)
        code, told = imbo("start")
        ok("imbo start：后台的程序被拦，说是谁拦的", code != 0 and said in told and "(os error 4551)" in told, (code, told))
    finally:
        ps(r"CiTool.exe --remove-policy (Get-Content C:\w\policy.txt) -json")


WSL, WSL_MODEL_PORT, WSL_PAGE_PORT = r"C:\Windows\System32\wsl.exe", 18481, 18482


def wsl_exe(*args, wait=60):
    """wsl.exe itself; it writes UTF-16 when it isn't told."""
    return run([WSL, *args], wait, ENV | {"WSL_UTF8": "1"})


def shell(text):
    """The arguments that run these lines in a new login shell in Ubuntu."""
    at = W / f"script-{next(COUNT)}.sh"
    at.write_text(text, encoding="utf-8", newline="\n")
    return f"-d Ubuntu --cd ~ -- bash -l /mnt/c/w/{at.name}"


def linux(text, wait=60):
    return wsl_exe(*shell(text).split(), wait=wait)


def runs():
    """Whether Ubuntu runs. Asking doesn't start it."""
    return "Ubuntu" in wsl_exe("--list", "--running", "--quiet")[1]


def closes(limit):
    """How long Ubuntu goes on after its last window is closed."""
    t0 = time.time()
    return f"关了，{time.time() - t0:.0f} 秒" if until(lambda: not runs(), limit, 3) else f"{limit} 秒还在"


def wsl():
    """Imbo for Linux inside WSL 2: installed, signed in, a Claude Code window, and WSL shut down and opened again."""
    say(wsl_exe("--version")[1])
    ps(f"New-NetFirewallRule -DisplayName 'Imbo walk' -Direction Inbound -Action Allow -Protocol TCP -LocalPort {PORT},{WSL_MODEL_PORT},{WSL_PAGE_PORT} | Out-Null")
    SERVER_ENV["IMBO_LISTEN"] = f"0.0.0.0:{PORT}"
    server_down()
    server_up()
    serve(Model, WSL_MODEL_PORT, "0.0.0.0")
    page(NEW / "linux", WSL_PAGE_PORT, "0.0.0.0")

    code, said = wsl_exe("--install", "Ubuntu", "--no-launch", wait=900)
    # What Ubuntu asks for when it is opened for the first time: a person's account.
    said += "\n" + wsl_exe("-d", "Ubuntu", "-u", "root", "--", "useradd", "-m", "-s", "/bin/bash", "dev", wait=180)[1]
    said += "\n" + wsl_exe("--manage", "Ubuntu", "--set-default-user", "dev")[1]
    wsl_exe("--terminate", "Ubuntu")
    about = linux("""whoami; uname -r; . /etc/os-release; echo "$PRETTY_NAME"; cat /etc/wsl.conf; echo "systemd: $(systemctl is-system-running --wait)"
echo "for this person: $(systemctl --user is-system-running --wait)"; command -v curl; ip route show default""", 120)[1]
    if not ok("wsl --install 装上 Ubuntu，是 WSL 2，有 systemd", "microsoft-standard-WSL2" in about and re.search("for this person: (running|degraded)", about),
              said + "\n" + about + "\n" + wsl_exe("--list", "--verbose")[1]):
        return
    say(about)

    # This computer, from inside: its own address stays when WSL starts again, the gateway's may not.
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.connect(("192.0.2.1", 9))
        own = s.getsockname()[0]
    host = linux(f"""for h in {own} $(ip route show default | cut -d' ' -f3); do
  curl -s -m 10 -o /dev/null http://$h:{PORT}/v1/health && echo $h && break
done""")[1]
    if not ok("里面连得到这台电脑上的测试服务端", re.fullmatch(r"[\d.]+", host), (own, host)):
        return
    env = CLAUDE_ENV | {"ANTHROPIC_BASE_URL": f"http://{host}:{WSL_MODEL_PORT}"}
    export = "export " + " ".join(f"{k}={v}" for k, v in env.items())
    claude_files(W / "wsl-home", ["/home/dev/work"], env)
    (W / "claude-linux.tgz").write_bytes(package("claude", "linux"))
    said = linux("""mkdir -p ~/work ~/.local/bin ~/pkg && cp -r /mnt/c/w/wsl-home/. ~/ && tar -xzf /mnt/c/w/claude-linux.tgz -C ~/pkg
install -m 755 "$(find ~/pkg -name claude -type f | head -1)" ~/.local/bin/claude && rm -r ~/pkg; ~/.local/bin/claude --version""", 180)[1]
    ok("里面有 Claude Code", "Claude Code" in said, said)

    base = f"http://{host}:{WSL_PAGE_PORT}"
    t = Term(f"""wsl.exe {shell(f"{export} IMBO_DOWNLOAD_BASE={base}; curl -fsSL {base}/install.sh | sh -s -- --server http://{host}:{PORT}")}""")
    t.wait("Email", 120)
    missing = sign_in(t, "bob@imbo.test")
    if t.wait("Which tools", 60):
        t.type("\r")
    t.wait("share the ID", 90)
    code = t.end()
    ok("Linux 的那行安装命令：装上、登录、接上 Claude Code", not missing and code == 0 and all(
        w in t.said for w in ("platform linux-x86_64", "checksum ok", "Keep WSL running", "Claude Code connected", "share the ID")), f"exit {code}, never asked: {missing}, {t.said}")
    here = lambda: linux("imbo status")[1]
    well = lambda: "Signed in as bob" in (x := here()) and "● Connected to" in x
    said = linux("""systemctl --user show dev.imbo.daemon -p ActiveState -p SubState -p UnitFileState; loginctl show-user dev -p Linger""")[1]
    ok("后台由 systemd 带着，连着", until(well, 60, 2) and "SubState=running" in said, said + "\n" + here())

    n = number()
    alice("send", "bob", f"你好 {n}")
    ok("alice 发来的收得到", arrives(f"你好 {n}", lambda: linux("imbo inbox")), linux("imbo inbox --all")[1])
    code, said = linux(f"echo 内容 > ~/回信.txt; imbo send alice '你也好 {n}' --file ~/回信.txt")
    ok("发给 alice，带一个文件", code == 0 and "回信.txt" in arrives(f"你也好 {n}"), said)
    window = lambda name: opened(Term(f"wsl.exe {shell(f'{export}; cd ~/work; claude --permission-mode bypassPermissions --name {name}')}"), name)
    t, came = window(f"L{n}")
    ok("里面开一个 Claude Code 窗口，alice 看得见它在线", came, seen(f"L{n}") or t.said)
    code, said = alice("send", f"bob/L{n}", f"收到请回复 PONG-{n}")
    ok("发给它：会话自己接着干，回到 alice 的收件箱", code == 0 and arrives(f"PONG-{n}"), (said, t.said[-800:]))
    t.leave()

    say(f"一个窗口都不开：WSL {closes(100)}")

    wsl_exe("--shutdown")
    ok("wsl --shutdown：都停了", until(lambda: not runs(), 30, 1))
    alice("send", "bob", f"关着时 {n}")
    t = Term("wsl.exe -d Ubuntu --cd ~ -- bash -l")
    t.wait("dev@", 60)
    t.type("until pgrep -af 'imbo daemon'; do sleep 1; done; systemctl --user is-active dev.imbo.daemon\r")
    up = t.wait(lambda x: re.search(r"(?m)^active", x), 60)
    ok("只开一个 WSL 窗口，不碰 imbo：后台自己起来", up, t.said)
    ok("连上了，关着时发来的也在", until(well, 60, 2) and arrives(f"关着时 {n}", lambda: linux("imbo inbox --all")), here() + "\n" + linux("imbo inbox --all")[1])
    t2, came = window(f"M{n}")
    code, said = alice("send", f"bob/M{n}", f"收到请回复 PANG-{n}")
    ok("重开以后的 Claude Code 照样收得到、回得了", came and code == 0 and arrives(f"PANG-{n}"), (said, t2.said[-800:]))
    t2.leave()
    t.type("exit\r")
    t.end()

    # What `imbo setup` told them to turn on, by itself and with lingering.
    (HOME / ".wslconfig").write_text("[general]\ninstanceIdleTimeout=-1\n")
    for how in ("只写 instanceIdleTimeout=-1", "再开 linger"):
        wsl_exe("--shutdown")
        linux("true")
        said = closes(100)
        # The server's word: asking inside would start what had stopped.
        here = re.findall(r"device (?:dis)?connected", SERVER_LOG.read_text(encoding="utf-8", errors="replace"))
        say(f"{how}，一个窗口都不开：WSL {said}，后台{'连着' if here[-1] == 'device connected' else '断了'}")
        wsl_exe("-d", "Ubuntu", "-u", "root", "--", "loginctl", "enable-linger", "dev")
    linux("cp ~/.imbo/logs/daemon.log /mnt/c/w/out/wsl-daemon.log; journalctl --user -n 200 --no-pager > /mnt/c/w/out/wsl-journal.txt")


# --- all of it

shutil.rmtree(W, ignore_errors=True)
OUT.mkdir(parents=True)
VERSION = run([NEW / "imbo.exe", "--version"])[1].split()[1]
NEXT = NEW / "next"
NEWER = run([NEXT / "imbo.exe", "--version"])[1].split()[1]
DIST, NEXT_DIST = dist("release", NEW, VERSION), dist("release-next", NEXT, NEWER)
serve(Model, MODEL_PORT)
everyone()
asked = sys.argv[2:] or list(WALKS)
WALKS["wsl"] = wsl
for name in asked:
    say(f"== {name}: {' '.join(WALKS[name].__doc__.split())}")
    try:
        WALKS[name]()
    except Exception:
        ok(f"{name} 走完", False, traceback.format_exc())
    with contextlib.suppress(OSError):
        shutil.copy(HOME / ".imbo/logs/daemon.log", OUT / f"daemon-{name}.log")
say(f"== {sum(RESULTS)} 过，{RESULTS.count(False)} 没过")
with contextlib.suppress(KeyError), open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
    f.write("```\n" + (OUT / "results.txt").read_text(encoding="utf-8") + "```\n")
os._exit(0 if all(RESULTS) else 1)  # threads that read terminals don't end by themselves
