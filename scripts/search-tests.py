#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""Searching (API-086, API-SEARCH-001), against the local server: what is
found and what is lit up in it, narrowed down, and never what the reader may
not see; what was just said and what was just deleted; many at once.

    . crates/scripts/local-env.sh
    crates/scripts/search-tests.py <RUN-ID> [case ...]

One server and seed for all cases, as in channel-tests.py. Writes its lines
to docs/test-runs/<run>-search.txt; exits 1 when any step failed. Under a
minute. What the words themselves find is in imbo-find/tests.
"""

import hashlib
import http.client
import importlib.util
import json
import os
import socket
import stat
import sys
import time
import urllib.parse

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("channel", os.path.join(HERE, "channel-tests.py"))
C = importlib.util.module_from_spec(spec)
spec.loader.exec_module(C)
P, L, A, S, APP = C.P, C.L, C.A, C.S, C.APP
ok, ask, do, code, cid, said, sql, group, channel, temp, people = (
    C.ok, C.ask, C.do, C.code, C.cid, C.said, C.sql, C.group, C.channel, C.temp, C.people)


def asked(who, q, chat=None, **k):
    """One conversation's answer, or that for all with these narrowings."""
    api = k.pop("api", 2)
    path = f"/v1/conversations/{chat}/search" if chat else "/v1/search"
    return ask("GET", f"{path}?{urllib.parse.urlencode({'q': q, **k})}", who, api=api)


def find(who, q, half="messages", **k):
    s, b = asked(who, q, **k)
    assert s == 200, (who, q, k, s, b)
    return b[half]


def best(b):
    return [f["id"] for f in b["found"]]


def lit(b, n=0):
    """The letters lit up in the nth best."""
    f = b["found"][n]
    m = next(m for m in b["messages"] if m["id"] == f["id"])
    cut = lambda text, at: [text.encode("utf-16-le")[a * 2:z * 2].decode("utf-16-le") for a, z in at]
    return cut(m["body"], f.get("body", [])) + [x for g in f.get("files", []) for x in cut(m["files"][g["n"]]["name"], g["name"])]


def upload(who, name, data=b"x"):
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=60)
    c.request("POST", "/v1/files", data, {"authorization": f"Bearer {APP[who]}", "content-type": "application/octet-stream",
                                          "imbo-file-name": urllib.parse.quote(name), "imbo-file-sha256": hashlib.sha256(data).hexdigest()})
    r = c.getresponse()
    assert r.status == 201, r.status
    return json.loads(r.read())["file"]["id"]


def fill(chat, who, bodies, ago="1 hour"):
    """Said a while ago, straight into the database."""
    with C.database(autocommit=True) as db:
        rows = db.execute("INSERT INTO messages (conversation_id, from_account, body, client_msg_id, created_at)"
                          " SELECT %s, %s, b, gen_random_uuid()::text, now() - %s::interval FROM unnest(%s::text[]) WITH ORDINALITY AS t (b, n) ORDER BY n RETURNING id",
                          (chat, A[who], ago, bodies)).fetchall()
    return [r[0] for r in rows]


def finds():
    g, main = group("搜索一", "bob", "carol")
    c = channel(g, "发布")
    dm = said("alice", str(A["bob"]), "👍 今天灰度发布，明天全量")
    a = said("alice", main, "huidu.dev 上线了")
    b = said("bob", c, "灰度的比例先放 5%", files=[upload("bob", "灰度计划.pdf"), upload("bob", "截图 1.PNG"), upload("bob", "huidu-demo.mp4")])
    t = do("POST", "/v1/temps", "bob", {"title": "碰头", "body": "那就灰度吧", "client_msg_id": cid(), "accounts": [A["alice"]]})["conversation"]["id"]
    m = find("alice", "灰度")
    h = m["messages"][0]["id"]
    ok("every conversation I read, newest first", [x["id"] for x in m["messages"]] == [h, b, dm] and m["messages"][0]["conversation"]["id"] == t and not m["has_more"], m["messages"])
    ok("the best of them where I say more", best(m) == [dm, h, b], best(m))
    m = find("alice", "huidu")
    ok("the letters before the pinyin", best(m)[0] == a and set(best(m)[1:]) >= {b, dm} and lit(m) == ["huidu"] and lit(m, best(m).index(dm)) == ["灰度"], best(m))
    m = find("alice", "hdfb")
    ok("lit up by first letters, past an emoji", best(m) == [dm] and lit(m) == ["灰度发布"] and m["found"][0]["body"] == [[5, 9]], m["found"])
    m = find("alice", "比例 灰度")
    ok("words in any order, each lit up", best(m) == [b] and lit(m) == ["灰度", "比例"], m["found"])
    ok("a slip is forgiven", best(find("alice", "huidu.dve")) == [a])
    f = find("alice", "灰度", "files")
    ok("names of files apart from what was said", best(f) == [b] and lit(f) == ["灰度"] and f["found"][0]["files"][0]["n"] == 0, f["found"])
    f = [find("alice", "huidu", "files", file=k) for k in ("other", "video", "image")]
    ok("only such files", [[x["n"] for x in y["found"][0]["files"]] if y["found"] else [] for y in f] == [[0], [2], []], f)
    ok("a picture by its name in any case", best(find("alice", "jietu", "files", file="image")) == [b])
    r = asked("alice", "灰度", file="image")[1]
    ok("no messages when files are asked for", "messages" not in r and "files" in r, list(r))
    ok("only one half", [sorted(asked("alice", "灰度", what=w)[1]) for w in ("messages", "files")] == [["messages"], ["files"]])
    ok("whose", best(find("alice", "灰度", **{"from": A["alice"]})) == [dm])
    ok("in one group, in one conversation", best(find("alice", "huidu", group=g)) == [a, b] and best(find("alice", "huidu", conversation=c)) == [b])
    now = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 60))
    ok("since and until", best(find("alice", "灰度", since=now)) == [] and len(best(find("alice", "灰度", until=now))) == 3)
    m = find("alice", "灰度", limit=1)
    ok("as many as asked for, and that there is more", len(m["messages"]) == len(m["found"]) == 1 and m["has_more"], m["has_more"])
    r = asked("alice", "灰度", chat=c)[1]
    ok("in one conversation what was said and the files together", best(r) == [b] and set(r["found"][0]) == {"id", "body", "files"} and [x["id"] for x in r["messages"]] == [b], r["found"])


def hidden():
    people("nia", "omar")
    g, main = group("搜索二", "bob", "nia", "omar")
    word = "珊瑚礁"
    mine, his = said("bob", main, f"{word}一", files=[upload("bob", f"{word}.png")]), said("nia", main, f"{word}二")
    ok("both to start with", best(find("omar", word)) == [his, mine] and best(find("omar", word, "files")) == [mine])
    do("POST", "/v1/blocks", "omar", {"account_id": A["bob"]})
    here = asked("omar", word, chat=main)[1]
    ok("not from someone I block, by name of file either", best(find("omar", word)) == [his] == best(here) and best(find("omar", word, "files")) == [], best(here))
    do("DELETE", f"/v1/blocks/{A['bob']}", "omar")
    ok("back when I no longer do", best(find("omar", word)) == [his, mine])
    ok("someone outside finds nothing and may not look there", best(find("dave", word)) == [] and code(asked("dave", word, chat=main)) == (404, "not-found"))
    ok("nor by naming the group", best(find("dave", word, group=g)) == [])
    do("DELETE", f"/v1/groups/{g}/members/me", "omar")
    ok("nothing after I leave", best(find("omar", word)) == [] and best(find("omar", word, "files")) == [] and asked("omar", word, chat=main)[0] == 404)
    do("DELETE", f"/v1/groups/{g}/members/{A['nia']}", "alice")
    ok("nor once I am removed", best(find("nia", word)) == [])
    lines = asked("nia", "removed", api=None)[1]["messages"], find("nia", "removed")
    ok("a line of what happened is found only by a client that knows it as words", len(best(lines[0])) == 1 and best(lines[1]) == [], [best(x) for x in lines])
    do("DELETE", f"/v1/groups/{g}", "alice", {"confirm": "搜索二"})
    ok("nor once it is dissolved", best(find("bob", word)) == [] == best(find("alice", word)))


def gone():
    people("pia", "quin")
    sql("INSERT INTO contacts (account_id, peer_id, share) VALUES (%s, %s, 'all'), (%s, %s, 'all')", A["pia"], A["quin"], A["quin"], A["pia"])
    g, main = group("搜索三", "bob", "pia", "quin")
    word = "琥珀色"
    ids = [said("pia", main, f"{word}在群里", files=[upload("pia", f"{word}.pdf")]), said("pia", str(A["quin"]), f"{word}在私聊里")]
    stay = said("bob", main, f"{word}是别人说的")
    fill(main, "pia", [f"{word} {i} " + "很长的一段话" * 40 for i in range(200)])
    ok("found before", best(find("quin", f"{word}在"))[:2] == ids[::-1] and find("quin", word)["has_more"])
    do("DELETE", "/v1/account", "pia", {"confirm": "DELETE"})
    ok("at once not any more, and what others said stays", best(find("quin", word)) == [stay] and best(find("quin", word, "files")) == [] and best(asked("quin", word, chat=main)[1]) == [stay], best(find("quin", word)))


def full():
    """A page is full when there is enough further back."""
    people("rex")
    g, main = group("搜索四", "bob", "rex")
    word = "松果"
    old = fill(main, "alice", [f"{word}老的 {i}" for i in range(60)], "2 hours")
    fill(main, "bob", [f"{word}新的 {i}" for i in range(900)])
    do("POST", "/v1/blocks", "rex", {"account_id": A["bob"]})
    m = find("rex", word)
    ok("past what I don't see", best(m) == old[::-1][:50] and m["has_more"] and [x["id"] for x in m["messages"]] == best(m), len(best(m)))
    m = find("alice", word)
    ok("the newest of many", len(best(m)) == 50 and m["has_more"] and min(best(m)) > max(old))


def fresh():
    g, main = group("搜索五", "bob")
    word = "银杏叶"
    find("alice", word)
    a = said("bob", main, f"{word}一")
    ok("as soon as it is said", best(find("alice", word)) == [a] == best(find("bob", word)))
    # A number given out, and written only after a later one was looked at
    late = sql("SELECT nextval('messages_id_seq')")[0][0]
    b = said("bob", main, f"{word}二")
    before = best(find("alice", word))
    sql("INSERT INTO messages (id, conversation_id, from_account, body, client_msg_id) VALUES (%s, %s, %s, %s, %s)", late, main, A["bob"], f"{word}晚到", cid())
    ok("one that shows up after a later one", before == [b, a] and best(find("alice", word)) == [b, late, a], [before, late])
    f = said("bob", main, "看附件", files=[upload("bob", f"{word}.jpg")])
    ok("a file as soon as it is sent", best(find("alice", word, "files")) == [f])


def large():
    """What doesn't fit in memory, and many who want it at once."""
    people("sam")
    g, main = group("搜索六", "bob", "sam")
    text = "把发布脚本里的检查挪到前面，这样失败得早一点。build passed in 42s; see notes. "
    ids = fill(main, "alice", [f"第 {i} 条 {text * (1 + i % 7)}" + ("孔雀石" if i % 4000 == 0 else "") for i in range(20000)], "3 hours")
    want = ids[::4000][::-1]
    t = time.time()
    r, _ = C.together(*[lambda w=w: best(find(w, "孔雀石")) for w in ("sam", "bob", "alice", "sam", "bob", "alice")])
    first = time.time() - t
    ok("six at once on a conversation nobody has looked in", r == [want] * 6, f"{first:.2f} s, {[len(x) for x in r]}")
    t = time.time()
    ok("by pinyin too", best(find("sam", "kongqueshi")) == want, f"{(time.time() - t) * 1e3:.0f} ms")
    d = f"{L}/server/find"
    ok("nothing of it in the folder, that only the server opens", os.listdir(d) == [] and stat.S_IMODE(os.stat(d).st_mode) == 0o700, [os.listdir(d), oct(os.stat(d).st_mode)])
    open_ = [x for x in sql("SELECT count(*) FROM messages WHERE conversation_id = %s", main)]
    ok("all of it was there", open_ == [(20000,)])
    # Typing on: the one before is hung up on
    for q in ("konk", "konkque", "konkqueshi") * 20:
        s = socket.create_connection(("127.0.0.1", P.PORT))
        s.sendall(f"GET /v1/search?q={q} HTTP/1.1\r\nhost: x\r\nimbo-api: 2\r\nauthorization: Bearer {APP['bob']}\r\n\r\n".encode())
        s.close()
    t = time.time()
    got = best(find("sam", "孔雀石"))
    ok("sixty hung up on leave the next one alone", got == want and time.time() - t < 3, f"{(time.time() - t) * 1e3:.0f} ms")


def refused():
    people("tess")
    bad = [asked("tess", ""), asked("tess", "  "), asked("tess", "字" * 101), asked("tess", "x", limit=0), asked("tess", "x", limit=51)]
    ok("nothing or too much typed, or too many wanted", [code(r) for r in bad] == [(400, "invalid-request")] * 5, bad)
    web = P.call("GET", "/v1/search?q=x", cookie=P.web_cookie("tess@imbo.test"))
    ok("on the web too", web[0] == 200 and web[1]["messages"]["found"] == [], web[:2])
    ok("signs only find nothing", asked("tess", "。。")[1]["messages"]["found"] == [])
    r = ask("GET", "/v1/search?q=x", None, actor="a1")
    ok("not for a session", code(r) == (403, "forbidden"), r)
    seen = [asked("tess", "x")[0] for _ in range(300)]
    r = asked("tess", "x")
    ok("three hundred a minute", 429 in seen + [r[0]] and seen.count(200) >= 295 and code(r) == (429, "rate-limited") and asked("bob", "x")[0] == 200, [seen.count(200), code(r)])


C.CASES = [finds, hidden, gone, full, fresh, large, refused]
C.NAME = "search"

if __name__ == "__main__":
    os.environ["IMBO_WEB_ORIGIN"] = P.ORIGIN
    C.main()
