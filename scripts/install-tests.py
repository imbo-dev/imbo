#!/usr/bin/env python3
"""TC-002 to TC-013, TC-048, TC-068 to TC-070, TC-084, TC-108 to TC-110,
TC-112, TC-302, TC-553, TC-UPDATE-002 and TC-UPDATE-003 (docs/TEST.md):
installing Imbo, signing up and in, updating and removing it, the way people
do on their own computer.

    . crates/scripts/local-env.sh
    python3 crates/scripts/install-tests.py <RUN-ID> [002 003 … UPDATE-002]

One server for all, up to four cases at once, each with accounts and a home
folder of its own under $L. The release page is this script on free ports, so
nothing comes from GitHub: the package is the program under test, or the one
in RELEASE, and the newer version is the same program with its version number
written over. Codex is the real one, which connecting needs and no sign-in;
the other tools are programs that only exist. TC-UPDATE-002 and -003 start
from the release named in OLD_IMBO and are left out without it; TC-553 is
macOS only.

Prints PASS or FAIL for every step and writes them, case by case, to
docs/test-runs/<run>-install.txt; exits 1 when any step failed. About a minute
and a half. On a Mac $L can't be in Documents, Desktop or Downloads, where
launchd isn't let start the daemon.
"""

import concurrent.futures
import contextlib
import fcntl
import hashlib
import http.client
import http.server
import json
import os
import platform
import pty
import re
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tarfile
import termios
import threading
import time

L = os.environ["L"]
PORT = int(os.environ["IMBO_TEST_PORT"])
IMBO, SERVER = os.environ["IMBO"], os.environ["S"]
HERE = os.path.dirname(os.path.abspath(__file__))
ENV, INSTALL = f"{HERE}/local-env.sh", os.path.realpath(f"{HERE}/../install.sh")
OLD = os.environ.get("OLD_IMBO")
WAS = OLD and subprocess.run([OLD, "--version"], capture_output=True, text=True).stdout.split()[1]
RELEASE = os.environ.get("RELEASE") or IMBO
URL, LOG = f"http://127.0.0.1:{PORT}", f"{L}/server.log"
MAC = sys.platform == "darwin"
CHIP = {"arm64": "aarch64", "aarch64": "aarch64", "x86_64": "x86_64"}[platform.machine()]
PKG = f"imbo-{'macos' if MAC else 'linux'}-{CHIP}.tar.gz"
ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\(B")
VERSION = subprocess.run([RELEASE, "--version"], capture_output=True, text=True).stdout.split()[1]
# As long as the real number, so it fits where that was.
NUMBERED = {n: f"{n}.{'0' * (len(VERSION) - 4)}" for n in ("2.0", "2.9")}
NEWER = NUMBERED["2.9"]


# --- the release page

def numbered(version):
    """The program under test, calling itself `version`."""
    at = f"{L}/imbo-{version}"
    with open(RELEASE, "rb") as f:
        body = f.read()
    with open(at, "wb") as f:
        f.write(body.replace(VERSION.encode(), version.encode()))
    os.chmod(at, 0o755)
    if MAC:  # it doesn't run with a signature that no longer fits
        subprocess.run(["codesign", "--force", "--sign", "-", at], check=True, capture_output=True)
    return at


def dist(name, program, version, listed=None):
    """A folder as package.sh lays it out, with another checksum `listed`."""
    at = f"{L}/www/{name}"
    os.makedirs(at)
    with tarfile.open(f"{at}/{PKG}", "w:gz", compresslevel=1) as tar:
        tar.add(program, "imbo")
    with open(f"{at}/{PKG}", "rb") as f:
        digest = hashlib.sha256(f.read()).hexdigest()
    open(f"{at}/checksums.txt", "w").write(f"{listed(digest) if listed else digest}  {PKG}\n")
    open(f"{at}/version", "w").write(f"{version}\n")
    shutil.copy(INSTALL, f"{at}/install.sh")
    return at


def one_off(digest):
    return digest[:-1] + ("0" if digest[-1] != "0" else "1")


def page(at, drops=0):
    """Serves the folder `at` and hangs up on the first `drops` requests for
    each file; where, and what was asked for."""
    asked = []

    class Page(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *a):
            super().__init__(*a, directory=at)

        def log_message(self, *_):
            pass

        def do_GET(self):
            n = sum(a[0] == self.path for a in asked) + 1
            asked.append((self.path, "dropped" if n <= drops else "served"))
            if n <= drops:
                self.close_connection = True
                return
            with contextlib.suppress(OSError):
                super().do_GET()

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{server.server_port}", asked


# --- a computer of its own

class Computer:
    """A home folder nobody has used, and what a new terminal there has."""

    def __init__(self, name, *tools, **env):
        self.home, self.bin = f"{L}/{name}", f"{L}/{name}-bin"
        self.imbo = f"{self.home}/.local/bin/imbo"
        for d in (self.home, self.bin, f"{self.home}/tmp"):
            os.makedirs(d)
        self.add(*tools)
        self.env = {"HOME": self.home, "PATH": f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin", "TMPDIR": f"{self.home}/tmp",
                    "LANG": "C.UTF-8", "TERM": "xterm-256color", "SHELL": "/bin/sh", "IMBO_DOWNLOAD_BASE": THIS,
                    "no_proxy": "127.0.0.1", "https_proxy": "http://127.0.0.1:9", **env}  # nothing gets out of here
        COMPUTERS.append(self)

    def add(self, *tools):
        """Codex and the node it may run on, as they are here; of the others
        only a program with their name."""
        for t in tools:
            if t == "codex":
                for p in filter(shutil.which, ("codex", "node")):
                    os.symlink(shutil.which(p), f"{self.bin}/{p}")
                continue
            with open(f"{self.bin}/{t}", "w") as f:
                f.write(f"#!/bin/sh\necho {'2.1.4' if t == 'opencode' else ''}\n")
            os.chmod(f"{self.bin}/{t}", 0o755)

    def at(self, path):
        return f"{self.home}/{path}"

    def read(self, path):
        with contextlib.suppress(FileNotFoundError):
            return open(self.at(path)).read()

    def write(self, path, text):
        os.makedirs(os.path.dirname(self.at(path)), exist_ok=True)
        open(self.at(path), "w").write(text)

    def put(self, program=IMBO):
        os.makedirs(os.path.dirname(self.imbo), exist_ok=True)
        shutil.copy(program, self.imbo)

    def sign_in_as(self, seeded):
        """As `dev seed` left that account's computer."""
        os.makedirs(self.at(".imbo"), exist_ok=True)
        for f in ("credentials", "config.toml"):
            shutil.copy(f"{seeded}/{f}", self.at(".imbo"))

    def run(self, *args, **env):
        """The command, away from a terminal; its exit code and all it said."""
        r = subprocess.run(args, env=self.env | env, cwd=self.home, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, text=True, timeout=180)
        return r.returncode, ANSI.sub("", r.stdout).strip()

    def do(self, *args, **env):
        return self.run(self.imbo, *args, **env)

    def install(self, base, *args):
        """The line from the home page, in a terminal."""
        line = f"curl -fsSL {base}/install.sh | sh -s -- {' '.join(args)}"
        return Terminal(["/bin/sh", "-c", line], self.env | {"IMBO_DOWNLOAD_BASE": base}, self.home)

    def pid(self):
        m = re.search(r"daemon running, pid (\d+)", self.do("status")[1])
        return m and int(m.group(1))

    def daemons(self):
        r = subprocess.run(["pgrep", "-f", f"^{re.escape(self.imbo)} daemon"], env=os.environ | {"LC_ALL": "C"}, capture_output=True, text=True)
        return [int(p) for p in r.stdout.split()]

    def left(self):
        """What is in its folder for temporary files."""
        return os.listdir(self.at("tmp"))

    def remove(self):
        if os.path.exists(self.env.get("IMBO_HOME") or self.at(".imbo")) and os.path.exists(self.imbo):
            self.do("uninstall", "--yes")


COMPUTERS = []


class Terminal:
    """A command in a terminal of its own, read and typed into."""

    def __init__(self, args, env, cwd=None):
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.chdir(cwd or L)
            os.execve(args[0], args, env)
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 60, 160, 0, 0))
        self.raw, self.seen, self.over = b"", 0, False

    @property
    def said(self):
        return ANSI.sub("", self.raw.decode(errors="replace")).replace("\r", "")

    def more(self):
        if select.select([self.fd], [], [], 0.2)[0]:
            try:
                got = os.read(self.fd, 65536)
            except OSError:
                got = b""
            self.raw += got
            self.over = not got

    def see(self, text, wait=30):
        """Whether `text` comes, after what was seen before."""
        end = time.time() + wait
        while text not in self.said[self.seen:]:
            if self.over or time.time() > end:
                return False
            self.more()
        self.seen = self.said.index(text, self.seen) + len(text)
        return True

    def type(self, keys):
        time.sleep(0.2)
        os.write(self.fd, keys.encode())

    def end(self, wait=90):
        """Its exit code, once it is through; None when it had to be ended."""
        end = time.time() + wait
        while not self.over and time.time() < end:
            self.more()
        if not self.over:
            os.kill(self.pid, signal.SIGKILL)
        code = os.waitstatus_to_exitcode(os.waitpid(self.pid, 0)[1])
        os.close(self.fd)
        return code if self.over else None


def typed(computer, *args, **env):
    """The command in a terminal, nothing typed: exit code and its lines."""
    t = Terminal([IMBO, *args], computer.env | env, computer.home)
    return t.end(), [l.rstrip() for l in t.said.strip().splitlines()]


# --- the server

def call(method, path, body=None, bearer=None):
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=30)
    h = {"content-type": "application/json"} | ({"authorization": f"Bearer {bearer}"} if bearer else {})
    c.request(method, path, json.dumps(body) if body is not None else None, h)
    r = c.getresponse()
    raw = r.read()
    return r.status, (json.loads(raw) if raw else {}), r.getheader("retry-after")


def codes(email):
    return re.findall(rf"mail-log-only code=(\d{{6}}) email={re.escape(email)}$", open(LOG, errors="replace").read(), re.M)


def until(what, wait=15):
    """The first true answer of `what`, or its last one."""
    end = time.time() + wait
    while not (got := what()) and time.time() < end:
        time.sleep(0.1)
    return got


def code_for(email, before=0):
    until(lambda: len(codes(email)) > before)
    return codes(email)[-1]


def verify(email, code, **more):
    return call("POST", "/v1/auth/verify", {"email": email, "code": code, "device_name": "pc", "platform": "linux",
                                            "client_version": VERSION, **more})


def kind(r):
    return f"{r[0]} {r[1].get('type')}"


def people(tc, *names, contacts=""):
    """New accounts, each with an Imbo home in $L/s<tc>/<name>; their IDs."""
    r = subprocess.run([SERVER, "dev", "seed", "--homes", f"{L}/s{tc}", "--names", ",".join(names), "--contacts", contacts],
                       env=os.environ | {"IMBO_DATA_DIR": f"{L}/server"}, check=True, capture_output=True, text=True)
    return {l.split("\t")[0]: l.split("\t")[1] for l in r.stdout.splitlines() if "\t" in l}


class Seeded(Computer):
    """The computer of a seeded account, its Imbo home in IMBO_HOME."""

    def __init__(self, tc, name, **env):
        super().__init__(f"h{tc}-{name}", IMBO_HOME=f"{L}/s{tc}/{name}")
        self.dir, self.imbo = f"{L}/s{tc}/{name}", IMBO
        self.start(**env)

    def start(self, **env):
        self.log = f"{self.dir}/daemon-{time.time_ns()}.log"
        with open(self.log, "w") as log:
            self.daemon = subprocess.Popen([IMBO, "daemon"], env=self.env | env, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
        assert until(lambda: "connected" in self.logged() or "needs a newer imbo" in self.logged()), self.logged()[-500:]

    def logged(self):
        return ANSI.sub("", open(self.log, errors="replace").read())

    def stop(self):
        self.daemon.terminate()
        self.daemon.wait(10)

    def remove(self):
        pass


def restart_server(**env):
    os.environ.update(env)
    subprocess.run(["sh", ENV, "server"], check=True, capture_output=True)


# --- what is written down

class Case:
    def __init__(self, tc):
        self.tc, self.lines, self.failed = tc, [], 0

    def ok(self, n, what, good, detail=""):
        good = bool(good)
        self.failed += not good
        text = detail if isinstance(detail, str) else json.dumps(detail, ensure_ascii=False, default=str)
        self.lines.append(f"{'PASS' if good else 'FAIL'} TC-{self.tc} #{n} {what}: {text.strip()}")
        print(self.lines[-1] if len(text) < 700 or not good else self.lines[-1][:700] + " …", flush=True)


def line(text, *parts):
    """The first line of `text` with all of `parts` in it, a spinner's turns
    before it left out."""
    return next((l.strip(" │") for l in re.split(r"\n| {3,}", text) if all(p in l for p in parts)), None)


# --- the cases

def tc002(c):
    pc = Computer("h002")
    names = "macos-aarch64 macos-x86_64 linux-x86_64 linux-aarch64"
    for n, (os_, chip) in enumerate((("MINGW64_NT", "x86_64"), ("Linux", "i686")), 1):
        code, said = pc.run("sh", INSTALL, IMBO_UNAME_S=os_, IMBO_UNAME_M=chip, IMBO_DOWNLOAD_BASE="http://127.0.0.1:9")
        c.ok(n, f"{os_} {chip} 上安装", code != 0 and "unsupported platform" in said and names in said, f"退出码 {code};{said}")
    c.ok(3, "没有装上", not os.path.exists(pc.imbo), os.listdir(pc.home))


def tc003(c):
    pc = Computer("h003")
    base, _ = page(dist("bad003", RELEASE, VERSION, one_off))
    code, said = pc.run("sh", INSTALL, IMBO_DOWNLOAD_BASE=base)
    c.ok(1, "校验和差一位", code != 0 and "checksum mismatch" in said, f"退出码 {code};{line(said, 'checksum')}")
    c.ok(2, "没有装上,临时文件已删", not os.path.exists(pc.imbo) and not pc.left(), f"临时目录里剩 {pc.left()}")


def sign_up(t, email, name):
    """Answers setup's questions as someone new; whether each step showed."""
    steps = [t.see("Email")]
    t.type(f"{email}\r")
    steps += [t.see("Code sent to"), t.see("Code from the email")]
    t.type(f"{code_for(email)}\r")
    steps += [t.see("New here. Pick a name"), t.see("Your name")]
    t.type(f"{name}\r")
    return steps + [t.see("Account created")]


def tools_asked(t):
    """The tools the question lists, once it is asked; ticked or not."""
    if not t.see("Which tools do you use Imbo in?"):
        return None
    until(lambda: t.more() or "◼" in t.said[t.seen:] or "◻" in t.said[t.seen:], 5)
    return {m.group(2).strip(): m.group(1) == "◼" for m in re.finditer(r"([◼◻]) ([^\n│]+)", t.said[t.seen:])}


def tc004(c):
    pc = Computer("h004", "codex")
    t = pc.install(THIS, "--server", URL)
    c.ok(1, "安装并注册", all([t.see("checksum ok"), t.see("installed")] + sign_up(t, "new4@imbo.test", "newer4")), line(t.said, "Account created"))
    asked = tools_asked(t)
    others = line(t.said, "Imbo also works with")
    c.ok(2, "没装的并成一句,问的只有装了的,已勾上", others and re.search(r"with Claude Code, Cursor, opencode and \d+ more\.$", others) and line(t.said, "Install one, then run `imbo setup` again.")
         and "not installed" not in t.said and asked == {"Codex": True}, f"{others};问的 {asked}")
    t.type("\r")
    code = t.end()
    said = t.said[t.seen:]
    changed = said.split("without asking each time:")[-1].split("Codex connected")[0]
    c.ok(3, "只改 Codex 的配置,接上了", code == 0 and "~/.codex/config.toml" in changed and ".claude" not in changed and "Codex connected" in said,
         f"退出码 {code};{line(said, 'config.toml')};{line(said, 'Codex connected')}")
    last = [l for l in said.splitlines() if l.strip(" │")][-3:]
    c.ok(4, "结尾说怎么把 imbo 加进 PATH", "isn't on your PATH yet" in last[0] and last[1].endswith(f'export PATH="{pc.home}/.local/bin:$PATH"') and "account ID" in last[2], last)


def signing_in(home, email):
    pc = Computer(f"h{home}", IMBO_HOME=f"{L}/{home}")
    return pc, Terminal([IMBO, "login", "--server", URL], pc.env)


def tc005(c):
    pc, t = signing_in("new5", "new5@imbo.test")
    t.see("Email")
    t.type("new5@imbo.test\r")
    c.ok(1, "输入邮箱", t.see("Code sent to new5@imbo.test") and t.see("Code from the email"), line(t.said, "Code sent to"))
    t.type(f"{code_for('new5@imbo.test')}\r")
    c.ok(2, "输入验证码", t.see("New here. Pick a name") and t.see("Your name"), line(t.said, "New here"))
    t.type("alice\r")
    code = t.end()
    got = re.search(r"Account created +alice +ID (\d+)", t.said)
    c.ok(3, "输入名称", code == 0 and got and re.fullmatch(r"[1-9]\d{7}", got.group(1)), f"退出码 {code};{got and got.group(0)}")
    code, said = pc.run(IMBO, "whoami")
    c.ok(4, "whoami", code == 0 and got and re.search(rf"^alice +{got.group(1)}$", said, re.M), said)
    mode = os.stat(f"{L}/new5/credentials").st_mode & 0o777
    c.ok(5, "凭据文件只有本人能读写", mode == 0o600, oct(mode))


def tc006(c):
    email = "new6@imbo.test"
    r = call("POST", "/v1/auth/code", {"email": email})
    c.ok(1, "要验证码", r[0] == 202, r[0])
    right = code_for(email)
    r = [kind(verify(email, "000000" if right != "000000" else "000001")) for _ in range(5)]
    c.ok(2, "错 4 次", r[:4] == ["400 /errors/code-invalid"] * 4, r[:4])
    c.ok(3, "第 5 次错", r[4] == "429 /errors/code-locked", r[4])
    r = verify(email, right, name="six")
    c.ok(4, "再用正确的", kind(r) in ("429 /errors/code-locked", "400 /errors/code-invalid") and "token" not in r[1], kind(r))


def tc007(c):
    email = "new7@imbo.test"
    call("POST", "/v1/auth/code", {"email": email})
    code = code_for(email)
    subprocess.run([SERVER, "dev", "expire-code", email], env=os.environ | {"IMBO_DATA_DIR": f"{L}/server"}, check=True, capture_output=True)
    r = verify(email, code, name="seven")
    c.ok(1, "过期的验证码", kind(r) == "410 /errors/code-expired" and "token" not in r[1], kind(r))


def tc008(c):
    _, t = signing_in("new8", "new8@imbo.test")
    t.see("Email")
    t.type("new8@imbo.test\r")
    t.see("Code from the email")
    t.type(f"{code_for('new8@imbo.test')}\r")
    c.ok(1, "输入正确的验证码", t.see("Your name"), line(t.said, "New here"))
    before = ""
    for n, (what, name, why) in enumerate((("全是数字", "12345678", "Name cannot be all digits."), ("33 个字", "字" * 33, "Name can be at most 32 characters."),
                                           ("带斜杠", "a/b", "Name cannot contain a slash.")), 2):
        t.type("\x7f" * len(before) + f"{name}\r")
        c.ok(n, f"名称{what}", t.see(why), line(t.said, why))
        before = name
    t.type("\x7f" * len(before) + "bob\r")
    code = t.end()
    got = re.search(r"Account created +bob +ID \d{8}", t.said)
    c.ok(5, "输入 bob", code == 0 and got and len(codes("new8@imbo.test")) == 1, f"退出码 {code};{got and got.group(0)};验证码只发过 {len(codes('new8@imbo.test'))} 次")


def tc010(c):
    """With TC-001's first four steps before it and TC-013's after them."""
    pc = Computer("h010", "claude", "codex")
    t = pc.install(THIS, "--server", URL)
    signed = sign_up(t, "new1@imbo.test", "newbie")
    asked = tools_asked(t)
    t.type("\r")
    code = t.end()
    c.lines.append(f"前置:第一次安装 退出码 {code};{line(t.said, 'Account created')};问的 {asked}")
    who, pid = pc.do("whoami")[1], pc.pid()
    at13 = Case("013")
    conf = pc.read(".imbo/config.toml") or ""
    at13.ok(1, "配置里的服务器", f'server = "{URL}"' in conf, conf)
    account = re.search(r"\d{8}", who).group(0)
    at13.ok(2, "服务端日志里它连上了", line(open(LOG, errors="replace").read(), "device connected", f"account={account}"),
            ANSI.sub("", line(open(LOG, errors="replace").read(), "device connected", f"account={account}") or ""))
    DONE.append(at13)

    t = pc.install(THIS, "--server", URL)
    asked = tools_asked(t)
    t.type("\r")
    code = t.end()
    c.ok(1, "再装一次", code == 0 and all(signed) and "Email" not in t.said and line(t.said, "Signed in as newbie", "skipping sign-in") and "Background daemon running" in t.said
         and pc.pid() not in (None, pid) and asked == {"Claude Code": True, "Codex": True},
         f"退出码 {code};{line(t.said, 'Signed in as')};后台 {pid} → {pc.pid()};问的 {asked}")
    c.ok(2, "账号没变", pc.do("whoami")[1] == who and account in who, who)
    rules = json.loads(pc.read(".claude/settings.json"))["permissions"]["allow"]
    modes = re.findall(r"^default_tools_approval_mode.*$", pc.read(".codex/config.toml"), re.M)
    c.ok(3, "放行的规则各只有一处", rules.count("mcp__plugin_imbo_imbo") == 1 and len(modes) == 1, f"{rules} {modes}")


def tc011(c):
    ids = people("011", "ann", "ben", contacts="ann:ben")
    a, b = Seeded("011", "ann"), Seeded("011", "ben")
    code, said = a.do("whoami")
    c.ok(1, "whoami", code == 0 and re.search(rf"^ann +{ids['ann']}$", said, re.M), said)
    code, said = a.do("rename", "ann2")
    c.ok(2, "改名", code == 0 and "ann2" in said, f"退出码 {code};{said}")
    code, said = b.do("contact", "list")
    c.ok(3, "联系人看到的", code == 0 and re.search(rf"ann2\b.*{ids['ann']}", said), said)


def tc012(c):
    people("012", "cat")
    a = Seeded("012", "cat")
    b, t = signing_in("cat2", "cat@imbo.test")
    t.see("Email")
    t.type("cat@imbo.test\r")
    t.see("Code from the email")
    t.type(f"{code_for('cat@imbo.test')}\r")
    code = t.end()
    c.lines.append(f"前置:另一台登录 退出码 {code};{line(t.said, 'Welcome back')}")
    log = f"{L}/cat2/logs/daemon.log"
    until(lambda: os.path.exists(log) and "connected" in open(log).read())
    time.sleep(3)
    code, said = a.do("device", "list")
    rows = said.splitlines()
    other = next((r.split()[-1] for r in rows if "this computer" not in r), None)
    c.ok(1, "看电脑", code == 0 and len(rows) == 2 and sum("this computer" in r for r in rows) == 1, said)
    code, said = a.do("device", "revoke", other, "--yes")
    c.ok(2, "在终端里让另一台退出:要本人在 App、网页或桌面端做", code == 1 and "Only you can do this" in said and len(a.do("device", "list")[1].splitlines()) == 2, f"退出码 {code};{said}")
    call("POST", "/v1/auth/code", {"email": "cat@imbo.test"})
    app = call("POST", "/v1/app/session", {"email": "cat@imbo.test", "code": code_for("cat@imbo.test", 1), "platform": "ios"})[1]["token"]
    ids = [d["id"] for d in call("GET", "/v1/devices", bearer=app)[1]["devices"] if d["id"].endswith(other)]
    r = call("DELETE", f"/v1/devices/{ids[0]}", bearer=app)
    c.ok(3, "在 App 里让它退出", r[0] == 204, r[0])
    said = until(lambda: line(ANSI.sub("", open(log).read()), "4401"), 10)
    time.sleep(3)
    after = ANSI.sub("", open(log).read()).split("4401")[-1]
    c.ok(4, "那台的长连接以 4401 断开,不再连", said and "connected to" not in after, said)
    code, said = b.run(IMBO, "whoami")
    c.ok(5, "那台上 whoami", code != 0 and "imbo login" in said, f"退出码 {code};{said}")
    b.put()
    n = len(codes("cat@imbo.test"))
    t = Terminal([b.imbo, "setup"], b.env, b.home)
    asked = t.see("This computer was signed out.") and t.see("Email")
    t.type("cat@imbo.test\r")
    t.see("Code from the email")
    t.type(f"{code_for('cat@imbo.test', n)}\r")
    code = t.end()
    who = b.run(b.imbo, "whoami")[1]
    c.ok(6, "那台上重跑 imbo setup:说已经退出,重新登录", asked and code == 0 and "skipping sign-in" not in t.said and who.startswith("cat "), f"退出码 {code};{line(t.said, 'This computer was signed out')};{line(t.said, 'Welcome back')};{who}")


def tc048(c):
    people("048", "dan", "eve", contacts="dan:eve")
    pc = Seeded("048", "dan")
    said = [pc.run("sh", "-c", f'"{IMBO}" contact list | true')[1] for _ in range(10)]
    c.ok(1, "输出接给提前退出的程序,10 次", not any(said), said)
    said = pc.run("sh", "-c", f'"{IMBO}" status | head -1')[1]
    c.ok(2, "只看第一行", re.fullmatch(rf"imbo +{re.escape(VERSION)} · daemon running, pid \d+", said), said)


def tc068(c):
    pc = Computer("h068")
    t = pc.install(THIS, "--server", URL)
    c.ok(1, "安装后进入 setup,问邮箱", all([t.see("checksum ok"), t.see("installed"), t.see("Email")]), line(t.said, "installed"))
    t.type("\x03")
    code = t.end()
    c.ok(2, "按 Ctrl-C 退出", code not in (None, 0) and "panicked" not in t.said, f"退出码 {code}")
    c.ok(3, "没留下临时目录", not pc.left(), pc.left())


def with_tools(tc, name, *tools):
    """A computer signed in as a new account, as TC-069 sets one up."""
    people(tc, name)
    pc = Computer(f"h{tc}", *tools)
    pc.sign_in_as(f"{L}/s{tc}/{name}")
    pc.put()
    return pc


def tc069(c):
    pc = with_tools("069", "gina", "opencode", "mcode", "cursor-agent")
    os.makedirs(pc.at("Applications/ZCode.app"))
    pc.write(".cursor/hooks.json", '{"version":1,"hooks":{"stop":[{"command":"notify.sh"}]}}')
    pc.write(".config/opencode/opencode.json", '{"model":"deepseek/deepseek-flash"}')
    files = (".config/opencode/opencode.json", ".cursor/mcp.json", ".cursor/hooks.json", ".cursor/cli-config.json", ".minimax/plugins/imbo/.claude-plugin/plugin.json",
             ".minimax/plugins/imbo/.mcp.json", ".minimax/plugins/imbo/hooks/hooks.json", ".minimax/permission.json", ".zcode/cli/config.json")
    read = lambda: {f: json.loads(pc.read(f) or "{}") for f in files}
    names = lambda hooks: {k: [h.get("command") or [x["command"] for x in h["hooks"]] for h in v] for k, v in hooks.items()}
    code, said = pc.do("setup")
    tools = {t: line(said, f"{t} connected") for t in ("opencode", "Cursor", "MiniMax Code", "ZCode")}
    rows = [line(said, t, "~/") for t in tools]
    c.ok(1, "四个都接上,没装的并成一句", code == 0 and "Signed in as gina" in said and "Imbo also works with Claude Code, Codex, " in said and "not installed" not in said
         and all(rows) and all(tools.values()) and "restart ZCode" in tools["ZCode"], f"退出码 {code};{line(said, 'also works with')};{rows};{tools}")
    now = read()
    d = now[files[0]]
    at = d.get("mcp", {}).get("servers", {}).get("imbo", {})
    c.ok(2, "opencode 的设置", at.get("command") == [pc.imbo, "mcp"] and at.get("codemode") is False and at.get("environment", {}).get("IMBO_HOST") == "opencode"
         and d.get("permission", {}).get("imbo_*") == "allow" and d["model"] == "deepseek/deepseek-flash", d)
    hooks = now[files[2]]["hooks"]
    stop = hooks["stop"][-1]
    c.ok(3, "Cursor 的三份设置", "imbo" in now[files[1]].get("mcpServers", {}) and hooks["stop"][0] == {"command": "notify.sh"} and len(hooks["stop"]) == 2
         and stop["command"].endswith("imbo hook cursor stop") and stop["timeout"] == 2000000 and "loop_limit" in stop and stop["loop_limit"] is None
         and [h["matcher"] for h in hooks["preToolUse"]] == ["^MCP:imbo_"] and len(hooks["postToolUse"]) == len(hooks["beforeSubmitPrompt"]) == 1
         and "Mcp(imbo:*)" in now[files[3]]["permissions"]["allow"], [now[f] for f in files[1:4]])
    hooks, rules = now[files[6]]["hooks"], now[files[7]]
    c.ok(4, "MiniMax Code 的插件和允许规则", now[files[4]] and now[files[5]]["mcpServers"]["imbo"]["timeout"] == 840000
         and sorted(hooks) == ["PreToolUse", "SessionEnd", "SessionStart", "Stop", "UserPromptSubmit"] and all(x["timeout"] == 10 for v in hooks.values() for h in v for x in h["hooks"])
         and rules["version"] == 2 and [r["tool_name"] for r in rules["allow"]] == ["bash"] and rules["allow"][0]["matcher"]["pattern"].endswith("imbo wait:*"), [names(hooks), rules])
    d = now[files[8]]
    mode = oct(os.stat(pc.at(files[8])).st_mode & 0o777)
    c.ok(5, "ZCode 的设置", mode == "0o600" and d["mcp"]["servers"]["imbo"]["enabled"] is True and d["hooks"]["enabled"] is True
         and all(len(d["hooks"]["events"][e]) == 1 and "imbo hook zcode" in json.dumps(d["hooks"]["events"][e]) for e in ("Stop", "UserPromptSubmit"))
         and {"mcp__imbo__send", "mcp__imbo__inbox"} <= set(d["permission"]["allowedTools"]), f"权限 {mode};{d}")
    code, said = pc.do("setup")
    c.ok(6, "再来一次,一处都没多", code == 0 and read() == now, f"退出码 {code};变了的 {[f for f, v in read().items() if v != now[f]]}")
    code, said = pc.do("uninstall", "--yes")
    d = read()
    c.ok(7, "卸载后 Imbo 写的都没了", code == 0 and not os.path.exists(pc.at(".minimax/plugins/imbo")) and d[files[7]].get("allow") == [] and d[files[2]]["hooks"] == {"stop": [{"command": "notify.sh"}]}
         and d[files[0]] == {"model": "deepseek/deepseek-flash"} and "imbo" not in json.dumps(d[files[8]]), f"退出码 {code};{d}")


def tc070(c):
    pc = with_tools("070", "hana", "mcode", "cursor-agent")
    with open(f"{pc.bin}/opencode", "w") as f:
        f.write("#!/bin/sh\necho 1.19.4\n")
    os.chmod(f"{pc.bin}/opencode", 0o755)
    broken = '{"version":1,'
    pc.write(".cursor/hooks.json", broken)
    pc.write(".minimax/permission.json", '{"allow":["bash(git status:*)"],"deny":[]}')
    pc.write(".minimax/config.yaml", "permission:\n  storageWriteVersion: 1\n")
    code, said = pc.do("setup")
    old = line(said, "opencode 1.19.4 isn't supported; Imbo works with opencode 2")
    cursor, mini, asks = line(said, "Cursor:", "~/.cursor/hooks.json"), line(said, "MiniMax Code connected"), line(said, "storageWriteVersion")
    c.ok(1, "旧版不接,坏的报错,没装的只在那一句里", code == 0 and old and not line(said, "opencode", "~/.config/opencode") and cursor and mini and asks
         and (line(said, "ZCode") or "Imbo also works with").startswith("●  Imbo also works with Claude Code, Codex, "), f"退出码 {code}\n{said}")
    c.ok(2, "坏的那份没动,opencode 的没建", pc.read(".cursor/hooks.json") == broken and not os.path.exists(pc.at(".config/opencode")), pc.read(".cursor/hooks.json"))
    d = json.loads(pc.read(".minimax/permission.json"))
    c.ok(3, "旧格式的允许规则换成新的", d["version"] == 2 and d["allow"][0] == {"tool_name": "bash", "matcher": {"kind": "command", "pattern": "git status:*"}}
         and d["allow"][1]["matcher"]["pattern"].endswith("imbo wait:*") and len(d["allow"]) == 2 and not d.get("deny"), d)


def tc084(c):
    pc = with_tools("084", "ivy", "opencode", "mcode", "cursor-agent")
    os.makedirs(pc.at("Applications/ZCode.app"))
    broken = '{"version":1,'
    pc.write(".cursor/hooks.json", broken)
    code, said = pc.do("setup")
    ready = line(said, "Background daemon running")
    tools = [line(said, f"{t} connected") for t in ("opencode", "MiniMax Code", "ZCode")]
    cursor = line(said, "Cursor:")
    c.ok(1, "不接终端时每一步都有结果", code == 0 and ready and f"connected to {URL}" in ready and all(tools) and "restart ZCode to load them" in tools[2]
         and cursor and "~/.cursor/hooks.json" in cursor and pc.read(".cursor/hooks.json") == broken, "\n".join([f"退出码 {code}", ready or said, *map(str, tools), str(cursor)]))


def tc302(c):
    pc = with_tools("302", "lena")
    code, said = pc.do("setup")
    ready = line(said, "Background daemon running")
    none = line(said, "Nothing to connect on this computer yet.")
    c.ok(1, "setup", code == 0 and "Signed in as lena" in said and ready and f"connected to {URL}" in ready and none, f"退出码 {code};{ready};{none}")
    ask = lambda: pc.run(sys.executable, f"{HERE}/mcp-call.py", pc.at(".imbo"), "contacts", "{}", "--session", "claude-code:302aaa", IMBO=pc.imbo)
    code, said = ask()
    c.ok(2, "已开着的会话调 contacts", code == 0 and "error" not in said.lower(), said)
    code, said = pc.do("uninstall", "--yes")
    lines = [l.strip() for l in said.splitlines()]
    gone = next((i for i, l in enumerate(lines) if "Background daemon stopped and removed" in l), None)
    down = lambda: not os.path.exists(pc.at(".imbo/daemon.sock")) and not pc.daemons()
    c.ok(3, "uninstall 停掉后台", code == 0 and gone is not None and lines[gone + 1].startswith("To delete the program too: ") and down(), f"退出码 {code};{said};后台 {pc.daemons()}")
    code, said = ask()
    time.sleep(3)
    c.ok(4, "那个会话再调:报错,后台没被拉起来", code != 0 and "imbo setup" in said and down(), f"{said};后台 {pc.daemons()}")


def uninstall001(c):
    pc = with_tools("un1", "nora", "claude", "codex")

    def asked():
        """`imbo uninstall` in a terminal, answered no: what it asks and its exit code."""
        t = Terminal([pc.imbo, "uninstall"], pc.env, pc.home)
        t.see("sign this computer out?")
        t.type("n")
        code = t.end()
        return line(t.said, "sign this computer out?"), code

    def drop(tool):
        """Disconnects it as the desktop App does."""
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(60)
        s.connect(pc.at(".imbo/daemon.sock"))
        s.sendall(json.dumps({"op": "disconnect_tool", "tool": tool}).encode() + b"\n")
        return s.makefile().readline()
    pc.do("setup")
    was = pc.pid(), pc.read(".claude/settings.json"), pc.read(".codex/config.toml")
    said, code = asked()
    c.ok(1, "两种都接着,只念这两种", said and said.endswith("Disconnect Claude Code and Codex, stop the daemon and sign this computer out?"), said)
    c.ok(2, "答不,什么都没动", was == (pc.pid(), pc.read(".claude/settings.json"), pc.read(".codex/config.toml")) and was[0], f"退出码 {code};{pc.pid()}")
    drop("codex")
    said, _ = asked()
    c.ok(3, "断开 Codex,只念 Claude Code", said and said.endswith("Disconnect Claude Code, stop the daemon and sign this computer out?"), said)
    drop("claude-code")
    said, _ = asked()
    c.ok(4, "一种都没接,不念工具", said and said.endswith("Stop the daemon and sign this computer out?"), said)


def tc553(c):
    pc = with_tools("553", "mia")

    def slow():
        """The daemon answers the signal to end five seconds late."""
        pid = pc.pid()
        os.kill(pid, signal.SIGSTOP)
        threading.Timer(5, os.kill, (pid, signal.SIGCONT)).start()
        return pid

    def set_up(n, what):
        code, said = pc.do("setup")
        ready = line(said, "Background daemon running")
        c.ok(n, what, code == 0 and "Signed in as mia" in said and ready and f"connected to {URL}" in ready and "bootstrap failed" not in said, f"退出码 {code};{ready or said}")

    set_up(1, "setup")
    was = slow()
    code, said = pc.do("setup", "--refresh")
    c.ok(2, "旧的退得慢时 setup --refresh", code == 0 and "Background daemon restarted" in said and "bootstrap failed" not in said, f"退出码 {code};{said}")
    now = pc.pid()
    c.ok(3, "只剩新的那个后台", now not in (None, was) and pc.daemons() == [now], f"{was} → {now};在跑的 {pc.daemons()}")
    slow()
    set_up(4, "旧的退得慢时 setup")


def tc108(c):
    people("108", "gus")
    base, _ = page(GOOD)
    pc = Seeded("108", "gus", IMBO_DOWNLOAD_BASE=base)
    until(lambda: "checked for a new version" in pc.logged(), 40)
    found = f"{pc.dir}/state/latest-version"
    said = line(pc.logged(), "checked for a new version")
    c.ok(1, "后台查到新版本", said and f"latest={NEWER}" in said and open(found).read() == f"{NEWER}\n", said)
    code, lines = typed(pc, "whoami")
    hint = f"imbo {NEWER} is out (you have {VERSION}) · run `imbo update`"
    c.ok(2, "终端里 whoami 末尾提示", code == 0 and lines[0].startswith("gus ") and lines[-1] == hint, lines)
    code, said = pc.do("whoami")
    c.ok(3, "不接终端时不提示", code == 0 and said.splitlines() == lines[:-1], said)
    three = pc.do("status")[1].splitlines()[:3]
    c.ok(4, "status 前三行", re.fullmatch(rf"imbo +{re.escape(VERSION)} · daemon running, pid \d+", three[0]) and three[1] == f"! imbo {NEWER} is out  run `imbo update`" and "Signed in as gus" in three[2], three)
    open(found, "w").write("0.2.9\n")
    code, lines = typed(pc, "whoami")
    two = pc.do("status")[1].splitlines()[:2]
    c.ok(5, "记下的版本更低时都不提示", code == 0 and not line("\n".join(lines), "is out") and "Signed in as gus" in two[1], [lines, two])
    pc.stop()
    pc.start(IMBO_DOWNLOAD_BASE="http://127.0.0.1:9")
    until(lambda: "version check failed" in pc.logged(), 40)
    said = line(pc.logged(), "version check failed")
    status = pc.do("status")[1].splitlines()[:4]
    c.ok(6, "查不到时照常用", said and open(found).read() == "0.2.9\n" and "Signed in as gus" in status[1] and status[2].endswith(f"Connected to {URL}"), [said, status])


def tc109(c):
    ids = people("109", "jade")
    pc = Computer("h109", "codex")
    pc.sign_in_as(f"{L}/s109/jade")
    os.makedirs(os.path.dirname(pc.imbo))
    subprocess.run(["tar", "-xzf", f"{L}/www/this/{PKG}", "-C", os.path.dirname(pc.imbo)], check=True)
    good, bad = page(GOOD)[0], page(dist("bad109", f"{L}/imbo-{NEWER}", NEWER, one_off))[0]
    code, said = pc.do("setup", IMBO_DOWNLOAD_BASE=good)
    c.lines.append(f"前置:setup 退出码 {code};{line(said, 'Claude Code')};{line(said, 'Codex connected')}")
    pc.add("claude")
    pid = pc.pid()
    code, said = pc.do("update", IMBO_DOWNLOAD_BASE=bad)
    want = [f"downloading imbo {NEWER} from {bad}", f"Couldn't update: checksum mismatch for {PKG} "]
    c.ok(1, "校验和不对的更新", pc.read(".imbo/state/tools") == "codex\n" and code == 1 and all(w in said for w in want) and said.endswith("Nothing was changed."), f"退出码 {code};{said}")
    now = pc.run(pc.imbo, "--version")[1]
    c.ok(2, "什么都没换", now == f"imbo {VERSION}" and pc.pid() == pid, f"{now};后台 {pid} → {pc.pid()}")
    code, said = pc.do("update", IMBO_DOWNLOAD_BASE=good)
    want = [f"Updated imbo {VERSION} → {NEWER}  ~/.local/bin/imbo", "Background daemon restarted", "Codex reconnected", "Sessions that were already open use the new version after a restart."]
    at = [said.find(w) for w in want]
    c.ok(3, "更新", code == 0 and -1 not in at and at == sorted(at) and "Claude Code" not in said, f"退出码 {code};{said}")
    until(lambda: "Connected to" in pc.do("status")[1])
    now, status = pc.run(pc.imbo, "--version")[1], pc.do("status")[1]
    c.ok(4, "换成了新的,后台也是", now == f"imbo {NEWER}" and f"{NEWER} · daemon running" in status and pc.pid() not in (None, pid) and "Signed in as jade" in status
         and f"Connected to {URL}" in status and "is out" not in status, f"{now};后台 {pid} → {pc.pid()};{status.splitlines()[:3]}")
    said = pc.do("whoami")[1]
    c.ok(5, "还是那个账号", re.search(rf"^jade +{ids['jade']}$", said, re.M), said)
    conf = pc.read(".codex/config.toml")
    c.ok(6, "Codex 还接着,没装过的不接", "[mcp_servers.imbo]" in conf and f'command = "{pc.imbo}"' in conf and not os.path.exists(pc.at(".claude")), conf)
    was = os.stat(pc.imbo).st_mtime_ns
    code, said = pc.do("update", IMBO_DOWNLOAD_BASE=good)
    c.ok(7, "已经是最新的", code == 0 and said.endswith(f"imbo {NEWER} is the latest version") and os.stat(pc.imbo).st_mtime_ns == was and not pc.left(), f"退出码 {code};{said}")


def tc112(c):
    www = dist("www112", RELEASE, NEWER)
    counted = lambda asked, path: [how for p, how in asked if p == path]
    pc = Computer("h112")
    base, asked = page(www, 2)
    code, said = pc.run("sh", INSTALL, IMBO_DOWNLOAD_BASE=base)
    tries = {p: counted(asked, p) for p in (f"/{PKG}", "/checksums.txt")}
    c.ok(1, "前两次断开,第三次下完", code == 0 and "checksum ok" in said and f"installed {pc.imbo}" in said and all(t == ["dropped", "dropped", "served"] for t in tries.values()), f"退出码 {code};{tries}")
    other = Computer("h112b")
    base, asked = page(www, 9)
    code, said = other.run("sh", INSTALL, IMBO_DOWNLOAD_BASE=base)
    c.ok(2, "一直断开:试四次,什么都没装", code == 1 and said.splitlines()[-1].endswith(f"download failed: {base}/{PKG}") and asked == [(f"/{PKG}", "dropped")] * 4
         and not os.path.exists(other.imbo) and not other.left(), f"退出码 {code};{said.splitlines()[-1]};{asked}")
    was = os.stat(pc.imbo).st_mtime_ns
    base, asked = page(www, 9)
    code, said = pc.do("update", IMBO_DOWNLOAD_BASE=base)
    c.ok(3, "一直断开时更新:试四次,什么都没换", code == 1 and f"Couldn't update: download {base}/version" in said and said.endswith("Nothing was changed.") and asked == [("/version", "dropped")] * 4
         and os.stat(pc.imbo).st_mtime_ns == was, f"退出码 {code};{said};{asked}")
    base, asked = page(www, 2)
    code, said = pc.do("update", IMBO_DOWNLOAD_BASE=base)
    tries = {p: counted(asked, p) for p in ("/version", f"/{PKG}", "/checksums.txt")}
    want = [f"downloading imbo {NEWER} from {base}", f"Updated imbo {VERSION} → {VERSION}  ~/.local/bin/imbo", "Not signed in on this computer · run `imbo setup` to sign in"]
    c.ok(4, "前两次断开时更新:第三次下完", code == 0 and all(w in said for w in want) and all(t == ["dropped", "dropped", "served"] for t in tries.values())
         and pc.run(pc.imbo, "--version")[1] == f"imbo {VERSION}" and not pc.left(), f"退出码 {code};{said};{tries}")


def before(tc, name, *tools, contacts="", also=()):
    """A computer the last release was set up on, with this server."""
    ids = people(tc, name, *also, contacts=contacts)
    pc = Computer(f"h{tc}", *tools)
    pc.sign_in_as(f"{L}/s{tc}/{name}")
    pc.put(OLD)
    code, said = pc.do("setup")
    return pc, ids, code == 0 and f"connected to {URL}" in said and said, pc.pid()


def once(pc):
    """What Imbo wrote for the tools, and whether each is there just once."""
    allow = json.loads(pc.read(".claude/settings.json"))["permissions"]["allow"]
    codex = pc.read(".codex/config.toml")
    keys = re.findall(r"^(?:\[mcp_servers\.imbo\]|default_tools_approval_mode|tool_timeout_sec|env_vars)", codex, re.M)
    hooks = json.loads(pc.read(".cursor/hooks.json") or '{"hooks": {}}')["hooks"]
    good = allow.count("mcp__plugin_imbo_imbo") == 1 and len(keys) == len(set(keys)) == 4 and all(len([h for h in v if "imbo" in h["command"]]) == 1 for v in hooks.values())
    return good, f"{allow};{keys};Cursor 的钩子 {sorted(hooks)}"


def same(pc, name, account, was, version):
    """Whether the new daemon runs, alone, for the same account and computer."""
    until(lambda: "Connected to" in pc.do("status")[1])
    status, who, devices = pc.do("status")[1], pc.do("whoami")[1], pc.do("device", "list")[1].splitlines()
    good = f"{version} · daemon running" in status and pc.pid() not in (None, was) and pc.daemons() == [pc.pid()] and f"Connected to {URL}" in status \
        and re.search(rf"^{name} +{account}$", who, re.M) and len(devices) == 1
    return good, f"后台 {was} → {pc.pid()};{status.splitlines()[:3]};{who.splitlines()[0]};电脑 {len(devices)} 台"


def update002(c):
    tools = ("Claude Code", "Codex", "opencode", "MiniMax Code", "Cursor")
    pc, ids, said, pid = before("u2", "olga", "claude", "codex", "opencode", "mcode", "cursor-agent", contacts="olga:pete", also=("pete",))
    pete = Seeded("u2", "pete")
    now = NUMBERED["2.0"]
    base, _ = page(dist("release", numbered(now), now))
    c.ok(1, f"{WAS} 接好五个工具,连着这一版的服务器", said and all(f"{t} connected" in said for t in tools), "\n".join(l for l in (said or "").splitlines() if "connected" in l))
    pete.do("send", "olga", "before the update")
    got = until(lambda: "before the update" in pc.do("inbox", "--all")[1])
    sent = threading.Timer(1, pete.do, ("send", "olga", "during the update"))
    sent.start()
    code, said = pc.do("update", IMBO_DOWNLOAD_BASE=base)
    sent.join()
    if MAC:
        c.ok(2, "更新,一条命令", got and code == 0 and f"Updated imbo {WAS} → {now}" in said and "Background daemon restarted" in said and all(f"{t} reconnected" in said for t in tools), f"退出码 {code};{said}")
    else:  # 0.2.36 looks for itself by a name Linux marks as deleted by then
        c.ok(2, "更新换好程序,说要跑一次 setup", got and code == 1 and f"Updated imbo {WAS} → {now}" in said and "run `imbo setup`" in said, f"退出码 {code};{said}")
        code, said = pc.do("setup")
        c.ok(2, "跑一次 setup", code == 0 and "Signed in as olga" in said and f"connected to {URL}" in said and all(f"{t} connected" in said for t in tools), f"退出码 {code}")
    c.ok(3, "后台是新的,还是那个账号、那台电脑", *same(pc, "olga", ids["olga"], pid, now))
    c.ok(4, "各工具的配置里 Imbo 的各只有一处", *once(pc))
    inbox = until(lambda: (lambda s: s if "during the update" in s else "")(pc.do("inbox", "--all")[1]))
    code, said = pc.do("send", "pete", "after the update")
    back = until(lambda: "after the update" in pete.do("inbox", "--all")[1])
    c.ok(5, "更新前和更新当中收到的各一条,更新后发得出去", all(inbox.count(t) == 1 for t in ("before the update", "during the update")) and code == 0 and back, f"{inbox};{said}")


def update003(c):
    pc, ids, said, pid = before("u3", "rita", "claude", "codex")
    c.ok(1, f"{WAS} 接好两个工具,连着这一版的服务器", said, line(said or "", "Background daemon running"))
    t = pc.install(THIS, "--server", URL)
    asked = tools_asked(t)
    t.type("\r")
    code = t.end()
    c.ok(2, "重跑安装命令,不用再登录", code == 0 and line(t.said, "installed", f"imbo {VERSION}") and line(t.said, "Signed in as rita", "skipping sign-in") and "you@example.com" not in t.said
         and asked == {"Claude Code": True, "Codex": True} and all(f"{x} connected" in t.said for x in asked), f"退出码 {code};{line(t.said, 'installed')};{line(t.said, 'Signed in as')};问的 {asked}")
    c.ok(3, "后台是新的,还是那个账号、那台电脑", *same(pc, "rita", ids["rita"], pid, VERSION))
    c.ok(4, "各工具的配置里 Imbo 的各只有一处", *once(pc))


def tc110(c):
    people("110", "hal", "ida", contacts="hal:ida")
    a, b = Seeded("110", "hal"), Seeded("110", "ida")
    restart_server(IMBO_MIN_CLIENT_VERSION=NEWER)
    said = until(lambda: line(a.logged(), "this server needs a newer imbo; run `imbo update`"))
    time.sleep(10)
    last = [l for l in a.logged().strip().splitlines() if "checked for a new version" not in l][-1]
    c.ok(1, "后台说要更新,10 秒里不再连", said and f"min={NEWER}" in said and last.endswith(said), said)
    why = f"Not connected to {URL} this server needs imbo {NEWER} or newer; run `imbo update`"
    said = a.do("status")[1]
    c.ok(2, "status", why in said, line(said, "Not connected"))
    code, said = a.do("send", "ida", "ping-110")
    must = f"This Imbo server needs imbo {NEWER} or newer; this computer has {VERSION}. Run `imbo update` in a terminal."
    c.ok(3, "发消息", code == 1 and "Imbo needs an update" in said.splitlines()[0] and must in said, f"退出码 {code};{said}")
    tool = lambda: a.run(sys.executable, f"{HERE}/mcp-call.py", a.dir, "send", '{"to":"ida","body":"ping-110"}', "--session", "claude-code:11111111-aaaa-bbbb-cccc-000000110001", IMBO=IMBO)[1]
    said = tool()
    c.ok(4, "会话里发", said == f"Imbo error (Imbo needs an update): {must}", said)
    del os.environ["IMBO_MIN_CLIENT_VERSION"]
    restart_server()
    time.sleep(5)
    said = a.do("status")[1]
    c.ok(5, "服务器放低要求后,没重启的后台照旧不连", why in said, line(said, "Not connected"))
    for pc in (a, b):
        pc.stop()
        pc.start()
    until(lambda: f"Connected to {URL}" in a.do("status")[1])
    said, inbox = a.do("status")[1], b.do("inbox", "--all")[1]
    c.ok(6, "重启后连上,没发出去的没有补发", f"Connected to {URL}" in said and "ping-110" not in inbox, [said.splitlines()[:3], inbox])


def tc009(c):
    restart_server(IMBO_SKIP_CODE_WAIT="0")
    r = call("POST", "/v1/auth/code", {"email": "not-an-email"})
    c.ok(1, "邮箱格式不对", kind(r) == "400 /errors/invalid-email", kind(r))
    a, b = (call("POST", "/v1/auth/code", {"email": "new9@imbo.test"}) for _ in range(2))
    c.ok(2, "一分钟内要两次", a[0] == 202 and kind(b) == "429 /errors/rate-limited" and 0 < int(b[2] or 0) <= 60, f"{a[0]};{kind(b)} Retry-After {b[2]}")


# TC-013 looks at what TC-010 installed.
AT_ONCE = {"109": tc109, "UPDATE-002": update002, "UPDATE-003": update003, "108": tc108, "553": tc553, "010": tc010, "112": tc112, "004": tc004, "302": tc302, "UNINSTALL-001": uninstall001, "084": tc084, "012": tc012, "068": tc068, "069": tc069, "070": tc070,
           "008": tc008, "005": tc005, "011": tc011, "048": tc048, "003": tc003, "002": tc002, "006": tc006, "007": tc007}
ALONE = {"110": tc110, "009": tc009}
DONE = []


def run(tc, case):
    c = Case(tc)
    try:
        case(c)
    except Exception as e:
        import traceback
        at = [f.lineno for f in traceback.extract_tb(e.__traceback__) if f.filename == __file__]
        c.ok("-", "没走完", False, f"{type(e).__name__}: {e},第 {at} 行")
    DONE.append(c)


def main():
    global THIS, GOOD
    name = sys.argv[1] if len(sys.argv) > 1 else "local"
    want = ["010" if w == "013" else w for w in sys.argv[2:]]
    chosen = lambda cases: {k: f for k, f in cases.items() if (k in want if want else (k != "553" or MAC) and (k not in ("UPDATE-002", "UPDATE-003") or OLD))}
    subprocess.run(["sh", ENV, "down"], capture_output=True)
    THIS, GOOD = page(dist("this", RELEASE, VERSION))[0], dist("good", numbered(NEWER), NEWER)
    # Every daemon looks for a newer version 10 s after it starts.
    subprocess.run(["sh", ENV, "up"], env=os.environ | {"IMBO_DOWNLOAD_BASE": THIS}, check=True, capture_output=True)
    try:
        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            list(pool.map(lambda kv: run(*kv), chosen(AT_ONCE).items()))
        for kv in chosen(ALONE).items():
            run(*kv)
    finally:
        for pc in COMPUTERS:
            with contextlib.suppress(Exception):
                pc.remove()
        subprocess.run(["sh", ENV, "down"], capture_output=True)
    root = os.path.dirname(HERE)
    out = next((d for d in (f"{root}/docs/test-runs", f"{root}/../docs/test-runs") if os.path.isdir(d)), None)
    if out:
        with open(f"{out}/{name.lower()}-install.txt", "w") as f:
            f.write("\n".join(l for c in sorted(DONE, key=lambda c: c.tc) for l in c.lines) + "\n")
    failed = sorted(c.tc for c in DONE if c.failed)
    print(f"cases: {len(DONE)}, failed steps: {sum(c.failed for c in DONE)}{' in ' + ', '.join(failed) if failed else ''}")
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
