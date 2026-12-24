#!/usr/bin/env python3
"""Uploads against the local server (docs/TEST.md).

TC-345 step 1: an upload past the day's 2 GB, sent whole before its answer
is read, as iOS and browsers send it.

    . crates/scripts/local-env.sh
    crates/scripts/local-env.sh up alice:bob
    python3 crates/scripts/upload-tests.py

Uploads from alice's computer sign-in until 2 MB of her day are left, then
sends 40 MB. Prints PASS or FAIL; exits 1 on FAIL.

TC-711 to TC-713: the size the server reads from a picture's header, a
video's cover, and files uploaded before the upgrade (REQ-153, API-026,
API-094, API-095).

    . crates/scripts/local-env.sh
    python3 crates/scripts/upload-tests.py <RUN-ID> [711 712 713]

Each case starts its own server and seed the way parity-tests.py does and
writes its lines to docs/test-runs/<run>-tc-NNN.txt (with RUN_HEADER, if
set, on the first line); exits 1 when any step failed. TC-713 takes the
path of an imbo-server built before migration 0021 from OLD_SERVER. About
ten seconds each. Tokens and cookies are never written out.

`refused` in place of a number: uploads turned away before their handler, as
the sign-in ended or the page isn't the web app's, sent slowly and whole
before the answer is read. Needs psql.
"""

import hashlib
import http.client
import importlib.util
import json
import os
import re
import struct
import subprocess
import sys
import time
import urllib.parse
import uuid
import zlib

PORT = int(os.environ.get("IMBO_TEST_PORT", 18080))

L = os.environ["L"]
MB = 1024 * 1024
HERE = os.path.dirname(os.path.abspath(__file__))
ENV = os.path.join(HERE, "local-env.sh")
SESSION = "55555555-aaaa-bbbb-cccc-000000712001"
COVER_MAX = 512 * 1024


def token(name):
    text = open(f"{L}/{name}/credentials").read()
    return re.search(r'^token = "(.*)"', text, re.M).group(1)


def upload(name, size):
    """Sends the whole body, then reads the answer: (status, parsed body), or
    (None, the error that cut the request off)."""
    body = os.urandom(1024) * (size // 1024)
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=60)
    try:
        c.request("POST", "/v1/files", body=body, headers={
            "authorization": f"Bearer {token(name)}",
            "content-type": "application/octet-stream",
            "imbo-file-name": "t345.bin",
            "imbo-file-sha256": hashlib.sha256(body).hexdigest(),
        })
        r = c.getresponse()
        raw = r.read()
        return r.status, json.loads(raw) if raw else None
    except OSError as e:
        return None, f"{type(e).__name__}: {e}"
    finally:
        c.close()


def tc345():
    left = 2048 * MB - 2 * MB
    while left > 0:
        n = min(left, 100 * MB)
        status, body = upload("alice", n)
        if status != 201:
            sys.exit(f"filling the day: {status} {body}")
        left -= n

    status, body = upload("alice", 40 * MB)
    ok = (
        status == 429
        and isinstance(body, dict)
        and body.get("type") == "/errors/upload-quota-exceeded"
        and body.get("detail", "").startswith("You uploaded 2046.0 MB today and this file is 40.0 MB")
    )
    print(f"{'PASS' if ok else 'FAIL'} TC-345 #1 40 MB past the day's limit: {status} {body}", flush=True)
    sys.exit(0 if ok else 1)


# ---- TC-711 to TC-713 ----

P = None  # parity-tests.py, loaded when a run names these cases


def auth(who):
    """Request headers for a token; a dict (a cookie, or nothing) goes as it is."""
    return who if isinstance(who, dict) else {"authorization": f"Bearer {who}"}


def req(method, path, body=None, **headers):
    """One request with a body of bytes: (status, JSON or bytes, the response)."""
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=60)
    c.request(method, path, body=body, headers=headers)
    r = c.getresponse()
    data = r.read()
    c.close()
    if "json" in (r.getheader("content-type") or ""):
        data = json.loads(data)
    return r.status, data, r


def put_file(who, name, data, path="/v1/files", **more):
    """API-026: (status, the `file` of the answer or the problem)."""
    s, b, _ = req("POST", path, data, **auth(who), **more, **{
        "content-type": "application/octet-stream",
        "imbo-file-name": urllib.parse.quote(name),
        "imbo-file-sha256": hashlib.sha256(data).hexdigest(),
    })
    return s, (b.get("file", b) if isinstance(b, dict) else b)


def put_cover(who, fid, data):
    """API-094: (status, parsed body)."""
    s, b, _ = req("PUT", f"/v1/files/{fid}/cover", data, **auth(who), **{"content-type": "image/jpeg"})
    return s, b


def get_cover(who, fid):
    """API-095: (status, body, Content-Type, X-Content-Type-Options)."""
    s, b, r = req("GET", f"/v1/files/{fid}/cover", **auth(who))
    return s, b, r.getheader("content-type"), r.getheader("x-content-type-options")


def send(tok, to, body, files):
    s, b, _ = P.call("POST", "/v1/messages",
                     {"to": str(to), "body": body, "files": files, "client_msg_id": uuid.uuid4().hex}, bearer=tok)
    assert s == 201, (s, b)
    return b["message_id"], b["conversation"]["id"]


def files_of(tok, n, conv=None):
    """(status, the `files` of message `n`) from API-024, or from API-031 when `conv` is given."""
    if conv is None:
        s, b, _ = P.call("GET", f"/v1/messages/{n}", bearer=tok)
        return s, b["message"]["files"]
    s, b, _ = P.call("GET", f"/v1/conversations/{conv}/messages", bearer=tok)
    return s, next((m["files"] for m in b["messages"] if m["id"] == n), [])


def age(*args):
    r = subprocess.run([os.environ["S"], "dev", "age-files", *map(str, args)], capture_output=True, text=True,
                       env={**os.environ, "IMBO_DATA_DIR": f"{L}/server"})
    return (r.stdout + r.stderr).strip()


def stored(fid, suffix=""):
    return os.path.exists(f"{L}/server/files/{fid}{suffix}")


def media(f):
    """What a `files` item says about size and cover; None where the key is absent."""
    return f.get("width"), f.get("height"), f.get("cover")


def bare(f):
    """No size and no cover, and no key holding null in their place."""
    return not {"width", "height", "cover"} & set(f)


def typ(b):
    return b.get("type") if isinstance(b, dict) else None


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def real_png(w, h):
    """A PNG any decoder opens: `w`×`h` of a colour ramp."""
    row = b"\0" + bytes((x * 7 + 13) % 256 for x in range(w * 3))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(row * h)) + chunk(b"IEND", b""))


def png_head(w, h):
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IEND", b"")


def seg(marker, body):
    return bytes([0xFF, marker]) + struct.pack(">H", len(body) + 2) + body


def exif(orientation):
    """An APP1 segment whose EXIF block holds only the Orientation tag."""
    return seg(0xE1, b"Exif\0\0II*\0" + struct.pack("<IHHHIHHI", 8, 1, 0x0112, 3, 1, orientation, 0, 0))


def jpeg_head(w, h, size=0):
    """The start of a JPEG stored `w` wide and `h` high, padded to `size` bytes."""
    frame = seg(0xC0, b"\x08" + struct.pack(">HH", h, w) + b"\x03\x01\x22\x00\x02\x11\x01\x03\x11\x01")
    b = b"\xFF\xD8" + seg(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0") + frame
    return b + b"\0" * (size - len(b))


def webp_head(kind, data):
    return b"RIFF" + struct.pack("<I", 12 + len(data)) + b"WEBP" + kind + struct.pack("<I", len(data)) + data


def sips(src, fmt, out):
    subprocess.run(["sips", "-s", "format", fmt, src, "--out", out], check=True, capture_output=True)
    return open(out, "rb").read()


def tc711():
    P.up("alice:bob")
    B = P.ids()["bob"]
    ta, tb = token("alice"), token("bob")
    w = f"{L}/work"
    open(f"{w}/real.png", "wb").write(real_png(300, 200))
    real_jpg = sips(f"{w}/real.png", "jpeg", f"{w}/real.jpg")
    pictures = [
        ("real.png", real_png(300, 200), (300, 200)),
        ("real.jpg", real_jpg, (300, 200)),
        ("real.gif", sips(f"{w}/real.png", "gif", f"{w}/real.gif"), (300, 200)),
        # The same picture marked "turn 90° clockwise to show".
        ("turned.jpg", real_jpg[:2] + exif(6) + real_jpg[2:], (200, 300)),
        ("big.jpg", jpeg_head(4032, 3024), (4032, 3024)),
        ("vp8.webp", webp_head(b"VP8 ", b"\x10\x02\x00\x9d\x01\x2a" + struct.pack("<HH", 800, 600) + b"\0" * 16),
         (800, 600)),
        ("vp8l.webp", webp_head(b"VP8L", b"\x2f" + struct.pack("<I", 3999 | (2999 << 14)) + b"\0" * 16), (4000, 3000)),
        ("vp8x.webp", webp_head(b"VP8X", b"\x10\0\0\0" + (1919).to_bytes(3, "little") + (1079).to_bytes(3, "little")),
         (1920, 1080)),
    ]
    others = [
        ("zero.png", png_head(0, 480)),
        ("wide.png", png_head(65536, 480)),
        ("cut.jpg", real_jpg[:20]),
        ("words.png", b"not a picture, whatever the name says\n" * 4),
        ("note.txt", b"T711 note\n"),
    ]

    ids, got = [], []
    for name, data, _ in pictures:
        s, f = put_file(ta, name, data)
        ids.append(f.get("id"))
        got.append((name, s, f.get("width"), f.get("height"), "cover" in f))
    want = [(name, 201, wh[0], wh[1], False) for name, _, wh in pictures]
    P.check(711, 1, "八张图片上传后带宽高", got == want, [(n, s, f"{a}x{b}") for n, s, a, b, _ in got])

    rest, got = [], []
    for name, data in others:
        s, f = put_file(ta, name, data)
        rest.append(f.get("id"))
        got.append((name, s, bare(f)))
    P.check(711, 2, "读不出宽高的照常上传,不带这三个键", got == [(name, 201, True) for name, _ in others],
            [(n, s, "没有 width/height/cover" if ok else "多了键") for n, s, ok in got])

    s, f = put_file(ta, "real.png", pictures[0][1], path="/v1/files?width=9&height=9",
                    **{"imbo-file-width": "9", "imbo-file-height": "9"})
    P.check(711, 3, "客户端报的宽高不算数", (s, f.get("width"), f.get("height")) == (201, 300, 200),
            f"{s} {f.get('width')}x{f.get('height')}")

    n, conv = send(ta, B, "T711", ids + rest)
    want = [(name, *wh, None) for name, _, wh in pictures] + [(name, None, None, None) for name, _ in others]

    def shown(files):
        return [(f["name"], *media(f)) for f in files]

    def sizes(files):
        return [f"{f['name']} {f['width']}x{f['height']}" if "width" in f else f"{f['name']} 无宽高" for f in files]

    s, files = files_of(tb, n)
    P.check(711, 4, "收件人取这条消息", s == 200 and shown(files) == want and all(bare(f) for f in files[len(ids):]),
            f"#{n}: {s} {sizes(files)}")

    s, b, _ = P.call("GET", "/v1/inbox", bearer=tb)
    inbox = next((i["message"]["files"] for i in b["items"] if i["message"]["id"] == n), [])
    s2, listed = files_of(P.app_token("bob@imbo.test"), n, conv)
    P.check(711, 5, "收件箱与 App 的对话消息列表", (s, s2) == (200, 200) and shown(inbox) == want and shown(listed) == want,
            f"收件箱 {s},{len(inbox)} 个文件,{'与第 4 步相同' if shown(inbox) == want else '不同'};"
            f"对话 {conv} {s2},{len(listed)} 个文件,{'与第 4 步相同' if shown(listed) == want else '不同'}")

    rc, out = P.imbo("bob", "get", str(n))
    folder = f"{L}/bob/files/{n}"
    have = sorted(os.listdir(folder)) if os.path.isdir(folder) else []
    same = "turned.jpg" in have and open(f"{folder}/turned.jpg", "rb").read() == pictures[3][1]
    _, ver = P.imbo("bob", "--version")
    P.check(711, 6, "命令行照常下载", rc == 0 and same and have == sorted(name for name, *_ in pictures + others),
            f"{ver}:imbo get {n} 退出码 {rc},下到 {len(have)} 个文件,turned.jpg {'与原文件相同' if same else '不同'}")


def tc712():
    P.up("alice:bob,alice:carol", IMBO_WEB_ORIGIN=P.ORIGIN)
    i = P.ids()
    A, B = i["alice"], i["bob"]
    P.imbo("alice", "dev", "fake-session", SESSION, "--title", "a712")
    ta, tb, tc = token("alice"), token("bob"), token("carol")
    aa, ab, ac = (P.app_token(f"{x}@imbo.test") for x in ("alice", "bob", "carol"))
    web = {"cookie": P.web_cookie("alice@imbo.test")}
    video = b"\0\0\0\x18ftypmp42" + os.urandom(2000)
    c1, c2, tiny = jpeg_head(720, 405, 20000), jpeg_head(405, 720, 30000), jpeg_head(16, 9)
    full = jpeg_head(640, 360, COVER_MAX)

    s, f = put_file(aa, "clip.mp4", video)
    V = f.get("id")
    P.check(712, 1, "上传视频", s == 201 and bare(f), f"<V> {V}: {s},{'没有' if bare(f) else '有'} width/height/cover")

    s, b = put_cover(aa, V, c1)
    on_disk = stored(V, ".cover") and open(f"{L}/server/files/{V}.cover", "rb").read() == c1
    P.check(712, 2, "App 登录传封面", (s, b) == (200, {"width": 720, "height": 405}) and on_disk,
            f"{s} {b};{V}.cover {'与上传的相同' if on_disk else '不在或不同'}")

    s0, b0 = put_cover(web, V, tiny)
    s, b = put_cover({**web, "origin": P.ORIGIN}, V, c2)
    P.check(712, 3, "网页登录再传一张", (s0, typ(b0)) == (403, "/errors/forbidden")
            and (s, b) == (200, {"width": 405, "height": 720}), f"不带 Origin {s0} {typ(b0)};带 Origin {s} {b}")

    g = [get_cover(x, V) for x in (aa, ta, web)]
    P.check(712, 4, "上传者取封面", all(x == (200, c2, "image/jpeg", "nosniff") for x in g),
            [(x[0], x[2], x[3], "第二张" if x[1] == c2 else "不是第二张") for x in g])

    got = [
        put_cover({}, V, tiny),
        put_cover(ta, V, tiny),
        put_cover({**auth(ta), "imbo-actor-session": f"claude-code:{SESSION}"}, V, tiny),
        put_cover(ab, V, c1),
        put_cover(aa, uuid.uuid4(), tiny),
        put_cover(aa, "abc", tiny),
    ]
    got = [(s, typ(b)) for s, b in got]
    want = [(401, "/errors/unauthorized")] + [(403, "/errors/forbidden")] * 2 + [(404, "/errors/not-found")] * 3
    P.check(712, 5, "没登录、电脑登录、会话、别人、不存在的文件", got == want, got)

    got = [
        put_cover(aa, V, real_png(64, 36)),
        put_cover(aa, V, b"cover " * 100),
        put_cover(aa, V, b"\xFF\xD8\xFF" + b"\0" * 400),
        put_cover(aa, V, full + b"\0"),
    ]
    got = [(s, typ(b)) for s, b in got]
    kept = get_cover(aa, V)[1] == c2
    s, b = put_cover(aa, V, full)
    P.check(712, 6, "不是 JPEG、读不出、超过 512 KB、正好 512 KB",
            got == [(422, "/errors/image-invalid")] * 3 + [(413, "/errors/file-too-large")] and kept
            and (s, b) == (200, {"width": 640, "height": 360}),
            f"{got};被拒后封面{'没变' if kept else '变了'};{len(full)} 字节 {s} {b}")

    n, conv = send(aa, B, "T712", [V])
    s, one = files_of(tb, n)
    s2, two = files_of(ab, n, conv)
    want = [(None, None, {"width": 640, "height": 360})]
    P.check(712, 7, "发出后附件带 cover", (s, s2) == (200, 200) and [media(f) for f in one] == want
            and [media(f) for f in two] == want and not {"width", "height"} & set(one[0]),
            f"#{n}: {s} {one[0]['name']} cover={one[0].get('cover')},{'没有' if 'width' not in one[0] else '有'} width;"
            f"对话 {conv} {s2} cover={two[0].get('cover') if two else None}")

    s, f = put_file(aa, "plain.mp4", video)
    W = f.get("id")
    g = [get_cover(x, V) for x in (tb, ab)]
    s3, b3, *_ = get_cover(tc, V)
    s4, b4, *_ = get_cover(aa, W)
    P.check(712, 8, "收件人取得到,不相干的人和没封面的取不到",
            all(x == (200, full, "image/jpeg", "nosniff") for x in g)
            and (s3, typ(b3), s4, typ(b4)) == (404, "/errors/not-found", 404, "/errors/not-found"),
            f"bob 电脑与 App {[x[0] for x in g]};carol {s3} {typ(b3)};<W> {W} 没封面 {s4} {typ(b4)}")

    s, b = put_cover(aa, V, c1)
    kept = get_cover(aa, V)[1] == full
    P.check(712, 9, "发出后不能再传", (s, typ(b)) == (409, "/errors/file-already-sent") and kept,
            f"{s} {typ(b)};封面{'没变' if kept else '变了'}")

    out = age("--message", n, "--hours", 169)
    gone = not stored(V) and not stored(V, ".cover")
    s, b, *_ = get_cover(tb, V)
    s2, b2 = put_cover(aa, V, c1)
    P.check(712, 10, "满 7 天后封面一并删掉", out == "aged 1 file(s) by 169 h; file.cleanup ran" and gone
            and (s, typ(b), s2, typ(b2)) == (410, "/errors/file-expired") * 2,
            f"{out};{V} 与 {V}.cover {'都不在了' if gone else '还在'};取 {s} {typ(b)};传 {s2} {typ(b2)}")

    s, f = put_file(aa, "late.mp4", video)
    X = f.get("id")
    s, b = put_cover(aa, X, c1)
    before = stored(X) and stored(X, ".cover")
    out = age("--account", A, "--hours", 2)
    gone = not stored(X) and not stored(X, ".cover")
    s2, b2, *_ = get_cover(aa, X)
    s3, b3 = put_cover(aa, X, c1)
    P.check(712, 11, "1 小时没发出,封面一并删掉",
            s == 200 and before and gone and (s2, typ(b2), s3, typ(b3)) == (410, "/errors/file-expired") * 2,
            f"<X> {X}: 传封面 {s};{out};{X} 与 {X}.cover {'都不在了' if gone else '还在'};取 {s2} {typ(b2)};传 {s3} {typ(b3)}")

    s, f = put_file(ac, "mine.mp4", video)
    Y = f.get("id")
    s, b = put_cover(ac, Y, c1)
    before = stored(Y) and stored(Y, ".cover")
    s2, _, _ = P.call("DELETE", "/v1/account", {"confirm": "DELETE"}, bearer=ac)
    gone = not stored(Y) and not stored(Y, ".cover")
    P.check(712, 12, "删除账号时封面一并删掉", s == 200 and before and s2 == 204 and gone,
            f"<Y> {Y}: 传封面 {s};删号 {s2};{Y} 与 {Y}.cover {'都不在了' if gone else '还在'}")


def tc713():
    old = os.environ.get("OLD_SERVER")
    if not old:
        sys.exit("TC-713: set OLD_SERVER to an imbo-server built before migration 0021")
    subprocess.run(["sh", ENV, "down"], capture_output=True)
    os.makedirs(f"{L}/work")
    env = {**os.environ, "IMBO_DATA_DIR": f"{L}/server", "IMBO_LISTEN": f"127.0.0.1:{PORT}",
           "IMBO_MAIL_LOG_ONLY": "1", "IMBO_DEV": "1", "IMBO_SKIP_CODE_WAIT": "1"}
    # Started the way local-env.sh starts the server, so `local-env.sh server` can replace it.
    subprocess.run(["sh", "-c", 'nohup "$0" >> server.log 2>&1 & echo $! > server.pid', old],
                   cwd=L, env=env, check=True)

    def version():
        try:
            return P.call("GET", "/v1/health")[1]["version"]
        except OSError:
            return None

    for _ in range(200):
        if version():
            break
        time.sleep(0.3)
    was = version()
    seeded = subprocess.run([old, "dev", "seed", "--homes", L, "--contacts", "alice:bob"],
                            capture_output=True, text=True, env=env, check=True)
    open(f"{L}/ids.tsv", "w").write(seeded.stdout)
    B = P.ids()["bob"]
    ta, tb = token("alice"), token("bob")
    picture = real_png(300, 200)
    video = b"\0\0\0\x18ftypmp42" + os.urandom(2000)
    s1, f1 = put_file(ta, "old.png", picture)
    s2, f2 = put_file(ta, "old.mp4", video)
    s3, f3 = put_file(ta, "kept.mp4", video)
    n, conv = send(ta, B, "T713", [f1["id"], f2["id"]])
    K = f3["id"]
    assert bare(f1) and bare(f2) and bare(f3), "OLD_SERVER already reads picture sizes"
    P.OUT.append(f"前置:旧服务端 {was} 上传 old.png {s1}、old.mp4 {s2}、kept.mp4 {s3}(三个的回答都没有 width/height/cover),"
                 f"发出 #{n}(old.png、old.mp4),kept.mp4 <K> {K} 没发")

    subprocess.run(["sh", ENV, "server"], check=True, capture_output=True)
    built = subprocess.run([os.environ["S"], "--version"], capture_output=True, text=True).stdout.split()[-1]
    now = version()
    P.check(713, 1, "换成被测服务端", now == built, f"health 通,version {was} → {now}")

    s, files = files_of(tb, n)
    s2, listed = files_of(P.app_token("bob@imbo.test"), n, conv)
    names = [f["name"] for f in files]
    P.check(713, 2, "升级前发的消息", (s, s2) == (200, 200) and names == ["old.png", "old.mp4"]
            and len(listed) == 2 and all(bare(f) for f in files + listed),
            f"#{n}: {s} {names},{'都没有' if all(bare(f) for f in files) else '有'} width/height/cover;"
            f"对话 {conv} {s2},{len(listed)} 个文件")

    s, got, _ = req("GET", f"/v1/files/{f1['id']}", **auth(tb))
    s2, b2, *_ = get_cover(tb, f2["id"])
    P.check(713, 3, "旧文件照常下载,没有封面", s == 200 and got == picture and (s2, typ(b2)) == (404, "/errors/not-found"),
            f"old.png {s},{'与原文件相同' if got == picture else '不同'};old.mp4 的封面 {s2} {typ(b2)}")

    s, f = put_file(ta, "new.png", picture)
    P.check(713, 4, "升级后再上传同一张图", (s, f.get("width"), f.get("height")) == (201, 300, 200),
            f"{s} {f.get('width')}x{f.get('height')}")

    s, b = put_cover(P.app_token("alice@imbo.test"), K, jpeg_head(720, 405, 20000))
    n2, _ = send(ta, B, "T713-2", [K])
    _, files = files_of(tb, n2)
    shown = [media(f) for f in files]
    P.check(713, 5, "升级前传、还没发的视频能补封面",
            (s, b) == (200, {"width": 720, "height": 405}) and shown == [(None, None, {"width": 720, "height": 405})],
            f"<K> 传封面 {s} {b};发出 #{n2} 后 kept.mp4 的 cover={files[0].get('cover') if files else None}")


def slowly(headers, size=20 * MB, step=256 * 1024, rest=0.02):
    """Sends all of it in steps with a rest after each, then reads the answer:
    (status, parsed body), or (None, where the connection was cut)."""
    body = os.urandom(step)
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=60)
    c.putrequest("POST", "/v1/files")
    for k, v in {**headers, "content-type": "application/octet-stream", "content-length": str(size), "imbo-file-name": "slow.bin",
                 "imbo-file-sha256": hashlib.sha256(body * (size // step)).hexdigest()}.items():
        c.putheader(k, v)
    sent = 0
    try:
        c.endheaders()
        while sent < size:
            c.send(body)
            sent += step
            time.sleep(rest)
        r = c.getresponse()
        return r.status, json.loads(r.read())
    except OSError as e:
        return None, f"{type(e).__name__} after {sent / MB:.2f} of {size // MB} MB"
    finally:
        c.close()


def tcrefused():
    P.up("alice:bob", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_ADMIN_EMAILS="carol@imbo.test")
    phone, web, banned, admin = P.app_token("alice@imbo.test"), P.web_cookie("alice@imbo.test"), P.app_token("bob@imbo.test"), P.web_cookie("carol@imbo.test")
    s, b = slowly(auth(phone))
    P.check("refused", 1, "登录有效,20 MB 慢慢传", s == 201 and b["file"]["size"] == 20 * MB, f"{s} {b if s != 201 else ''}")

    port = open(f"{L}/server/pg/pgdata/postmaster.pid").read().splitlines()[3].strip()
    subprocess.run(["psql", "-qX", "-v", "ON_ERROR_STOP=1", f"postgres://postgres@127.0.0.1:{port}/postgres", "-c",
                    f"UPDATE app_sessions SET expires_at = now() WHERE account_id = {P.ids()['alice']}"], check=True)
    s, b = slowly(auth(phone))
    P.check("refused", 2, "登录过期", (s, typ(b)) == (401, "/errors/unauthorized") and b.get("reason") == "expired", f"{s} {b}")

    assert P.call("POST", f"/v1/admin/accounts/{P.ids()['bob']}/ban", cookie=admin)[0] == 200
    s, b = slowly(auth(banned))
    P.check("refused", 3, "账号被封禁", (s, typ(b)) == (401, "/errors/unauthorized") and b.get("reason") == "revoked", f"{s} {b}")

    s, b = slowly({"cookie": web})
    P.check("refused", 4, "不是从网页端的页面来的", (s, typ(b)) == (403, "/errors/forbidden"), f"{s} {b}")

    s, b = slowly(auth(phone), size=100 * MB + 256 * 1024)
    P.check("refused", 5, "登录过期,文件又大过 100 MB:不收,直接断开", s is None, f"{s} {b}")
    s, b = slowly(auth("imboapp_" + "x" * 43))
    P.check("refused", 6, "从没有过的登录:不收,直接断开", s is None, f"{s} {b}")


def main():
    global P
    if len(sys.argv) == 1:
        tc345()
    spec = importlib.util.spec_from_file_location("parity", os.path.join(HERE, "parity-tests.py"))
    P = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(P)
    run = sys.argv[1]
    want = sys.argv[2:] or ["711", "712", "refused", "713"]
    head = os.environ.get("RUN_HEADER")
    root = os.path.dirname(os.path.dirname(HERE))
    for tc in want:
        P.OUT.clear()
        if head:
            P.OUT.append(head.replace("<TC>", f"TC-{tc}"))
        globals()[f"tc{tc}"]()
        if os.path.isdir(f"{root}/docs/test-runs"):
            with open(f"{root}/docs/test-runs/{run.lower()}-tc-{tc}.txt", "w") as f:
                f.write("\n".join(P.OUT) + "\n")
    subprocess.run(["sh", ENV, "down"], capture_output=True)
    print(f"failed steps: {P.FAILS}")
    sys.exit(1 if P.FAILS else 0)


if __name__ == "__main__":
    main()
