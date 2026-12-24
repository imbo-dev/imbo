#!/usr/bin/env python3
"""TC-ASK-013 (docs/TEST.md): real Claude Code windows ask before they run a
command or write a file, and the answer comes from the phone, the desktop App
or the terminal.

    . crates/scripts/local-env.sh
    python3 crates/scripts/claude-ask-tests.py <RUN-ID> [1 2 ... 13]

`claude` is the real program, in tmux windows, and its model answers from here:
it does what the words typed into the window say. No sign-in, no cost, about
four minutes. Steps 11 and 12 need 10 in the same run. On Linux it also needs
git, tmux and curl. Writes docs/test-runs/<run>-tc-ask-013.txt; exits 1 when
any step failed.
"""

import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), os.path.join(HERE, name + ".py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


C, A = load("claude-tests"), load("ask-tests")
P, L, until, screen, tmux = C.P, C.L, C.until, C.screen, C.tmux
A.HOME = f"{L}/bob"
W, R = C.WORK, os.path.realpath(L) + "/repo"
SAID_NO = "The user said no to this in Imbo"
CURL = "curl -s http://127.0.0.1:9/x; true"  # a command Claude Code always asks about
ONCE = "Run exactly this bash command once and nothing else, then stop: "
HELPER = "Use the Agent tool to start one general-purpose subagent. Its whole task: "


# ---- the model

def wanted(text):
    """The tool calls the words of a message ask for, in order."""
    bash = lambda c: ("Bash", {"command": c.strip(), "description": "Make the marker file"})
    if m := re.search(re.escape(HELPER) + "(.+)", text):
        return [("Agent", {"description": "Make the marker file", "prompt": m[1], "subagent_type": "general-purpose", "run_in_background": False})]
    out = [("EnterWorktree", {"name": m[1]}) for m in re.finditer(r"Call the EnterWorktree tool with name (\w+)", text)]
    out += [("Write", {"file_path": m[1], "content": "hello\n"}) for m in re.finditer(r"Write hello to the file (\S+)", text)]
    return out + [bash(m[1]) for m in re.finditer(re.escape(ONCE) + "(.+)", text)]


def model(msgs):
    asks, done = [], 0
    for m in msgs:
        if m["role"] == "assistant":
            done += sum(b.get("type") == "tool_use" for b in m["content"] if isinstance(m["content"], list))
        elif m["role"] == "user":
            asks += [w for t in C.texts(m) for w in wanted(t)]
    return asks[done] if done < len(asks) else "done"


# ---- the windows

def settings():
    C.settings(C.CONFIG)
    os.makedirs(R, exist_ok=True)
    if not os.path.isdir(f"{R}/.git"):
        open(f"{R}/a.txt", "w").write("hi\n")
        for a in (["init", "-q", "-b", "main"], ["add", "a.txt"], ["-c", "user.name=t", "-c", "user.email=t@imbo.test", "commit", "-qm", "init"]):
            subprocess.run(["git", "-C", R, *a], check=True)
    f = f"{C.CONFIG}/.claude.json"
    x = json.load(open(f))
    x["projects"][R] = x["projects"][W]
    json.dump(x, open(f, "w"))
    f = f"{C.CONFIG}/settings.json"
    x = json.load(open(f))
    x["permissions"]["defaultMode"] = "default"
    json.dump(x, open(f, "w"))


def opened(w, at):
    subprocess.run([*C.TMUX, "new-session", "-d", "-s", w, "-x", "150", "-y", "50", "-c", at, "claude", "--permission-mode", "default"], env=C.ENV, check=True)

    def ready():
        s = screen(w)
        if "Make auto mode your default" in s:
            tmux("send-keys", "-t", w, "Escape")
            return None
        return "? for shortcuts" in s
    if not until(ready, 60):
        raise RuntimeError(f"Claude Code didn't start in {w}:\n{screen(w)}")
    time.sleep(1.5)


def moved(w, to):
    """`/cd`, and its question about the folder answered with the second choice."""
    C.typed(w, f"/cd {to}")
    until(lambda: "Yes" in screen(w), 8)
    time.sleep(1)
    tmux("send-keys", "-t", w, "Down")
    time.sleep(0.6)
    tmux("send-keys", "-t", w, "Enter")
    time.sleep(3)


def results(w):
    """What the tools in the window's session answered."""
    pid = tmux("display-message", "-p", "-t", w, "#{pane_pid}").strip()
    try:
        s = json.load(open(f"{C.CONFIG}/sessions/{pid}.json"))["sessionId"]
    except (OSError, ValueError):
        return []
    return [t for k, t in C.record(s) if k == "gets"]


def asking(w):
    return "Do you want" in screen(w)


class Step:
    """One window in the folder `at` that is told `words`; `file` is what it makes."""

    def __init__(self, n, at, file):
        self.n, self.at, self.file, self.w = n, at, f"{at}/{file}", f"ask{n}"
        self.old = {a["id"] for a in A.asks(app)}
        shutil.rmtree(self.file, ignore_errors=True)

    def cards(self):
        return [a for a in A.asks(app) if a["id"] not in self.old]

    def card(self, wait=40):
        return until(lambda: next((a for a in self.cards() if A.is_open(a)), None), wait, 0.7)

    def closed(self, a):
        return until(lambda: next((x for x in self.cards() if x["id"] == a["id"] and not A.is_open(x)), None), 15, 0.7) or a

    def made(self, wait=15):
        return until(lambda: os.path.exists(self.file), wait)

    def check(self, what, good, detail):
        P.check("ASK-013", self.n, what, bool(good), detail)
        if not good:
            P.OUT.append(screen(self.w))
        C.shut(self.w)


def phone(x, allow=True):
    """The card comes, the phone answers it."""
    a = x.card()
    if not a:
        return {}, None
    s, _ = A.answer(app, a["id"], allow)
    return x.closed(a), s


def by_phone(n, at, file, words, what, card=None, before=lambda w: None, start=None, **more):
    x = Step(n, at, file)
    opened(x.w, start or at)
    before(x.w)
    C.typed(x.w, words)
    a, s = phone(x)
    made = x.made()
    good = s == 200 and A.how(a) == (True, "app", False) and made and (card is None or a["content"] == card)
    x.check(what, good, (s, a.get("content"), A.how(a), "made" if made else "not made"))


def hello(w):
    C.typed(w, "Say hi")
    until(lambda: "done" in screen(w), 30)
    time.sleep(2)


# ---- the steps

def step1():
    by_phone(1, W, "r-allow.txt", f"{ONCE}touch r-allow.txt && {CURL}", "allowed on the phone: it runs")


def step2():
    x = Step(2, W, "r-deny.txt")
    opened(x.w, W)
    C.typed(x.w, f"{ONCE}touch r-deny.txt && {CURL}")
    a, s = phone(x, False)
    got = until(lambda: next((t for t in results(x.w) if SAID_NO in t), ""), 15)
    x.check("refused on the phone: it doesn't run, the session is told why", s == 200 and A.how(a) == (False, "app", False) and got and not os.path.exists(x.file), (s, A.how(a), got))


def step3():
    x = Step(3, W, "r-none.txt")
    opened(x.w, W)
    C.typed(x.w, f"{ONCE}touch r-none.txt && {CURL}")
    a = x.card()
    time.sleep(35)
    still = asking(x.w) and A.is_open(next(y for y in x.cards() if y["id"] == a["id"]))
    tmux("send-keys", "-t", x.w, "Enter")
    a = x.closed(a)
    x.check("nobody answers for 35 s: the terminal still asks, Return there runs it", still and A.how(a) == (True, "terminal", False) and x.made(), (still, A.how(a)))


def step4():
    x = Step(4, W, "r-esc.txt")
    opened(x.w, W)
    C.typed(x.w, f"{ONCE}touch r-esc.txt && {CURL}")
    a = x.card()
    until(lambda: asking(x.w), 10)
    time.sleep(2)
    tmux("send-keys", "-t", x.w, "Escape")
    a = x.closed(a)
    x.check("Escape in the terminal: it doesn't run", A.how(a) == (False, "terminal", False) and not x.made(3), A.how(a))


def step5():
    by_phone(5, W, "r-write.txt", f"Write hello to the file {W}/r-write.txt", "a file: the card has its name and one line more", {"files": [{"path": "r-write.txt", "added": 1, "removed": 0}]})


def step6():
    by_phone(6, f"{R}/.claude/worktrees/t2", "r-wt.txt", f"Call the EnterWorktree tool with name t2 first. {ONCE}touch r-wt.txt && {CURL}", "in a worktree it went into: a card, then it runs", start=R)


def step7():
    by_phone(7, R, "r-cdto.txt", f"{ONCE}touch r-cdto.txt && {CURL}", "moved with /cd right after it opened: a card, then it runs", before=lambda w: moved(w, R), start=W)


def step8():
    by_phone(8, W, "r-helper.txt", f"{HELPER}{ONCE}touch {W}/r-helper.txt && {CURL}", "a helper asks, nobody at the computer: a card, then it runs")


def step9():
    C.daemon("bob", IMBO_FAULT_INJECT="someone-here")
    x = Step(9, W, "r-helperhere.txt")
    opened(x.w, W)
    C.typed(x.w, f"{HELPER}{ONCE}touch {W}/r-helperhere.txt && {CURL}")
    asked = until(lambda: asking(x.w), 40)
    time.sleep(4)
    none = not x.cards()
    tmux("send-keys", "-t", x.w, "Enter")
    made = x.made()
    x.check("a helper asks, someone at the computer: the terminal asks, no card", asked and none and made, (asked, none, "made" if made else "not made"))
    C.daemon("bob", IMBO_FAULT_INJECT="nobody-here")


def step10():
    x = Step(10, R, "r-free2.txt")
    opened(x.w, R)
    C.typed(x.w, f"{ONCE}touch r-free1.txt && {CURL}")
    a = x.card()
    r, _ = A.answer(A.mine(), a["id"], True, always=True)
    a = x.closed(a)
    until(lambda: "done" in screen(x.w), 20)
    C.typed(x.w, f"{ONCE}touch r-free2.txt && {CURL}")
    made = x.made(30)
    x.check("on the desktop, don't ask here any more: the next one just runs", r == 200 and A.how(a) == (True, "desktop", False) and made and len(x.cards()) == 1, (r, A.how(a), len(x.cards())))


def step11():
    by_phone(11, W, "r-into.txt", f"{ONCE}touch {W}/r-into.txt && {CURL}", "begun in work, moved into that folder: still a card", before=lambda w: (hello(w), moved(w, R)))


def step12():
    by_phone(12, W, "r-out.txt", f"{ONCE}touch {W}/r-out.txt && {CURL}", "begun in that folder, moved out of it: still a card", before=lambda w: (hello(w), moved(w, W)), start=R)


def step13():
    P.check("ASK-013", 13, "the `claude` in use is the one there was", program() == BEFORE, BEFORE)


def program():
    f = os.path.realpath(shutil.which("claude", path=C.ENV["PATH"]))
    return f, os.stat(f).st_size, os.stat(f).st_mtime


def main():
    global app, BEFORE
    P.up("alice:bob", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_PUSH_LOG_ONLY="1")
    C.answer = model
    C.sign_in()
    settings()
    BEFORE = program()
    C.daemon("bob", IMBO_FAULT_INJECT="nobody-here")
    app = P.app_token("bob@imbo.test")
    for n in sys.argv[2:] or range(1, 14):
        try:
            globals()[f"step{n}"]()
        except Exception as e:
            P.check("ASK-013", n, "the step ran to its end", False, f"{type(e).__name__}: {e}")
            P.OUT.append(screen(f"ask{n}"))
            C.shut(f"ask{n}")
    d = os.path.join(HERE, "../../docs/test-runs")
    os.makedirs(d, exist_ok=True)
    with open(f"{d}/{sys.argv[1]}-tc-ask-013.txt", "w") as f:
        f.write("\n".join(P.OUT) + "\n")


if __name__ == "__main__":
    try:
        main()
    finally:
        C.put_away()
    print("failed steps:", P.FAILS)
    sys.exit(1 if P.FAILS else 0)
