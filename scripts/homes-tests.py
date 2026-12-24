#!/usr/bin/env python3
"""A tool with several config directories, with the real Claude Code and the
real Codex against the local server: the daemon finds every one, connects them
one at a time, and disconnects one without touching the others.

    . crates/scripts/local-env.sh
    python3 crates/scripts/homes-tests.py <RUN-ID> [claude codex update setup]

As undo-tests.py, whose windows and layout this uses: `claude` and `codex` are
the first on PATH, nothing is said in the windows and no model answers. The
requests are those of the desktop App.

Each case writes its lines to docs/test-runs/<run>-homes-<case>.txt; exits 1
when any step failed. About a minute in all.
"""

import importlib.util
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("undo", os.path.join(HERE, "undo-tests.py"))
U = importlib.util.module_from_spec(spec)
spec.loader.exec_module(U)
P, L, H, STATE, OUT, until = U.P, U.L, U.H, U.STATE, U.OUT, U.until
U.TMUX[2] = f"imbo-homes-{P.PORT}"
# Where people have them. The one elsewhere is only in an alias.
U.CC.update({"默认": f"{H}/.claude", "独立": f"{H}/.claude-profiles/own", "半链接": f"{H}/.claude-profiles/half",
             "整个是链接": f"{H}/.claude-profiles/whole", "设置是链接": f"{H}/elsewhere/dot"})
CC = U.CC
CASE, STEP = "", 0


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"homes-{CASE}", STEP, what, bool(good), "" if good else detail)


def short(path):
    return path.replace(H, "~", 1)


def desk(**req):
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(120)
    s.connect(f"{L}/bob/daemon.sock")
    s.sendall(json.dumps(req).encode() + b"\n")
    r = json.loads(s.makefile().readline())
    return r["body"] if r["ok"] else r


def found(tool, quick=True):
    return next(t for t in desk(op="find_tools", quick=quick) if t["tool"] == tool)


def homes(tool="claude-code", quick=True):
    return {h["path"]: h for h in found(tool, quick)["homes"]}


def connected():
    try:
        return desk(op="status")["connected"]
    except OSError:  # Its socket isn't there yet.
        return False


def restart(shell="/bin/sh"):
    """bob's daemon as the desktop App starts it: with the person's home, and no directory named."""
    pid = int(open(f"{L}/bob/daemon.pid").read())
    os.kill(pid, signal.SIGTERM)
    until(lambda: subprocess.run(["kill", "-0", str(pid)], capture_output=True).returncode, 10)
    subprocess.run(["sh", P.ENV, "daemon", "bob"], check=True, env={k: v for k, v in U.ENV.items() if k != "IMBO_HOME"} | {"SHELL": shell})
    until(connected, 15)


def online(i):
    return any(f"UNDO{i}" in x and "●" in x for x in P.imbo("alice", "contact", "list")[1].splitlines())


def text(path):
    return open(path).read()


def used(d, settings="{}"):
    """A folder Claude Code was used with."""
    os.makedirs(f"{d}/projects")
    open(f"{d}/history.jsonl", "w").close()
    open(f"{d}/settings.json", "w").write(settings)
    return d


def case_claude():
    P.up("alice:bob")
    os.makedirs(f"{H}/.claude-profiles")
    os.makedirs(f"{H}/elsewhere")
    U.lay()
    open(f"{H}/.zshrc", "w").write("alias dot='CLAUDE_CONFIG_DIR=~/elsewhere/dot claude'\n")
    broken = used(f"{H}/.claude-profiles/broken", '{"model": "x",}')
    used(f"{H}/.claude.bak-1201")
    # Not Claude Code's.
    os.makedirs(f"{H}/.claude-mem")
    open(f"{H}/.claude-mem/settings.json", "w").write("{}")
    shell = f"{H}/login"
    by_shell = used(f"{H}/elsewhere/shell")
    open(shell, "w").write(f'#!/bin/sh\nexport CLAUDE_CONFIG_DIR={by_shell}\nexec /bin/sh -c "$2"\n')
    os.chmod(shell, 0o755)
    restart(shell)
    first = {n: U.settings(n) for n in CC}
    path = {n: short(d) for n, d in CC.items()}

    t = homes()
    rest = sorted([path["独立"], path["半链接"], short(broken), path["设置是链接"]])
    ok("都找到了，默认的在最前，备份在最后，别的程序的不算", list(t) == ["~/.claude", *rest, "~/.claude.bak-1201"], list(t))
    ok("整个是链接的那个并进默认的一行", t["~/.claude"]["same"] == [path["整个是链接"]] and t["~/.claude"]["default"], t["~/.claude"])
    ok("还没接，也不算刚找到的", not any(h.get("connected") or h.get("new") for h in t.values()), t)
    ok("写坏的那个先说出原因，备份的标出来", "(not valid JSON" in t[short(broken)].get("why", "") and [k for k, h in t.items() if h.get("backup")] == ["~/.claude.bak-1201"] and sum("why" in h for h in t.values()) == 1, t)
    ok("等登录 shell 答了，多一个它说的", set(homes(quick=False)) - set(t) == {short(by_shell)}, set(homes(quick=False)) - set(t))
    up = U.windows(["默认", "半链接", "半链接"])
    t = homes()
    ok("没接以前也数得出各开着几个窗口", all(up) and {k: h["sessions"] for k, h in t.items() if h["sessions"]} == {"~/.claude": 1, path["半链接"]: 2} and found("claude-code")["sessions"] == 3, (up, t))

    r = {n: desk(op="connect_tool", tool="claude-code", home=path[n]) for n in CC if n != "整个是链接"}
    ok("一个个接，都接上；开着窗口的说要重开", r == {n: {"state": "connected"} | ({"reopen": True} if n in ("默认", "半链接") else {}) for n in r}, r)
    b = desk(op="connect_tool", tool="claude-code", home=short(broken))
    ok("写坏的接不上，说原因，文件没动", b["state"] == "failed" and "(not valid JSON" in b["why"] and text(f"{broken}/settings.json") == '{"model": "x",}', b)
    t = homes()
    ok("接上的看得出来，别的没有", {k for k, h in t.items() if h.get("connected")} == {path[n] for n in r}, t)
    ok("没勾的不算刚找到", not any(h.get("new") for h in t.values()), t)
    U.shut()

    time.sleep(0.01)
    used(f"{H}/.claude-profiles/intern")
    t = homes()
    ok("后来多出来的排最前，标着刚找到", list(t)[0] == "~/.claude-profiles/intern" and [k for k, h in t.items() if h.get("new")] == ["~/.claude-profiles/intern"], t)
    team = used(f"{H}/work/.team")
    os.symlink(CC["独立"], f"{H}/work/link")
    os.makedirs(f"{H}/Downloads")
    c = [desk(op="check_home", tool="claude-code", path=p) for p in (team, f"{H}/work/link", f"{H}/Downloads", f"{H}/nowhere")]
    ok("自己加：没列的给出一行，列着的给出那一行，不是的不给", c[0]["path"] == "~/work/.team" and c[1]["path"] == path["独立"] and c[1]["connected"] and c[2:] == [None, None], c)

    up = U.windows(["默认", "半链接", "独立"])
    ok("三个目录各开一个窗口，都在线", all(up) and until(lambda: all(map(online, range(3))), 15), P.imbo("alice", "contact", "list")[1])
    r = desk(op="disconnect_tool", tool="claude-code", homes=[path["半链接"]])
    ok("只断一个：说别的还接着，没有剩下的", r == {"connected": True}, r)
    ok("它的设置和接之前一样", U.settings("半链接") == first["半链接"], U.settings("半链接"))
    ok("它开着的窗口当场离线，另外两个还在", until(lambda: not online(1), 3) and online(0) and online(2), P.imbo("alice", "contact", "list")[1])
    ok("和它共用插件目录的，插件还在", "imbo@imbo-" in " ".join(U.plugins("默认")) and homes()["~/.claude"]["connected"], U.plugins("默认"))
    time.sleep(6)
    ok("过几秒也没有自己回来", not online(1) and online(0) and online(2))
    restart(shell)
    ok("后台重启以后，断开的还是离线，别的照常", until(lambda: online(0) and online(2), 30) and not online(1), P.imbo("alice", "contact", "list")[1])
    U.shut()
    up = U.windows(["默认", "半链接"])
    ok("各再开一个窗口：断开的不起 Imbo，默认的照常", all(up) and until(lambda: online(0), 15) and U.servers("默认") == 1 and U.servers("半链接") == 0, (up, U.servers("默认"), U.servers("半链接")))
    r = desk(op="connect_tool", tool="claude-code", home=path["半链接"])
    U.shut()
    up = U.windows(["半链接"])
    ok("再接上，重开的窗口又在线", r["state"] == "connected" and all(up) and until(lambda: online(0), 15), r)
    U.shut()

    dot = os.path.dirname(os.path.realpath(f"{CC['设置是链接']}/settings.json"))
    os.chmod(f"{dot}/claude.json", 0o444)
    os.chmod(dot, 0o555)
    r = desk(op="disconnect_tool", tool="claude-code", homes=[path["设置是链接"], path["独立"]])
    left = r.get("left", [{}])[0]
    ok("只读的断不了：说是哪个目录、哪个文件、为什么、手工删什么", r["connected"] and len(r["left"]) == 1 and left["home"] == path["设置是链接"] and left["path"] == "~/elsewhere/dot/settings.json" and "can't be written" in left["why"] and "mcp__plugin_imbo_imbo" in left["what"], r)
    t = homes()
    ok("它还接着，一起断的那个断了", t[path["设置是链接"]]["connected"] and "why" in t[path["设置是链接"]] and not t[path["独立"]].get("connected") and U.settings("独立") == first["独立"], t)
    os.chmod(dot, 0o755)
    os.chmod(f"{dot}/claude.json", 0o644)

    up = U.windows(["默认"])
    until(lambda: online(0), 15)
    r = desk(op="disconnect_tool", tool="claude-code")
    ok("断整个工具：一个都不剩，窗口当场离线", r == {"connected": False} and up == [True] and until(lambda: not online(0), 3), r)
    ok("每个目录都和接之前一样", all(U.settings(n) == first[n] for n in CC) and not any(h.get("connected") for h in homes().values()), {n: U.settings(n) for n in CC})
    ok("工具名单里没有它了", "claude-code" not in text(f"{STATE}/tools").split() and not found("claude-code")["connected"], text(f"{STATE}/tools"))
    U.shut()


def case_codex():
    P.up("alice:bob")
    CX = {"默认": f"{H}/.codex", "独立": f"{H}/.codex-profiles/own", "配置是链接": f"{H}/.codex-profiles/linked"}
    for d in CX.values():
        os.makedirs(f"{d}/sessions")
    os.symlink(f"{CX['默认']}/config.toml", f"{CX['配置是链接']}/config.toml")
    for n in ("默认", "独立"):
        open(f"{CX[n]}/config.toml", "w").write(U.CONFIG)
    restart()
    config = lambda n: text(f"{CX[n]}/config.toml")
    t = homes("codex")
    ok("用同一份配置的并成一行", list(t) == ["~/.codex", "~/.codex-profiles/own"] and t["~/.codex"]["same"] == ["~/.codex-profiles/linked"], t)
    r = desk(op="connect_tool", tool="codex", home="~/.codex-profiles/own")
    t = homes("codex")
    ok("只接一个，默认的没动", r == {"state": "connected"} and "[mcp_servers.imbo]" in config("独立") and config("默认") == U.CONFIG and [h.get("connected", False) for h in t.values()] == [False, True], (r, t))
    r = desk(op="connect_tool", tool="codex", home="~/.codex")
    ok("再接默认的，用同一份配置的一起接上", r == {"state": "connected"} and "[mcp_servers.imbo]" in config("配置是链接") and os.path.islink(f"{CX['配置是链接']}/config.toml"), r)
    r = desk(op="disconnect_tool", tool="codex", homes=["~/.codex-profiles/linked"])
    ok("断开说的是并进去的那个，也认得", r == {"connected": True} and config("默认") == U.CONFIG and "[mcp_servers.imbo]" in config("独立"), (r, config("默认")))
    r = desk(op="disconnect_tool", tool="codex")
    ok("断整个工具，一字不差地还原", r == {"connected": False} and config("独立") == U.CONFIG and config("默认") == U.CONFIG, (r, config("独立")))
    open(f"{CX['独立']}/config.toml", "a").write("[broken\n")
    r = desk(op="connect_tool", tool="codex", home="~/.codex-profiles/own")
    ok("写坏的接不上，说原因，文件没动", r["state"] == "failed" and "(not valid TOML" in r["why"] and config("独立") == U.CONFIG + "[broken\n", r)
    os.makedirs(f"{H}/site")
    open(f"{H}/site/config.toml", "w").write("title = 'a site'\n")
    ok("别的程序的 config.toml，不当成 Codex 的", desk(op="check_home", tool="codex", path=f"{H}/site") is None)


def versions():
    """The version of Imbo's plugin in each folder with plugins of its own."""
    at = {n: f"{CC[n]}/plugins/installed_plugins.json" for n in ("默认", "独立")}
    got = {n: [v[0]["version"] for p, v in json.load(open(f))["plugins"].items() if p.startswith("imbo@")] for n, f in at.items() if os.path.exists(f)}
    return {n: v[0] for n, v in got.items() if v}


def age(*names):
    """Leave the plugin there as the version before did."""
    for n in names:
        f = f"{CC[n]}/plugins/installed_plugins.json"
        d = json.load(open(f))
        for p, at in d["plugins"].items():
            if p.startswith("imbo@"):
                at[0]["version"] = "0.0.1"
        json.dump(d, open(f, "w"))


def case_update():
    P.up("alice:bob")
    os.makedirs(f"{H}/.claude-profiles")
    os.makedirs(f"{H}/elsewhere")
    U.lay()
    # In the home folder ~/.claude is also the settings of the project there,
    # which Claude Code's own commands change along with those they are told to.
    os.chdir(H)
    restart()
    on = lambda: {k for k, h in homes().items() if h.get("connected")}
    code, out = U.run(P.IMBO, "setup", "--reconnect")
    ok("什么都没接过，升级时不去碰", code == 0 and "reconnected" not in out and not on(), out)
    both = {short(CC[n]) for n in ("默认", "独立")}
    for d in both:
        desk(op="connect_tool", tool="claude-code", home=d)
    age("默认", "独立")
    code, out = U.run(P.IMBO, "setup", "--reconnect")
    ok("升级时接过的两个目录都重接，插件都换成新的", code == 0 and all(f"reconnected in {d}" in out for d in both) and len(versions()) == 2 and "0.0.1" not in versions().values(), (out, versions()))
    ok("在主目录里重接，两个都还开着；没接的还是没接", on() == both, homes())
    r = desk(op="disconnect_tool", tool="claude-code", homes=[short(CC["独立"])])
    ok("断开自己有插件的那个，默认的还接着", r == {"connected": True} and on() == {"~/.claude"}, (r, on()))
    code, out = U.run(P.IMBO, "setup", "--reconnect")
    ok("断开的，下次升级不接回来", code == 0 and on() == {"~/.claude"}, (out, on()))


def case_setup():
    P.up("alice:bob")
    os.makedirs(f"{H}/.claude-profiles")
    os.makedirs(f"{H}/elsewhere")
    U.lay()
    restart()
    on = lambda: {k for k, h in homes().items() if h.get("connected")}
    more = [short(CC[n]) for n in ("独立", "半链接")]
    code, out = U.run(P.IMBO, "setup")
    ok("只接默认的，说还有哪几个文件夹、怎么一起接", code == 0 and on() == {"~/.claude"} and "keeps settings in 2 more folders" in out and all(d in out for d in more) and "--all-folders" in out, (on(), out))
    code, out = U.run(P.IMBO, "setup", "--all-folders")
    asked = out[out.index("Changing these"):].split(" connected")[0]
    ok("动手前把每个目录要改的设置文件都写出来", all(f"the same in {d}/plugins, {d}/settings.json" in asked for d in more), asked)
    ok("带 --all-folders 全接上，一个个写", code == 0 and on() == {"~/.claude", *more} and all(f"connected in {d}" in out for d in more), (on(), out))
    age("默认", "独立")
    code, out = U.run(P.IMBO, "setup")
    ok("再跑一次，接过的文件夹也写进要改的里，插件都换成新的", all(f"the same in {d}/plugins, {d}/settings.json" in out for d in more) and "0.0.1" not in versions().values(), (out, versions()))
    ok("接过的都还接着，也不再提", code == 0 and on() == {"~/.claude", *more} and "more folder" not in out, (on(), out))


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
        os.chdir(HERE)
        U.tmux("kill-server")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{name}-homes-{c}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    shutil.rmtree(H, ignore_errors=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
