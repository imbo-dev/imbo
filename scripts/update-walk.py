#!/usr/bin/env python3
"""One computer through its updates, with real Claude Code and Codex windows
open all along: TC-UPDATE-004 (0.2.36 to this version), TC-UPDATE-006 (on to
the next, with a folder and a tool disconnected) and TC-UPDATE-007 (0.2.36 put
back by hand, then updated again), as docs/TEST.md has them.

    . crates/scripts/local-env.sh
    OLD_IMBO=<imbo 0.2.36> python3 crates/scripts/update-walk.py <RUN-ID>

The three follow each other on the same computer, so they always run together.
The release page is this script (install-tests.py, whose computers these are);
the models are those of claude-tests.py and codex-job-tests.py, so nothing
needs a sign-in and nothing comes from GitHub. Writes its lines to
docs/test-runs/<run>-update-walk.txt; exits 1 when any step failed. About
three minutes.
"""

import contextlib
import glob
import http.server
import importlib.util
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), os.path.join(HERE, f"{name}.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


T, C, X = load("install-tests"), load("claude-tests"), load("codex-job-tests")
L = T.L
TMUX = ["tmux", "-L", f"imbo-walk-{T.PORT}"]
NEXT, AFTER = T.NUMBERED["2.0"], T.NUMBERED["2.9"]


def until(what, wait=15):
    """The first true answer of `what`, asked once a second: the server takes
    a few requests a second from a computer, and the windows need theirs."""
    end = time.time() + wait
    while not (got := what()) and time.time() < end:
        time.sleep(1)
    return got


def reply(items):
    """Codex's model: sends back the word it is asked for, once."""
    said = [(i, X.text(m)) for i, m in enumerate(items) if m.get("type") == "message" and m.get("role") == "user"]
    at, last = said[-1]
    word = re.search(r"请回复 ([A-Z]+-\d+)", last)
    if word and not any(m.get("type") == "function_call" for m in items[at:]):
        return {"tool": "send", "to": "pete", "body": word[1]}, None
    return None, "ok"


X.reply = reply


class Walk:
    """olga's computer, and pete, who writes to her."""

    def __init__(self):
        self.ids = T.people("walk", "olga", "pete", contacts="olga:pete")
        self.pete = T.Seeded("walk", "pete")
        self.pc = pc = T.Computer("walk", "codex", "opencode")
        real = shutil.which("claude", path=f"{os.environ.get('CLAUDE_BIN', '')}:{os.environ['PATH']}")
        os.symlink(real, f"{pc.bin}/claude")
        pc.sign_in_as(f"{L}/swalk/olga")
        pc.put(T.OLD)
        model = http.server.ThreadingHTTPServer(("127.0.0.1", 0), C.Model)
        model.handle_error = lambda *a: None
        threading.Thread(target=model.serve_forever, daemon=True).start()
        self.env = pc.env | {"ANTHROPIC_BASE_URL": f"http://127.0.0.1:{model.server_port}", "ANTHROPIC_AUTH_TOKEN": "fake", "DISABLE_AUTOUPDATER": "1",
                             "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        self.work = os.path.realpath(pc.home) + "/work"
        self.dirs = {"A": pc.at(".claude"), "B": pc.at(".claude-work")}
        os.makedirs(self.work)
        signed = {"hasCompletedOnboarding": True, "theme": "dark", "bypassPermissionsModeAccepted": True, "officialMarketplaceAutoInstallAttempted": True,
                  "officialMarketplaceAutoInstalled": True, "projects": {self.work: {"hasTrustDialogAccepted": True, "hasCompletedProjectOnboarding": True}}}
        for d in self.dirs.values():
            os.makedirs(f"{d}/projects")
            json.dump(signed, open(f"{d}/.claude.json", "w"))
            json.dump({"permissions": {"defaultMode": "bypassPermissions", "allow": ["Bash(ls:*)"]}, "skipDangerousModePermissionPrompt": True, "disableRemoteControl": True,
                       "skipWebFetchPreflight": True}, open(f"{d}/settings.json", "w"))
        json.dump(signed, open(pc.at(".claude.json"), "w"))
        pc.write(".codex/config.toml", f"""check_for_update_on_startup = false
model = "fake"
model_provider = "fake"
approval_policy = "never"
[model_providers.fake]
name = "fake"
base_url = "http://127.0.0.1:{X.MODEL.server_port}/v1"
wire_api = "responses"
[projects."{self.work}"]
trust_level = "trusted"
""")
        self.sessions, self.sent, self.words = {}, [], []
        self.looked, self.rows, self.lock = 0.0, [], threading.Lock()

    def var(self, name):
        return {"CLAUDE_CONFIG_DIR": self.dirs["B"]} if name[0] == "B" else {}

    def tmux(self, *a):
        return subprocess.run([*TMUX, *a], env=self.env, capture_output=True, text=True).stdout

    def screen(self, w):
        return self.tmux("capture-pane", "-p", "-J", "-t", w)

    def open(self, name):
        """A window: Claude Code in the folder its first letter names, or Codex for C."""
        more = [x for k, v in self.var(name).items() for x in ("-e", f"{k}={v}")]
        args = ["codex"] if name[0] == "C" else ["claude", "--name", f"WALK-{name}"]
        subprocess.run([*TMUX, "new-session", "-d", "-s", name, "-x", "160", "-y", "45", "-c", self.work, *more, *args], env=self.env, check=True)
        if name[0] == "C":
            until(lambda: "for shortcuts" in self.screen(name), 40)
            self.tmux("send-keys", "-t", name, "-l", f"hello {name}")
            until(lambda: f"hello {name}" in self.screen(name), 10)
            for _ in range(8):  # Return right after other keys counts as pasted
                time.sleep(1)
                self.tmux("send-keys", "-t", name, "Enter")
                if until(lambda: "• ok" in self.screen(name), 4):
                    break
            index = self.pc.at(".codex/session_index.jsonl")
            known = set(self.sessions.values())
            find = lambda: next((i for i in (json.loads(x)["id"] for x in open(index)) if i not in known), None) if os.path.exists(index) else None
        else:
            def ready():
                if "Make auto mode your default" in self.screen(name):
                    self.tmux("send-keys", "-t", name, "Escape")
                return "permissions on" in self.screen(name)
            until(ready, 40)

            def find():
                for f in glob.glob(f"{self.dirs[name[0]]}/sessions/*.json"):
                    try:
                        x = json.load(open(f))
                    except ValueError:
                        continue
                    if x.get("name") == f"WALK-{name}":
                        return x["sessionId"]
        self.sessions[name] = until(find, 30)
        return self.sessions[name]

    def close(self, name):
        self.tmux("kill-session", "-t", name)

    def online(self, name):
        """Whether pete sees that session online."""
        with self.lock:
            if time.time() - self.looked > 0.9:
                code, said = self.pete.do("contact", "list")
                assert code == 0, said
                self.rows, self.looked = said.splitlines(), time.time()
        s = self.sessions[name]
        return bool(s) and any("●" in r and s[-6:] in r for r in self.rows)

    def all_on(self, names, wait=20):
        return bool(until(lambda: all(map(self.online, names)), wait))

    def came(self, name, word):
        """How often `word` was put into that session."""
        s = self.sessions[name]
        if name[0] == "C":
            rows = [json.loads(x) for f in glob.glob(self.pc.at(f".codex/sessions/**/*{s}.jsonl"), recursive=True) for x in open(f) if x.endswith("\n")]
            return sum(x["type"] == "response_item" and x["payload"].get("role") == "user" and word in X.text(x["payload"]) for x in rows)
        rows = [json.loads(x) for f in glob.glob(f"{self.dirs[name[0]]}/projects/*/{s}.jsonl") for x in open(f) if x.endswith("\n")]
        return sum(x.get("type") == "queue-operation" and x.get("operation") == "enqueue" and word in (x.get("content") or "") for x in rows)

    def send(self, name, word):
        # Imbo takes 30 messages a minute between two people, answers counted.
        while sum(t > time.time() - 61 for t in self.sent) >= 13:
            time.sleep(1)
        self.sent.append(time.time())
        self.words.append(word)
        code, said = self.pete.do("send", f"olga/{self.sessions[name][-6:]}", f"请回复 {word}")
        assert code == 0, said

    def talk(self, names, tag, wait=40):
        """pete writes to each and each answers with its own tools: what didn't work."""
        words = {n: f"{tag}{n[0]}-{i + 1}" for i, n in enumerate(names)}
        for n, w in words.items():
            self.send(n, w)
        return self.answered(words, wait)

    def answered(self, words, wait=40):
        got = lambda: self.pete.do("inbox", "--all")[1]
        until(lambda: all(w in got() for w in words.values()), wait)
        time.sleep(1)
        box = got()
        self.bad = {n: (w, self.came(n, w), w in box, self.told(n)) for n, w in words.items() if self.came(n, w) != 1 or w not in box}
        return self.bad

    def told(self, name):
        """What Imbo's tool last answered in that Claude Code window."""
        rows = [json.loads(x) for f in glob.glob(f"{self.dirs.get(name[0])}/projects/*/{self.sessions[name]}.jsonl") for x in open(f) if x.endswith("\n")]
        said = [b.get("content") for x in rows for b in (x.get("message") or {}).get("content") or [] if isinstance(b, dict) and b.get("type") == "tool_result"]
        return C.words(said[-1])[:600] if said else ""

    def desk(self, **req):
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(60)
        s.connect(self.pc.at(".imbo/daemon.sock"))
        s.sendall(json.dumps(req).encode() + b"\n")
        r = json.loads(s.makefile().readline())
        return r["body"] if r["ok"] else r

    def plugin(self, folder):
        """The version of Imbo's plugin Claude Code has in that folder."""
        try:
            at = json.load(open(f"{self.dirs[folder]}/plugins/installed_plugins.json"))["plugins"]
        except OSError:
            return None
        return next((v[0]["version"] for p, v in at.items() if p.startswith("imbo@")), None)

    def left(self):
        """What updating left: the windows keep files in the same place."""
        return [f for d in (self.pc.at("tmp"), os.path.dirname(self.pc.imbo)) for f in os.listdir(d) if "imbo-update" in f]

    def on(self, folder):
        s = json.load(open(f"{self.dirs[folder]}/settings.json"))
        return any(p.startswith("imbo@") and v for p, v in s.get("enabledPlugins", {}).items())


class Seen(threading.Thread):
    """Asks every second which sessions pete sees online."""

    def __init__(self, walk, names):
        super().__init__(daemon=True)
        self.walk, self.names, self.gone, self.over = walk, names, {n: 0.0 for n in names}, False
        self.start()

    def run(self):
        last = time.time()
        while not self.over:
            rows = {n: self.walk.online(n) for n in self.names}
            now = time.time()
            for n, on in rows.items():
                if not on:
                    self.gone[n] += now - last
            last = now
            time.sleep(1)

    def end(self):
        self.over = True
        self.join()
        return {n: round(s, 1) for n, s in self.gone.items()}


def first(w, c):
    pc, on = w.pc, ("A", "B", "C")
    code, said = pc.do("setup")
    code2, said2 = pc.do("setup", **w.var("B"))
    c.ok(1, f"{T.WAS} 接上 Claude Code 的两个文件夹、Codex 和 opencode", code == code2 == 0 and all(f"{t} connected" in said for t in ("Claude Code", "Codex", "opencode")) and w.on("A") and w.on("B"), said if code else said2)
    opened = [w.open(n) for n in on]
    c.ok(2, "各开一个窗口，对方看得到都在线", all(opened) and w.all_on(on), [w.pete.do("contact", "list")[1], *(w.screen(n)[-600:] for n in on)])
    c.ok(3, "各收到一条，各自回得出去", not (bad := w.talk(on, "OLD")), bad)

    pid = pc.pid()
    for n, what, base in ((4, "校验对不上", T.page(T.dist("walk-bad", T.numbered(NEXT), NEXT, T.one_off))[0]), (5, "一直断线", T.page(f"{L}/www/walk-bad", 9)[0])):
        code, said = pc.do("update", IMBO_DOWNLOAD_BASE=base)
        c.ok(n, f"{what}：说没换，还是旧的，窗口照常在线", code == 1 and said.endswith("Nothing was changed.") and pc.do("--version")[1] == f"imbo {T.WAS}" and pc.pid() == pid and w.all_on(on, 5) and not w.left(), said)

    seen = Seen(w, on)
    words = {n: f"MID{n}-{i + 1}" for i, n in enumerate(on)}
    during = threading.Timer(1, lambda: [w.send(n, x) for n, x in words.items()])
    during.start()
    base = T.page(T.dist("walk-next", T.numbered(NEXT), NEXT))[0]
    code, said = pc.do("update", IMBO_DOWNLOAD_BASE=base)
    if T.MAC:
        c.ok(6, "更新，一条命令，两个文件夹都重接", code == 0 and "Background daemon restarted" in said and all(f"reconnected in {d}" in said for d in ("~/.claude ", "~/.claude-work ")) and "Codex reconnected" in said and "opencode reconnected" in said, said)
    else:
        during.join()
        c.ok(6, "更新换好程序，说要跑一次 setup；没跑之前窗口照常收发", code == 1 and "run `imbo setup`" in said and not (bad := w.answered(words)) and w.all_on(on, 5), (said, bad))
        w.open("A2")
        c.ok(7, "这时新开的窗口也在线，收得到、回得出去", w.all_on(["A2"]) and not (bad := w.talk(["A2"], "GAP")), (w.screen("A2")[-600:], w.pete.do("contact", "list")[1]))
        w.close("A2")
        words = {n: f"SET{n}-{i + 1}" for i, n in enumerate(on)}
        during = threading.Timer(1, lambda: [w.send(n, x) for n, x in words.items()])
        during.start()
        code, said = pc.do("setup")
        c.ok(8, "照着跑一次 setup", code == 0 and "Signed in as olga" in said and all(f"{t} connected" in said for t in ("Claude Code", "Codex", "opencode")), said)
    during.join()
    c.ok(9, "更新当中发来的各到一次，各自回得出去", not (bad := w.answered(words)), bad)
    back = w.all_on(on)
    gone = seen.end()
    # 0.2.36's own processes in those windows say they are there every 15 s.
    c.ok(10, "开着的窗口 20 秒内都回到在线", back and max(gone.values()) < 20, gone)
    c.ok(11, "后台是新的，还是那个账号、那台电脑", *T.same(pc, "olga", w.ids["olga"], pid, NEXT))
    now = w.plugin("A")
    c.ok(12, "两个文件夹里的插件都换成新的", now and now != w.was and w.plugin("B") == now, (w.was, now, w.plugin("B")))
    c.ok(13, "各工具的配置里 Imbo 的各只有一处", *T.once(pc))
    c.ok(14, "更新以前开的窗口，再收再回", not (bad := w.talk(on, "NEW")), bad)
    for n in on:
        w.close(n)
    opened = [w.open(n) for n in ("A3", "B3", "C3")]
    c.ok(15, "重开的窗口都在线，收得到、回得出去", all(opened) and w.all_on(("A3", "B3", "C3")) and not (bad := w.talk(("A3", "B3", "C3"), "RE")), [w.bad, w.pete.do("contact", "list")[1], *(w.screen(n)[-900:] for n in w.bad)])


def again(w, c):
    pc, was = w.pc, w.pc.pid()
    r = w.desk(op="disconnect_tool", tool="claude-code", homes=["~/.claude-work"])
    r2 = w.desk(op="disconnect_tool", tool="codex")
    c.ok(1, "断开一个文件夹和整个 Codex", r == {"connected": True} and r2 == {"connected": False} and until(lambda: not w.online("B3"), 5) and w.online("A3"), (r, r2))
    base = T.page(T.dist("walk-after", T.numbered(AFTER), AFTER))[0]
    seen = Seen(w, ["A3"])
    code, said = pc.do("update", IMBO_DOWNLOAD_BASE=base)
    time.sleep(2)
    back = w.all_on(["A3"])
    gone = seen.end()["A3"]
    c.ok(2, "再更新一次，一条命令，只重接还接着的", code == 0 and f"Updated imbo {NEXT} → {AFTER}" in said and "Background daemon restarted" in said and "Claude Code reconnected" in said and "opencode reconnected" in said
         and "claude-work" not in said and "Codex" not in said, said)
    c.ok(3, "后台是新的，还是那个账号、那台电脑", *T.same(pc, "olga", w.ids["olga"], was, AFTER))
    c.ok(4, "没断开的窗口 8 秒内回到在线，收得到、回得出去；断开的没有回来", back and gone < 8 and not (bad := w.talk(["A3"], "TWO")) and not w.online("B3") and not w.online("C3"), [gone, w.pete.do("contact", "list")[1]])
    c.ok(5, "断开的文件夹和 Codex 的设置里都没有 Imbo", not w.on("B") and "imbo" not in pc.read(".codex/config.toml") and w.on("A"), (open(f"{w.dirs['B']}/settings.json").read(), pc.read(".codex/config.toml")))
    code, said = pc.do("update", IMBO_DOWNLOAD_BASE=base)
    c.ok(6, "已经是最新的", code == 0 and said.endswith(f"imbo {AFTER} is the latest version") and not w.left(), said)
    for n in ("A3", "B3", "C3"):
        w.close(n)


def back(w, c):
    pc, was = w.pc, w.pc.pid()
    pc.do("send", "pete", "before going back")
    shutil.copy(T.OLD, f"{pc.imbo}.old")
    os.rename(f"{pc.imbo}.old", pc.imbo)
    w.open("A4")
    c.ok(1, "旧程序放回去，还没跑 setup：新开的窗口在线，收得到、回得出去", w.all_on(["A4"]) and not (bad := w.talk(["A4"], "BACK")), (w.screen("A4")[-900:], w.pete.do("contact", "list")[1]))
    w.close("A4")
    code, said = pc.do("setup")
    c.ok(2, "旧版 setup 不用再登录，工具都接上", code == 0 and "Signed in as olga" in said and all(f"{t} connected" in said for t in ("Claude Code", "Codex", "opencode")), said)
    c.ok(3, "后台是旧版，还是那个账号、那台电脑", *T.same(pc, "olga", w.ids["olga"], was, T.WAS))
    code, box = pc.do("inbox", "--all")
    c.ok(4, "以前的消息都还在，各一条", code == 0 and w.words and all(box.split().count(x) == 1 for x in w.words), box)
    c.ok(5, "插件是旧版的", w.plugin("A") == w.was, (w.was, w.plugin("A")))
    opened = [w.open(n) for n in ("A5", "C5")]
    c.ok(6, "新开的窗口在线，收得到、回得出去，窗口里没有报错", all(opened) and w.all_on(("A5", "C5")) and not (bad := w.talk(("A5", "C5"), "OFF")) and "error" not in w.screen("A5").lower(), [w.screen(n)[-900:] for n in ("A5", "C5")])
    base = T.page(T.dist("walk-last", T.numbered(AFTER), AFTER))[0]
    pid = pc.pid()
    code, said = pc.do("update", IMBO_DOWNLOAD_BASE=base)
    if not T.MAC:
        code, said = pc.do("setup")
    c.ok(7, "再更新到新版", code == 0 and T.same(pc, "olga", w.ids["olga"], pid, AFTER)[0], said)
    c.ok(8, "窗口还在线，收得到、回得出去", w.all_on(("A5", "C5")) and not (bad := w.talk(("A5", "C5"), "END")), w.pete.do("contact", "list")[1])
    for n in ("A5", "C5"):
        w.close(n)


def main():
    name = sys.argv[1] if len(sys.argv) > 1 else sys.exit(__doc__)
    if not T.OLD:
        sys.exit("OLD_IMBO: the program of the last 1.x release")
    subprocess.run(["sh", T.ENV, "down"], capture_output=True)
    T.THIS = T.page(T.dist("this", T.RELEASE, T.VERSION))[0]
    subprocess.run(["sh", T.ENV, "up"], env=os.environ | {"IMBO_DOWNLOAD_BASE": T.THIS}, check=True, capture_output=True)
    lines, failed = [], 0
    try:
        w = Walk()
        w.was = T.WAS
        for tc, case in (("UPDATE-004", first), ("UPDATE-006", again), ("UPDATE-007", back)):
            c = T.Case(tc)
            try:
                case(w, c)
            except Exception as e:  # noqa: BLE001 - the others start from where it ends
                import traceback
                at = [f.lineno for f in traceback.extract_tb(e.__traceback__) if f.filename == __file__]
                c.ok("-", "没走完", False, f"{type(e).__name__}: {e},第 {at} 行")
                case = None
            lines += c.lines
            failed += c.failed
            if not case:
                break
    finally:
        if not os.environ.get("STAY"):
            subprocess.run([*TMUX, "kill-server"], capture_output=True)
            for pc in T.COMPUTERS:
                pc.remove()
                # Codex leaves two servers running that start each other again,
                # and the next run's windows would wait for them.
                left = lambda: [int(x.split()[0]) for x in subprocess.run(["ps", "-axo", "pid=,args="], capture_output=True, text=True).stdout.splitlines()
                                if x.split(None, 1)[1].startswith(f"{pc.home}/.codex/packages/")]
                while pids := left():
                    for pid in pids:
                        with contextlib.suppress(ProcessLookupError):
                            os.kill(pid, 9)
                    time.sleep(0.5)
            subprocess.run(["sh", T.ENV, "down"], capture_output=True)
    root = os.path.dirname(HERE)
    out = next((d for d in (f"{root}/docs/test-runs", f"{root}/../docs/test-runs") if os.path.isdir(d)), None)
    if out:
        open(f"{out}/{name.lower()}-update-walk.txt", "w").write("\n".join(lines) + "\n")
    sys.exit(failed > 0)


if __name__ == "__main__":
    main()
