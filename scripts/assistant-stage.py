#!/usr/bin/env python3
"""Plays the clouds of Dot, Grok Bot and Duet beside a local server, for
looking at a client's screens. Nothing here talks to the real ones.

    export IMBO_TEST_HOME=/tmp/… IMBO_TEST_PORT=… WEB_ORIGIN=http://localhost:5190
    python3 scripts/assistant-stage.py up &        # a server, alice's computer with two sessions, and the three clouds
    python3 scripts/assistant-stage.py play &      # only the clouds, beside a server that is up already (see below)
    python3 scripts/assistant-stage.py down

Then, from another terminal with the same three variables. KIND is dot, grok or duet, and the person is alice@imbo.test:

    … connect dot              # all the steps at once
    … add dot                  # step 1, as if the address was added there: prints the page to allow it on
    … lost dot                 # allowed on that page, and then it never came: back to step 2
    … tell dot                 # step 3, as if the sentence was said there; for grok prints what to paste into Imbo
    … say dot "text"           # it says something by itself
    … ask dot "登录页" "text"   # it writes to a session, which answers two seconds later
    … as grok 管家              # from now on this is the bot of the account that comes, writes and asks
    … look duet                # it comes for its messages now, and answers them
    … mode dot reply           # what it does when told: reply (at first), read (comes, says nothing), away (doesn't come),
                               #   busy (500), gone (410: disconnected), key (401: disconnected)
    … leave dot                # it stops listening by itself: disconnected
    … later 4                  # as if all that was 4 minutes longer ago; reload the client
    … code alice@imbo.test     # the newest sign-in code sent there
    … api alice GET /v1/agents

Dot and Grok Bot come 3 seconds after they are told and answer 2 seconds later; asked about a session by its name
(「问问「登录页」做到哪了」) they say they will, ask it, and pass on what it says. Beside a server that was started
otherwise, that server needs IMBO_CALLBACK_PRIVATE=1 and IMBO_WEB_ORIGIN=$WEB_ORIGIN.
"""

import http.server
import importlib.util
import json
import os
import re
import secrets
import subprocess
import sys
import threading
import time
import urllib.parse
import urllib.request
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
if "L" not in os.environ:
    os.execvp("sh", ["sh", "-c", 'f=$0; set -- "$@"; . "$(dirname "$f")/local-env.sh"; exec python3 -u "$f" "$@"', os.path.abspath(__file__), *sys.argv[1:]])

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("assistant", os.path.join(HERE, "assistant-tests.py"))
T = importlib.util.module_from_spec(spec)
spec.loader.exec_module(T)
P, req, sql, wait = T.P, T.req, T.sql, T.wait
P.ORIGIN = os.environ.get("WEB_ORIGIN", "http://localhost:5190")
KEPT = f"{P.L}/assistants.json"
NAMES = {"dot": "Dot", "grok": "Grok Bot", "duet": "Duet"}
TODAY = "今天有三件：\n\n- 「退款对账」有 2 笔对不上，等你定怎么记\n- 「证书轮换」要在电脑上重新登录\n- 15:00 和周牧过灰度的数据"
CODES = {"busy": 500, "gone": 410, "key": 401}


def alice():
    return P.app_token("alice@imbo.test")


class Played(T.Cloud):
    """One of the three clouds: what it does by itself."""

    def __init__(self, kind, at):
        super().__init__(kind)
        self.mode, self.key, self.busy = "reply", "whk_" + secrets.token_hex(12), threading.Lock()
        self.back, self.url = f"{at}/back/{kind}", f"{at}/hook/{kind}"
        self.asked = None  # what I said that it asked a session about
        self.bot = None  # which Bot of the account this is, of Grok's

    def tool(self, name, **args):
        return super().tool(name, **args, **({"bot": self.bot} if self.bot and name != "list_sessions" else {}))

    def hook(self, headers, body):
        """What it answers when it is told: a status and a body."""
        v = json.loads(body)
        if v.get("type") == "verification":
            return 200, {"challenge": v["challenge"]}
        if self.kind == "grok" and headers.get("authorization") != f"Bearer {self.key}":
            return 401, {}
        if self.mode in CODES:
            return CODES[self.mode], {}
        if self.mode != "away":
            threading.Thread(target=self.look, args=(3,), daemon=True).start()
        return 200, {}

    def look(self, after=0):
        """Comes for its messages and answers each, naming it as the real ones do."""
        with self.busy:
            time.sleep(after)
            box = self.tool("inbox")
            print(f"{NAMES[self.kind]} took {len(box['messages'])}", flush=True)
            if self.mode == "read":
                return
            for m in box["messages"]:
                time.sleep(2)
                if m["from"] != "user":
                    self.tool("send_message", text=f"「{m['session_title']}」说：{m['text']}", **({"reply_to": self.asked} if self.asked else {}))
                    continue
                named = next((s for s in self.tool("list_sessions")["sessions"] if s["title"] in m["text"]), None)
                if named:
                    self.asked = m["message_id"]
                    self.tool("send_message", text="我去问一下。", reply_to=self.asked)
                    self.ask_about(named, m["text"])
                else:
                    self.tool("send_message", text=TODAY if "今天" in m["text"] else "好，记下了。", reply_to=m["message_id"])

    def ask_about(self, session, text):
        r = self.tool("ask_session", session=session["session"], text=text)
        if isinstance(r, str):
            return r
        threading.Thread(target=answer, args=(session["session"], int(r["message_id"])), daemon=True).start()
        return r


def answer(short, message):
    """The session asked says something back, as its tool would."""
    time.sleep(2)
    me = alice()
    agents = req("GET", "/v1/agents", me, api=4)[1]["agents"]
    s = next(a for a in agents if a["short_id"] == short or a["id"] == short)
    of = sql(f"SELECT from_agent_id FROM messages WHERE id = {message}").strip()
    to = next(a["short_id"] for a in agents if a["id"] == of)
    r = req("POST", "/v1/messages", P.computer_token(f"{P.L}/alice"), {
        "to": f"{P.ids()['alice']}/{to}", "body": "还差两处：找回密码那一页，和错误提示的英文。今晚能做完。",
        "client_msg_id": str(uuid.uuid4()), "quote": message}, f"{s['tool']}:{s['session_id']}", 3)
    print("session answered", r[0], flush=True)


class Stage(http.server.ThreadingHTTPServer):
    """The clouds' addresses, and where the commands below arrive."""

    def __init__(self):
        stage = self

        class H(http.server.BaseHTTPRequestHandler):
            def out(self, status, body, kind="application/json"):
                body = (json.dumps(body, ensure_ascii=False) if kind == "application/json" else body).encode()
                self.send_response(status)
                self.send_header("content-type", f"{kind}; charset=utf-8")
                self.send_header("content-length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                body = self.rfile.read(int(self.headers["content-length"]))
                where, _, kind = self.path[1:].partition("/")
                if where == "hook" and kind in stage.clouds:
                    return self.out(*stage.clouds[kind].hook({k.lower(): v for k, v in self.headers.items()}, body))
                if where == "do":
                    try:
                        return self.out(200, stage.do(*json.loads(body)))
                    except Exception as e:  # noqa: BLE001 - the words go to the terminal
                        return self.out(500, f"{type(e).__name__}: {e}")
                self.out(404, {})

            def do_GET(self):
                """Where the page to allow it on goes back to."""
                u = urllib.parse.urlparse(self.path)
                kind, q = u.path.rpartition("/")[2], dict(urllib.parse.parse_qsl(u.query))
                if kind not in stage.clouds:
                    return self.out(404, {})
                said = stage.came_back(stage.clouds[kind], q)
                self.out(200, f"<!doctype html><title>{NAMES[kind]}</title><h1>{said}</h1><p>This page stands in for {NAMES[kind]}'s own.</p>", "text/html")

            def log_message(self, *a):
                pass

        super().__init__(("127.0.0.1", 0), H)
        at = f"http://127.0.0.1:{self.server_port}"
        self.clouds = {k: Played(k, at) for k in T.TOOLS}
        json.dump({"at": at}, open(KEPT, "w"))
        print(f"playing at {at}", flush=True)

    def came_back(self, d, q):
        if "code" not in q:
            return f"Not connected: {q.get('error')}"
        s, b, _ = d.token(grant_type="authorization_code", code=q["code"], redirect_uri=d.back, code_verifier=d.verifier)
        if s != 200:
            return f"Not connected: {b}"
        d.take(b)
        return "Imbo is added"

    def do(self, what, *more):
        d = self.clouds.get(more[0]) if more else None
        return getattr(self, f"do_{what}")(*([d, *more[1:]] if d else more))

    def do_add(self, d):
        if not d.client:
            d.register()
        s, to = d.ask()
        return to if s in (302, 303, 307) else f"{s} {to}"

    def do_lost(self, d):
        me = alice()
        a = T.begin(me, d.kind)
        to = self.do_add(d)
        req("POST", f"/v1/assistants/grants/{to.rsplit('/', 1)[1]}/allow", me, {}, api=4)
        sql(f"UPDATE assistants SET allowed_at = now() - interval '6 minutes' WHERE id = '{a['id']}'")
        return a["id"] if wait(lambda: T.mine(me, a["id"])["assistant"].get("lost"), 10) else "still allowed"

    def do_tell(self, d):
        if d.kind == "grok":
            return {"Webhook URL": d.url, "Webhook key": d.key}
        if d.kind == "dot":
            return d.listen()
        d.look()
        return "looked"

    def do_connect(self, d):
        me = alice()
        a = T.begin(me, d.kind)
        d.sign_in(me)
        if d.kind == "grok":
            s, b, _ = req("PUT", f"/v1/assistants/{a['id']}/hook", me, {"url": d.url, "key": d.key}, api=4)
            return b if s != 200 else a["id"]
        r = self.do_tell(d)
        return r if isinstance(r, dict) and "error" in r else a["id"]

    def do_say(self, d, text):
        return d.tool("send_message", text=text)

    def do_ask(self, d, title, text):
        s = next((s for s in d.tool("list_sessions")["sessions"] if s["title"] == title), None)
        return d.ask_about(s, text) if s else f"it sees no session called {title}"

    def do_as(self, d, bot):
        d.bot = bot
        return bot

    def do_look(self, d):
        d.look()
        return "looked"

    def do_mode(self, d, mode):
        assert mode in ("reply", "read", "away", *CODES), mode
        d.mode = mode
        return mode

    def do_leave(self, d):
        return d.rpc("events/unsubscribe", {"name": "message.received", "arguments": {}, "delivery": {"mode": "webhook", "url": d.url}})[1]

    def do_later(self, minutes):
        by = f"interval '{float(minutes)} minutes'"
        sql(f"UPDATE messages SET created_at = created_at - {by} WHERE from_agent_id IN (SELECT id FROM assistants) OR id IN "
            "(SELECT message_id FROM deliveries WHERE agent_id IN (SELECT id FROM assistants))")
        sql(f"UPDATE deliveries SET pushed_at = pushed_at - {by}, delivered_at = delivered_at - {by} WHERE agent_id IN (SELECT id FROM assistants)")
        sql(f"UPDATE assistants SET heard_at = heard_at - {by}, woken_at = woken_at - {by}, ready_at = ready_at - {by}, gone_at = gone_at - {by}, asked_at = asked_at - {by}")
        return "done"


def up():
    T.up()
    for title in ("登录页", "退款对账"):
        P.imbo("alice", "dev", "fake-session", str(uuid.uuid4()), "--title", title)
    print(f"server at http://127.0.0.1:{P.PORT}, sign in as alice@imbo.test", flush=True)


def code(email):
    found = [m[1] for m in re.finditer(rf"mail-log-only code=(\d+) email={re.escape(email)}", open(P.LOG, errors="replace").read())]
    return found[-1] if found else "none sent"


def main():
    what, *more = sys.argv[1:] or sys.exit(__doc__)
    if what == "down":
        return subprocess.run(["sh", P.ENV, "down"], check=True)
    if what in ("up", "play"):
        if what == "up":
            up()
        return Stage().serve_forever()
    if what == "code":
        return print(code(*more))
    if what == "api":
        who, method, path, *body = more
        s, b, _ = req(method, path, P.app_token(f"{who}@imbo.test"), json.loads(body[0]) if body else None, api=4)
        return print(s, json.dumps(b, ensure_ascii=False, indent=1))
    ask = urllib.request.Request(json.load(open(KEPT))["at"] + "/do", json.dumps([what, *more]).encode(), method="POST")
    try:
        got = json.load(urllib.request.build_opener(urllib.request.ProxyHandler({})).open(ask))
    except urllib.error.HTTPError as e:
        sys.exit(json.load(e))
    print(got if isinstance(got, str) else json.dumps(got, ensure_ascii=False, indent=1))


if __name__ == "__main__":
    main()
