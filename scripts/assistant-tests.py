#!/usr/bin/env python3
"""The rules of personal assistants (FLOW-ASSISTANT), against the local
server: signing in, being told and coming for messages, whom they reach and
who reaches them, and going away.

    . crates/scripts/local-env.sh
    python3 crates/scripts/assistant-tests.py <RUN-ID> [case ...]

This script plays the assistant's cloud and a computer with sessions. Each
case starts its own server and writes its lines to
docs/test-runs/<run>-assistants-<case>.txt; exits 1 when any step failed.
About three minutes in all.
"""

import base64
import hashlib
import hmac
import http.client
import http.server
import importlib.util
import json
import os
import re
import socket
import subprocess
import sys
import threading
import time
import urllib.parse
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, f"{name}-tests.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


J = load("job")
P, req, sql, Computer = J.P, J.req, J.sql, J.Computer
CASE, STEP = "", 0
TOOLS = {"dot": "dots", "grok": "grok-bot", "duet": "claude-duet"}


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"assistants-{CASE}", STEP, what, bool(good), detail)


def wait(test, secs=6):
    end = time.time() + secs
    while True:
        v = test()
        if v or time.time() > end:
            return v
        time.sleep(0.05)


def raw(method, path, body=None, headers=None):
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
    c.request(method, path, body=body, headers=headers or {})
    r = c.getresponse()
    data = r.read()
    c.close()
    try:
        data = json.loads(data)
    except ValueError:
        data = data.decode()
    return r.status, data, {k.lower(): v for k, v in r.getheaders()}


class Cloud(http.server.ThreadingHTTPServer):
    """Where an assistant lives: keeps what it is told, answers challenges."""

    def __init__(self, kind):
        self.kind, self.told, self.code, self.challenges, self.slow = kind, [], 200, True, 0
        self.access = self.refresh = self.client = None
        self.back = "http://127.0.0.1/back"
        self.secret = os.urandom(32)
        outer = self

        class H(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                body = self.rfile.read(int(self.headers["content-length"]))
                v = json.loads(body)
                out = b""
                if v.get("type") == "verification":
                    out = json.dumps({"challenge": v["challenge"] if outer.challenges else "no"}).encode()
                    self.send_response(200)
                else:
                    code, slow = outer.code, outer.slow
                    outer.told.append((v, {k.lower(): x for k, x in self.headers.items()}, body))
                    time.sleep(slow)
                    self.send_response(code)
                self.send_header("content-length", str(len(out)))
                self.end_headers()
                self.wfile.write(out)

            def log_message(self, *a):
                pass

        super().__init__(("127.0.0.1", 0), H)
        threading.Thread(target=self.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server_port}/hook"

    # -- signing in --

    def register(self):
        s, b, _ = raw("POST", f"/mcp/{self.kind}/register", json.dumps({"client_name": "Cloud", "redirect_uris": [self.back]}),
                      {"content-type": "application/json"})
        assert s == 201, (s, b)
        self.client = b["client_id"]

    def ask(self, **change):
        """Send the person to be asked; (status, where to)."""
        self.verifier = base64.urlsafe_b64encode(os.urandom(32)).rstrip(b"=").decode()
        challenge = base64.urlsafe_b64encode(hashlib.sha256(self.verifier.encode()).digest()).rstrip(b"=").decode()
        q = {"client_id": self.client, "redirect_uri": self.back, "response_type": "code", "state": "s&1",
             "code_challenge": challenge, "code_challenge_method": "S256", **change}
        s, _, h = raw("GET", f"/mcp/{self.kind}/authorize?{urllib.parse.urlencode({k: v for k, v in q.items() if v is not None})}")
        return s, h.get("location", "")

    def token(self, **form):
        return raw("POST", f"/mcp/{self.kind}/token", urllib.parse.urlencode({"client_id": self.client, **form}),
                   {"content-type": "application/x-www-form-urlencoded"})

    def take(self, b):
        self.access, self.refresh = b["access_token"], b["refresh_token"]

    def sign_in(self, app):
        """All of it, with the person's yes; the grant's answer."""
        if not self.client:
            self.register()
        s, to = self.ask()
        assert s == 303 or s == 307 or s == 302, (s, to)
        s, b, _ = req("POST", f"/v1/assistants/grants/{to.rsplit('/', 1)[1]}/allow", app, {}, api=4)
        assert s == 200, (s, b)
        code = urllib.parse.parse_qs(urllib.parse.urlparse(b["redirect"]).query)["code"][0]
        s, t, _ = self.token(grant_type="authorization_code", code=code, redirect_uri=self.back, code_verifier=self.verifier)
        assert s == 200, (s, t)
        self.take(t)
        return b

    # -- MCP --

    def rpc(self, method, params=None, id=1):
        return raw("POST", f"/mcp/{self.kind}", json.dumps({"jsonrpc": "2.0", "id": id, "method": method, "params": params or {}}),
                   {"content-type": "application/json", "authorization": f"Bearer {self.access}"})

    def tool(self, name, /, **args):
        """What the tool gave, or the words of its error."""
        s, b, _ = self.rpc("tools/call", {"name": name, "arguments": args})
        if s != 200 or "error" in b:
            return b
        r = b["result"]
        return r["content"][0]["text"] if r.get("isError") else r["structuredContent"]

    def listen(self, url=None, ttl=None):
        s, b, _ = self.rpc("events/subscribe", {"name": "message.received", "arguments": {}, "ttlMs": ttl, "delivery": {
            "mode": "webhook", "url": url or self.url, "secret": "whsec_" + base64.b64encode(self.secret).decode()}})
        return b


class Desk(Computer):
    """The desktop app on a computer of its own, as it hears `/v1/events`."""

    def __init__(self, email, name, api=4):
        device = {"name": name, "platform": "macos", "os": "macOS 27.2", "client_version": "2.3.0"}
        s, b, _ = P.sign_in(email, "/v1/app/session", {"platform": "macos", "device": device}, False)
        assert s == 200, (s, b)
        self.api, self.token, self.frames, self.closed = api, b["token"], [], b""
        self.connect()

    def connect(self):
        self.sock = socket.create_connection(("127.0.0.1", P.PORT), timeout=5)
        key = base64.b64encode(os.urandom(16)).decode()
        self.sock.sendall((f"GET /v1/events?api={self.api} HTTP/1.1\r\nHost: 127.0.0.1:{P.PORT}\r\nUpgrade: websocket\r\n"
                           f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
                           f"Authorization: Bearer {self.token}\r\n\r\n").encode())
        head = b""
        while b"\r\n\r\n" not in head:
            head += self.sock.recv(1)
        assert b" 101 " in head, head
        self.sock.settimeout(None)
        threading.Thread(target=self.read, args=(self.sock,), daemon=True).start()


def up(**env):
    P.up("alice:bob", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_CALLBACK_PRIVATE="1", **env)


def begin(app, kind):
    s, b, _ = req("POST", "/v1/assistants", app, {"tool": TOOLS[kind]}, api=4)
    assert s == 200, (s, b)
    return b["agent"]


def mine(app, id=None, api=4):
    agents = req("GET", "/v1/agents", app, api=api)[1]["agents"]
    if id is None:
        return [a for a in agents if a["tool"] in TOOLS.values()]
    return next((a for a in agents if a["id"] == id), None)


def write(app, id, text, **more):
    return req("POST", f"/v1/agents/{id}/messages", app, {"body": text, "client_msg_id": str(uuid.uuid4()), **more}, api=4)


def chat(app, id):
    return req("GET", f"/v1/agents/{id}/messages", app, api=4)[1]["messages"]


def state(app, id, message, of="state"):
    return next((m.get(of) for m in chat(app, id) if m["id"] == message), None)


def dot(app):
    """A connected Dot: (its cloud, its ID)."""
    d, a = Cloud("dot"), begin(app, "dot")
    d.sign_in(app)
    b = d.listen()
    assert "result" in b, b
    return d, a["id"]


# ---- Cases ----


def case_signin():
    """Connecting, step by step, and every wrong turn on the way."""
    up()
    app = P.app_token("alice@imbo.test")
    d = Cloud("dot")
    s, b, h = d.rpc("initialize")
    ok("没登录是 401，并告诉它去哪里登录", s == 401 and "/.well-known/oauth-protected-resource/mcp/dot" in h.get("www-authenticate", ""), f"{s} {h.get('www-authenticate')}")
    where = h["www-authenticate"].split('resource_metadata="')[1].split('"')[0]
    s, r, _ = raw("GET", urllib.parse.urlparse(where).path)
    s2, m, _ = raw("GET", "/.well-known/oauth-authorization-server/mcp/dot")
    ok("两份登录说明对得上", s == s2 == 200 and r["authorization_servers"] == [m["issuer"]] and r["resource"].endswith("/mcp/dot")
       and m["code_challenge_methods_supported"] == ["S256"], f"{s} {s2}")
    s, _, _ = raw("GET", "/mcp/nobody")
    s2, _, _ = raw("GET", "/mcp/dot")
    ok("没有的那一家是 404，GET 是 405", s == 404 and s2 == 405, f"{s} {s2}")
    a = begin(app, "dot")
    again = begin(app, "dot")
    v = a["assistant"]
    ok("点了连接，三步都没做；再点还是同一个", again["id"] == a["id"] and not (v["added"] or v["allowed"] or v["ready"])
       and v["address"].endswith("/mcp/dot") and a["title"] == "Dot" and not a["online"], json.dumps(v))
    d.register()
    wrong = {"换了跳回的网址": {"redirect_uri": "http://127.0.0.1/other"}, "没登记过": {"client_id": "x"}, "没有 PKCE": {"code_challenge": None},
             "PKCE 不是 S256": {"code_challenge_method": "plain"}, "要的是别家": {"resource": "https://x.test/mcp/duet"}}
    bad = {k: d.ask(**c)[0] for k, c in wrong.items()}
    ok("请求不对的都不跳走", all(s == 400 for s in bad.values()), str(bad))
    s, to = d.ask()
    grant = to.rsplit("/", 1)[1]
    ok("对的跳到网页端的授权页", to.startswith(f"{P.ORIGIN}/allow/"), to.rsplit("/", 1)[0])
    s, g, _ = req("GET", f"/v1/assistants/grants/{grant}", app, api=4)
    v = mine(app, a["id"])["assistant"]
    ok("授权页认得是我刚点的那个，第一步打勾", s == 200 and g["expected"] and g["assistant"]["id"] == a["id"] and g["tool"] == "dots"
       and g["back"] == "127.0.0.1" and v["added"] and not v["allowed"], f"{s} {g}")
    s, b, _ = req("POST", f"/v1/assistants/grants/{grant}/deny", app, {}, api=4)
    v = mine(app, a["id"])["assistant"]
    ok("不允许：带着原因跳回去，我这边也看得到", s == 200 and "error=access_denied" in b["redirect"] and "state=s%261" in b["redirect"] and v.get("denied") and not v["allowed"], b["redirect"])
    s, _, _ = req("POST", f"/v1/assistants/grants/{grant}/allow", app, {}, api=4)
    ok("答过的不能再答", s == 404, f"{s}")
    begin(app, "dot")
    _, to = d.ask()
    pc = Computer("alice")
    path = f"/v1/assistants/grants/{to.rsplit('/', 1)[1]}/allow"
    s, _, _ = req("POST", path, pc.token, {}, api=4)
    ok("电脑上的命令行和会话不能替我点允许", s == 403, f"{s}")
    s, b, _ = req("POST", path, app, {}, api=4)
    v = b["agent"]["assistant"]
    code = urllib.parse.parse_qs(urllib.parse.urlparse(b["redirect"]).query)["code"][0]
    ok("允许以后第二步打勾，还没算连上", s == 200 and v["allowed"] and not v["ready"] and not v.get("denied"), json.dumps(v))
    late = "UPDATE assistants SET allowed_at = now() - interval '%s'"
    sql(late % "5 minutes")
    time.sleep(6)
    ok("5 分钟里没来换令牌，还算允许着", mine(app, a["id"])["assistant"]["allowed"], "")
    sql(late % "5 minutes 11 seconds")
    ok("过了就退回第二步，写着没连上", wait(lambda: mine(app, a["id"])["assistant"].get("lost"), 8) and not mine(app, a["id"])["assistant"]["allowed"], json.dumps(mine(app, a["id"])["assistant"]))
    ok("再点连接还是它，不会多出一个，那句也收了", begin(app, "dot")["id"] == a["id"] and not mine(app, a["id"])["assistant"].get("lost") and len(mine(app)) == 1, "")
    form = {"grant_type": "authorization_code", "code": code, "redirect_uri": d.back}
    s, _, _ = d.token(**form, code_verifier="x" * 43)
    s2, _, _ = d.token(**form, code_verifier=d.verifier)
    ok("验证串不对换不到，那个码也跟着作废", s == s2 == 400, f"{s} {s2}")
    d.sign_in(app)
    s, b, _ = d.rpc("initialize", {"protocolVersion": "2025-11-25", "clientInfo": {"name": "t"}})
    r = b["result"]
    tools = [t["name"] for t in d.rpc("tools/list")[1]["result"]["tools"]]
    ok("登录好了，工具五个，能订阅新消息", s == 200 and r["protocolVersion"] == "2025-11-25" and "events" in r["capabilities"]
       and tools == ["inbox", "send_message", "get_upload_url", "list_sessions", "ask_session"], f"{r['capabilities']} {tools}")
    s, b, _ = d.rpc("server/discover")
    ok("不认识的方法照规矩报，它会退回老的问法", s == 200 and b["error"]["code"] == -32601, str(b))
    s, _, _ = raw("POST", "/mcp/dot", json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}), {"authorization": f"Bearer {d.access}"})
    s2, _, _ = raw("POST", "/mcp/duet", json.dumps({"jsonrpc": "2.0", "id": 1, "method": "ping"}), {"authorization": f"Bearer {d.access}"})
    ok("通知回 202；拿这家的令牌去别家不认", s == 202 and s2 == 401, f"{s} {s2}")
    old = d.refresh
    s, b, _ = d.token(grant_type="refresh_token", refresh_token=old)
    s2, b2, _ = d.token(grant_type="refresh_token", refresh_token=old)
    d.take(b)
    ok("能续；马上用旧的再续一次也行，两份都好用", s == s2 == 200 and d.rpc("ping")[0] == 200 and d.token(grant_type="refresh_token", refresh_token=b2["refresh_token"])[0] == 200, f"{s} {s2}")
    sql(late % "1 hour")
    time.sleep(6)
    v = mine(app, a["id"])["assistant"]
    ok("换过令牌的，第三步拖多久都不退回", v["allowed"] and not v["ready"] and not v.get("lost"), json.dumps(v))
    sql("UPDATE oauth_tokens SET renewed_at = now() - interval '5 minutes' WHERE renewed_at IS NOT NULL")
    s, _, _ = d.token(grant_type="refresh_token", refresh_token=old)
    sql("UPDATE oauth_tokens SET access_until = now() - interval '1 second'")
    s2, _, h = d.rpc("ping")
    ok("过一会儿旧的就不认了；过期的令牌是 401", s == 400 and s2 == 401 and "invalid_token" in h["www-authenticate"], f"{s} {s2}")
    # 别人把我骗到授权页
    sql("UPDATE assistants SET asked_at = NULL")
    d2 = Cloud("grok")
    d2.register()
    _, to = d2.ask()
    g = req("GET", f"/v1/assistants/grants/{to.rsplit('/', 1)[1]}", app, api=4)[1]
    ok("我没点过连接，授权页会说这不是我要的", g["expected"] is False and "assistant" not in g, str(g))


def case_hosts():
    """On a real server only the assistant's own hosts will do."""
    P.up("alice:bob", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_CALLBACK_PRIVATE="0")
    app = P.app_token("alice@imbo.test")

    def reg(kind, uri):
        return raw("POST", f"/mcp/{kind}/register", json.dumps({"redirect_uris": [uri]}), {"content-type": "application/json"})[0]
    good = {("duet", "https://claude.ai/api/mcp/auth_callback"), ("dot", "https://chatgpt.com/connector_platform_oauth_redirect"), ("grok", "https://www.cursor.com/x")}
    bad = {("duet", "https://chatgpt.com/x"), ("duet", "https://claude.ai.evil.test/x"), ("duet", "https://notclaude.ai/x"), ("duet", "http://claude.ai/x"),
           ("dot", "https://evil.test/chatgpt.com"), ("dot", "https://chatgpt.com:8443/x"), ("dot", "https://user@evil.test"), ("grok", "cursor://x/y")}
    got = {k: reg(*k) for k in good | bad}
    ok("只跳回各家自己的网址", all(got[k] == 201 for k in good) and all(got[k] == 400 for k in bad), str(got))
    # https://cursor.com/oauth/mcp-client.json 2027-01-01 写的五个
    listed = ["https://www.cursor.com/agents/mcp/oauth/callback", "https://www.cursor.com/bot/mcp/oauth/callback", "https://grok.com/connectors-oauth-exchange-code/",
              "http://localhost:8787/callback", "http://127.0.0.1:8787/callback"]
    many = lambda kind, uris: raw("POST", f"/mcp/{kind}/register", json.dumps({"redirect_uris": uris}), {"content-type": "application/json"})[0]
    near = ["http://localhost:8788/callback", "http://localhost:8787/other", "http://localhost:8787/callback?x=1", "https://localhost:8787/callback"]
    ok("Grok Bot 一次报五个，连它在本机的那两个也收；差一点的、别家报的不收",
       many("grok", listed) == 201 and all(many("grok", [u]) == 400 for u in near) and all(many(k, listed[3:]) == 400 for k in ("dot", "duet")), "")
    many("grok", [listed[0], "cursor://anysphere.cursor-mcp/oauth/callback"])
    g = Cloud("grok")
    g.back = listed[3]
    s, to = g.sign_in(app) and g.ask(redirect_uri="https://www.cursor.com/unknown")
    log = open(P.LOG, errors="replace").read()
    ok("从本机那个跳回也登录得上；没收的网址日志里写着全文", s == 400 and g.rpc("ping")[0] == 200
       and "cursor://anysphere.cursor-mcp/oauth/callback" in log and "https://www.cursor.com/unknown" in log, f"{s}")
    d = Cloud("dot")
    d.back = "https://chatgpt.com/connector_platform_oauth_redirect"
    begin(app, "dot")
    d.sign_in(app)
    b = [d.listen(u) for u in (d.url, "https://evil.test/x", "https://openai.com.evil.test/x")]
    ok("回调只认 OpenAI 的网址", all(x["error"]["data"]["reason"] == "invalid_url" for x in b), str(b[0]))
    a = begin(app, "grok")
    g = Cloud("grok")
    g.back = "https://www.cursor.com/x"
    g.sign_in(app)
    r = [req("PUT", f"/v1/assistants/{a['id']}/hook", app, {"url": u, "key": "k"}, api=4)[1] for u in (g.url, "https://evil.test/automations/webhook/1")]
    ok("webhook 只认它家的网址", all(x["reason"] == "url" for x in r), str(r[0]))


def case_anon():
    """Whoever isn't signed in can't fill the disk or the log, and a token
    that was taken back stays so."""
    up()
    app = P.app_token("alice@imbo.test")
    d, id = dot(app)
    log = lambda: os.path.getsize(f"{P.L}/server.log")
    n = log()
    s, b, _ = d.token(grant_type="x" * 1_000_000)
    s2 = raw("POST", "/mcp/dot/register", json.dumps({"redirect_uris": ["ftp://" + "y" * 1_000_000]}), {"content-type": "application/json"})[0]
    ok("请求里塞一百万个字，日志只多一点点", s == s2 == 400 and log() - n < 4000, f"{s} {s2} {log() - n} 字节")
    s, b = d.ask(state="z" * 3000)
    ok("附言太长的不收", s == 400, f"{s}")
    got = [d.ask()[0] for _ in range(125)]
    ok("一个地址一小时最多来要 120 次授权", got[0] in (302, 303, 307) and got[-1] == 429 and 110 < got.index(429) <= 120, f"第 {got.index(429) if 429 in got else None} 次")
    for n, (ago, allowed) in enumerate((("4 days", "NULL"), ("2 days", "NULL"), ("400 days", "now() - interval '30 days'"), ("400 days", "now() - interval '380 days'"))):
        sql(f"INSERT INTO oauth_clients (id, tool, name, redirect_uris, created_at, allowed_at) VALUES ('old{n}', 'dots', 'old', '{{}}', now() - interval '{ago}', {allowed})")
    sql("UPDATE oauth_grants SET created_at = now() - interval '31 minutes'")
    before = sql("SELECT count(*) FROM oauth_grants")
    subprocess.run(["sh", P.ENV, "server"], check=True, capture_output=True)
    ok("半小时没人答的授权请求清掉；没人允许过的登记 3 天后清，允许过的留一年",
       int(before) > 100 and wait(lambda: sql("SELECT count(*) FROM oauth_grants") == "0") and sql("SELECT count(*) FROM oauth_clients WHERE name = 'old'") == "2", f"{before} 条")
    left = []
    for _ in range(12):
        d.sign_in(app)
        stop = threading.Event()

        def renew():
            while not stop.is_set():
                d.token(grant_type="refresh_token", refresh_token=d.refresh)
                time.sleep(0.005)  # 6000 an hour is all one address gets
        crowd = [threading.Thread(target=renew) for _ in range(6)]
        [t.start() for t in crowd]
        time.sleep(0.05)
        req("POST", f"/v1/assistants/{id}/disconnect", app, {}, api=4)
        stop.set()
        [t.join() for t in crowd]
        left.append(sql("SELECT count(*) FROM oauth_tokens"))
    ok("一边断开一边有人拼命续，一个令牌都活不下来", set(left) == {"0"}, " ".join(left))
    codes = []
    for _ in range(2):
        s, to = d.ask()
        b = req("POST", f"/v1/assistants/grants/{to.rsplit('/', 1)[1]}/allow", app, {}, api=4)[1]
        codes.append((urllib.parse.parse_qs(urllib.parse.urlparse(b["redirect"]).query)["code"][0], d.verifier))
    got = [d.token(grant_type="authorization_code", code=c, redirect_uri=d.back, code_verifier=v)[0] for c, v in codes]
    ok("连着允许两次，只有后一次换得到令牌", got == [400, 200], str(got))


def case_talk():
    """Told once, comes, answers."""
    up()
    app = P.app_token("alice@imbo.test")
    d, a = Cloud("dot"), begin(app, "dot")
    id = a["id"]
    d.sign_in(app)
    s, b, _ = write(app, id, "早说的一句")
    early = b["message"]["id"]
    time.sleep(0.5)
    ok("还没连上时说的话先留着", s == 201 and state(app, id, early) == "pending" and not d.told, f"{s}")
    d.challenges = False
    b = d.listen()
    ok("回调答不对暗号就不给订", b.get("error", {}).get("data", {}).get("reason") == "challenge_failed", str(b))
    d.challenges = True
    b = d.listen()
    v = mine(app, id)["assistant"]
    ok("订上了就算连上", b["result"]["refreshBefore"] is None and v["ready"] and v.get("ready_at"), str(b))
    wait(lambda: d.told)
    v, h, body = d.told[0]
    signed = base64.b64encode(hmac.new(d.secret, f"{h['webhook-id']}.{h['webhook-timestamp']}.".encode() + body, hashlib.sha256).digest()).decode()
    ok("一连上就把留着的告诉它：签了名，不带正文", h["webhook-signature"] == f"v1,{signed}" and h["x-mcp-subscription-id"] == b["result"]["id"]
       and v["data"] == {"message_id": str(early), "waiting": 1} and "早说" not in body.decode(), str(v))
    ok("告诉到了是已送达", wait(lambda: state(app, id, early) == "pushed"), str(state(app, id, early)))
    reached = state(app, id, early, "state_at")
    ok("什么时候送到的写着，从告诉到它算，不从我说的时候算", reached > mine(app, id)["assistant"]["ready_at"] > state(app, id, early, "created_at"), str(reached))
    more = [write(app, id, t)[1]["message"]["id"] for t in ("第二句", "第三句")]
    ok("它还没来读，再说的不另叫它，也算送达", wait(lambda: state(app, id, more[1]) == "pushed") and len(d.told) == 1, f"叫了 {len(d.told)} 次")
    box = d.tool("inbox")
    ok("读到三句，按次序，都是我说的", [m["text"] for m in box["messages"]] == ["早说的一句", "第二句", "第三句"]
       and {m["from"] for m in box["messages"]} == {"user"} and box["more"] == 0, json.dumps(box, ensure_ascii=False)[:300])
    ok("读了我这边就看得到", all(state(app, id, m) == "delivered" for m in (early, *more)) and mine(app, id)["assistant"].get("heard_at"), "")
    ok("什么时候读的也写着", state(app, id, early, "state_at") > reached, str(state(app, id, early, "state_at")))
    ok("再读是空的", d.tool("inbox")["messages"] == [], "")
    r = d.tool("send_message", text="**好的**", reply_to=str(more[0]))
    r2 = d.tool("send_message", text="**好的**", reply_to=str(more[0]))
    r3 = d.tool("send_message", text="**好的**", reply_to=str(more[1]))
    got = [m for m in chat(app, id) if m["from"].get("agent")]
    ok("回一句；同一句对同一条再发一遍不会重", r["message_id"] == r2["message_id"] != r3["message_id"] and "note" in r2 and len(got) == 2
       and got[-1]["quote"]["id"] == more[0] if got[0]["id"] > got[-1]["id"] else got[0]["quote"]["id"] == more[0], f"{r} {r2} {r3}")
    ok("没读的数和最后一句对", mine(app, id)["unread"] == 2 and mine(app, id)["last"]["body"] == "**好的**", str(mine(app, id)["unread"]))
    s, b, _ = write(app, id, "第四句", quote=int(r["message_id"]))
    ok("它来过了，再说一句就再叫一次", wait(lambda: len(d.told) == 2), f"叫了 {len(d.told)} 次")
    box = d.tool("inbox")
    m = box["messages"][0]
    ok("回的是哪条带着；之前的几句当上下文", m["reply_to"] == r["message_id"] and [e["text"] for e in box["earlier"]][-4:] == ["第二句", "第三句", "**好的**", "**好的**"]
       and box["earlier"][-1]["from"] == "you", json.dumps(box["earlier"], ensure_ascii=False)[:400])
    ok("乱写的编号说清楚错在哪", "message" in str(d.tool("send_message", text="x", reply_to="99999999")).lower() and "message_id" in str(d.tool("send_message", text="x", reply_to="abc")),
       str(d.tool("send_message", text="x", reply_to="99999999")))
    ok("空话不发", "1 to 32000" in str(d.tool("send_message", text="  ")), str(d.tool("send_message", text=" ")))
    # 两份同时来读
    for i in range(6):
        write(app, id, f"并发 {i}")
    out = []
    ts = [threading.Thread(target=lambda: out.append(d.tool("inbox")["messages"])) for _ in range(4)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    texts = [m["text"] for o in out for m in o]
    ok("几份同时来读，每句只给一份", sorted(texts) == [f"并发 {i}" for i in range(6)], str([len(o) for o in out]))


def case_same():
    """It reads a message as the chat is fetched: counted as read, its state says so too."""
    up()
    apps = [P.app_token("alice@imbo.test") for _ in range(4)]
    d, id = dot(apps[0])
    fetched, bad = [], []

    def fetch(app, last, stop):
        while not stop.is_set():
            s, b, _ = req("GET", f"/v1/agents/{id}/messages?after={last - 1}", app, api=4)
            m = next((m for m in b.get("messages", []) if m["id"] == last), None)
            fetched.append(s)
            if m and m["receipts"]["read"] == m["receipts"]["total"] and m["state"] != "delivered":
                bad.append((last, m["state"]))
            time.sleep(0.01)  # an account may ask only so often in a minute

    for i in range(20):
        last, stop = write(apps[0], id, f"第 {i} 句")[1]["message"]["id"], threading.Event()
        ts = [threading.Thread(target=fetch, args=(app, last, stop)) for app in apps]
        [t.start() for t in ts]
        time.sleep(0.05)
        d.tool("inbox")
        time.sleep(0.05)
        stop.set()
        [t.join() for t in ts]
    ok("它来读的同时取对话：数着已读的，状态也是已读", set(fetched) == {200} and not bad, f"取了 {len(fetched)} 次，对不上 {len(bad)} 次，落在 {len({x[0] for x in bad})} 句上")


def case_retry():
    """Not coming, not reachable, gone."""
    up()
    app = P.app_token("alice@imbo.test")
    d, id = dot(app)
    s, b, _ = write(app, id, "在吗")
    m = b["message"]["id"]
    wait(lambda: state(app, id, m) == "pushed")
    reached = state(app, id, m, "state_at")
    sql("UPDATE assistants SET wake_next = now()")
    ok("告诉了一直不来，过几分钟再告诉一次，编号换新的", wait(lambda: len(d.told) == 2, 8) and d.told[0][0]["eventId"] != d.told[1][0]["eventId"], f"{len(d.told)}")
    time.sleep(0.5)
    ok("再告诉一次，送到的时间不往后挪", reached and state(app, id, m, "state_at") == reached, f"{reached} {state(app, id, m, 'state_at')}")
    d.tool("inbox")
    d.code = 503
    n = len(d.told)
    m = write(app, id, "它那边坏了")[1]["message"]["id"]
    wait(lambda: len(d.told) > n)
    time.sleep(0.3)
    write(app, id, "再说一句")
    time.sleep(0.5)
    ok("送不到就还是没送达，不因为我多说几句就多试", state(app, id, m) == "pending" and len(d.told) == n + 1, f"{state(app, id, m)} {len(d.told) - n}")
    d.code = 200
    sql("UPDATE assistants SET wake_next = now()")
    ok("好了以后自己补上", wait(lambda: state(app, id, m) == "pushed", 8), str(state(app, id, m)))
    d.tool("inbox")
    d.code = 410
    write(app, id, "它不要了")
    v = wait(lambda: (lambda v: v if v.get("gone") else None)(mine(app, id)["assistant"]))
    ok("它说不要了：断开，允许还在，差最后一步", v and v["gone"] == "silent" and v["allowed"] and not v["ready"], json.dumps(v))
    d.code = 200
    n = len(d.told)
    d.listen()
    v = mine(app, id)["assistant"]
    ok("重新听就接上，断着时说的补给它", v["ready"] and "gone" not in v and wait(lambda: len(d.told) > n) and [x["text"] for x in d.tool("inbox")["messages"]] == ["它不要了"], json.dumps(v))
    s, b, _ = d.rpc("events/unsubscribe", {"name": "message.received", "delivery": {"url": d.url}})
    v = mine(app, id)["assistant"]
    ok("它自己退订也是断开", s == 200 and v["gone"] == "silent", json.dumps(v))
    d.listen(ttl=60000)
    write(app, id, "没人来")
    wait(lambda: state(app, id, m) == "delivered")
    sql("UPDATE assistants SET wakes = 5, wake_next = now(), heard_at = now() - interval '2 days'")
    sql("UPDATE messages SET created_at = now() - interval '25 hours'")
    v = wait(lambda: (lambda v: v if v.get("gone") else None)(mine(app, id)["assistant"]), 8)
    ok("一整天叫了好几次都不来读，算断开", v and v["gone"] == "silent", json.dumps(v))
    d.tool("inbox")
    d.listen()
    many = [write(app, id, f"第 {i} 句")[1]["message"]["id"] for i in range(25)]
    wait(lambda: state(app, id, many[-1]) == "pushed")
    n, box = len(d.told), d.tool("inbox")
    due = sql("SELECT round(extract(epoch FROM wake_next - now())) FROM assistants")
    sql("UPDATE assistants SET wake_next = now()")
    ok("一次只取走 20 句，剩下的 5 句过 3 分钟再告诉它", box["more"] == 5 and len(box["messages"]) == 20 and 170 < int(due or 0) <= 180
       and wait(lambda: len(d.told) > n, 8) and d.told[-1][0]["data"]["waiting"] == 5, f"{box['more']} {due}")
    d.tool("inbox")


class Relay:
    """`deploy/relay` on a port of its own; takes `hosts`, or only OpenAI's."""

    def __init__(self, hosts="", port=0):
        with socket.socket() as s:
            s.bind(("127.0.0.1", port))
            self.port = s.getsockname()[1]
        self.url, self.hosts = f"http://127.0.0.1:{self.port}/", hosts
        self.start()

    def start(self, key="relay-key"):
        env = {**os.environ, "KEY": key, "HOSTS": self.hosts, "PORT": str(self.port)}
        self.run = subprocess.Popen(["node", os.path.join(HERE, "../deploy/relay/index.mjs")], env=env)
        assert wait(lambda: self.ask() is not None), "no relay"

    def stop(self):
        self.run.kill()
        self.run.wait()

    def ask(self, to="", key="relay-key", method="POST"):
        """The status it answers with itself, or None when it isn't there."""
        c = http.client.HTTPConnection("127.0.0.1", self.port, timeout=12)
        try:
            c.request(method, "/", "{}", {"authorization": f"Bearer {key}", "x-relay-to": to})
            r = c.getresponse()
            return None if r.getheader("x-relay-status") else r.status
        except OSError:
            return None
        finally:
            c.close()


def case_relay():
    """What Dot is told goes by way of the relay."""
    real, r = Relay(), Relay("127.0.0.1")
    try:
        bad = ["https://evil.test/x", "https://openai.com.evil.test/x", "http://chatgpt.com/x", "https://chatgpt.com:8443/x", "https://openai.com@evil.test/", ""]
        got = [real.ask(u) for u in bad]
        ok("只送到 OpenAI 的网址，别的一概不送", got == [403] * len(bad), str(got))
        got = [real.ask("https://chatgpt.com/x", key="no"), real.ask("https://chatgpt.com/x", method="GET")]
        ok("钥匙不对的、不是 POST 的不送", got == [401, 405], str(got))
        up(IMBO_RELAY_URL=r.url, IMBO_RELAY_KEY="relay-key")
        app = P.app_token("alice@imbo.test")
        d, id = dot(app)
        m = write(app, id, "在吗")[1]["message"]["id"]
        wait(lambda: d.told)
        v, h, body = d.told[0]
        mac = hmac.new(d.secret, f"{h['webhook-id']}.{h['webhook-timestamp']}.".encode() + body, hashlib.sha256).digest()
        ok("订阅和告诉都从转发走，签名对得上，转发的钥匙不给它", h["webhook-signature"] == "v1," + base64.b64encode(mac).decode()
           and h.get("x-mcp-subscription-id") and "authorization" not in h and not [k for k in h if k.startswith("x-relay")], str(h))
        ok("告诉到了", wait(lambda: state(app, id, m) == "pushed"), str(state(app, id, m)))
        d.tool("inbox")
        r.stop()
        m = write(app, id, "转发停了")[1]["message"]["id"]
        time.sleep(1)
        one = (state(app, id, m), mine(app, id)["assistant"]["ready"])
        r.start(key="another")
        sql("UPDATE assistants SET wake_next = now()")
        time.sleep(6)
        two = (state(app, id, m), mine(app, id)["assistant"]["ready"])
        ok("转发停了、不认钥匙：没送达，可是不算断开", one == two == ("pending", True), f"{one} {two}")
        r.stop()
        r.start()
        sql("UPDATE assistants SET wake_next = now()")
        ok("转发好了自己补上", wait(lambda: state(app, id, m) == "pushed", 8), str(state(app, id, m)))
        d.challenges = False
        b = d.listen(d.url + "?secret=1")
        said = [l for l in open(P.LOG, errors="replace") if "assistant_callback_failed" in l]
        ok("它答不对暗号就不给订，日志写着是哪个域名、答了什么，不写整个网址",
           b["error"]["data"]["reason"] == "challenge_failed" and len(said) == 1 and "127.0.0.1" in said[0] and "answered 200" in said[0] and "secret=1" not in said[0], str(said))
        d.tool("inbox")
        d.code = 410
        write(app, id, "它不要了")
        ok("它说不要了，从转发来也算断开", wait(lambda: mine(app, id)["assistant"].get("gone") == "silent"), "")
    finally:
        real.stop()
        r.stop()
        for k in ("IMBO_RELAY_URL", "IMBO_RELAY_KEY"):
            os.environ.pop(k, None)


def case_sessions():
    """Whom it reaches, and who reaches it."""
    up()
    app = P.app_token("alice@imbo.test")
    pc = Computer("alice", api=3)
    one, two = str(uuid.uuid4()), str(uuid.uuid4())
    pc.sessions = {one: "登录页", two: "官网"}
    pc.send({"type": "presence", "sessions": pc.presence()})
    d, id = dot(app)
    found = wait(lambda: (lambda l: l if len(l) == 2 else None)(d.tool("list_sessions")["sessions"]))
    ok("看得到开着的会话：名字、电脑、忙不忙", {s["title"] for s in found} == {"登录页", "官网"} and all(s["computer"] and s["busy"] is False for s in found), str(found))
    short = {s["title"]: s["session"] for s in found}
    acting = f"claude-code:{one}"
    me = P.ids()["alice"] if "alice" in P.ids() else req("GET", "/v1/me", app)[1]["account"]["id"]

    def back(text, actor=acting, **more):
        return req("POST", "/v1/messages", pc.token, {"to": f"{me}/{mine(app, id)['short_id']}", "body": text, "client_msg_id": str(uuid.uuid4()), **more}, actor, 3)
    s, b, _ = back("我先说")
    s2, _, _ = back("我先说", None)
    ok("会话不能先找它，电脑上的命令行也不能", s == 404 and s2 == 404, f"{s} {s2} {b.get('detail')}")
    r = d.tool("ask_session", session=short["登录页"], text="做到哪了？")
    f = pc.got("deliver")
    ok("问一个会话，会话收到，写着是谁问的", f and f["message"]["id"] == int(r["message_id"]) and f["message"]["from"]["agent"]["title"] == "Dot", str(f)[:300])
    s, b, _ = back("还差两处", quote=int(r["message_id"]))
    wait(lambda: d.told)
    m = d.tool("inbox")["messages"][0]
    ok("问过的就能答，答的进它的收件箱", s == 201 and m["from"] == "session" and m["session"] == short["登录页"] and m["reply_to"] == r["message_id"] and m["text"] == "还差两处", f"{s} {m}")
    s, _, _ = back("别的会话", f"claude-code:{two}")
    ok("没问过的还是不行", s == 404, f"{s}")
    s, b, _ = req("PATCH", f"/v1/assistants/{id}", app, {"open_to_sessions": True}, api=4)
    s2, _, _ = back("别的会话", f"claude-code:{two}")
    listed = [a["title"] for a in req("GET", "/v1/agents", pc.token, actor=acting, api=4)[1]["agents"]]
    ok("我打开开关，会话就能找它，也看得到它", s == 200 and s2 == 201 and "Dot" in listed, f"{s} {s2} {listed}")
    req("PATCH", f"/v1/assistants/{id}", app, {"open_to_sessions": False}, api=4)
    listed = [a["title"] for a in req("GET", "/v1/agents", pc.token, actor=acting, api=4)[1]["agents"]]
    ok("关上就又看不到", "Dot" not in listed, str(listed))
    desk = Desk("alice@imbo.test", "Mac")
    sql(f"UPDATE app_sessions SET from_computer = true WHERE platform = 'macos'")
    s, b, _ = write(desk.token, id, "没确认过的桌面端")
    ok("桌面端还没确认是本人，不能替我对它说话", s == 403 and P.typ(b).endswith("owner-unconfirmed") and mine(desk.token, id) is not None, f"{s} {b}")
    ids = {a["title"]: a["id"] for a in req("GET", "/v1/agents", app, api=4)[1]["agents"]}
    s, b, _ = req("PATCH", f"/v1/assistants/{id}", app, {"asks": "some", "sessions": [ids["官网"]]}, api=4)
    left = [x["title"] for x in d.tool("list_sessions")["sessions"]]
    no = d.tool("ask_session", session=short["登录页"], text="在吗")
    ok("只给几个：别的看不到也问不到", b["agent"]["assistant"]["sessions"] == [ids["官网"]] and left == ["官网"] and "can't write" in str(no), f"{left} {no}")
    sql(f"UPDATE agents SET project_key = 'k-shop', project_name = 'shop' WHERE id = '{ids['登录页']}'")
    device = sql(f"SELECT device_id FROM agents WHERE id = '{ids['登录页']}'").strip()
    folder = {"device": device, "key": "k-shop"}
    s, b, _ = req("PATCH", f"/v1/assistants/{id}", app, {"sessions": [], "projects": [folder]}, api=4)
    left = [x["title"] for x in d.tool("list_sessions")["sessions"]]
    s2, b2, _ = req("PATCH", f"/v1/assistants/{id}", app, {"projects": [{"device": device, "key": "没有这个"}]}, api=4)
    s3, b3, _ = req("PATCH", f"/v1/assistants/{id}", app, {"projects": [folder, folder]}, api=4)
    ok("给一个文件夹：里面的都看得到；乱写的文件夹不收，原来的还在", s == s3 == 200 and left == ["登录页"] and s2 == 400
       and b["agent"]["assistant"]["projects"] == b3["agent"]["assistant"]["projects"] == [folder] and "sessions" not in b3["agent"]["assistant"], f"{s} {s2} {s3} {left}")
    req("PATCH", f"/v1/assistants/{id}", app, {"asks": "none"}, api=4)
    ok("一个都不给", d.tool("list_sessions")["sessions"] == [] and "can't write" in str(d.tool("ask_session", session=short["官网"], text="在吗")), "")
    s, _, _ = req("PATCH", f"/v1/assistants/{id}", app, {"asks": "some", "sessions": [id]}, api=4)
    s2, _, _ = req("PATCH", f"/v1/assistants/{id}", pc.token, {"asks": "all"}, api=4)
    s3, _, _ = req("PATCH", f"/v1/assistants/{id}", P.app_token("bob@imbo.test"), {"asks": "all"}, api=4)
    ok("助理不算会话；电脑上的程序改不了；别人的号找不到它", s == 404 and s2 == 403 and s3 == 404, f"{s} {s2} {s3}")


def case_hidden():
    """Its chat shows only what it and I say to each other, where I ask for that."""
    up()
    app = P.app_token("alice@imbo.test")
    pc = Computer("alice", api=3)
    one = str(uuid.uuid4())
    pc.sessions = {one: "登录页"}
    pc.send({"type": "presence", "sessions": pc.presence()})
    d, id = dot(app)
    me = req("GET", "/v1/me", app)[1]["account"]["id"]
    it = f"{me}/{mine(app, id)['short_id']}"

    def page(**q):
        return req("GET", f"/v1/agents/{id}/messages?" + "&".join(f"{k}={v}" for k, v in q.items()), app, api=4)[1]
    own = []
    for n in range(3):
        own.append(write(app, id, f"我说 {n}")[1]["message"]["id"])
        short = wait(lambda: d.tool("list_sessions")["sessions"])[0]["session"]
        for k in range(3):
            asked = d.tool("ask_session", session=short, text=f"问 {n}.{k}")["message_id"]
            s, b, _ = req("POST", "/v1/messages", pc.token, {"to": it, "body": f"答 {n}.{k}", "client_msg_id": str(uuid.uuid4()), "quote": int(asked)}, f"claude-code:{one}", 3)
            assert s == 201, b
        own.append(int(d.tool("send_message", text=f"回 {n}", reply_to=str(own[-1]))["message_id"]))
    d.tool("ask_session", session=short, text="最后问一句")
    got = [m["body"] for m in chat(app, id)]
    ok("一开始是关着的，全都看得到", mine(app, id)["assistant"]["hide_sessions"] is False and len(got) == 25 and mine(app, id)["last"]["body"] == "最后问一句", f"{len(got)} {got[-1]}")
    s, b, _ = req("PATCH", f"/v1/assistants/{id}", app, {"hide_sessions": True}, api=4)
    ok("打开：别的设置不动，名单那一行是我和它的最后一句", s == 200 and b["agent"]["assistant"]["hide_sessions"] is True and b["agent"]["assistant"]["asks"] == "all" and b["agent"]["assistant"]["open_to_sessions"] is False
       and mine(app, id)["last"]["id"] == own[-1], f"{s} {mine(app, id)['last']['body']}")
    p = page(sessions="false")
    ok("只取我和它说的：一条不多一条不少", [m["id"] for m in p["messages"]] == own and p["has_more"] is False, str([m["body"] for m in p["messages"]]))
    p = page(sessions="false", limit=4); q = page(sessions="false", limit=4, before=p["messages"][0]["id"]); r = page(sessions="false", after=own[3])
    ok("翻页、接着取都跳过它们", [m["id"] for m in p["messages"]] == own[2:] and p["has_more"] and [m["id"] for m in q["messages"]] == own[:2] and not q["has_more"] and [m["id"] for m in r["messages"]] == own[4:], f"{p['has_more']} {q['has_more']}")
    ok("不写就还是全的；会话自己的对话里照样有", len(page()["messages"]) == 25 and len(req("GET", f"/v1/agents/{wait(lambda: [a for a in req('GET', '/v1/agents', app, api=4)[1]['agents'] if a['title'] == '登录页'])[0]['id']}/messages", app, api=4)[1]["messages"]) == 19, "")
    s, _, _ = req("PATCH", f"/v1/assistants/{id}", pc.token, {"hide_sessions": False}, api=4)
    s2, b, _ = req("PATCH", f"/v1/assistants/{id}", app, {"hide_sessions": False}, api=4)
    ok("电脑上的程序改不了；我关上，名单那一行又是最新一句", s == 403 and s2 == 200 and mine(app, id)["last"]["body"] == "最后问一句", f"{s} {s2}")


def case_unseen():
    """Who never sees one: contacts, groups, clients from before, other programs."""
    up()
    app, bob = P.app_token("alice@imbo.test"), P.app_token("bob@imbo.test")
    d, id = dot(app)
    ids = P.ids()
    req("PUT", f"/v1/contacts/{ids['bob']}/share", app, {"share": "all"}, api=4)
    got = req("GET", "/v1/contacts?offline=true", bob, api=4)[1]
    ok("联系人名单里没有它", "Dot" not in json.dumps(got), "")
    short = mine(app, id)["short_id"]
    s, b, _ = req("POST", "/v1/messages", P.computer_token(f"{J.L}/bob"), {"to": f"{ids['alice']}/{short}", "body": "hi", "client_msg_id": "b1"}, api=4)
    s2, _, _ = req("POST", "/v1/messages", bob, {"to": f"{ids['alice']}/Dot", "body": "hi", "client_msg_id": "b2"}, api=4)
    ok("联系人用编号、用名字都写不到它", s == 404 and s2 == 404, f"{s} {s2}")
    ok("老客户端的名单里没有它", mine(app, id, api=3) is None and mine(app, id) is not None, "")
    gid = P.make_group("组", [("bob", ids["bob"])])
    s, _, _ = req("PUT", f"/v1/groups/{gid}/sessions", app, {"agents": [id], "sessions": [id]}, api=4)
    s2, _, _ = req("POST", "/v1/temps", app, {"people": [ids["bob"]], "sessions": [id], "accounts": [ids["bob"]]}, api=4)
    n = sql(f"SELECT count(*) FROM conversation_sessions WHERE agent_id = '{id}'")
    ok("拉不进群和临时群", s >= 400 and s2 >= 400 and n == "0", f"{s} {s2} {n}")
    pc = Computer("alice", api=3)
    s, _, _ = req("GET", "/v1/inbox", pc.token, actor=f"dots:{id}", api=4)
    pc.sessions = {}
    pc.send({"type": "presence", "sessions": [{"tool": "dots", "session_id": id, "title": "假的", "online": True}]})
    time.sleep(0.5)
    ok("电脑不能冒充它", s in (401, 403, 404, 409, 422) and mine(app, id)["title"] == "Dot" and not mine(app, id)["online"], f"{s}")
    s, b, _ = req("GET", f"/v1/agents/{id}/models", app, api=4)
    s2, _, _ = req("POST", f"/v1/agents/{id}/end", app, {}, api=4)
    ok("没有换模型、结束这回事", s == 404 and s2 == 404, f"{s} {s2}")
    s, b, _ = req("PUT", f"/v1/agents/{id}/title", app, {"title": "小点"}, api=4)
    ok("能改名", s == 200 and b["agent"]["title"] == "小点" and b["agent"]["assistant"]["ready"], f"{s}")
    d.code = 503
    write(app, id, "没被取走")
    pic = lambda v: (lambda r: (r[0], (r[1].get("agent") or {}).get("avatar")))(req("PUT", f"/v1/agents/{id}/avatar", app, {"avatar": v}, api=4))
    first = mine(app, id).get("avatar")
    got = [pic("a005"), pic(""), pic("a999")]
    ok("没换过头像就不带，三端画它自己的标志；换了能换回来", first is None and got == [(200, "a005"), (200, None), (400, None)], f"{first} {got}")
    pc = Computer("alice", api=3)
    seen = {v: json.dumps(req("GET", "/v1/inbox", pc.token, api=v)[1], ensure_ascii=False) for v in (3, 4)}
    ok("旧命令行的收件箱里没有发给它的话", "没被取走" not in seen[3] and "没被取走" in seen[4], "")
    s, _, _ = raw("GET", f"/v1/agents/{id}/messages", None, {"authorization": f"Bearer {d.access}"})
    s2, _, _ = raw("GET", "/v1/conversations", None, {"authorization": f"Bearer {d.access}"})
    ok("它的令牌只能用在它那个入口", s == 401 and s2 == 401, f"{s} {s2}")


def case_grok():
    """One that is told through a webhook its owner pastes."""
    up()
    app = P.app_token("alice@imbo.test")
    g, a = Cloud("grok"), begin(app, "grok")
    id, path = a["id"], f"/v1/assistants/{a['id']}/hook"
    s, b, _ = req("PUT", path, app, {"url": g.url, "key": "k1"}, api=4)
    ok("还没允许，先不收", s == 400 and "reason" not in b, f"{s} {b.get('detail')}")
    g.sign_in(app)
    r = {}
    for code, want in ((401, "key"), (404, "url"), (500, "unreachable")):
        g.code = code
        r[want] = req("PUT", path, app, {"url": g.url, "key": "k1"}, api=4)[1].get("reason")
    g.code = 200
    r["url2"] = req("PUT", path, app, {"url": "not a url", "key": "k1"}, api=4)[1].get("reason")
    r["key2"] = req("PUT", path, app, {"url": g.url, "key": "有 空格"}, api=4)[1].get("reason")
    ok("粘错了说得清是网址、是钥匙还是连不上", r == {"key": "key", "url": "url", "unreachable": "unreachable", "url2": "url", "key2": "key"}
       and not mine(app, id)["assistant"]["ready"], str(r))
    s, b, _ = req("PUT", path, app, {"url": f" {g.url} ", "key": "Authorization: Bearer k1\n"}, api=4)
    v = b["agent"]["assistant"]
    ok("粘对了马上试一次就算连上；整行抄过来也认；钥匙不再给出来", s == 200 and v["ready"] and v["hook"]["url"] == g.url and "k1" not in json.dumps(b)
       and g.told[-1][0]["type"] == "test" and g.told[-1][1]["authorization"] == "Bearer k1", json.dumps(v))
    n = len(g.told)
    write(app, id, "你好")
    ok("说一句就叫它，不带正文", wait(lambda: len(g.told) == n + 1) and "你好" not in g.told[-1][2].decode() and g.told[-1][0]["data"]["waiting"] == 1, str(g.told[-1][0]))
    g.tool("inbox")
    s, b, _ = g.rpc("events/list")
    ok("它没有订阅这回事", b["error"]["code"] == -32601, str(b))
    g.code = 401
    write(app, id, "换了钥匙")
    v = wait(lambda: (lambda v: v if v.get("gone") else None)(mine(app, id)["assistant"]))
    ok("钥匙不好用了：断开，并说是钥匙", v and v["gone"] == "silent" and v["hook"]["error"] == "key", json.dumps(v))
    g.code = 200
    s, b, _ = req("PUT", path, app, {"url": g.url, "key": "k2"}, api=4)
    ok("换一把就接上，留着的补给它", b["agent"]["assistant"]["ready"] and wait(lambda: g.told[-1][1]["authorization"] == "Bearer k2" and g.told[-1][0]["type"] != "test")
       and g.tool("inbox")["messages"][0]["text"] == "换了钥匙", "")
    g.code, g.slow, n = 401, 2, len(g.told)
    write(app, id, "慢一拍")
    wait(lambda: len(g.told) > n)
    g.code, g.slow = 200, 0
    s, b, _ = req("PUT", path, app, {"url": g.url, "key": "k3"}, api=4)
    time.sleep(2.5)
    ok("旧钥匙的回音来晚了，刚换好的不受影响", s == 200 and mine(app, id)["assistant"]["ready"], f"{s}")
    r = g.sign_in(app)
    v = mine(app, id)["assistant"]
    ok("同一次登记重新授权，粘过的网址还在", r["agent"]["id"] == id and v["ready"] and v["hook"]["url"] == g.url, json.dumps(v))
    req("POST", f"/v1/assistants/{id}/disconnect", app, {}, api=4)
    sql("UPDATE assistants SET gone_at = now() - interval '8 days'")
    g.sign_in(app)
    s, b, _ = req("PUT", path, app, {"url": g.url, "key": "k4"}, api=4)
    ok("断开一周以后从它那边连回来，名单里有它，粘上就好", s == 200 and mine(app, id)["assistant"]["ready"] and len(mine(app)) == 1, f"{s}")


def case_bots():
    """Several Grok Bots behind one connection."""
    up(IMBO_PUSH_LOG_ONLY="1")
    app = P.app_token("alice@imbo.test")
    pc = Computer("alice", api=3)
    one = str(uuid.uuid4())
    pc.sessions = {one: "登录页"}
    pc.send({"type": "presence", "sessions": pc.presence()})
    d, _ = dot(app)
    g, a = Cloud("grok"), begin(app, "grok")
    id = a["id"]
    g.sign_in(app)
    s, b, _ = req("PUT", f"/v1/assistants/{id}/hook", app, {"url": g.url, "key": "k"}, api=4)
    assert s == 200, (s, b)
    s, _, _ = req("PUT", "/v1/app/push", app, {"push_token": "ExponentPushToken[bots]"}, api=4)
    assert s < 300, s
    asks = {c.kind: {t["name"]: "bot" in t["inputSchema"].get("required", []) for t in c.rpc("tools/list")[1]["result"]["tools"]} for c in (g, d)}
    ok("只有 Grok Bot 的工具要它报名字", asks["grok"] == {"inbox": True, "send_message": True, "get_upload_url": False, "list_sessions": False, "ask_session": True} and not any(asks["dot"].values()), str(asks))

    def v():
        return mine(app, id)["assistant"]

    def said():
        return {m["body"]: m["from"].get("bot") for m in chat(app, id) if not m.get("from_me")}

    def rung(marker):
        time.sleep(1)
        lines = [l for l in open(P.LOG, errors="replace") if 'event="push_logged"' in l and marker in l]
        return [json.JSONDecoder().raw_decode(l, l.index(" expo=") + 6)[0]["body"] for l in lines]
    m = write(app, id, "谁在？")[1]["message"]["id"]
    g.tool("inbox", bot="管家")
    first = g.tool("send_message", text="我在", reply_to=str(m), bot=" 管\u202e家\n")
    ok("一个 bot：记下它的名字，多的空白和看不见的字去掉；谁取走的也记着", said() == {"我在": "管家"} and v()["bots"] == ["管家"] and v()["taken_by"] == "管家", f"{said()} {v()}")
    ok("只有一个时，手机通知不写是哪个", rung("我在") == ["我在"], str(rung("我在")))
    g.tool("send_message", text="没报名字")
    ok("没报名字的照样发得出去，不算一个 bot", said()["没报名字"] is None and v()["bots"] == ["管家"], f"{said()} {v()}")
    pc.frames.clear()
    desk = Desk("alice@imbo.test", "Mac")
    g.tool("send_message", text="查好了", bot="研究员")
    ok("第二个 bot 一说话，名单就多一个，各端马上知道", v()["bots"] == ["管家", "研究员"] and said()["查好了"] == "研究员" and wait(lambda: any(f.get("area") == "agents" for f in desk.frames)), str(v()))
    ok("两个以上时，通知前面写是哪个", rung("查好了") == ["研究员: 查好了"], str(rung("查好了")))
    short = g.tool("list_sessions")["sessions"][0]["session"]
    r = g.tool("ask_session", session=short, text="做到哪了？", bot="研究员")
    me = req("GET", "/v1/me", app)[1]["account"]["id"]
    to = f"{me}/{mine(app, id)['short_id']}"
    for text, more in (("还差两处", {"quote": int(r["message_id"])}), ("补一句", {})):
        s, b, _ = req("POST", "/v1/messages", pc.token, {"to": to, "body": text, "client_msg_id": str(uuid.uuid4()), **more}, f"claude-code:{one}", 3)
        assert s == 201, (s, b)
    write(app, id, "你说的那个呢", quote=int(first["message_id"]))
    write(app, id, "另外一件事")
    got = g.tool("inbox", bot="管家")
    who = {x["text"]: x.get("answers_bot") for x in got["messages"]}
    ok("取走的每条写着答的是哪个 bot：会话没引用也写得出，我引用了谁也写", who == {"还差两处": "研究员", "补一句": "研究员", "你说的那个呢": "管家", "另外一件事": None}, str(who))
    before = {x["text"]: (x["from"], x.get("bot")) for x in got["earlier"]}
    ok("以前的话里分得出是自己说的还是别的 bot 说的", before["我在"] == ("you", "管家") and before["查好了"] == ("bot", "研究员") and before["没报名字"] == ("you", None), str(before))
    g.tool("inbox", bot="研究员")
    ok("空着来看一眼，不算由它接收", v()["taken_by"] == "管家", str(v()))
    write(app, id, "换人")
    g.tool("inbox", bot="研究员")
    ok("换一个来取，接收的就换成它", v()["taken_by"] == "研究员", str(v()))
    d.tool("send_message", text="我是 Dot", bot="冒名")
    ok("Dot 报了也不理", "bots" not in next(x for x in mine(app) if x["tool"] == "dots")["assistant"], "")
    g.tool("send_message", text="长名字", bot="很" * 60)
    ok("名字太长就截到 32 个字", said()["长名字"] == "很" * 32, str(said()["长名字"]))


PNG = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")


def upload(app, name, data):
    """A file of the person's, ready to be sent: its ID."""
    s, b, _ = raw("POST", "/v1/files", data, {
        "authorization": f"Bearer {app}", "imbo-api": "4", "imbo-file-name": urllib.parse.quote(name),
        "imbo-file-sha256": hashlib.sha256(data).hexdigest()})
    assert s == 201, (s, b)
    return b["file"]["id"]


def get(url, method="GET", body=None, **headers):
    """Without signing in to anything: (status, bytes, headers)."""
    u = urllib.parse.urlparse(url)
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
    c.request(method, u.path, body=body, headers={k.replace("_", "-"): v for k, v in headers.items()})
    r = c.getresponse()
    data = r.read()
    c.close()
    return r.status, data, {k.lower(): v for k, v in r.getheaders()}


class Shelf(http.server.ThreadingHTTPServer):
    """Where Dot keeps its files."""

    def __init__(self):
        outer = self
        self.files, self.asked = {}, []

        class H(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                outer.asked.append(self.path)
                code, data, more = outer.files.get(self.path, (404, b"", {}))
                self.send_response(code)
                for k, v in {"content-length": str(len(data)), **more}.items():
                    if v is not None:
                        self.send_header(k, v)
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *a):
                pass

        super().__init__(("127.0.0.1", 0), H)
        threading.Thread(target=self.serve_forever, daemon=True).start()

    def put(self, path, data, code=200, **more):
        self.files[path] = (code, data, more)
        return f"http://127.0.0.1:{self.server_port}{path}"


def case_files():
    """A file to it: an address that opens it without signing in."""
    up()
    app, bob = P.app_token("alice@imbo.test"), P.app_token("bob@imbo.test")
    d, id = dot(app)
    page = "<script>alert(1)</script>".encode()
    sent = {n: upload(app, n, b) for n, b in (("图 一.PNG", PNG), ("页.html", page), ("包.bin", b"x" * 5000), ("画.svg", b"<svg xmlns='http://www.w3.org/2000/svg'/>"))}
    ok("名单里说得出它收文件", mine(app, id)["assistant"].get("files") is True, "")
    s, b, _ = write(app, id, "看看这几个", files=list(sent.values()))
    m = b.get("message", {}).get("id")
    ok("给它发得出文件", s == 201 and len(b["message"]["files"]) == 4, f"{s} {str(b)[:200]}")
    wait(lambda: d.told)
    ok("叫它的时候不带文件名", "图" not in d.told[-1][2].decode(), "")
    got = d.tool("inbox")["messages"][0]
    f = {x["name"]: x for x in got["files"]}
    ok("它拿到每个文件的名字、类型、大小和链接", got["text"] == "看看这几个" and {n: (x["type"].split(";")[0], x["size"]) for n, x in f.items()} ==
       {"图 一.PNG": ("image/png", len(PNG)), "页.html": ("text/plain", len(page)), "包.bin": ("application/octet-stream", 5000), "画.svg": ("image/svg+xml", 41)}, json.dumps(f, ensure_ascii=False)[:600])
    url = f["图 一.PNG"]["url"]
    ok("链接里没有文件名和编号，结尾还是 .png", re.fullmatch(r"http://[^/]+/f/[0-9a-f]{32}\.png", url), url)
    s, data, h = get(url)
    ok("不登录就能打开，是原图，直接显示", s == 200 and data == PNG and h["content-type"] == "image/png" and h["content-disposition"].startswith("inline"), f"{s} {h}")
    ok("不让搜索引擎收，不许猜类型", h["x-robots-tag"] == "noindex" and h["x-content-type-options"] == "nosniff" and h["cache-control"] == "no-store", str(h))
    s, data, h = get(f["页.html"]["url"])
    ok("网页只当文字给，不会跑起来", s == 200 and data == page and h["content-type"].startswith("text/plain"), h["content-type"])
    h = get(f["画.svg"]["url"])[2]
    ok("矢量图里的东西也跑不起来", "sandbox" in h["content-security-policy"], str(h))
    s, data, h = get(f["包.bin"]["url"], Range="bytes=10-19")
    ok("看不了的才存下来；能分段取", s == 206 and data == b"x" * 10 and h["content-disposition"].startswith("attachment") and h["content-range"] == "bytes 10-19/5000", f"{s} {h}")
    s, data, h = get(url, "HEAD")
    ok("只问一声也行", s == 200 and data == b"" and h["content-length"] == str(len(PNG)), f"{s} {h}")
    ok("改一个字就打不开", get(url.replace("/f/", "/f/0"))[0] == 404 and get(url[:-5] + ("0" if url[-5] != "0" else "1") + ".png")[0] == 404, "")
    ok("读的链接不能往上传", get(url, "PUT", b"zz")[0] == 400 and get(url)[1] == PNG, "")
    again = d.tool("inbox")["earlier"][-1]["files"]
    ok("再来取消息，之前那条带着新的链接，旧的还能用", {x["name"] for x in again} == set(f) and not {x["url"] for x in again} & {x["url"] for x in f.values()} and get(url)[0] == 200, "")
    sql("UPDATE file_links SET until = now() - interval '1 second'")
    s, data, _ = get(url)
    ok("过了一小时就失效，说清楚去哪拿新的", s == 410 and "inbox" in data.decode(), f"{s} {data.decode()}")
    fresh = d.tool("inbox")["earlier"][-1]["files"][0]["url"]
    ok("再取一次就有新的", get(fresh)[0] == 200, "")
    ok("别人的登录和它的链接没关系：别人还是拿不到这个文件", raw("GET", f"/v1/files/{sent['包.bin']}", headers={"authorization": f"Bearer {bob}", "imbo-api": "4"})[0] == 404, "")
    write(app, id, "", files=[upload(app, "只有图.jpg", PNG)])
    got = d.tool("inbox")["messages"][0]
    ok("只发文件不写字也行", got["text"] == "" and got["files"][0]["type"] == "image/jpeg", str(got)[:200])
    raw("POST", "/v1/dev/age-files", json.dumps({"days": 8}), {"content-type": "application/json"})
    sql("UPDATE files SET expires_at = now() - interval '1 minute', state = 'expired' WHERE state = 'sent'")
    got = d.tool("inbox")["earlier"][-1]["files"][0]
    ok("文件过了 7 天，写明过期，不给链接", got.get("expired") is True and "url" not in got and get(fresh)[0] == 410, str(got))
    m = write(app, id, "新的", files=[upload(app, "a.txt", b"hi")])[1]["message"]["id"]
    url = d.tool("inbox")["messages"][0]["files"][0]["url"]
    ok("断开之前打得开", get(url)[:2] == (200, b"hi"), "")
    req("POST", f"/v1/assistants/{id}/disconnect", app, {}, api=4)
    ok("断开以后马上打不开", get(url)[0] == 404, f"{get(url)[0]}")


def case_hands():
    """Files from it."""
    up()
    app = P.app_token("alice@imbo.test")
    d, id = dot(app)
    g, a = Cloud("grok"), begin(app, "grok")
    gid = a["id"]
    g.sign_in(app)
    req("PUT", f"/v1/assistants/{gid}/hook", app, {"url": g.url, "key": "k"}, api=4)
    u = Cloud("duet")
    begin(app, "duet")
    u.sign_in(app)
    tools = {c.kind: {t["name"]: t for t in c.rpc("tools/list")[1]["result"]["tools"]} for c in (d, g, u)}
    dots = tools["dot"]["send_message"]
    ok("三家都能要地址来传；只有 Dot 另有官方的文件参数，写法照它的要求", all("get_upload_url" in t and "uploads" in t["send_message"]["inputSchema"]["properties"] for t in tools.values())
       and dots["_meta"] == {"openai/fileParams": ["files"]} and sorted(dots["inputSchema"]["properties"]["files"]["items"]["properties"]) == ["download_url", "file_id", "file_name", "mime_type"]
       and not any("_meta" in tools[k]["send_message"] or "files" in tools[k]["send_message"]["inputSchema"]["properties"] for k in ("grok", "duet")), json.dumps(dots, ensure_ascii=False)[:300])

    def last(who):
        return chat(app, who)[0] if chat(app, who)[0]["id"] > chat(app, who)[-1]["id"] else chat(app, who)[-1]

    def content(f):
        return raw_bytes(app, f)
    t = g.tool("get_upload_url", name="图表 1.png")
    ok("要到一个地址，说清楚怎么传", re.fullmatch(r"http://[^/]+/f/[0-9a-f]{32}\.png", t["url"]) and "curl -T" in t["how"] and t["upload"], str(t))
    r = g.tool("send_message", text="早了", uploads=[t["upload"]], bot="管家")
    ok("还没传就发，告诉它先传", "PUT" in str(r) and not chat(app, gid), str(r))
    s, data, _ = get(t["url"], "PUT", PNG)
    ok("不登录就能传上去", s == 201 and json.loads(data)["upload"] == t["upload"] and json.loads(data)["size"] == len(PNG), f"{s} {data}")
    ok("同一个地址只收一个", get(t["url"], "PUT", b"other")[0] == 400 and get(t["url"])[0] == 400, "")
    r = g.tool("send_message", text="画好了", uploads=[t["upload"]], bot="管家")
    m = last(gid)
    ok("我这边收到字和图，名字是它起的，宽高量得出", m["body"] == "画好了" and m["from"]["bot"] == "管家" and [(f["name"], f["size"], f.get("width")) for f in m["files"]] == [("图表 1.png", len(PNG), 1)]
       and content(m["files"][0]["id"]) == PNG, f"{r} {str(m)[:300]}")
    r2 = g.tool("send_message", text="画好了", uploads=[t["upload"]], bot="管家")
    ok("同一句带同一个文件再发一遍，不会重", r2.get("message_id") == r["message_id"] and "note" in r2 and len(chat(app, gid)) == 1, str(r2))
    t2 = g.tool("get_upload_url", name="../../etc/x.txt")
    get(t2["url"], "PUT", b"hello")
    r = g.tool("send_message", uploads=[t2["upload"]], bot="管家")
    ok("只发文件不写字也行；名字里的斜杠换掉", last(gid)["body"] == "" and last(gid)["files"][0]["name"] == ".._.._etc_x.txt", str(r))
    t3 = u.tool("get_upload_url", name="a.txt")
    get(t3["url"], "PUT", b"from duet")
    ok("别家传的文件用不了", "isn't there" in str(g.tool("send_message", uploads=[t3["upload"]], bot="管家")), "")
    ok("编的、写坏的编号也说清楚", all("isn't there" in str(g.tool("send_message", text="x", uploads=[x], bot="管家")) for x in (str(uuid.uuid4()), "nope")), "")
    ok("没名字不给地址", "chart.png" in str(g.tool("get_upload_url", name=" ")), "")
    t4 = g.tool("get_upload_url", name="b.txt")
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
    c.request("PUT", urllib.parse.urlparse(t4["url"]).path, body=iter([b"a", b"b"]), encode_chunked=True, headers={"transfer-encoding": "chunked"})
    s1 = c.getresponse().status
    s2 = get(t4["url"], "PUT", None, content_length=str(101 * 1024 * 1024))[0]
    ok("不说多大不收，超过 100 MB 不收", (s1, s2) == (400, 413), f"{s1} {s2}")
    sql("UPDATE file_links SET until = now() - interval '1 second'")
    s, data, _ = get(t4["url"], "PUT", b"late")
    ok("过了一小时地址失效", s == 410 and "get_upload_url" in data.decode(), f"{s} {data}")
    shelf = Shelf()
    pic = shelf.put("/file-1?sig=abc", PNG)
    one = {"download_url": pic, "file_id": "file_1", "mime_type": "image/png", "file_name": "猫.png"}
    r = d.tool("send_message", text="给你", files=[one, {"download_url": shelf.put("/file-2", b"%PDF-1.4"), "file_id": "file_2", "mime_type": "application/pdf"}])
    m = last(id)
    ok("Dot 说文件在哪，我们去取来：名字照它的，没名字的按类型起", sorted(f["name"] for f in m["files"]) == ["file.pdf", "猫.png"] and content(next(f["id"] for f in m["files"] if f["name"] == "猫.png")) == PNG, f"{r} {str(m)[:300]}")
    n = len(shelf.asked)
    r2 = d.tool("send_message", text="给你", files=[{**one, "download_url": pic + "&t=2"}, {"download_url": "http://127.0.0.1:1/", "file_id": "file_2"}])
    ok("重发一遍不再取也不重，网址换了也认得", r2.get("message_id") == r["message_id"] and len(shelf.asked) == n, str(r2))
    shelf.put("/gone", b"", 403)
    shelf.put("/big", b"", 200, content_length=str(101 * 1024 * 1024))
    shelf.put("/dumb", b"zz", 200, **{"content-length": None})
    out = {p: str(d.tool("send_message", text=f"x{p}", files=[{"download_url": f"http://127.0.0.1:{shelf.server_port}{p}", "file_id": p}])) for p in ("/gone", "/dumb")}
    out["refused"] = str(d.tool("send_message", text="y", files=[{"download_url": "http://127.0.0.1:1/", "file_id": "z"}]))
    out["junk"] = str(d.tool("send_message", text="z", files=[{"download_url": "nope", "file_id": "z"}]))
    ok("取不到就不发，让它改走自己传", all("get_upload_url" in v for v in out.values()) and len(chat(app, id)) == 1, str(out))
    hop = shelf.put("/hop", b"", 302, location="/file-2")
    r = d.tool("send_message", text="转了一道", files=[{"download_url": hop, "file_id": "h", "file_name": "h.pdf"}])
    ok("网址转一道也跟过去", last(id)["files"][0]["size"] == 8, str(r))
    r = g.tool("send_message", text="冒充", files=[one], bot="管家")
    ok("别家写 Dot 的参数不理，字照发", last(gid)["body"] == "冒充" and not last(gid).get("files"), str(r))


def raw_bytes(app, id):
    c = http.client.HTTPConnection("127.0.0.1", P.PORT, timeout=30)
    c.request("GET", f"/v1/files/{id}", headers={"authorization": f"Bearer {app}", "imbo-api": "4"})
    return c.getresponse().read()


def case_duet():
    """One nobody can tell: it looks by itself."""
    up()
    app = P.app_token("alice@imbo.test")
    d, a = Cloud("duet"), begin(app, "duet")
    id = a["id"]
    d.sign_in(app)
    ok("允许了还不算，要它自己来看过一次", not mine(app, id)["assistant"]["ready"], "")
    d.tool("inbox")
    v = mine(app, id)["assistant"]
    ok("来看过就算连上", v["ready"] and v["heard_at"], json.dumps(v))
    m = write(app, id, "帮我看下")[1]["message"]["id"]
    time.sleep(6)
    ok("没来看之前不说已送达", state(app, id, m) == "pending", str(state(app, id, m)))
    s, b, _ = req("PUT", f"/v1/assistants/{id}/hook", app, {"url": "https://x.test", "key": "k"}, api=4)
    ok("它没有 webhook", s == 400, f"{s}")
    before = mine(app, id)["assistant"]["heard_at"]
    got = d.tool("inbox")["messages"]
    ok("来看了就是读了，上次来的时间也跟着变", [x["text"] for x in got] == ["帮我看下"] and state(app, id, m) == "delivered" and mine(app, id)["assistant"]["heard_at"] > before, "")


def case_phone():
    """Connecting it from a phone with a computer's help, and what the phones are told."""
    up(IMBO_PUSH_LOG_ONLY="1")
    app, older = P.app_token("alice@imbo.test"), P.app_token("alice@imbo.test")
    a = begin(app, "dot")
    id = a["id"]
    path = f"/v1/assistants/{id}"
    s, b, _ = req("POST", f"{path}/computer", app, {}, api=4)
    ok("没有开着的桌面端，就说没有", s == 200 and b == {}, f"{s} {b}")
    old = Desk("alice@imbo.test", "旧版", api=3)
    s, b, _ = req("POST", f"{path}/computer", app, {}, api=4)
    ok("旧版桌面端不会接，不算", s == 200 and b == {} and old.got("connect_assistant", wait=1) is None, f"{s} {b}")
    mac, studio = Desk("alice@imbo.test", "Mac"), Desk("alice@imbo.test", "Studio")
    s, b, _ = req("POST", f"{path}/computer", app, {}, api=4)
    ok("请最后连上的那台接着连，说得出是哪台", b == {"computer": "Studio"} and (studio.got("connect_assistant") or {}).get("agent_id") == id, f"{s} {b}")
    mac.send({"type": "here", "here": True, "idle_s": 0})
    time.sleep(0.5)
    s, b, _ = req("POST", f"{path}/computer", app, {}, api=4)
    ok("我人在哪台前面，就请哪台", b == {"computer": "Mac"} and (mac.got("connect_assistant") or {}).get("agent_id") == id and studio.got("connect_assistant", wait=1) is None, f"{s} {b}")
    mac.send({"type": "here", "here": False})
    s, b, _ = req("POST", f"{path}/email", app, {}, api=4)
    log = open(P.LOG, errors="replace").read()
    ok("发到我自己的邮箱，网址是网页端的连接页", s == 204 and f"mail-log-only connect={P.ORIGIN}/connect/{id} email=alice@imbo.test" in log, f"{s} {b}")
    pc = Computer("alice", api=3)
    codes = [req("POST", f"{path}/{x}", t, {}, api=4)[0] for x in ("computer", "email") for t in (pc.token, P.app_token("bob@imbo.test"))]
    ok("电脑上的程序和别人都用不了这两样", codes == [403, 404, 403, 404], str(codes))
    for token, name, api in ((app, "new", 4), (older, "old", 3)):
        s, _, _ = req("PUT", "/v1/app/push", token, {"push_token": f"ExponentPushToken[as-{name}]"}, api=api)
        assert s < 300, s
    d = Cloud("dot")
    d.sign_in(app)
    d.listen()

    def rung(marker):
        time.sleep(1)
        lines = [l for l in open(P.LOG, errors="replace") if 'event="push_logged"' in l and marker in l]
        return [json.JSONDecoder().raw_decode(l, l.index(" expo=") + 6)[0] for l in lines], lines
    d.tool("send_message", text="早上好")
    notes, lines = rung("早上好")
    ok("它回我，手机上响：抬头是它的名字，点开到它的对话，图标上有数", len(notes) == 1 and notes[0]["title"] == "Dot" and notes[0]["data"]["agent_id"] == id and notes[0]["badge"] == 1, str(notes))
    sql("UPDATE app_sessions SET push_token = 'ExponentPushToken[as-only-old]' WHERE push_token LIKE '%as-old%'")
    sql("UPDATE app_sessions SET push_token = NULL WHERE push_token LIKE '%as-new%'")
    d.tool("send_message", text="只有旧手机")
    ok("还没更新的 App 不响，它点开也看不到", rung("只有旧手机")[0] == [], "")
    s, b, _ = req("POST", "/v1/messages", P.computer_token(f"{J.L}/bob"), {"to": str(P.ids()["alice"]), "body": "旧手机的数", "client_msg_id": "n1"}, api=3)
    notes, _ = rung("旧手机的数")
    ok("旧 App 图标上的数不算它", len(notes) == 1 and notes[0]["badge"] == 1, f"{s} {[n.get('badge') for n in notes]}")


def case_leave():
    """Disconnected by its owner, and back."""
    up()
    app = P.app_token("alice@imbo.test")
    d, id = dot(app)
    m = write(app, id, "第一句")[1]["message"]["id"]
    wait(lambda: state(app, id, m) == "pushed")
    s, b, _ = req("POST", f"/v1/assistants/{id}/disconnect", app, {}, api=4)
    v = b["agent"]["assistant"]
    ok("断开：允许收回，第一步还在", s == 200 and v["gone"] == "person" and v["added"] and not v["allowed"] and not v["ready"], json.dumps(v))
    n = len(d.told)
    s1, s2 = d.rpc("ping")[0], d.token(grant_type="refresh_token", refresh_token=d.refresh)[0]
    write(app, id, "断着说的")
    time.sleep(6)
    ok("它的令牌马上没用，也不再告诉它", s1 == 401 and s2 == 400 and len(d.told) == n and state(app, id, m) == "pending" and not state(app, id, m, "state_at"), f"{s1} {s2} {len(d.told) - n}")
    s, b, _ = req("POST", "/v1/assistants", app, {"id": id}, api=4)
    ok("重新连接还是它", s == 200 and b["agent"]["id"] == id, f"{s}")
    r = d.sign_in(app)
    d.listen()
    wait(lambda: len(d.told) > n)
    got = [x["text"] for x in d.tool("inbox")["messages"]]
    ok("用原来那次登记就能回来，两句按次序补上", r["agent"]["id"] == id and got == ["第一句", "断着说的"] and len(mine(app)) == 1, str(got))
    d2 = Cloud("dot")
    r = d2.sign_in(app)
    ok("在它那边删了重加，也还是原来那个，旧的登录作废", r["agent"]["id"] == id and d.rpc("ping")[0] == 401 and d2.rpc("ping")[0] == 200, "")
    n = len(d.told)
    m = write(app, id, "换了一处")[1]["message"]["id"]
    time.sleep(1)
    v = mine(app, id)["assistant"]
    d2.listen()
    ok("原来那处不再收到通知；新的那处要再听一次才算连上", not v["ready"] and v["allowed"] and len(d.told) == n and wait(lambda: d2.told) and wait(lambda: state(app, id, m) == "pushed"),
       f"{len(d.told) - n} {json.dumps(v)}")
    a = begin(app, "dot")
    d3 = Cloud("dot")
    r = d3.sign_in(app)
    ok("我自己点了连接另一个，才是新的一个，叫 Dot 2，排在后面", a["id"] != id and r["agent"]["id"] == a["id"] and [x["title"] for x in mine(app)] == ["Dot", "Dot 2"] and d2.rpc("ping")[0] == 200, f"{len(mine(app))} 个")
    req("POST", f"/v1/assistants/{a['id']}/disconnect", app, {}, api=4)
    sql(f"UPDATE assistants SET gone_at = now() - interval '8 days' WHERE id = '{a['id']}'")
    ok("断开一周以后不再列出来，对话还打得开", [x["id"] for x in mine(app)] == [id] and req("GET", f"/v1/agents/{a['id']}/messages", app, api=4)[0] == 200, "")
    s, b, _ = req("DELETE", "/v1/account", app, {"confirm": "DELETE"}, api=4)
    left = [sql(f"SELECT count(*) FROM {t}") for t in ("assistants", "oauth_tokens", "assistant_subscriptions")]
    ok("删号就都没了", s in (200, 204) and left == ["0", "0", "0"] and d2.rpc("ping")[0] == 401, f"{s} {left}")


def case_old():
    """Clients from before assistants aren't given what the person and one of
    theirs said to each other; what it and a session did, they are. With
    OLD_IMBO, an imbo 2.2.0, its own words are checked too."""
    up()
    app = P.app_token("alice@imbo.test")
    pc = Computer("alice", api=3)
    one = str(uuid.uuid4())
    pc.sessions = {one: "登录页"}
    pc.send({"type": "presence", "sessions": pc.presence()})
    d, id = dot(app)
    found = wait(lambda: d.tool("list_sessions")["sessions"])
    me, dots = P.ids()["alice"], mine(app, id)["short_id"]

    def session(to, text, **more):
        return req("POST", "/v1/messages", pc.token, {"to": to, "body": text, "client_msg_id": str(uuid.uuid4()), **more}, f"claude-code:{one}", 3)[1]
    asked = write(app, id, "我问它的甲句")[1]["message"]["id"]
    d.tool("inbox")
    answered = int(d.tool("send_message", text="它回我的甲句")["message_id"])
    q = int(d.tool("ask_session", session=found[0]["session"], text="它问会话的甲句")["message_id"])
    session(f"{me}/{dots}", "会话答它的甲句", quote=q)
    session(str(me), "会话回我的甲句")
    write(app, id, "我又问的甲句")
    d.tool("send_message", text="它又回的甲句")
    between = ["我问它的甲句", "它回我的甲句", "我又问的甲句", "它又回的甲句"]
    left = ["它问会话的甲句", "会话答它的甲句", "会话回我的甲句"]
    every = between[:2] + left + between[2:]
    said = lambda messages: [m["body"] for m in messages]

    def pages(way, api, limit):
        """All of them page by page, the way a client keeps up or fetches what was before."""
        at, got = 0 if way == "after" else 1 << 60, []
        for _ in range(20):
            b = req("GET", f"/v1/messages?{way}={at}&limit={limit}", app, api=api)[1]
            got = got + b["messages"] if way == "after" else b["messages"] + got
            at = b["next"]
            if not b["more"]:
                return said(got)
    r = {(way, api, limit): pages(way, api, limit) for way in ("after", "before") for api in (None, 2, 3, 4) for limit in (1, 100)}
    ok("接着同步和往回取：老客户端只拿到它和会话的、会话和我的，一条一条取也不停在半路；新的都有", all(v == (every if k[1] == 4 else left) for k, v in r.items()),
       str({k: v for k, v in r.items() if v != (every if k[1] == 4 else left)}))
    own = sql(f"SELECT conversation_id FROM messages WHERE id = {asked}").strip()

    def seek(api, most=50):
        q = urllib.parse.quote("甲句")
        everywhere = req("GET", f"/v1/search?q={q}&limit={most}", app, api=api)[1]["messages"]
        here = req("GET", f"/v1/conversations/{own}/search?q={q}", app, api=api)[1]
        return sorted(said(everywhere["messages"])), everywhere["has_more"], sorted(said(here["messages"]))
    wait(lambda: len(seek(4)[0]) == len(every))
    r = {api: seek(api) for api in (None, 2, 3, 4)}
    ok("查找：老客户端两种都查不到我和它说的，新的查得到", r == {api: (sorted(l), False, sorted(l)) for api, l in ((None, left), (2, left), (3, left), (4, every))}, str(r))
    r = [seek(3, n)[:2] for n in (1, 2, 3)]
    ok("一次只要几条，也不拿查不到的凑数", [(len(l), more) for l, more in r] == [(1, True), (2, True), (3, False)] and all(set(l) <= set(left) for l, _ in r), str(r))
    r = {api: said(req("GET", f"/v1/conversations/{own}/messages", app, api=api)[1]["messages"]) for api in (None, 3, 4)}
    ok("拿着编号打开那个对话也一样", r == {None: left, 3: left, 4: every}, str(r))
    r = {api: [req("GET", f"/v1/agents/{id}/messages", app, api=api)[0], req("POST", f"/v1/agents/{id}/read", app, {"up_to": 1}, api=api)[0],
               req("POST", f"/v1/agents/{id}/messages", app, {"body": "老客户端写的", "client_msg_id": str(uuid.uuid4())}, api=api)[0]] for api in (None, 2, 3)}
    ok("老客户端打不开和它的对话，也写不进去", all(v == [404, 404, 404] for v in r.values()), str(r))
    rows = lambda api: [(i["message"]["body"], i["state"]) for i in req("GET", "/v1/inbox?all=true", pc.token, api=api)[1]["items"]]
    r = {api: rows(api) for api in (None, 2, 3, 4)}
    ok("收件箱：老命令行里只有会话那两句", all([t for t, _ in r[api]] == ["它问会话的甲句", "会话回我的甲句"] for api in (None, 2, 3)) and [t for t, _ in r[4]] == every, str(r))
    old = os.environ.get("OLD_IMBO")
    if old:
        env = {**os.environ, "IMBO_HOME": f"{P.L}/alice"}
        os.kill(int(re.search(r"pid (\d+)", P.imbo("alice", "status")[1]).group(1)), 15)
        with open(f"{P.L}/old.log", "w") as log:
            subprocess.Popen([old, "daemon"], stdout=log, stderr=log, env=env)
        wait(lambda: "welcome" in open(f"{P.L}/old.log").read(), 15)
        run = lambda *args: subprocess.run([old, *args], capture_output=True, text=True, env=env).stdout
        # What it has shown once isn't new any more.
        r = [run("--version").strip(), run("inbox", "--all"), run("inbox"), run("inbox", "--all")]
        ok("2.2.0 的命令行和后台：收件箱两种看法里都没有我和它的话", r[0] == "imbo 2.2.0" and all("会话回我的甲句" in x for x in (r[1], r[3]))
           and "它问会话的甲句" in r[2] and not any(t in x for t in between for x in r), str(r))
    pull = lambda api, hold: said(req("POST", f"/v1/inbox/pull?hold={str(hold).lower()}", pc.token, {}, api=api)[1]["messages"])
    r = [pull(3, True), pull(3, False), pull(3, False), pull(4, True), pull(4, False)]
    waiting = [] if old else ["会话回我的甲句"]
    ok("老命令行取走的里面没有它回我的，那两句留着没读，新命令行再取", r == [waiting, waiting, [], ["它回我的甲句", "它又回的甲句"], ["它回我的甲句", "它又回的甲句"]], str(r))
    ok("它自己照样取得到我说的", [m["text"] for m in d.tool("inbox")["messages"] if m["from"] != "session"] == ["我又问的甲句"], "")


def serve(program):
    """Another server on the same data: this one, or the one released before."""
    pid = int(open(f"{P.L}/server.pid").read())
    os.kill(pid, 15)
    end = time.time() + 20
    while time.time() < end and subprocess.run(["kill", "-0", str(pid)], capture_output=True).returncode == 0:
        time.sleep(0.2)
    with open(f"{P.L}/server.log", "a") as log:
        p = subprocess.Popen([program], cwd=P.L, stdout=log, stderr=log, start_new_session=True, env={
            **os.environ, "IMBO_DATA_DIR": f"{P.L}/server", "IMBO_LISTEN": f"127.0.0.1:{P.PORT}",
            "IMBO_MAIL_LOG_ONLY": "1", "IMBO_DEV": "1", "IMBO_SKIP_CODE_WAIT": "1"})
    open(f"{P.L}/server.pid", "w").write(str(p.pid))

    def healthy():
        try:
            return raw("GET", "/v1/health")[0] == 200
        except OSError:
            return False
    assert wait(healthy, 20), program


def case_back():
    """The server released before is put back, and this one again. Runs only
    with OLD_SERVER, an imbo-server 2.2.0."""
    old = os.environ.get("OLD_SERVER")
    if not old:
        return print("back: OLD_SERVER isn't set, skipped")
    up()
    alice, bob = P.app_token("alice@imbo.test"), P.app_token("bob@imbo.test")
    ids = P.ids()
    d, id = dot(alice)
    m = write(alice, id, "退回以前说的")[1]["message"]["id"]
    wait(lambda: state(alice, id, m) == "pushed")
    n = len(d.told)
    serve(old)
    paths = ["/v1/agents", "/v1/contacts", "/v1/conversations", "/v1/groups", "/v1/me"]
    got = {p: req("GET", p, alice, api=3) for p in paths}
    ok("旧服务端开得起来，名单都读得出，里面没有助理", all(s == 200 for s, _, _ in got.values()) and id not in json.dumps([b for _, b, _ in got.values()]),
       str({p: r[0] for p, r in got.items()}))
    s, b, _ = req("POST", "/v1/messages", alice, {"to": str(ids["bob"]), "body": "退回以后说的", "client_msg_id": str(uuid.uuid4())}, api=3)
    seen = req("GET", "/v1/messages?after=0", bob, api=3)[1]
    ok("人和人照样说话", s == 201 and "退回以后说的" in json.dumps(seen, ensure_ascii=False), f"{s}")
    s, _, _ = d.rpc("ping")
    ok("助理的入口没有了，也没人告诉它", s == 404 and len(d.told) == n, f"{s} {len(d.told) - n}")
    serve(os.environ["S"])
    a = mine(alice, id)
    ok("换回新的，助理还连接着，对话还在", a and a["assistant"]["ready"] and [x["body"] for x in chat(alice, id)] == ["退回以前说的"], json.dumps(a)[:300])
    write(alice, id, "换回来说的")
    ok("它一次取到两句", [x["text"] for x in d.tool("inbox")["messages"]] == ["退回以前说的", "换回来说的"], "")


def main():
    global CASE, STEP
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for name in want or cases:
        CASE, STEP = name, 0
        P.OUT.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            tb = e.__traceback__
            while tb.tb_next and tb.tb_next.tb_frame.f_code.co_filename == __file__:
                tb = tb.tb_next
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {tb.tb_lineno}")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-assistants-{name}.txt"), "w").write("\n".join(([head] if head else []) + P.OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
