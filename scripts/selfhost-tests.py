#!/usr/bin/env python3
"""A server someone runs themselves, and the local interfaces under the
sessions list (docs/TEST.md): TC-039, TC-040 and TC-103 (the bundled
database, sign-up by email domain, a database a newer build has migrated),
TC-043 (memory of 30 sessions), TC-067, TC-515 and TC-647 (registering
sessions, listing them), TC-318 (the public count of live sessions), TC-554
(a slow network) and TC-JOB-022 (50 jobs a day).

    . crates/scripts/local-env.sh
    python3 crates/scripts/selfhost-tests.py <RUN-ID> [318 515 647 067 043 554 039 040 103 JOB-022]

The cases share one `local-env.sh up alice:bob`, always in the order above,
and those from 554 on run while TC-318 waits out the two minutes its count is
kept. The servers of TC-039, TC-040 and TC-103 have their own data in $L and
a free port each. TC-043 weighs the release build, $RELEASE_IMBO or
target/release/imbo. Needs psql. Lines go to docs/test-runs/<run>-tc-NNN.txt
as in parity-tests.py; exits 1 when any step failed. Under four minutes.
"""

import datetime
import http.client
import importlib.util
import json
import os
import pty
import re
import select
import socket
import subprocess
import sys
import time
import types
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, f"{name}-tests.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


P, J = load("parity"), load("job")
L, PORT, IMBO, OUT, check, imbo, typ, ids = P.L, P.PORT, P.IMBO, P.OUT, P.check, P.imbo, P.typ, P.ids
RELEASE = os.environ.get("RELEASE_IMBO") or os.path.join(os.path.dirname(HERE), "target/release/imbo")
ORDER = ["318", "515", "647", "067", "043", "554", "039", "040", "103", "JOB-022"]
# What runs while TC-318 waits, and the seconds each takes at most.
MEANWHILE = {"554": 70, "039": 20, "040": 10, "103": 20, "JOB-022": 6}
TODO = []
RUN = ""
SHARED = False


def skip(tc, n, why):
    OUT.append(f"SKIP TC-{tc} #{n} {why}")
    print(OUT[-1], flush=True)


def share():
    """The server and the seed the cases have in common."""
    global SHARED
    if not SHARED:
        os.environ.pop("IMBO_JOBS_PER_DAY", None)
        P.up("alice:bob")
        SHARED = True


def until(f, seconds):
    end = time.time() + seconds
    while not (v := f()) and time.time() < end:
        time.sleep(0.1)
    return v


def text(path):
    return open(path, errors="replace").read() if os.path.exists(path) else ""


def sql(q, data=f"{L}/server"):
    port = text(f"{data}/pg/pgdata/postmaster.pid").splitlines()[3].strip()
    return subprocess.run(["psql", "-qAtX", "-v", "ON_ERROR_STOP=1", f"postgres://postgres@127.0.0.1:{port}/postgres", "-c", q],
                          check=True, capture_output=True, text=True).stdout.strip()


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def get(port, method, path, body=None, headers=()):
    """(status, body, headers), or None when nothing answers."""
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        c.request(method, path, json.dumps(body) if body else None, {"content-type": "application/json", **dict(headers)})
        r = c.getresponse()
        return r.status, json.loads(r.read() or b"{}"), {k.lower(): v for k, v in r.getheaders()}
    except OSError:
        return None
    finally:
        c.close()


def below(who, contact):
    """The sessions `who` sees under a contact: {short ID: line}."""
    rows, inside = {}, False
    for line in imbo(who, "contact", "list")[1].splitlines():
        if not line.startswith(" "):
            inside = line.split()[:1] == [contact]
        elif inside and (m := re.search(rf"{contact}/(\w+)", line)):
            rows[m.group(1)] = " ".join(line.split())
    return rows


def stop_daemon(who):
    pid = int(text(f"{who if who.startswith('/') else f'{L}/{who}'}/daemon.pid") or 0)
    if pid:
        subprocess.run(["kill", str(pid)], capture_output=True)
        until(lambda: subprocess.run(["kill", "-0", str(pid)], capture_output=True).returncode, 10)


def connects(who):
    return len(re.findall(r"\bconnected sessions=", text(f"{L}/{who}/daemon.log")))


def ask_daemon(who, **request):
    with socket.socket(socket.AF_UNIX) as s:
        s.connect(f"{L}/{who}/daemon.sock")
        s.sendall((json.dumps(request) + "\n").encode())
        return json.loads(s.makefile().readline())


class Server:
    """A server beside the shared one, with its data in $L/<name>."""

    def __init__(self, name, **env):
        self.data, self.log, self.port = f"{L}/{name}", f"{L}/{name}.log", free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        clean = {k: v for k, v in os.environ.items() if k not in ("DATABASE_URL", "IMBO_SIGNUP_EMAIL_DOMAINS")}
        self.env = {**clean, "IMBO_DATA_DIR": self.data, "IMBO_LISTEN": f"127.0.0.1:{self.port}", "IMBO_MAIL_LOG_ONLY": "1", **env}

    def start(self):
        """Its health, within a minute, and what it wrote to the log."""
        before = len(text(self.log))
        with open(self.log, "a") as f:
            self.process = subprocess.Popen([os.environ["S"]], env=self.env, stdout=f, stderr=f)
        health = until(lambda: self.process.poll() is not None or get(self.port, "GET", "/v1/health"), 60)
        return health[1] if isinstance(health, tuple) else {}, text(self.log)[before:]

    def stop(self):
        self.process.terminate()
        return self.process.wait(30)


def sign_in(home, server, email, name):
    """`imbo login` the way a person does it, in a terminal: the account ID it shows."""
    pid, fd = pty.fork()
    if pid == 0:
        os.environ["IMBO_HOME"] = home
        os.execv(IMBO, [IMBO, "login", "--server", server.url])
    out = ""

    def says(pattern, seconds=15):
        nonlocal out
        end = time.time() + seconds
        while not (m := re.search(pattern, P.ANSI.sub("", out))) and time.time() < end:
            if select.select([fd], [], [], 0.2)[0]:
                try:
                    out += os.read(fd, 4096).decode(errors="replace")
                except OSError:
                    break
        return m

    def code():
        return re.findall(rf"mail-log-only code=(\d{{6}}) email={re.escape(email)}", text(server.log))

    for prompt, answer in ((r"Email", lambda: email), (r"Code from the email", lambda: until(code, 5)[-1]), (r"Your name", lambda: name)):
        if not says(prompt):
            break
        os.write(fd, answer().encode() + b"\r")
    m = says(r"account ID (\d+)\s")
    os.close(fd)
    os.waitpid(pid, 0)
    return m and m.group(1)


def tc039():
    s = Server("selfhost")
    home = f"{L}/selfhost-home"
    health, log = s.start()
    lines = [re.sub(r"^\S+\s+INFO ", "", l).replace(s.data, "$L/selfhost") for l in log.splitlines() if "embedded" in l]
    check("039", 1, "不设 DATABASE_URL 也起得来", health.get("status") == "ok" and "starting embedded postgres" in log
          and re.search(r'database ready .*db="embedded"', log), f"health {health.get('status')};日志 {lines}")
    me = sign_in(home, s, "self@imbo.test", "self")
    check("039", 2, "imbo login 注册", bool(me), f"账号 ID {me}")
    ended = s.stop()
    health, log = s.start()
    check("039", 3, "停掉再启动", health.get("status") == "ok", f"停时退出码 {ended};health {health.get('status')}")
    rc, out = imbo(home, "whoami")
    check("039", 4, "重启后 imbo whoami", rc == 0 and me and re.search(rf"\b{me}\b", out), f"退出码 {rc};{' '.join(out.split())}")
    rows = [l.split(None, 3) for l in subprocess.run(["ps", "-ax", "-o", "pid=,ppid=,user=,comm="], capture_output=True, text=True).stdout.splitlines()]
    mine = {str(s.process.pid), text(f"{s.data}/pg/pgdata/postmaster.pid").split("\n")[0]}
    while more := {r[0] for r in rows if r[1] in mine} - mine:
        mine |= more
    who = [(r[2], os.path.basename(r[3])) for r in rows if r[0] in mine]
    check("039", 5, "服务端和 postgres 都不是 root", {"imbo-server", "postgres"} <= {c.rstrip(":") for _, c in who} and all(u != "root" for u, _ in who),
          f"{len(who)} 个进程 {sorted(set(who))}")
    stop_daemon(home)
    s.stop()


def tc040():
    s = Server("selfhost-domain", IMBO_SIGNUP_EMAIL_DOMAINS="example.com")
    s.start()
    st, b, _ = get(s.port, "POST", "/v1/auth/code", {"email": "x@gmail.com"})
    sent = "email=x@gmail.com" in text(s.log)
    check("040", 1, "域外的邮箱", st == 403 and typ(b) == "/errors/signup-closed" and not sent, f"{st} {typ(b)};{b.get('detail')};验证码{'发了' if sent else '没发'}")
    st, b, _ = get(s.port, "POST", "/v1/auth/code", {"email": "x@example.com"})
    sent = "email=x@example.com" in text(s.log)
    check("040", 2, "域内的邮箱", st == 202 and sent, f"{st};验证码{'发了' if sent else '没发'}")
    s.stop()


def tc103():
    s = Server("rollback", IMBO_DEV="1")
    version = subprocess.run([os.environ["S"], "--version"], capture_output=True, text=True).stdout.split()[-1]
    health, log = s.start()
    check(103, 1, "空数据目录启动", health.get("status") == "ok" and "database ready" in log, f"health {health.get('status')} {health.get('version')}")
    # What a newer build would leave, without building one: its migration's table and the record that it ran.
    sql("CREATE TABLE rollback_probe (id int); INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) "
        "VALUES (9999, 'rollback probe', true, '\\x00', 0)", s.data)
    s.stop()
    s.start()
    left = sql("SELECT version, success, to_regclass('rollback_probe') FROM _sqlx_migrations ORDER BY version DESC LIMIT 1", s.data)
    check(103, 2, "库被更新的版本升过（不另编新版本，直接在库里写 9999 号迁移的记录和它的表代替）", left == "9999|t|rollback_probe", f"最新一条迁移 {left}")
    s.stop()
    health, log = s.start()
    refused = "previously applied but is missing" in log
    check(103, 3, "被测构建在这个库上再启动", health.get("status") == "ok" and health.get("version") == version and "database ready" in log and not refused,
          f"health {health.get('status')} {health.get('version')};被测 {version};previously applied but is missing {'有' if refused else '没有'}")
    s.stop()


def tc043():
    if not os.access(RELEASE, os.X_OK):
        return skip("043", 1, f"没有 release 版的 imbo：{RELEASE}")
    share()
    home = f"{L}/bob"
    stop_daemon("bob")
    before = connects("bob")
    env = {**os.environ, "IMBO_HOME": home, "ANTIGRAVITY_APP_DATA_DIR": f"{home}/agy-none", "IMBO": RELEASE, "PYTHONUNBUFFERED": "1"}
    with open(f"{home}/daemon.log", "a") as f:
        daemon = subprocess.Popen([RELEASE, "daemon"], env=env, stdout=f, stderr=f)
    until(lambda: connects("bob") > before, 15)
    wanted = {f"43434343-aaaa-bbbb-cccc-0000000430{n:02d}" for n in range(30)}
    calls = [subprocess.Popen([sys.executable, os.environ["M"], home, "inbox", "{}", "--session", f"claude-code:{s}", "--hold", "90"],
                              env=env, stdout=subprocess.PIPE, text=True) for s in sorted(wanted)]
    token = P.computer_token(home)

    def online():
        return {a["session_id"] for a in P.call("GET", "/v1/agents", bearer=token)[1]["agents"] if a["online"]} & wanted

    until(lambda: len(online()) == 30, 40)
    answered = [c.stdout.readline().strip() for c in calls]
    # Beside each window of Claude Code there is Imbo's helper too (FLOW-MODEL).
    windows = [subprocess.Popen(["sh", "-c", '"$0" hook claude-code attend; :', RELEASE], env=env, stdout=subprocess.DEVNULL) for _ in wanted]

    def under(parents, args):
        rows = subprocess.run(["ps", "-axww", "-o", "pid=,ppid=,args="], capture_output=True, text=True, errors="replace").stdout
        rows = [l.split(None, 2) for l in rows.splitlines()]
        return [r[0] for r in rows if r[1] in {str(p.pid) for p in parents} and r[2] == f"{RELEASE} {args}"]

    tools = under(calls, "mcp")
    until(lambda: len(under(windows, "hook claude-code attend")) == 30, 10)
    time.sleep(3)
    helpers = under(windows, "hook claude-code attend")
    # RSS would count the program's own pages once for each of the 61 processes.
    if sys.platform == "linux":
        kb = lambda p: int(re.search(r"(?m)^Pss:\s+(\d+)", text(f"/proc/{p}/smaps_rollup")).group(1))  # noqa: E731
    else:
        def kb(p):
            n, unit = re.search(r"phys_footprint: (\d+) (KB|MB)", subprocess.run(["footprint", p], capture_output=True, text=True).stdout).groups()
            return int(n) * (1024 if unit == "MB" else 1)
    each, beside, own = [kb(p) for p in tools], [kb(p) for p in helpers], kb(str(daemon.pid))
    total = (sum(each) + sum(beside) + own) * 1024 / 1e6
    many = lambda all: f"{len(all)} 个 {sum(all)} KB（每个 {min(all, default=0)}～{max(all, default=0)}）"  # noqa: E731
    check("043", 1, "30 个会话占的内存", len(online()) == len(tools) == len(helpers) == 30 and total <= 200,
          f"登记 {len(online())} 个;imbo mcp {many(each)} + 窗口旁的小进程 {many(beside)}"
          f" + 常驻程序 {own} KB = {total:.0f} MB;inbox 都答了 {sorted(set(answered))};{sys.platform}")
    for c in calls + windows:
        c.terminate()
        c.wait()
    daemon.terminate()
    daemon.wait()


def tc067():
    share()
    sid, bob = "67676767-aaaa-bbbb-cccc-000000000067", ids()["bob"]
    pid = int(text(f"{L}/alice/daemon.pid"))

    def refused(r):
        p = r.get("problem") or {}
        return r["ok"] is False and r["status"] == 400 and p.get("type") == "/errors/invalid-request" and "no-such-tool" in p.get("detail", "")

    def told(r):
        return f"ok={r['ok']} {r['status']} {(r.get('problem') or {}).get('type')} {(r.get('problem') or {}).get('detail')}"

    def presence(tool):
        return len(re.findall(rf"presence.*tool={tool}\b", text(f"{L}/alice/daemon.log")))

    r = ask_daemon("alice", op="register", tool="no-such-tool", session_id=sid, pid=pid)
    check("067", 1, "登记没登记过的工具", refused(r), told(r))
    time.sleep(3)
    seen, said = below("bob", "alice"), presence("no-such-tool")
    check("067", 2, "这个会话没出现", "000067" not in seen and not said, f"bob 看 alice 下{'有' if '000067' in seen else '没有'} 000067;alice 日志里它的 presence {said} 行")
    r = ask_daemon("alice", op="call", method="POST", path="/v1/messages", actor=f"no-such-tool:{sid}",
                   body={"to": str(bob), "body": "T67", "client_msg_id": str(uuid.uuid4())})
    time.sleep(1)
    got = "T67" in imbo("bob", "inbox")[1]
    check("067", 3, "以它的身份发消息", refused(r) and not got, f"{told(r)};bob 收件箱{'有' if got else '没有'} T67")
    r = ask_daemon("alice", op="hook_prompt", tool="no-such-tool", session_id=sid)
    check("067", 4, "它的发话钩子", refused(r), told(r))
    # Codex sessions come with their CODEX_HOME and show up at the next look, every 5 s (ADR-083).
    r = ask_daemon("alice", op="register", tool="codex", session_id=sid, pid=pid, config_dir=f"{L}/alice/codex-none")
    line = until(lambda: below("bob", "alice").get("000067"), 7) or ""
    check("067", 5, "换成 codex、带上它的目录就登记上", r["ok"] is True and "●" in line and "Codex" in line and presence("codex"),
          f"ok={r['ok']};{line};alice 日志里 codex 的 presence {presence('codex')} 行")


def sessions(who):
    return P.call("GET", "/v1/agents", bearer=P.computer_token(f"{L}/{who}"))[1]["agents"]


def tc515():
    share()
    imbo("alice", "dev", "fake-session", "51500000-0000-0000-0000-000000515001", "--title", "t515a")
    until(lambda: sessions("alice"), 5)
    sql("INSERT INTO agents (id, account_id, device_id, tool, session_id, short_id, title, online, created_at, last_online_at) "
        "SELECT gen_random_uuid(), a.account_id, a.device_id, 'claude-code', 'many-' || i, 'm' || lpad(i::text, 7, '0'), 'tmp515-' || i, false, "
        "now() - i * interval '2 minutes', now() - i * interval '2 minutes' "
        "FROM agents a, generate_series(1, 4000) i WHERE a.title = 't515a'")

    def right(a, online):
        rest = a[len(online):]
        return (len(a) == 200 and [(x["title"], x["online"]) for x in a[:len(online)]] == [(t, True) for t in online]
                and [x["title"] for x in rest] == [f"tmp515-{i + 1}" for i in range(len(rest))] and not any(x["online"] for x in rest)
                and [x["last_online_at"] for x in rest] == sorted((x["last_online_at"] for x in rest), reverse=True))

    def shown(a):
        return f"{len(a)} 项,在线 {sum(x['online'] for x in a)};{'、'.join(x['title'] for x in a[:4])} … {a[-1]['title']}"

    a = sessions("alice")
    check(515, 1, "4000 个关着的，只列 200 个", right(a, ["t515a"]) and a[-1]["title"].endswith("-199"), shown(a))
    imbo("alice", "dev", "fake-session", "51500000-0000-0000-0000-000000515002", "--title", "t515b")
    until(lambda: sessions("alice")[0]["title"] == "t515b", 5)
    a = sessions("alice")
    check(515, 2, "再上线一个", right(a, ["t515b", "t515a"]) and a[-1]["title"].endswith("-198"), shown(a))


def tc647():
    share()
    names = [f"t647{c}" for c in "abc"]
    for n, title in enumerate(names, 1):
        imbo("alice", "dev", "fake-session", f"64700000-0000-0000-0000-00000064700{n}", "--title", title)

    def three():
        a = [x for x in sessions("alice") if x["title"] in names]
        return [x["title"] for x in a], {x["title"]: datetime.datetime.fromisoformat(x["last_message_at"].replace("Z", "+00:00"))
                                         for x in a if x.get("last_message_at")}

    def shown(at):
        return f"{order};带时间的 {({t: v.strftime('%H:%M:%S') for t, v in sorted(at.items())})}"

    until(lambda: len(three()[0]) == 3, 5)
    first, at = three()
    order = first
    check(647, 1, "还没收发过", sorted(first) == names and not at, shown(at))
    rc, out = imbo("bob", "send", "alice/t647b", "T647 one")
    until(lambda: three()[1], 5)
    order, at = three()
    b = at.get("t647b")
    age = b and abs((datetime.datetime.now(datetime.timezone.utc) - b).total_seconds())
    check(647, 2, "t647b 收到一条", rc == 0 and set(at) == {"t647b"} and age < 60 and order == first, f"退出码 {rc};{shown(at)}")
    r = subprocess.run([sys.executable, os.environ["M"], f"{L}/alice", "send", '{"to":"bob","body":"T647 two"}',
                        "--session", "claude-code:64700000-0000-0000-0000-000000647003"], capture_output=True, text=True)
    until(lambda: "t647c" in three()[1], 5)
    order, at = three()
    check(647, 3, "t647c 发出一条", r.returncode == 0 and set(at) == {"t647b", "t647c"} and at["t647c"] >= at["t647b"] and order == first,
          f"退出码 {r.returncode};{shown(at)}")
    n = sql("WITH u AS (UPDATE messages SET created_at = now() - interval '8 days' WHERE body = 'T647 two' RETURNING 1) SELECT count(*) FROM u")
    order, at = three()
    check(647, 4, "那条改到 8 天前", n == "1" and set(at) == {"t647b"} and at["t647b"] == b, f"改了 {n} 条;{shown(at)}")


def tc318():
    share()
    live = [subprocess.Popen(["sleep", "900"]) for _ in range(2)]
    c1, c2 = (f"31831831-aaaa-bbbb-cccc-00000031800{n}" for n in (1, 2))

    def stats():
        st, b, h = get(PORT, "GET", "/v1/stats", headers={"origin": "https://imbo.dev"})
        return time.time(), st, b, h.get("access-control-allow-origin")

    def count(n, r):
        return r[1:3] == (200, {"sessions_live": n})

    def online():
        return {k for k, line in below("alice", "bob").items() if "●" in line}

    r = stats()
    t1 = r[0]
    check(318, 1, "不登录取在线会话数", count(0, r) and r[3] == "*", f"{r[1]} {r[2]} access-control-allow-origin: {r[3]}")
    ok = [ask_daemon("bob", op="register", tool="cursor", session_id=c, pid=p.pid, messaging_socket=None, messaging_token=None)["ok"]
          for c, p in zip((c1, c2), live)]
    until(lambda: online() == {"318001", "318002"}, 7)
    seen = below("alice", "bob")
    check(318, 2, "bob 上线两个会话", ok == [True, True] and online() == {"318001", "318002"}, f"ok={ok};{list(seen.values())}")
    r = stats()
    check(318, 3, "60 秒内还是原来的数", r[0] - t1 < 60 and count(0, r), f"T1 后 {r[0] - t1:.0f} 秒 {r[2]}")
    idle(t1 + 61)
    r = stats()
    t2 = r[0]
    check(318, 4, "过了 60 秒", count(2, r), f"T1 后 {t2 - t1:.0f} 秒 {r[2]}")
    live[0].kill()
    live[0].wait()
    until(lambda: online() == {"318002"}, 7)
    seen = below("alice", "bob")
    check(318, 5, "关掉一个", online() == {"318002"}, f"{list(seen.values())}")
    idle(t2 + 61)
    r = stats()
    check(318, 6, "再过 60 秒", count(1, r), f"T2 后 {r[0] - t2:.0f} 秒 {r[2]}")
    live[1].kill()
    live[1].wait()


def tc554():
    share()
    bob, path = ids()["bob"], f"{L}/alice/credentials"
    kept = text(path)

    def through(url):
        stop_daemon("alice")
        with open(path, "w") as f:
            f.write(re.sub(r"(?m)^server = .*$", f'server = "{url}"', kept))

    def network(mode, *more):
        port, log = free_port(), f"{L}/{mode}-554.log"
        p = subprocess.Popen([sys.executable, os.path.join(HERE, "slow-net.py"), mode, str(port), *more], stdout=open(log, "w"))
        until(lambda: socket.socket().connect_ex(("127.0.0.1", port)) == 0, 5)
        return p, port, log

    def timed(*args):
        t = time.time()
        rc, out = imbo("alice", *args)
        return time.time() - t, rc, " ".join(out.split())

    slow, port, log = network("delay", str(PORT), "7")
    through(f"http://127.0.0.1:{port}")
    took, rc, out = timed("send", str(bob), "t554 slow")
    check(554, 1, "服务器 7 秒才回", 7 <= took < 10 and rc == 0 and re.search(r"Sent #\d+ to bob's inbox", out), f"{took:.1f} 秒,退出码 {rc};{out}")
    posts, got = text(log).count("POST /v1/messages"), imbo("bob", "inbox")[1].count("t554 slow")
    check(554, 2, "只发一次，只收一条", posts == got == 1, f"请求 {posts} 次;bob 收到 {got} 条")
    slow.kill()
    slow.wait()
    stall, port, _ = network("stall")
    through(f"https://127.0.0.1:{port}")
    took, rc, out = timed("send", str(bob), "t554 stall")
    check(554, 3, "握手一直不完", 12 <= took <= 14 and rc != 0 and "Cannot reach the Imbo server" in out and "TLS handshake timed out" in out,
          f"{took:.1f} 秒,退出码 {rc};{out}")
    tries = [l for l in P.ANSI.sub("", text(f"{L}/alice/logs/daemon.log")).splitlines() if "server request failed" in l and "/v1/messages" in l][-2:]
    at = [datetime.datetime.fromisoformat(l.split()[0].replace("Z", "+00:00")) for l in tries]
    gap = (at[-1] - at[0]).total_seconds() if at else 0
    check(554, 4, "日志里试了两次", [re.search(r"attempt=(\d)", l).group(1) for l in tries] == ["1", "2"]
          and all("TLS handshake timed out" in l for l in tries) and 6.5 <= gap <= 8, f"{len(tries)} 行,相隔 {gap:.1f} 秒;{[l.split('failed', 1)[1].strip() for l in tries]}")
    through(f"http://127.0.0.1:{port}")
    took, rc, out = timed("whoami")
    check(554, 5, "连上了没有回音", 30 <= took <= 32 and rc != 0 and "The Imbo server is slow to answer" in out and "didn't answer within 30 seconds" in out,
          f"{took:.1f} 秒,退出码 {rc};{out}")
    stall.kill()
    stall.wait()
    through(re.search(r'(?m)^server = "(.*)"', kept).group(1))
    before = connects("alice")
    subprocess.run(["sh", P.ENV, "daemon", "alice"], check=True)
    until(lambda: connects("alice") > before, 15)


def tcJOB022():
    share()
    pc = types.SimpleNamespace(token=P.computer_token(f"{L}/{J.home()}"), programs=[])
    _, key, _ = J.add(pc)
    made = [J.start(key)[0] for _ in range(50)]
    s, b, h = J.start(key)
    after = next((int(v) for k, v in h.items() if k.lower() == "retry-after"), None)
    check("JOB-022", 1, "派满 50 件再派一件", made == [202] * 50 and s == 429 and typ(b) == "/errors/rate-limited" and "50 jobs in 24 hours" in b.get("detail", "")
          and after == b.get("retry_after_s") and 86000 < (after or 0) <= 86400,
          f"前 {made.count(202)} 件 202;第 51 件 {s} {typ(b)} {b.get('detail')} Retry-After {after} retry_after_s {b.get('retry_after_s')}")


def idle(end):
    """Wait, with the cases that fit in the meantime."""
    for tc, seconds in MEANWHILE.items():
        if tc in TODO and time.time() + seconds < end:
            case(tc)
    time.sleep(max(0, end - time.time()))


def case(tc):
    TODO.remove(tc)
    held, head = OUT[:], os.environ.get("RUN_HEADER")
    OUT[:] = [head.replace("<TC>", f"TC-{tc}")] if head else []
    globals()[f"tc{tc.replace('-', '')}"]()
    root = os.path.dirname(os.path.dirname(HERE))
    with open(f"{root}/docs/test-runs/{RUN.lower()}-tc-{tc.lower()}.txt", "w") as f:
        f.write("\n".join(OUT) + "\n")
    OUT[:] = held


def main():
    global RUN
    RUN, *want = sys.argv[1:]
    TODO.extend(tc for tc in ORDER if not want or tc in want)
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    os.makedirs(L)
    while TODO:
        case(TODO[0])
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
