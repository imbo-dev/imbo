#!/usr/bin/env python3
"""A project's task sheets from its code to the session that does the work and
back: TC-SHEET-001 to TC-SHEET-006 (docs/TEST.md), against the local server.

    . crates/scripts/local-env.sh
    python3 crates/scripts/sheet-tests.py <RUN-ID> [001 ...]

`claude` is the real program and its model answers from here, as in
claude-job-tests.py, so nothing is signed in and nothing costs anything.
Needs node and git. Lines go to docs/test-runs/<run>-tc-sheet-NNN.txt; exits 1
when any step failed. About three minutes in all.
"""

import http.client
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

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("claudejob", os.path.join(HERE, "claude-job-tests.py"))
W = importlib.util.module_from_spec(spec)
spec.loader.exec_module(W)
C, J, P, L, WORK, OUT = W.C, W.J, W.P, W.L, W.WORK, W.OUT
DEV = P.PORT + 1
GIT = ["git", "-c", "user.name=t", "-c", "user.email=t@imbo.test"]

COUNT = """---
用: claude-code, opus, low
最晚: 5 分钟
交回:
  n: integer # 几个
  为什么: string?
---

DONE {"n": 3, "为什么": null}
"""


def check(tc, n, what, good, detail=""):
    P.check(f"SHEET-{tc}", n, what, bool(good), detail if isinstance(detail, str) else json.dumps(detail, ensure_ascii=False, default=str)[:1500])


def sheet(name, text, at=WORK):
    os.makedirs(f"{at}/imbo", exist_ok=True)
    open(f"{at}/imbo/{name}.md", "w").write(text)


def git(*args, at=WORK):
    return subprocess.run([*GIT, *args], cwd=at, check=True, capture_output=True, text=True).stdout


def imbo(*args, at=WORK):
    r = subprocess.run([P.IMBO, *args], cwd=at, env=C.ENV, capture_output=True, text=True, stdin=subprocess.DEVNULL)
    return r.returncode, P.ANSI.sub("", r.stdout + r.stderr).strip()


def code(js, at=WORK, **env):
    """What a file of the project says, that calls `imbo`."""
    open(f"{at}/try.mjs", "w").write(js)
    keep = {k: v for k, v in os.environ.items() if k not in ("NODE_ENV", "IMBO_KEY", "IMBO_URL")}
    r = subprocess.run(["node", "try.mjs"], cwd=at, env={**keep, **env}, capture_output=True, text=True, timeout=180)
    return (r.stdout + r.stderr).strip()


CALL = """import { imbo } from "./imbo/index.js";
try { console.log("GOT", JSON.stringify(await imbo(%s))); }
catch (e) { console.log(e.name, JSON.stringify({ state: e.state, error: e.error, reason: e.reason, id: e.id, key: e.key, message: e.message })); }
"""


def start(key, name, text, **content):
    s, b, _ = J.req("POST", "/v1/jobs", key, {"content": {"sheet": {"name": name, "text": text}, **content}})
    assert s == 202, (s, b)
    return b["job"]["id"]


def clean():
    shutil.rmtree(f"{WORK}/imbo", ignore_errors=True)


# ---- the cases


def tc001():
    """`imbo tasks`: what is wrong is said, the code is written, CI can check it."""
    at = f"{WORK}/shop"
    shutil.rmtree(at, ignore_errors=True)
    os.makedirs(at)
    c, said = imbo("tasks", at=at)
    check("001", 1, "without the folder it shows a first sheet to write", c == 1 and "imbo/check-backup.md" in said and "await imbo(" in said, said)
    sheet("数一数", COUNT, at)
    sheet("live", "---\nto: c912\n---\nWe are live.", at)
    sheet("README", "What these are.", at)
    sheet("坏的", COUNT.replace("用: claude-code, opus, low", "用: claude"), at)
    c, said = imbo("tasks", at=at)
    check("001", 2, "one that is wrong: which file, which line, and nothing is written", c == 1 and "imbo/坏的.md, line 2" in said and not os.path.exists(f"{at}/imbo/index.js"), said)
    os.remove(f"{at}/imbo/坏的.md")
    c, said = imbo("tasks", "--check", at=at)
    check("001", 3, "--check writes nothing and fails", c == 1 and "imbo/index.js is out of date" in said and not os.path.exists(f"{at}/imbo/index.js"), said)
    c, said = imbo("tasks", at=at)
    check("001", 4, "it lists each and writes the code", c == 0 and "claude-code, opus, low → n, 为什么" in said and "to c912" in said and sorted(os.listdir(f"{at}/imbo")) == ["README.md", "index.d.ts", "index.js", "live.md", "数一数.md"], said)
    c, said = imbo("tasks", "--check", at=at)
    check("001", 5, "then --check passes", c == 0, said)
    json.dump({"name": "shop", "type": "commonjs"}, open(f"{at}/package.json", "w"))
    c, said = imbo("tasks", at=at)
    check("001", 6, "a CommonJS project gets a package.json there that says this folder isn't", c == 0 and json.load(open(f"{at}/imbo/package.json")) == {"type": "module"}, said)
    x = code(CALL % '"live"', at, NODE_ENV="test")
    check("001", 7, "and its code can load it", 'Say what comes back: imbo.fake(\\"live\\"' in x, x)


def tc002():
    """The code: in tests, without anyone to answer, and wrong names."""
    clean()
    sheet("数一数", COUNT)
    imbo("tasks")
    x = code('import { imbo } from "./imbo/index.js";\nimbo.fake("数一数", { n: 7, 为什么: null });\nconsole.log(await imbo("数一数"));\nimbo.fake("数一数", async (i) => ({ n: i.length, 为什么: null }));\nconsole.log(await imbo("数一数", [1, 2]));', NODE_ENV="test")
    check("002", 1, "a test says what comes back, plainly or by the input", x == "{ n: 7, '为什么': null }\n{ n: 2, '为什么': null }", x)
    x = code(CALL % '"数一数"', NODE_ENV="test")
    check("002", 2, "one that didn't is told, and nobody is asked", "ImboError" in x and "A test asked for" in x, x)
    x = code(CALL % '"没有"')
    check("002", 3, "a sheet that isn't there", "There is no task sheet imbo/没有.md" in x, x)
    x = code(CALL % '"数一数"', IMBO_URL=f"http://127.0.0.1:{DEV}")
    check("002", 4, "no key and no `imbo dev`: it says which to do, at once", "Nothing answers at" in x and "imbo dev" in x and "IMBO_KEY" in x, x)
    x = code(CALL % '"数一数"', IMBO_URL=f"http://127.0.0.1:{P.PORT}", IMBO_KEY="imbojob_wrong")
    check("002", 5, "a key that isn't one", "ImboError" in x and '"state"' not in x, x)
    open(f"{WORK}/types.mts", "w").write('import { imbo } from "./imbo/index.js";\nconst r = await imbo("数一数", { a: 1 }, { key: "k" });\nconst n: number = r.n;\nconst w: string | null = r.为什么;\n// @ts-expect-error not a sheet\nawait imbo("没有");\n// @ts-expect-error not a string\nconst bad: string = r.n;\nimbo.fake("数一数", (i) => ({ n: 1, 为什么: null }));\n// @ts-expect-error a field is missing\nimbo.fake("数一数", { n: 1 });\nexport { n, w, bad };\n')
    r = subprocess.run(["pnpm", "dlx", "--package", "typescript@5", "tsc", "--noEmit", "--strict", "--target", "es2023", "--module", "nodenext", "--moduleResolution", "nodenext", "types.mts"], cwd=WORK, capture_output=True, text=True)
    check("002", 6, "an editor knows the names and what comes back from each", r.returncode == 0, (r.stdout + r.stderr)[-800:])
    os.remove(f"{WORK}/types.mts")


def tc003():
    """Which tool, model and how hard: as the sheet says, or not at all."""
    clean()
    sheet("数一数", COUNT)
    git("add", "-A")
    git("commit", "-qm", "sheets")
    code_, said = W.terminal("program", "add", "Sheets")
    key = re.search(r"imbojob_[\w-]+", said)[0]
    check("003", 1, "a program in a folder with sheets says it does those and nothing else", code_ == 0 and "nothing else" in said and "--any-task" in said, said)
    C.RAN_ON.clear()
    j = W.over(key, start(key, "数一数", COUNT))
    check("003", 2, "done, with what the sheet asks for", j["state"] == "done" and j["content"]["result"] == {"n": 3, "为什么": None}, j)
    ran = set(C.RAN_ON)
    check("003", 3, "its session ran on that model and thought as hard as written", ran and all("opus" in m and e == "low" for m, e in ran), str(ran))
    check("003", 4, "the program sees what did it", j["sheet"] == "数一数" and j["by"]["tool"] == "claude-code" and "Opus" in j["by"]["model"] and j["by"]["effort"] == "low", j["by"])
    for n, (use, word) in enumerate((("claude-code, opus 4", "There is no model opus 4"), ("claude-code, opus, enormous", "can't think at enormous"), ("codex, gpt-6", "Codex")), 5):
        text = COUNT.replace("claude-code, opus, low", use)
        sheet("数一数", text)
        git("commit", "-qam", "x")
        t = time.time()
        j = W.over(key, start(key, "数一数", text))
        check("003", n, f"{use}: not opened, and it says why", j["state"] == "failed" and j["error"] == "not_opened" and word in j["content"]["reason"], [j, round(time.time() - t, 1)])


def tc004():
    """Only what is committed."""
    clean()
    sheet("数一数", COUNT)
    git("add", "-A")
    git("commit", "-qm", "sheets")
    key = W.program("Committed")
    j = W.over(key, W.start(key, 'DONE {"n": 1}'))
    check("004", 1, "a task of the program's own: refused", j["error"] == "not_opened" and "only does the task sheets" in j["content"]["reason"], j)
    other = COUNT.replace('"n": 3', '"n": 4')
    j = W.over(key, start(key, "数一数", other))
    check("004", 2, "a sheet nobody committed: refused, and it says what to do", j["error"] == "not_opened" and "isn't committed like this" in j["content"]["reason"] and "push it" in j["content"]["reason"], j)
    sheet("数一数", other)
    j = W.over(key, start(key, "数一数", other))
    check("004", 3, "written there but not committed: refused still", j["error"] == "not_opened", j)
    git("commit", "-qam", "four")
    j = W.over(key, start(key, "数一数", other))
    check("004", 4, "committed: done", j["state"] == "done" and j["content"]["result"]["n"] == 4, j)
    j = W.over(key, start(key, "数一数", COUNT))
    check("004", 5, "code that runs with the one before is still served", j["state"] == "done" and j["content"]["result"]["n"] == 3, j)
    s, b, _ = J.req("POST", "/v1/jobs", key, {"content": {"sheet": {"name": "数一数", "text": COUNT.replace("4", "5")}, "dev": True}})
    j = W.over(key, b["job"]["id"])
    check("004", 6, "saying it is from `imbo dev` doesn't get around that", j["state"] == "failed", j)
    far = f"{L}/far.git"
    shutil.rmtree(far, ignore_errors=True)
    git("clone", "-q", "--bare", WORK, far)
    git("remote", "add", "origin", far)
    mate = f"{L}/mate"
    shutil.rmtree(mate, ignore_errors=True)
    git("clone", "-q", far, mate)
    new = COUNT.replace('"n": 3', '"n": 6')
    sheet("数一数", new, mate)
    git("commit", "-qam", "six", at=mate)
    git("push", "-q", at=mate)
    j = W.over(key, start(key, "数一数", new))
    check("004", 7, "one a colleague pushed is fetched, and what is checked out here stays", j["state"] == "done" and j["content"]["result"]["n"] == 6 and open(f"{WORK}/imbo/数一数.md").read() == other, j)
    git("remote", "remove", "origin")
    key = W.program("Any", "--any-task")
    j = W.over(key, W.start(key, 'DONE {"n": 1}', content={"schema": W.N}))
    check("004", 8, "--any-task: its own tasks too", j["state"] == "done", j)


def tc005():
    """`imbo dev`: the project's code works on this computer, by the sheets as they are."""
    clean()
    sheet("数一数", COUNT)
    line = f"{P.IMBO} dev --port {DEV}"
    C.tmux("new-session", "-d", "-s", "dev", "-x", "170", "-y", "50", "-c", WORK, "sh", "-c", f"{line}; sleep 60")
    up = C.until(lambda: "Ctrl-C to stop" in C.screen("dev"), 30)
    check("005", 1, "it starts, and writes the code", up and os.path.exists(f"{WORK}/imbo/index.js"), C.screen("dev").strip())
    at = {"IMBO_URL": f"http://127.0.0.1:{DEV}"}
    x = code(CALL % '"数一数", { a: 1 }', **at)
    check("005", 2, "the code gets the result, from a sheet nobody committed", x == 'GOT {"n":3,"为什么":null}', [x, C.screen("dev").strip()])
    sheet("数一数", COUNT.replace('"n": 3', '"n": 8'))
    x = code(CALL % '"数一数"', **at)
    check("005", 3, "changed: the next call goes by the new one", x == 'GOT {"n":8,"为什么":null}', x)
    sheet("值班", '---\n发到: "#没有这个频道"\n交回:\n  n: integer\n---\nDONE {"n": 9}\n')
    C.until(lambda: "值班" in open(f"{WORK}/imbo/index.js").read(), 5)
    x = code(CALL % '"值班"', **at)
    check("005", 4, "one for a channel is done by a session here, and bothers nobody", x == 'GOT {"n":9}', x)
    sheet("值班", "---\n发到: 1\n")
    C.until(lambda: "imbo/值班.md, line" in C.screen("dev"), 5)
    x = code(CALL % '"值班"', **at)
    check("005", 5, "written wrong meanwhile: the window and the code both say where", "imbo/值班.md, line" in C.screen("dev") and "imbo/值班.md, line" in x, [x, C.screen("dev").strip()])
    os.remove(f"{WORK}/imbo/值班.md")

    def raw(method, path, **h):
        c = http.client.HTTPConnection("127.0.0.1", DEV, timeout=10)
        c.request(method, path, body=json.dumps({"content": {"sheet": {"name": "数一数", "text": ""}}}), headers={"content-type": "text/plain", **h})
        r = c.getresponse()
        return r.status, r.read().decode()
    page = [raw("POST", "/v1/jobs", Origin="https://evil.test"), raw("POST", "/v1/jobs", Host="evil.test"), raw("GET", "/v1/me")]
    check("005", 6, "a web page can't start anything, nor anyone ask for anything else", [s for s, _ in page] == [403, 403, 404], page)
    programs = J.req("GET", "/v1/programs", W.APP["bob"])[1]["programs"]
    check("005", 7, "one program stands for the folder", [p["name"] for p in programs if p["name"].endswith("(dev)")] == ["work (dev)"], [p["name"] for p in programs])
    kept = [f"{L}/bob/dev/{f}" for f in os.listdir(f"{L}/bob/dev")]
    check("005", 8, "its key is only this person's to read", len(kept) == 1 and oct(os.stat(kept[0]).st_mode)[-3:] == "600", kept)
    C.tmux("send-keys", "-t", "dev", "C-c")
    C.shut("dev")
    C.tmux("new-session", "-d", "-s", "dev", "-x", "170", "-y", "50", "-c", WORK, "sh", "-c", f"{line}; sleep 60")
    C.until(lambda: "Ctrl-C to stop" in C.screen("dev"), 30)
    sheet("数一数", COUNT.replace("DONE", "RUN sleep 60\nDONE"))
    time.sleep(1.5)
    x = code('import { imbo } from "./imbo/index.js";\nconst stop = AbortSignal.timeout(9000);\ntry { await imbo("数一数", null, { signal: stop }); } catch (e) { console.log(e.name); }', **at)
    until = C.until(lambda: "canceled" in C.screen("dev"), 10)
    n = len([p for p in J.req("GET", "/v1/programs", W.APP["bob"])[1]["programs"] if p["name"].endswith("(dev)")])
    check("005", 9, "again: the same program; the code stops waiting and the job is canceled", x == "TimeoutError" and n == 1 and until, [x, n, C.screen("dev").strip()])
    C.shut("dev")


class Shaky(http.server.BaseHTTPRequestHandler):
    """An Imbo that can't be reached the way it should: what is asked of it is
    written down, and `how` says what becomes of each."""
    asked, how = [], None

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        body = json.loads(body) if body else None
        Shaky.asked.append((self.command, self.path, (body or {}).get("key")))
        status, more, wait = Shaky.how(len(Shaky.asked), self.command, self.path)
        time.sleep(wait)
        said = {"job": {"id": "j1", "rev": 1, "state": "working", **more}} if status < 300 else {"detail": "no"}
        try:
            self.send_response(status)
            self.send_header("retry-after", "400")
            self.end_headers()
            self.wfile.write(json.dumps(said).encode())
        except OSError:
            pass

    do_GET = do_POST

    def log_message(self, *_):
        pass


def tc006():
    """The project's code when Imbo is hard to reach, or it stops waiting."""
    clean()
    sheet("数一数", COUNT)
    imbo("tasks")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Shaky)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    at = {"IMBO_URL": f"http://127.0.0.1:{server.server_port}", "IMBO_KEY": "imk_x"}

    def run(js, how):
        Shaky.asked, Shaky.how = [], how
        t0 = time.time()
        return code(js, **at), list(Shaky.asked), time.time() - t0

    stop = 'import { imbo } from "./imbo/index.js";\ntry { await imbo("数一数", null, { signal: AbortSignal.timeout(1000) }); } catch (e) { console.log(e.name); }'
    x, asked, _ = run(stop, lambda n, *_: (202, {}, 2.5 if n == 1 else 0))
    check("006", 1, "it stops waiting before it hears that the job was started: that one is canceled", x == "TimeoutError" and [a[1] for a in asked] == ["/v1/jobs", "/v1/jobs", "/v1/jobs/j1/cancel"] and asked[0][2] == asked[1][2], [x, asked])
    x, asked, _ = run('import { imbo } from "./imbo/index.js";\ntry { await imbo("数一数", null, { signal: AbortSignal.abort() }); } catch (e) { console.log(e.name); }', lambda *_: (202, {}, 0))
    check("006", 2, "stopped before it began: nothing is started", x == "AbortError" and not asked, [x, asked])
    x, asked, took = run(CALL % '"数一数", { id: 10n }', lambda *_: (202, {}, 0))
    check("006", 3, "material that can't be sent: it says so at once", x.startswith("TypeError") and "BigInt" in x and not asked and took < 5, [x, asked, took])
    x, asked, _ = run(CALL % '"数一数", null, { key: "k1" }', lambda *_: (503, {}, 0))
    check("006", 4, "nobody knows whether it was started: the error has the key to ask again with", '"key":"k1"' in x and '"state"' not in x, x)
    x, asked, _ = run(CALL % '"数一数"', lambda n, how, path: (202, {}, 0) if how == "POST" else (503, {}, 0))
    check("006", 5, "nor how it stands: the key and the job", f'"key":"{asked[0][2]}"' in x and '"id":"j1"' in x and '"state"' not in x, [x, asked])
    over = {"state": "failed", "error": "gave_up", "finished_at": "2026-12-31T08:00:00Z", "key": "k2", "content": {"reason": "why"}}
    x, asked, _ = run(CALL % '"数一数"', lambda *_: (202, over, 0))
    check("006", 6, "one that failed has how, and no such key", '"state":"failed"' in x and '"key"' not in x, x)
    x, asked, _ = run(CALL % '"数一数"', lambda *_: (400, {}, 0))
    check("006", 7, "refused: neither", '"key"' not in x and '"state"' not in x and '"id"' not in x, x)
    server.shutdown()

    git("rm", "-rqf", "--cached", "imbo")
    git("commit", "-qm", "none", "--allow-empty")
    s, x = W.terminal("program", "add", "无")
    check("006", 8, "a program for a folder whose sheets aren't committed: it stops, and says what to do", s != 0 and "none of them is committed" in x and "--any-task" in x, [s, x])


CASES = [n[2:] for n in globals() if re.fullmatch(r"tc\d+", n)]


def main():
    run = sys.argv[1]
    C.answer = W.answer
    P.up("alice:bob", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_JOBS_PER_DAY="1000", IMBO_CALLBACK_PRIVATE="1")
    C.sign_in()
    C.settings(C.CONFIG)
    C.woken()
    W.APP["bob"] = P.app_token("bob@imbo.test")
    git("init", "-q")
    d = os.path.join(HERE, "../../docs/test-runs")
    os.makedirs(d, exist_ok=True)
    for n in sys.argv[2:] or CASES:
        OUT.clear()
        t0 = time.time()
        try:
            globals()[f"tc{n}"]()
        except Exception as e:
            check(n, "?", "the case ran to its end", False, f"{type(e).__name__}: {e} @ line {e.__traceback__.tb_next.tb_lineno}")
        print(f"     {n}: {time.time() - t0:.0f} s", flush=True)
        with open(f"{d}/{run}-tc-sheet-{n}.txt", "w") as f:
            f.write("\n".join(([os.environ["RUN_HEADER"]] if os.environ.get("RUN_HEADER") else []) + OUT) + "\n")


if __name__ == "__main__":
    try:
        main()
    finally:
        C.put_away()
    print("failed steps:", P.FAILS)
    sys.exit(1 if P.FAILS else 0)
