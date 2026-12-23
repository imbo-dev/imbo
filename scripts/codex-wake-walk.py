#!/usr/bin/env python3
"""Waking a Codex session from the phone with Codex's real model: does it
answer the phone, a minute after Codex has unloaded it, still knowing what was
said before (TC-WAKE-007)?

    . crates/scripts/local-env.sh
    python3 crates/scripts/codex-wake-walk.py [--fake]

CODEX_AUTH is the sign-in file to link (~/.codex/auth.json unless set) and
CODEX_MODEL the model (Codex's own default unless set). About four turns and
five minutes. --fake plays the model here, signed out, to check the steps in
a minute. Prints nine lines and what the phone shows; exits 1 when any failed.
"""
import hashlib, importlib.util, json, os, re, subprocess, sys, time

FAKE = "--fake" in sys.argv
spec = importlib.util.spec_from_file_location("cw", os.path.join(os.path.dirname(os.path.abspath(__file__)), "codex-wake-tests.py"))
W = importlib.util.module_from_spec(spec); spec.loader.exec_module(W)
C, P, L, WORK, CODEX = W.C, W.P, W.L, W.WORK, W.C.CODEX
AUTH = os.path.realpath(os.path.expanduser(os.environ.get("CODEX_AUTH") or "~/.codex/auth.json"))
MODEL = os.environ.get("CODEX_MODEL")
ROWS = []
C.UNLOAD = 8 if FAKE else 60


def ok(what, good, detail=""):
    ROWS.append(bool(good)); print("过  " if good else "不过", f"{len(ROWS)}. {what}", f"｜{detail}" if detail != "" else "", flush=True)


def fake(items):
    """The model played here: answers its owner with Imbo's send tool, and nobody else."""
    if items[-1].get("type") == "function_call_output":
        return None, "ok"
    said = [C.text(m) for m in items if m.get("type") == "message" and m.get("role") == "user"]
    to = re.search(r"account ID (\d+)", said[-1])
    if "from your own user" not in said[-1]:
        return None, "ok"
    word = re.search(r"PLUM-\d+", " ".join(said))
    return {"tool": "send", "to": to[1], "body": word[0] if "?" in said[-1] else "OK"}, None


if FAKE:
    C.reply = fake


def real_config():
    """Without the fake model, writing only in the work folder, the sign-in linked."""
    p = f"{CODEX}/config.toml"; s = open(p).read()
    s = re.sub(r'(?m)^(thread_unload_delay_secs|model|model_provider) = .*\n', "", s)
    s = re.sub(r"\[model_providers\.fake\]\n(?:[^\[].*\n)*", "", s)
    open(p, "w").write((f'model = "{MODEL}"\n' if MODEL else "") + 'sandbox_mode = "workspace-write"\n' + s)
    os.symlink(AUTH, f"{CODEX}/auth.json")
    # The server read the other settings as it started.
    env = {**os.environ, "CODEX_HOME": CODEX}
    subprocess.run(["codex", "app-server", "daemon", "stop"], capture_output=True, env=env, timeout=30)
    subprocess.run(["codex", "app-server", "daemon", "start"], capture_output=True, env=env, timeout=30)


def shown(s):
    """The session's page on the phone, oldest first: (who, text)."""
    ms = s.phone.get(f"/v1/agents/{s.agent}/messages")["messages"]
    who = lambda m: "我" if m.get("from_me") else "会话" if (m["from"].get("agent") or {}).get("id") == s.agent else "联系人"
    return [(who(m), m["body"]) for m in sorted(ms, key=lambda m: m["id"])]


def answer(s, n):
    """The session's `n`th answer on the phone, and how long it took; None if there is none."""
    said = lambda: [t for who, t in shown(s) if who == "会话"]
    secs = W.until(lambda: len(said()) >= n, 180)
    return None if secs is None else (said()[n - 1], secs)


def main():
    if not FAKE and not os.path.exists(AUTH):
        sys.exit(f"没有登录文件 {AUTH}")
    was = None if FAKE else hashlib.sha256(open(AUTH, "rb").read()).hexdigest()
    s = None
    try:
        alice, phone = W.begin()
        if not FAKE:
            real_config()
        s = phone.open("Remember this word: PLUM-42. Reply to me with OK and do nothing else.")
        ok("手机开了一个 Codex 会话，它在手机上回话", (a := answer(s, 1)), a)
        t = C.asleep(s.id, 240)
        gone = W.until(lambda: not s.view()["online"], 12)
        ok("没人打开，过一分钟离线，手机上显示能叫醒", gone is not None and s.view()["wakeable"], f"{t} 秒后卸掉")
        alice.send(s.id, "FYI the build is green, no reply needed.")
        time.sleep(20)
        ok("联系人发来的不叫醒它", not s.view()["online"] and W.wakes() == 0, f"叫醒 {W.wakes()} 次")

        s.send("Which word did I ask you to remember? Reply to me with the word only.")
        ok("手机上再发一条，会话上线", (t := s.online()) is not None, f"{t} 秒 {(s.view().get('wake') or {}).get('detail') or ''}")
        a = answer(s, 2)
        ok("它记得之前的话，在手机上答对", a and "PLUM-42" in a[0], a)
        ok("联系人那条和这条都送到，各一次", W.heard("the build is green") == 1 and W.heard("Which word did I") == 1, f"{W.heard('the build is green')} 次、{W.heard('Which word did I')} 次")
        t = C.asleep(s.id, 240)
        ok("又闲满一分钟，照旧离线", W.until(lambda: not s.view()["online"], 12) is not None, f"{t} 秒后卸掉")

        W.switch(False)
        ok("关掉「允许从别处打开会话」，手机上显示叫不醒", W.until(lambda: not s.view()["wakeable"], 10) is not None)
        s.send("Reply to me with the word DONE.")
        time.sleep(15)
        ok("这时发的留着，会话没被打开", not s.view()["online"] and W.wakes() == 1 and not W.heard("the word DONE"), f"叫醒过 {W.wakes()} 次")
    finally:
        for who, body in shown(s) if s else []:
            print(f"  {who}：{body[:200]}".replace("\n", " "))
        if s and not all(ROWS):
            log = P.ANSI.sub("", open(f"{L}/bob/daemon.log").read()).splitlines()
            print("\n电脑的日志：", *[l for l in log if s.id in l][-20:], sep="\n  ")
        print(f"\n{sum(ROWS)}/{len(ROWS)} 过")
        if was:
            now = hashlib.sha256(open(AUTH, "rb").read()).hexdigest()
            print("登录：", "这次续过，新令牌已写回原文件" if now != was else "没有续过，原文件没变", "；链接还在" if os.path.islink(f"{CODEX}/auth.json") else "；链接没了")
        subprocess.run(["codex", "app-server", "daemon", "stop"], capture_output=True, env={**os.environ, "CODEX_HOME": CODEX}, timeout=30)
        subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(not ROWS or not all(ROWS))


main()
