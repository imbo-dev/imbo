#!/usr/bin/env python3
"""Disconnecting a tool that has several config directories, with the real
Claude Code and the real Codex against the local server: every directory goes
back to what it was, links stay links, and Imbo doesn't come back in any.

    . crates/scripts/local-env.sh
    python3 crates/scripts/undo-tests.py <RUN-ID> [claude codex]

`claude` and `codex` are the first on PATH; the windows are in a tmux server
of their own. Nothing is said in them, so no model answers and none is signed
in. The directories are laid out as on computers in use: some link folders or
files of ~/.claude or ~/.codex, some are a link themselves.

Each case writes its lines to docs/test-runs/<run>-undo-<case>.txt; exits 1
when any step failed. About a minute in all.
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
spec = importlib.util.spec_from_file_location("parity", os.path.join(HERE, "parity-tests.py"))
P = importlib.util.module_from_spec(spec)
spec.loader.exec_module(P)
L, OUT = P.L, P.OUT
H, WORK = f"{L}/h", f"{os.path.realpath(L)}/work"
STATE = f"{L}/bob/state"
TMUX = ["tmux", "-L", f"imbo-undo-{P.PORT}"]
KEEP = {k: v for k, v in os.environ.items() if k not in ("AI_AGENT", "AGENT", "CODEX_HOME", "ZDOTDIR") and not k.startswith(("CLAUDE", "ANTHROPIC", "KEEP_"))}
ENV = KEEP | {"HOME": H, "IMBO_HOME": f"{L}/bob", "TERM": "xterm-256color", "LANG": "C.UTF-8" if sys.platform == "linux" else "en_US.UTF-8", "DISABLE_AUTOUPDATER": "1",
              "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "ANTHROPIC_BASE_URL": "http://127.0.0.1:9", "ANTHROPIC_AUTH_TOKEN": "fake"}
CASE, STEP = "", 0


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"undo-{CASE}", STEP, what, bool(good), "" if good else detail)


def until(f, limit, every=0.3):
    end = time.time() + limit
    while not (v := f()) and time.time() < end:
        time.sleep(every)
    return v


def run(*args, **env):
    r = subprocess.run(args, env=ENV | env, capture_output=True, text=True, timeout=90)
    return r.returncode, P.ANSI.sub("", r.stdout + r.stderr).strip()


def undo(creds=[]):
    """`imbo uninstall` in a terminal that names no directory; bob can connect again after."""
    f = f"{L}/bob/credentials"
    creds[:] = [open(f).read()]
    r = run(P.IMBO, "uninstall", "--yes")
    open(f, "w").write(creds[0])
    return r


def links(dirs):
    return {p: os.readlink(p) for d in dirs.values() for p in [d, *(f"{d}/{x}" for x in (os.listdir(d) if os.path.isdir(d) else []))] if os.path.islink(p)}


# ---- Claude Code

CC = {"默认": f"{H}/.claude", "独立": f"{H}/p/own", "半链接": f"{H}/p/half", "整个是链接": f"{H}/p/whole", "设置是链接": f"{H}/p/dot"}


def var(name):
    """The default directory goes without the variable, as when someone types `claude`."""
    return {} if name == "默认" else {"CLAUDE_CONFIG_DIR": CC[name]}


def tmux(*a):
    return subprocess.run([*TMUX, *a], env=ENV, capture_output=True, text=True).stdout


def screen(w):
    return tmux("capture-pane", "-p", "-J", "-t", w)


def lay():
    signed = {"hasCompletedOnboarding": True, "theme": "dark", "bypassPermissionsModeAccepted": True, "officialMarketplaceAutoInstallAttempted": True,
              "officialMarketplaceAutoInstalled": True, "projects": {WORK: {"hasTrustDialogAccepted": True, "hasCompletedProjectOnboarding": True}}}
    mine = {"permissions": {"defaultMode": "bypassPermissions", "allow": ["Bash(ls:*)"]}, "skipDangerousModePermissionPrompt": True, "disableRemoteControl": True, "env": {"我的": "别动"}}
    shared = ("plugins", "projects", "sessions")
    main = CC["默认"]
    for d in (WORK, f"{H}/p", f"{H}/dotfiles", CC["独立"], CC["半链接"], CC["设置是链接"], *(f"{main}/{s}" for s in shared)):
        os.makedirs(d, exist_ok=True)
    for s in shared:
        os.symlink(f"{main}/{s}", f"{CC['半链接']}/{s}")
    os.symlink(main, CC["整个是链接"])
    os.symlink("../../dotfiles/claude.json", f"{CC['设置是链接']}/settings.json")
    for d in (H, *CC.values()):
        json.dump(signed, open(f"{d}/.claude.json", "w"))
    for name, d in CC.items():
        if name != "整个是链接":
            json.dump(mine | ({"crossSessionInbound": "accept"} if name == "独立" else {}), open(f"{d}/settings.json", "w"), indent=2, ensure_ascii=False)
    # A plugin of the person's own.
    shop = f"{L}/shop"
    os.makedirs(f"{shop}/.claude-plugin")
    os.makedirs(f"{shop}/mine/.claude-plugin")
    json.dump({"name": "shop", "owner": {"name": "me"}, "plugins": [{"name": "mine", "source": "./mine", "description": "x"}]}, open(f"{shop}/.claude-plugin/marketplace.json", "w"))
    json.dump({"name": "mine", "version": "1.0.0", "description": "x"}, open(f"{shop}/mine/.claude-plugin/plugin.json", "w"))
    for a in (["marketplace", "add", shop], ["install", "mine@shop", "--scope", "user"]):
        assert run("claude", "plugin", *a, **var("独立"))[0] == 0, a


def connect(tool, **env):
    code, out = run(P.IMBO, "dev", "connect", tool, **env)
    assert code == 0, out
    return out


def settings(name):
    return json.load(open(f"{CC[name]}/settings.json"))


def plugins(name):
    try:
        return sorted(json.load(open(f"{CC[name]}/plugins/installed_plugins.json"))["plugins"])
    except OSError:
        return []


def servers(name):
    """How many Imbo tool processes run with this directory, by their environment."""
    ps = subprocess.run(["ps", "axeww", "-o", "command="], capture_output=True, text=True, errors="replace").stdout
    mine = [x.split() for x in ps.splitlines() if re.match(r"\S*/imbo mcp( |$)", x)]
    has = lambda e: f"CLAUDE_CONFIG_DIR={CC[name]}" in e if name != "默认" else not any(x.startswith("CLAUDE_CONFIG_DIR=") for x in e)
    return sum(f"HOME={H}" in e and has(e) for e in mine)


def windows(names):
    """One in each of these directories; whether each came up."""
    for i, name in enumerate(names):
        more = [x for k, v in var(name).items() for x in ("-e", f"{k}={v}")]
        subprocess.run([*TMUX, "new-session", "-d", "-s", f"w{i}", "-x", "150", "-y", "45", "-c", WORK, *more, "claude", "--name", f"UNDO{i}"], env=ENV, check=True)

    def up(w):
        if "Make auto mode your default" in screen(w):
            tmux("send-keys", "-t", w, "Escape")
        return "permissions on" in screen(w)
    return [bool(until(lambda: up(f"w{i}"), 20, 0.5)) for i in range(len(names))]


def shut():
    tmux("kill-server")
    until(lambda: not any(map(servers, CC)), 5)


def case_claude():
    P.up("alice:bob")
    lay()
    first, link = {n: settings(n) for n in CC}, links(CC)
    for n in CC:
        connect("claude-code", **var(n))
    ok("五个目录都接上了", all("mcp__plugin_imbo_imbo" in settings(n)["permissions"]["allow"] for n in CC), {n: settings(n) for n in CC})
    # The last one is only connected; nobody opened a session in it.
    opened = [n for n in CC if n != "设置是链接"]
    up = windows(opened)
    row = lambda i: next((x for x in P.imbo("alice", "contact", "list")[1].splitlines() if f"UNDO{i}" in x and "●" in x), "")
    ok("各开一个窗口，都在线", all(up) and until(lambda: all(map(row, range(len(opened)))), 15), (up, P.imbo("alice", "contact", "list")[1], screen("w0")[-600:]))
    shut()

    code, out = undo()
    ok("断开一次，说断好了", code == 0 and "Claude Code disconnected" in out, out)
    for n in CC:
        ok(f"{n}：设置和接之前一样", settings(n) == first[n], settings(n))
    ok("链接都还是链接", link.items() <= links(CC).items(), links(CC))
    ok("他自己装的插件还在", plugins("独立") == ["mine@shop"] and settings("独立")["enabledPlugins"] == {"mine@shop": True}, plugins("独立"))
    up = windows(list(CC))
    came = until(lambda: [n for n in CC if servers(n)], 10)
    ok("五个目录再各开一个窗口，等 10 秒，没有一个再起 Imbo", all(up) and not came, (up, came))
    ok("插件清单里也没有", not [n for n in CC if any("imbo" in p for p in plugins(n))], {n: plugins(n) for n in CC})
    shut()

    for n in CC:
        connect("claude-code", **var(n))
    # As versions before this one left it: nothing noted when connecting.
    known = open(f"{STATE}/claude-dirs").read().splitlines()
    open(f"{STATE}/claude-dirs", "w").write("".join(f"{x}\n" for x in known if not x.startswith("- ")))
    shutil.rmtree(CC["独立"])
    dot = f"{H}/dotfiles/claude.json"
    os.chmod(dot, 0o444)
    code, out = undo()
    said = next((x for x in out.splitlines() if "still in" in x), "")
    ok("有一份设置只读：说出是哪个文件、手工删哪几样", "~/p/dot/settings.json" in said and all(x in said for x in ('"imbo@imbo', '"mcp__plugin_imbo_imbo"', '"crossSessionInbound"')) and "p/half" not in said and "Claude Code disconnected" not in out, out)
    ok("有一个目录已经删了：不把它建回来，其余照样干净", not os.path.exists(CC["独立"]) and all(settings(n) == first[n] for n in CC if n not in ("独立", "设置是链接")), {n: settings(n) for n in CC if n != "独立"})
    os.chmod(dot, 0o644)
    code, out = undo()
    ok("能写了再断一次，那份也干净了", settings("设置是链接") == first["设置是链接"] and "still in" not in out, (settings("设置是链接"), out))


# ---- Codex

CX = {"默认": f"{H}/.codex", "独立": f"{H}/x/own", "配置是链接": f"{H}/x/linked", "整个是链接": f"{H}/x/whole"}
CONFIG = """# 用户自己写的注释，别丢
model = "fake"
check_for_update_on_startup = false

[mcp_servers.mine]   # 用户自己的
command = "true"
enabled = false
"""


def case_codex():
    P.up("alice:bob")
    for d in (CX["默认"], CX["独立"], CX["配置是链接"]):
        os.makedirs(d)
    os.symlink(CX["默认"], CX["整个是链接"])
    os.symlink(f"{CX['默认']}/config.toml", f"{CX['配置是链接']}/config.toml")
    for n in ("默认", "独立"):
        open(f"{CX[n]}/config.toml", "w").write(CONFIG)
    text = lambda n: open(f"{CX[n]}/config.toml").read()
    link = links(CX)
    for n, d in CX.items():
        connect("codex", **({} if n == "默认" else {"CODEX_HOME": d}))
    ok("四个目录都接上了", all("[mcp_servers.imbo]" in text(n) for n in CX), {n: text(n) for n in CX})
    code, out = undo()
    ok("断开一次，说断好了", code == 0 and "Codex disconnected" in out, out)
    for n in CX:
        ok(f"{n}：和接之前一字不差", text(n) == CONFIG, text(n))
    ok("链接都还是链接", link == links(CX), links(CX))

    # The server another Imbo on this computer put there isn't this one's.
    connect("codex", CODEX_HOME=CX["独立"], IMBO_HOME=f"{L}/alice")
    other = text("独立")
    connect("codex")
    os.chmod(f"{CX['默认']}/config.toml", 0o444)
    os.chmod(CX["默认"], 0o555)
    code, out = undo()
    os.chmod(CX["默认"], 0o755)
    os.chmod(f"{CX['默认']}/config.toml", 0o644)
    ok("别的 Imbo 接的不动", text("独立") == other, text("独立"))
    ok("改不了的：说出是哪个文件、手工删哪一节", "Codex: Imbo is still in ~/.codex/config.toml" in out and "[mcp_servers.imbo]" in out and "own" not in out, out)


def main():
    global CASE, STEP
    name, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for c in want or cases:
        CASE, STEP = c, 0
        OUT.clear()
        try:
            cases[c]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            line = e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {line}")
        tmux("kill-server")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{name}-undo-{c}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
