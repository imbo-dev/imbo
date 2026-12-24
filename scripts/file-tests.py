#!/usr/bin/env python3
"""TC-054, TC-056 to TC-059, TC-064, TC-075, TC-628 and, as `range`,
TC-FILE-LOCAL-001 (docs/TEST.md): files sent from a session and from a
terminal, what the server refuses, who can fetch them, going on with half a
download, how long they are kept and how much goes up in a day (FLOW-FILE,
API-026, API-027), against the local server.

    . crates/scripts/local-env.sh
    python3 crates/scripts/file-tests.py <RUN-ID> [054 056 …]

The cases share a server and seed, each with messages of its own. Needs psql,
and member-tests.py beside it. TC-056 moves the files' times back rather than
wait; TC-058 waits the 30 seconds after which the server drops an upload that
stalls, and TC-075 the 55 a slow upload is held back; TC-628 writes the day's first 1900 MB into the database and sends the
last 100 MB. Writes each case's lines to docs/test-runs/<run>-tc-NNN.txt (with
RUN_HEADER, if set, on the first line); exits 1 when any step failed. About two
minutes. Tokens are never written out.
"""

import datetime
import hashlib
import http.client
import importlib.util
import json
import os
import re
import subprocess
import sys
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("member", os.path.join(HERE, "member-tests.py"))
M = importlib.util.module_from_spec(spec)
spec.loader.exec_module(M)
P = M.P
L, OUT, ENV, PORT, check, imbo, typ = P.L, P.OUT, P.ENV, P.PORT, P.check, P.imbo, P.typ
flat, number, tool, fake = M.flat, M.number, M.tool, M.fake
W, MB = f"{L}/work", 1024 * 1024


def made():
    """The server, and the files the cases send: everyone's account ID."""
    ids = M.need("alice:bob,alice:carol")
    if not os.path.exists(f"{W}/n1.txt"):
        for i in range(1, 22):
            write(f"n{i}.txt", f"line {i}\n".encode())
        write("report.pdf", os.urandom(1500000))
        zeros("b60.bin", 60)
        zeros("b50.bin", 50)
    return ids


def write(name, raw):
    with open(f"{W}/{name}", "wb") as f:
        f.write(raw)
    return f"{W}/{name}"


def zeros(name, mb):
    """A file that takes no room on the disk."""
    with open(f"{W}/{name}", "wb") as f:
        f.truncate(mb * MB)
    return f"{W}/{name}"


def read(path):
    with open(path, "rb") as f:
        return f.read()


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def token(who):
    return P.computer_token(f"{L}/{who}")


def ups():
    """How many files the server took."""
    return sum("file_uploaded" in l for l in open(P.LOG, errors="replace"))


def upload(who, name, raw, digest=None, declared=None):
    """POST /v1/files, `declared` bytes promised when they aren't those of `raw`: (status, body)."""
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=40)
    c.putrequest("POST", "/v1/files")
    head = {"content-type": "application/octet-stream", "content-length": str(declared or len(raw)), "imbo-file-name": name,
            "imbo-file-sha256": digest or sha(raw), **({"authorization": f"Bearer {token(who)}"} if who else {})}
    for k, v in head.items():
        c.putheader(k, v)
    c.endheaders()
    c.send(raw)
    r = c.getresponse()
    out = r.status, json.loads(r.read() or b"{}")
    c.close()
    return out


def fetch(who, file):
    """GET /v1/files/<file>: (status, bytes, the hash its header gives)."""
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=30)
    c.request("GET", f"/v1/files/{file}", headers={"authorization": f"Bearer {token(who)}"})
    r = c.getresponse()
    out = r.status, r.read(), r.getheader("imbo-file-sha256")
    c.close()
    return out


def part(who, file, asked, stop=None):
    """GET /v1/files/<file> with a Range, hanging up after `stop` bytes: (status, bytes, headers)."""
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=30)
    c.request("GET", f"/v1/files/{file}", headers={"authorization": f"Bearer {token(who)}", **({"range": asked} if asked else {})})
    r = c.getresponse()
    out = r.status, r.read(stop), {k.lower(): v for k, v in r.getheaders()}
    c.close()
    return out


def post(who, to, files, body=""):
    s, b, _ = P.call("POST", "/v1/messages", {"to": str(to), "body": body, "files": files, "client_msg_id": str(uuid.uuid4())}, bearer=token(who))
    return s, b


def files_of(who, message):
    return P.call("GET", f"/v1/messages/{message}", bearer=token(who))[1]["message"]["files"]


def age(*args):
    r = subprocess.run([os.environ["S"], "dev", "age-files", *args], capture_output=True, text=True, env={**os.environ, "IMBO_DATA_DIR": f"{L}/server"})
    return (r.stdout + r.stderr).strip()


def tc054():
    B = made()["bob"]
    s = fake("alice", "55555555-aaaa-bbbb-cccc-000000054001", "Kando 主 Agent")
    send = lambda files, to=str(B): tool("alice", "send", {"to": to, "body": "T54-1", "files": files}, s)
    out = send([f"{W}/report.pdf"])
    check("054", 1, "a session sends a file", re.match(r"Sent: message #\d+ with 1 file\(s\) went to bob's inbox", out) is not None, out)
    out = send(["report.pdf"])
    check("054", 2, "a path that isn't absolute", out.startswith("Imbo error (Invalid request)") and "absolute path" in out, out)
    out = send([f"{W}/nope.txt"])
    check("054", 3, "a file that isn't there", out.startswith("Imbo error (Cannot read the file)") and f"{W}/nope.txt" in out, out)
    was = ups()
    out = send([f"{W}/b60.bin", f"{W}/b50.bin"])
    now = ups()
    check("054", 4, "over 100 MB together: nothing goes up", out.startswith("Imbo error (File too large)") and "110.0 MB" in out and "100 MB" in out and now == was,
          f"{out}; uploads {was}, then {now}")
    out = send([f"{W}/n{i}.txt" for i in range(1, 22)])
    now = ups()
    check("054", 5, "21 files: nothing goes up", out.startswith("Imbo error (Invalid request)") and "at most 20 files" in out and now == was,
          f"{out}; uploads {was}, then {now}")
    # A line no other case sends: the daemon keeps what went up for the next message with it.
    path = write("n54.txt", b"line 54\n")
    out = send([path], "nobody")
    now = ups()
    check("054", 6, "nobody by that name: the file is up already", out.startswith("Imbo error (Recipient not found)") and now == was + 1,
          f"{out}; uploads {was}, then {now}")
    kept = lambda: open(f"{L}/alice/daemon.log").read().count("reusing an upload not sent yet")
    had = kept()
    out = send([path])
    again = ups()
    check("054", 7, "the right name: sent without going up again", re.match(r"Sent: message #\d+ with 1 file\(s\)", out) is not None and kept() == had + 1 and again == now,
          f"{out}; uploads {now}, then {again}; reused {kept() - had}")


def tc056():
    ids = made()
    A, B, raw = ids["alice"], ids["bob"], read(f"{W}/n1.txt")
    rc, out = imbo("alice", "send", str(B), "T56", "--file", f"{W}/n1.txt")
    n = number(r"Sent #(\d+)", out)
    files = files_of("bob", n)
    left = datetime.datetime.fromisoformat(files[0]["expires_at"]) - datetime.datetime.now(datetime.timezone.utc)
    check("056", 1, "a file is kept seven days", rc == 0 and len(files) == 1 and abs(left.total_seconds() - 7 * 86400) < 60, f"{flat(out)}; {len(files)} file, {left} left")
    f = files[0]["id"]
    there = f in os.listdir(f"{L}/server/files")
    out = age("--message", str(n), "--hours", "169")
    check("056", 2, "seven days and an hour later", out == "aged 1 file(s) by 169 h; file.cleanup ran", out)
    gone = f not in os.listdir(f"{L}/server/files")
    check("056", 3, "it is off the server's disk", there and gone, f"there before: {there}; gone: {gone}")
    rc, out = imbo("bob", "get", str(n))
    check("056", 4, "bob can't download it", rc != 0 and "n1.txt" in out and "expired: the server keeps files for 7 days" in out, f"exit {rc}: {out}")
    s, body, _ = fetch("bob", f)
    check("056", 5, "nor over the API", s == 410 and typ(json.loads(body)) == "/errors/file-expired", f"{s} {typ(json.loads(body))}")
    s, b = upload("alice", "n1.txt", raw)
    g = b.get("file", {}).get("id")
    out = age("--account", str(A), "--hours", "2")
    check("056", 6, "one that went up two hours ago", s == 201 and (number(r"aged (\d+) file", out) or 0) >= 1, f"{s}; {out}")
    s, b = post("alice", B, [g])
    check("056", 7, "can't be sent any more", s == 410 and typ(b) == "/errors/file-expired", f"{s} {typ(b)}: {b.get('detail')}")


def tc057():
    B = made()["bob"]
    path = write("t57.bin", os.urandom(300000))
    rc, out = imbo("alice", "send", str(B), "--file", path)
    n = number(r"Sent #(\d+)", out)
    check("057", 1, "a file and no words", rc == 0 and "Uploaded t57.bin  293.0 KB" in out and f"Sent #{n} with 1 file to bob's inbox" in out, f"exit {rc}: {flat(out)}")
    lines = imbo("bob", "inbox")[1].splitlines()
    at = next((i for i, l in enumerate(lines) if l.startswith(f"  #{n}  ")), 0)
    under = [l.strip() for l in lines[at + 1:at + 3]]
    check("057", 2, "bob's inbox lists it and how to get it", any(l.startswith("Inbox") for l in lines[:at]) and under == ["file t57.bin  293.0 KB", f"download with `imbo get {n}`"],
          [lines[at].strip(), *under])
    here = f"{L}/bob/files/{n}/t57.bin"
    rc, out = imbo("bob", "get", str(n))
    same = os.path.exists(here) and read(here) == read(path)
    check("057", 3, "he downloads it", rc == 0 and f"{here}  293.0 KB" in out and same, f"exit {rc}: {out}; the same bytes: {same}")
    rc, out = imbo("bob", "inbox", str(n))
    check("057", 4, "his inbox gives its place now", rc == 0 and f"file {here}  293.0 KB" in out and "imbo get" not in out, flat(out))
    was = os.stat(here).st_mtime_ns
    rc, out = imbo("bob", "get", str(n))
    kept = os.stat(here).st_mtime_ns == was
    check("057", 5, "a second time downloads nothing", rc == 0 and f"{here}  293.0 KB" in out and kept, f"exit {rc}: {out}; untouched: {kept}")
    os.remove(path)


def tc058():
    B, raw = made()["bob"], read(f"{W}/n1.txt")
    s, b = upload(None, "n1.txt", raw)
    check("058", 1, "no token", s == 401 and typ(b) == "/errors/unauthorized", f"{s} {typ(b)}")
    s, b = upload("alice", "n1.txt", raw, digest="XYZ")
    check("058", 2, "not a hash", s == 400 and typ(b) == "/errors/invalid-request" and "64 lowercase hex digits" in b["detail"], f"{s} {typ(b)}: {b.get('detail')}")
    s, b = upload("alice", "n1.txt", raw, digest="0" * 64)
    check("058", 3, "the hash of something else", s == 422 and typ(b) == "/errors/file-hash-mismatch", f"{s} {typ(b)}")
    s, b = upload("alice", "n1.txt", raw, declared=100 * MB + 1)
    check("058", 4, "a byte over 100 MB", s == 413 and typ(b) == "/errors/file-too-large", f"{s} {typ(b)}")
    s, b = upload("alice", "%E6%8A%A5%E5%91%8A%2Fx.txt", raw)
    used = b.get("quota", {}).get("used")
    check("058", 5, "a slash in the name becomes _", s == 201 and b["file"]["name"] == "报告_x.txt", f"{s} {b.get('file', {}).get('name')}; {used} used today")
    t = time.time()
    s, b = upload("alice", "n1.txt", raw, declared=1000)
    took = time.time() - t
    s2, b2 = upload("alice", "n1.txt", raw)
    after = b2.get("quota", {}).get("used")
    check("058", 6, "one that stalls is dropped and costs nothing", s == 400 and 28 < took < 36 and "No data for 30 seconds" in b["detail"] and s2 == 201
          and after == used + len(raw), f"{s} after {took:.0f} s: {b.get('detail')}; then {s2}, {after} used = {used} + {len(raw)}")
    big = [upload("alice", n, read(f"{W}/{n}")) for n in ("b60.bin", "b50.bin")]
    s, b = post("alice", B, [b["file"]["id"] for _, b in big])
    check("058", 7, "two that fit alone, not together", [x for x, _ in big] == [201, 201] and s == 413 and typ(b) == "/errors/file-too-large",
          f"{[x for x, _ in big]}; {s} {typ(b)}: {b.get('detail')}")
    s, b = post("alice", B, [str(uuid.uuid4()) for _ in range(21)])
    check("058", 8, "21 files in a message", s == 400 and typ(b) == "/errors/invalid-request" and "at most 20 files" in b["detail"], f"{s} {typ(b)}: {b.get('detail')}")


def tc059():
    B, raw = made()["bob"], read(f"{W}/n1.txt")
    n = number(r"Sent #(\d+)", imbo("alice", "send", str(B), "T59", "--file", f"{W}/n1.txt")[1])
    f = files_of("bob", n)[0]["id"]
    s, b = upload("carol", "n1.txt", raw)
    hers = b["file"]["id"]
    s, got, digest = fetch("bob", f)
    check("059", 1, "bob, whom it was sent to, fetches it", s == 200 and got == raw and digest == sha(raw), f"{s}, the same bytes: {got == raw}, the hash in the header: {digest == sha(raw)}")
    s, got, _ = fetch("carol", f)
    check("059", 2, "carol can't", s == 404 and typ(json.loads(got)) == "/errors/not-found", f"{s} {typ(json.loads(got))}")
    rc, out = imbo("carol", "get", str(n))
    check("059", 3, "nor from the terminal", rc != 0 and "Not found" in out and not os.path.exists(f"{L}/carol/files/{n}"), f"exit {rc}: {flat(out)}")
    s, b = post("alice", B, [hers], "T59")
    check("059", 4, "alice can't send carol's file", s == 404 and typ(b) == "/errors/not-found", f"{s} {typ(b)}: {b.get('detail')}")
    s, b = post("alice", B, [f], "T59")
    check("059", 5, "nor her own a second time", s == 404 and typ(b) == "/errors/not-found", f"{s} {typ(b)}: {b.get('detail')}")


def tcrange():
    B, raw = made()["bob"], read(f"{W}/report.pdf")
    size = len(raw)
    n = number(r"Sent #(\d+)", imbo("alice", "send", str(B), "续传", "--file", f"{W}/report.pdf")[1])
    f = files_of("bob", n)[0]["id"]
    s, half, h = part("bob", f, None, 700001)
    check("FILE-LOCAL-001", 1, "the whole file, and it says parts can be asked for", s == 200 and h["content-length"] == str(size) and h.get("accept-ranges") == "bytes" and "content-range" not in h,
          f"{s}, content-length {h['content-length']}, accept-ranges {h.get('accept-ranges')}; hung up after {len(half)} bytes")
    s, rest, h = part("bob", f, f"bytes={len(half)}-")
    check("FILE-LOCAL-001", 2, "the rest, from where it broke off", s == 206 and h["content-range"] == f"bytes {len(half)}-{size - 1}/{size}" and h["content-length"] == str(len(rest)) == str(size - len(half)),
          f"{s}, content-range {h.get('content-range')}, {len(rest)} bytes")
    check("FILE-LOCAL-001", 3, "both halves make the file its header gives the hash of", half + rest == raw and h["imbo-file-sha256"] == sha(half + rest), f"the same bytes: {half + rest == raw}; the hash: {h['imbo-file-sha256'] == sha(raw)}")
    got = [part("bob", f, a) for a in ("bytes=10-19", f"bytes={size - 5}-{size + 100}", "bytes=-7")]
    check("FILE-LOCAL-001", 4, "a piece in the middle, one past the end, the last seven", [s for s, _, _ in got] == [206] * 3 and [b for _, b, _ in got] == [raw[10:20], raw[-5:], raw[-7:]],
          [(s, h.get("content-range")) for s, _, h in got])
    wrong = [f"bytes={size}-", "bytes=9-3", "bytes=x-", "bytes=0-1,5-6"]
    got = [part("bob", f, a) for a in wrong]
    check("FILE-LOCAL-001", 5, "written wrong, or past the end", all(s == 416 and h.get("content-range") == f"bytes */{size}" and typ(json.loads(b)) == "/errors/invalid-request" for s, b, h in got),
          [(a, s, h.get("content-range")) for a, (s, _, h) in zip(wrong, got)])
    s, b, h = part("carol", f, "bytes=0-9")
    check("FILE-LOCAL-001", 6, "who can't see the message gets no piece of it either", s == 404 and typ(json.loads(b)) == "/errors/not-found", f"{s} {typ(json.loads(b))}")
    age("--message", str(n), "--hours", "169")
    s, b, h = part("bob", f, f"bytes={len(half)}-")
    check("FILE-LOCAL-001", 7, "seven days later there is nothing to go on with", s == 410 and typ(json.loads(b)) == "/errors/file-expired", f"{s} {typ(json.loads(b))}")


def tc064():
    B = made()["bob"]
    sid = fake("alice", "55555555-aaaa-bbbb-cccc-000000064001", "粘贴测试")
    a1, a2, b1 = (write(n, os.urandom(k)) for n, k in (("a1.png", 3000), ("a2.jpg", 4000), ("b1.png", 5000)))
    subprocess.run([sys.executable, os.path.join(HERE, "pasted.py"), "transcript", f"{L}/claude-a/projects/p/{sid}.jsonl", f"1,2:{a1},{a2}", f"1:{b1}"], check=True)
    send = lambda **a: tool("alice", "send", {"to": str(B), **a}, sid, CLAUDE_CONFIG_DIR=f"{L}/claude-a")
    out = send(body="T64-1", images=[1, 2])
    n = number(r"message #(\d+)", out)
    check("064", 1, "two pasted pictures by their numbers", out.startswith(f"Sent: message #{n} with 2 file(s) went to bob's inbox"), out)
    rc, out = imbo("bob", "get", str(n))
    at = f"{L}/bob/files/{n}"
    got = {f: sha(read(f"{at}/{f}")) for f in sorted(os.listdir(at))} if os.path.isdir(at) else {}
    check("064", 2, "each number is the last picture that had it", rc == 0 and got == {"pasted-image-1.png": sha(read(b1)), "pasted-image-2.jpg": sha(read(a2))},
          f"exit {rc}: {flat(out)}; {({f: h[:8] for f, h in got.items()})}, b1.png {sha(read(b1))[:8]}, a2.jpg {sha(read(a2))[:8]}")
    was = ups()
    out = send(images=[9])
    now = ups()
    check("064", 3, "a number nobody pasted", out.startswith("Imbo error (Invalid request)") and "[Image #9]" in out and now == was, f"{out}; uploads {was}, then {now}")
    out = send(files=[f"{W}/n{i}.txt" for i in range(1, 20)], images=[1, 2])
    now = ups()
    check("064", 4, "19 files and 2 pictures", out.startswith("Imbo error (Invalid request)") and "at most 20 files" in out and now == was, f"{out}; uploads {was}, then {now}")
    out = tool("alice", "send", {"to": str(B), "images": [1]}, "019a0000-0000-7000-8000-000000064002", kind="codex")
    check("064", 5, "Codex: the tag has the path", out.startswith("Imbo error (Invalid request)") and "path in the image tag" in out and "in files" in out, out)


def tc075():
    ids = made()
    c = "75757575-aaaa-bbbb-cccc-000000075001"
    raw = os.urandom(MB)
    at = write("f75.bin", raw)
    tool_process = subprocess.Popen(["sleep", "300"])
    slow = lambda how: subprocess.run(["sh", ENV, "daemon", "bob"], check=True, env={**os.environ, "IMBO_FAULT_INJECT": how})
    subprocess.run(["kill", open(f"{L}/bob/daemon.pid").read().strip()], check=True)
    slow("slow-upload")
    subprocess.run([sys.executable, f"{HERE}/local-op.py", f"{L}/bob", "register", "cursor", c, str(tool_process.pid)], check=True, capture_output=True)

    def send():
        t = time.time()
        said = subprocess.run([sys.executable, os.environ["M"], f"{L}/bob", "send", json.dumps({"to": str(ids["alice"]), "body": "F75", "files": [at]}), "--session", f"cursor:{c}"],
                              capture_output=True, text=True).stdout
        return round(time.time() - t), flat(said)
    try:
        secs, said = send()
        early = imbo("alice", "inbox")[1]
        check("075", 1, "it answers before the tool gives up: still uploading, call again", 45 <= secs <= 55 and "again" in said and "F75" not in early, f"after {secs} s: {said}")
        secs, said = send()
        check("075", 2, "called again: sent, with the file", secs <= 10 and "1 file" in said, f"after {secs} s: {said}")
        there = imbo("alice", "inbox")[1]
        lines = P.ANSI.sub("", open(f"{L}/bob/daemon.log", errors="replace").read()).splitlines()
        up = [m[1] for x in lines if (m := re.search(rf" uploaded file=(\S+) size={MB} ", x))]
        again = [m[1] for x in lines if (m := re.search(r"reusing an upload not sent yet file=(\S+)", x))]
        check("075", 3, "alice has it once; it went up once and was used again", there.count("F75") == 1 and "f75.bin" in there and len(up) == 1 and again == up,
              f"{flat(there)[-160:]} | up {up}, again {again}")
    finally:
        tool_process.kill()
        tool_process.wait()
        subprocess.run(["kill", open(f"{L}/bob/daemon.pid").read().strip()])
        slow("")


def tc628():
    ids = made()
    A, B = ids["alice"], ids["bob"]
    OUT.append("The day's first 1900 MB, big1 to big19, are rows in the database, not files; big20 goes up.")
    print(OUT[-1], flush=True)
    big, over = zeros("big20.bin", 100), zeros("c50.bin", 50)
    left = 1900 * MB - upload("alice", "n1.txt", read(f"{W}/n1.txt"))[1]["quota"]["used"]
    rows = [100 * MB] * (left // (100 * MB)) + [left % (100 * MB)]
    M.sql("".join(f"INSERT INTO files (id, account_id, name, size, sha256, state, expires_at) VALUES (gen_random_uuid(), {A}, 't628', {n}, decode(repeat('00', 32), 'hex'), 'expired', now());" for n in rows))
    rc, out = imbo("alice", "send", str(B), "--file", big)
    check("628", 1, "the last 100 MB of 2000 go", rc == 0 and "Uploaded big20.bin  100.0 MB" in out and re.search(r"Sent #\d+ with 1 file to bob's inbox", out) is not None, f"exit {rc}: {flat(out)}")
    rc, out = imbo("alice", "send", str(B), "超额", "--file", over)
    said = re.search(r"You uploaded 2000\.0 MB today and this file is 50\.0 MB; the limit is 2 GB a day\. It resets at midnight Beijing time, in (\d+) h (\d+) min\.", out)
    now = datetime.datetime.now(datetime.timezone(datetime.timedelta(hours=8)))
    wait = 24 * 60 - now.hour * 60 - now.minute
    check("628", 2, "50 MB more don't, and it says why and until when", rc != 0 and "c50.bin was not uploaded" in out and "Daily upload limit reached" in out and said is not None
          and abs(int(said[1]) * 60 + int(said[2]) - wait) <= 1, f"exit {rc}: {flat(out)}; {wait} min to midnight in Beijing")
    box = M.bodies(M.inbox("bob"))
    check("628", 3, "bob gets no message for it", "超额" not in box, box)
    M.sql(f"DELETE FROM files WHERE account_id = {A} AND name = 't628'")


def main():
    run = sys.argv[1]
    want = sys.argv[2:] or ["057", "054", "059", "range", "064", "056", "058", "628", "075"]
    head = os.environ.get("RUN_HEADER")
    root = os.path.dirname(os.path.dirname(HERE))
    try:
        for tc in want:
            OUT.clear()
            if head:
                OUT.append(head.replace("<TC>", f"TC-{tc}"))
            globals()[f"tc{tc}"]()
            with open(f"{root}/docs/test-runs/{run.lower()}-tc-{tc}.txt", "w") as f:
                f.write("\n".join(OUT) + "\n")
    finally:
        subprocess.run(["sh", ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
