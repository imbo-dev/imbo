#!/usr/bin/env python3
"""The tools on a computer against the local server: the desktop App lists
them, connects them one at a time and asks about what changes more than Imbo.

    . crates/scripts/local-env.sh
    python3 crates/scripts/tools-tests.py <RUN-ID> [case ...]

The daemon is the real one, with a home folder of its own and tools played by
programs of their names; the login shell is a script that knows one more
folder. Each case starts its own server and seed and writes its lines to
docs/test-runs/<run>-tools-<case>.txt; exits 1 when any step failed. About a
minute and a half in all.
"""

import importlib.util
import json
import os
import pty
import signal
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("spawn", os.path.join(HERE, "spawn-tests.py"))
S = importlib.util.module_from_spec(spec)
spec.loader.exec_module(S)
A, P, L, OUT, HOME, H, until = S.A, S.P, S.L, S.OUT, S.HOME, S.H, S.until
CASE, STEP = "", 0
LATE = f"{H}/late folder"
# What each says of itself; Claude Code does what it is told, or not.
SAYS = {
    "claude": '[ -e "$HOME/broken" ] && { echo "Fetching" >&2; echo "no such marketplace" >&2; exit 1; }; echo ok',
    "copilot": 'echo "GitHub Copilot CLI 1.0.130."',
    "cursor-agent": "echo 2026.12.01",
    "kimi": 'case "$1" in open) "$0" helper & wait ;; helper) sleep 60 ;; *) echo 2.4.0 ;; esac',
    "pi": "echo 0.9.1",
}


def ok(what, good, detail=""):
    global STEP
    STEP += 1
    P.check(f"tools-{CASE}", STEP, what, bool(good), detail)


def program(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    open(path, "w").write(text)
    os.chmod(path, 0o755)


def begin():
    P.up("alice:bob,alice:carol", IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_PUSH_LOG_ONLY="1")
    for name, does in SAYS.items():
        program(f"{H}/bin/{name}", f"#!/bin/sh\necho {name} >> \"$HOME/ran\"\n{does}\n")
    # Installed after Imbo, with what runs it in the same folder.
    program(f"{LATE}/own-node", '#!/bin/sh\necho "qwen $(PATH=/bin:/usr/bin basename "$1")" >> "$HOME/ran"\necho 0.31.2\n')
    program(f"{LATE}/qwen", "#!/usr/bin/env own-node\n")
    login()
    restart()
    return P.app_token("alice@imbo.test")


def login(sleep=0, path=f"{LATE}:/nowhere"):
    """The person's shell, which takes `sleep` seconds to start and has `path` before the rest."""
    # Ended with the shell when that is given up.
    program(f"{H}/login", f'#!/bin/sh\necho hello\n{"exec sleep 60" if sleep > 15 else f"sleep {sleep}"}\nexport PATH="{path}:$PATH"\nexec /bin/sh -c "$2"\n')


def restart():
    pid = int(open(f"{HOME}/daemon.pid").read())
    before = S.connects()
    os.kill(pid, signal.SIGTERM)
    until(lambda: subprocess.run(["kill", "-0", str(pid)], capture_output=True).returncode, 10)
    env = {k: v for k, v in os.environ.items() if k not in ("CURSOR_CONFIG_DIR", "XDG_CONFIG_HOME", "COPILOT_HOME", "KIMI_CODE_HOME", "QWEN_HOME")}
    subprocess.run(["sh", P.ENV, "daemon", "alice"], check=True,
                   env={**env, "HOME": H, "PATH": f"{H}/bin:/usr/bin:/bin:/usr/sbin:/sbin", "SHELL": f"{H}/login"})
    until(lambda: S.connects() > before, 15)


def desk(**req):
    """As the desktop App, which waits longer than most."""
    r = A.desktop(**req)
    return r["body"] if r["ok"] else r


def found():
    return {t["tool"]: t for t in desk(op="find_tools")}


def connect(tool, more=None):
    return desk(op="connect_tool", tool=tool, **({} if more is None else {"more": more}))


def read(path):
    return json.load(open(f"{H}/{path}"))


def files():
    """Every file in the home folder, and what is in it."""
    out = {}
    for d, _, names in os.walk(H):
        out |= {os.path.join(d, n): open(os.path.join(d, n), "rb").read() for n in names if n != "ran"}
    return out


def told(app):
    """The tools its owner sees on this computer."""
    return [t["tool"] for t in S.computer(app)["tools"] if t["connected"]]


def case_find():
    begin()
    before = files()
    t = found()
    ok("找到装着的这几个，没装的不列", set(t) == {"claude-code", "copilot-cli", "cursor", "kimi-code", "pi", "qwen-code"}, sorted(t))
    ok("都还没接", not any(x["connected"] for x in t.values()), t)
    c = t["cursor"]
    ok("改哪几个文件、各改什么，一个个列出来", [x["path"] for x in c["changes"]] == ["~/.cursor/mcp.json", "~/.cursor/hooks.json", "~/.cursor/cli-config.json"]
       and all(x["what"] for y in t.values() for x in y["changes"]) and c["name"] == "Cursor", c)
    ok("版本太旧的说明原因，别的不说", "0.9.1 is too old" in t["pi"].get("unsupported", "") and not any("unsupported" in x for k, x in t.items() if k != "pi"), t["pi"])
    ok("只是看一遍，什么都没改", files() == before)
    kept = open(f"{HOME}/state/path").read().splitlines()
    ok("装 Imbo 以后才有的文件夹，从登录 shell 里问来，次序照它的", kept[:2] == [LATE, f"{H}/bin"] and "/nowhere" not in kept, kept)
    found()
    ok("再问一遍不重复记", open(f"{HOME}/state/path").read().splitlines() == kept and len(set(kept)) == len(kept), kept)
    os.remove(f"{H}/login")
    restart()
    ok("后台重启以后，不问也还找得到", "qwen-code" in found())
    ok("会话也能看，只是接不了", A.inside(op="find_tools")["ok"])


def case_shell():
    begin()
    login(6)
    t0 = time.time()
    t = {x["tool"] for x in desk(op="find_tools", quick=True)}
    took = round(time.time() - t0, 1)
    ok("登录 shell 要 6 秒：先看认得的文件夹，不等它", took < 5 and "cursor" in t and "qwen-code" not in t, (took, sorted(t)))
    t0 = time.time()
    t = found()
    took = round(time.time() - t0, 1)
    ok("再等它答，多找到它知道的那个", "qwen-code" in t and 6 <= took < 12, (took, sorted(t)))
    ok("下一次不等也找得到了", "qwen-code" in {x["tool"] for x in desk(op="find_tools", quick=True)})
    login(60)
    said = os.path.getsize(f"{HOME}/daemon.log")
    t0 = time.time()
    again = found()
    took = round(time.time() - t0, 1)
    log = P.ANSI.sub("", open(f"{HOME}/daemon.log").read()[said:])
    ok("一直不答的，等到 15 秒为止，列出上次找到的", set(again) == set(t) and 14 < took < 19, (took, sorted(again)))
    ok("认得的文件夹没丢，日志里写了", open(f"{HOME}/state/path").read().splitlines()[0] == LATE and "login shell didn't say" in log and "15 seconds" in log, log)


def case_twice():
    """Two copies of a tool on one computer."""
    begin()
    program(f"{LATE}/claude", '#!/bin/sh\necho late >> "$HOME/ran"\necho ok\n')

    def ran():
        open(f"{H}/ran", "w").close()
        found()
        r = connect("claude-code")
        return r["state"], {l for l in open(f"{H}/ran").read().split("\n") if l in ("claude", "late")}
    r = ran()
    ok("装好 Imbo 以后，终端里换成了新的一份：接的时候用新的", r == ("connected", {"late"}), r)
    login(path=f"{H}/bin:{LATE}")
    r = ran()
    ok("终端里又把原来那份排到前面：用原来那份", r == ("connected", {"claude"}), r)
    os.remove(f"{H}/login")
    restart()
    open(f"{H}/ran", "w").close()
    connect("claude-code")
    r = open(f"{H}/ran").read().split()
    ok("后台重启、登录 shell 没答：还照上次记下的次序", "claude" in r and "late" not in r, r)


def case_connect():
    app = begin()
    r = connect("cursor")
    ok("接上一个，没有别的要问", r == {"state": "connected"}, r)
    ok("它的文件里有了 Imbo", read(".cursor/mcp.json")["mcpServers"]["imbo"]["args"] == ["mcp"] and "imbo" in json.dumps(read(".cursor/hooks.json")))
    t = found()
    ok("再看一遍，它接上了，别的没有", [k for k, x in t.items() if x["connected"]] == ["cursor"], t)
    ok("手机上看得到这台电脑接了它", until(lambda: told(app) == ["cursor"]), S.computer(app))
    r = connect("qwen-code")
    ok("刚找到的文件夹里的也接得上", r["state"] == "connected" and "imbo" in read(".qwen/settings.json")["mcpServers"], r)
    os.remove(f"{H}/bin/cursor-agent")
    r = [connect("cursor"), connect("pi")]
    ok("刚卸载的、版本太旧的，各说各的", r[0] == {"state": "missing"} and r[1]["state"] == "unsupported" and "too old" in r[1]["why"], r)
    r = connect("no-such-tool")
    ok("不认识的工具", r["problem"]["type"] == "/errors/invalid-request", r)
    n = files()
    r = A.inside(op="connect_tool", tool="kimi-code")
    ok("会话接不了工具", r["problem"]["type"] == "/errors/forbidden" and files() == n, r)

    both = {}
    ts = [threading.Thread(target=lambda k=k: both.update({k: connect(k)})) for k in ("kimi-code", "claude-code")]
    [x.start() for x in ts]
    [x.join() for x in ts]
    ok("两个一起接，都接上", {k: v["state"] for k, v in both.items()} == {"kimi-code": "connected", "claude-code": "connected"}, both)
    ok("都记着", until(lambda: set(told(app)) == {"cursor", "qwen-code", "kimi-code", "claude-code"}), told(app))


def cut(tool, **more):
    return desk(op="disconnect_tool", tool=tool, **more)


def case_disconnect():
    app = begin()
    os.makedirs(f"{H}/.cursor")
    json.dump({"mcpServers": {"mine": {"command": "true"}}}, open(f"{H}/.cursor/mcp.json", "w"))
    os.makedirs(f"{H}/.kimi-code")
    open(f"{H}/.kimi-code/config.toml", "w").write('theme = "dark"\n')
    for tool, more in (("cursor", None), ("kimi-code", True)):
        connect(tool, more)
    until(lambda: set(told(app)) == {"cursor", "kimi-code"})
    n = files()
    r = A.inside(op="disconnect_tool", tool="cursor")
    ok("会话断不了工具", r["problem"]["type"] == "/errors/forbidden" and files() == n, r)
    r = cut("kimi-code")
    ok("断开一个：它的设置和接之前一样，别的工具不动", r == {"connected": False} and open(f"{H}/.kimi-code/config.toml").read() == 'theme = "dark"\n' and "imbo" in read(".cursor/mcp.json")["mcpServers"], r)
    ok("手机上看得到少了一个", until(lambda: told(app) == ["cursor"]), told(app))
    os.chmod(f"{H}/.cursor/mcp.json", 0o444)
    os.chmod(f"{H}/.cursor", 0o555)
    r = cut("cursor")
    left = r.get("left", [{}])
    ok("文件夹只读：没断干净，说是哪个、为什么、手工删什么", r["connected"] and "~/.cursor/mcp.json" in [x["path"] for x in left] and "can't be written" in left[0]["why"] and left[0]["what"] == "mcpServers.imbo" and "home" not in left[0], r)
    ok("它还算接着", told(app) == ["cursor"] and found()["cursor"]["connected"])
    os.chmod(f"{H}/.cursor", 0o755)
    os.chmod(f"{H}/.cursor/mcp.json", 0o644)
    r = cut("cursor")
    ok("能写了再断一次，用户自己的留着", r == {"connected": False} and list(read(".cursor/mcp.json")["mcpServers"]) == ["mine"] and until(lambda: told(app) == []), r)
    ok("没接过的、不认识的", cut("qwen-code") == {"connected": False} and cut("no-such-tool")["problem"]["type"] == "/errors/invalid-request")
    ok("没有目录可选的工具，不能加目录", desk(op="check_home", tool="cursor", path=f"{H}/.cursor") is None and "homes" not in found()["cursor"])


def case_asks():
    app = begin()
    os.makedirs(f"{H}/.copilot")
    json.dump({"theme": "dark"}, open(f"{H}/.copilot/settings.json", "w"))
    n = files()
    r = connect("copilot-cli")
    ok("非改不可的先问，问的时候还没动", r == {"state": "asks", "more": {"path": "~/.copilot/settings.json", "line": "experimental: true", "optional": False}} and files() == n, r)
    r = connect("copilot-cli", False)
    ok("说不改：跳过，照旧没动", r == {"state": "skipped"} and files() == n and not told(app), r)
    r = connect("copilot-cli", True)
    done = {"state": "connected", "allow_in": ["Copilot CLI"]}
    ok("说改：接上，他原来的设置还在，说第一次要在 Copilot 里允许", r == done and read(".copilot/settings.json") == {"theme": "dark", "experimental": True}, r)
    kept = f"{HOME}/state/before/copilot-cli{H}/.copilot/settings.json"
    ok("改之前的那份留着，只有本人读得到", json.load(open(kept)) == {"theme": "dark"} and os.stat(kept).st_mode & 0o777 == 0o600, oct(os.stat(kept).st_mode))
    ok("再接一次就不问了，也没有东西要改", connect("copilot-cli") == done and json.load(open(kept)) == {"theme": "dark"})

    config = lambda: open(f"{H}/.kimi-code/config.toml").read()
    r = connect("kimi-code")
    more = {"path": "~/.kimi-code/config.toml", "line": 'default_permission_mode = "yolo"', "optional": True}
    ok("不改也能用的先接上，再问", r == {"state": "connected", "more": more} and "yolo" not in config() and "imbo" in config(), r)
    ok("这时已经算接上", until(lambda: set(told(app)) == {"copilot-cli", "kimi-code"}), told(app))
    r = connect("kimi-code", False)
    ok("说不改：不再问，也没改", r == {"state": "connected"} and "yolo" not in config(), r)
    r = connect("kimi-code", True)
    ok("说改：改了那一行", r == {"state": "connected"} and more["line"] in config(), r)
    ok("改过以后不再问", connect("kimi-code") == {"state": "connected"})


def case_apps():
    """Only Apps, each with the command it brings along. Not on a computer that has them: those in /Applications go first."""
    begin()
    for name in ("claude", "copilot"):
        os.remove(f"{H}/bin/{name}")
    app = f"{H}/Applications"
    editor = lambda v: f"{H}/.vscode/extensions/anthropic.claude-code-{v}-darwin-arm64"
    def brought(path, says):
        program(path, f'#!/bin/sh\necho "$0" >> "$HOME/ran"\n{says}\n')
    brought(f"{editor('2.1.350')}/resources/native-binary/claude", SAYS["claude"])
    brought(f"{app}/ChatGPT.app/Contents/Resources/codex-cli/bin/codex", '[ "$1 $2" = "mcp add" ] && printf "[mcp_servers.imbo]\\ncommand = \\"x\\"\\n" >> "$CODEX_HOME/config.toml"; echo codex-cli 0.180.0')
    brought(f"{app}/OpenCode.app/Contents/Resources/opencode-cli", "echo 2.1.4")
    os.makedirs(f"{app}/Antigravity.app")
    code = f"{app}/Visual Studio Code.app/Contents/Resources/app"
    ours, theirs = f"{H}/.copilot/extensions/imbo/extension.mjs", f"{H}/.copilot/settings.json"
    def vs_code(version):
        os.makedirs(f"{code}/node_modules.asar.unpacked/@microsoft/copilot-sdk-darwin-arm64", exist_ok=True)
        json.dump({"version": version}, open(f"{code}/package.json", "w"))
    vs_code("1.147.0")

    t = found()
    apps = {"claude-code", "codex", "opencode"}
    ok("App 自带命令行的都列出来，标着只装了 App", {k for k, x in t.items() if x.get("app_only")} == apps | {"antigravity", "copilot-cli"} and not any("unsupported" in t[k] for k in apps), t)
    ok("各写是哪个 App", {k: x["app"] for k, x in t.items() if "app" in x} == {"claude-code": "VS Code", "codex": "ChatGPT", "opencode": "OpenCode", "copilot-cli": "VS Code", "antigravity": "Antigravity"}, t)
    grants = lambda: read(".gemini/config/config.json").get("userSettings", {}).get("globalPermissionGrants", {}).get("allow", [])
    os.makedirs(f"{H}/.gemini/config/projects")
    json.dump({"plugins": {"imbo": {"enabled": False}, "swarm": {"enabled": True}}, "userSettings": {"globalPermissionGrants": {"allow": ["command(ls)"]}}}, open(f"{H}/.gemini/config/config.json", "w"))
    a, r = t["antigravity"], connect("antigravity")
    ok("只有 Antigravity 的 App 也接得上，放行规则写进它的设置", (a["name"], r) == ("Antigravity", {"state": "connected"}) and grants()[0] == "command(ls)" and "mcp(imbo_imbo/*)" in grants() and os.path.exists(f"{H}/.gemini/config/plugins/imbo/sidecars/live/sidecar.json") and not os.path.exists(f"{H}/.gemini/antigravity-cli/settings.json"), (a, r, grants()))
    v = read(".gemini/config/config.json")
    v["sidecars"] = {"imbo/live": {"projectId": "p1", "schemaVersion": 1}}
    json.dump(v, open(f"{H}/.gemini/config/config.json", "w"))
    open(f"{H}/.gemini/config/projects/p1.json", "w").write("{}")
    ok("断开还原，App 替插件记的也清掉", cut("antigravity") == {"connected": False} and read(".gemini/config/config.json") == {"plugins": {"swarm": {"enabled": True}}, "userSettings": {"globalPermissionGrants": {"allow": ["command(ls)"]}}} and os.listdir(f"{H}/.gemini/config/projects") == [] and not os.path.exists(f"{H}/.gemini/config/plugins/imbo"), read(".gemini/config/config.json"))
    ok("VS Code 太旧：写要哪一版，接不上", "1.147.0 is too old" in t["copilot-cli"]["unsupported"] and connect("copilot-cli")["state"] == "unsupported", t["copilot-cli"])
    config = os.path.expanduser(t["codex"]["changes"][0]["path"].replace("~", H, 1))
    os.makedirs(os.path.dirname(config), exist_ok=True)
    r = {k: connect(k)["state"] for k in apps}
    ok("三个都接得上，改的是和命令行同一份设置", set(r.values()) == {"connected"} and "[mcp_servers.imbo]" in open(config).read(), (r, config))
    os.remove(f"{H}/ran")
    os.rename(editor("2.1.350"), editor("2.1.358"))
    r = connect("claude-code")
    ran = open(f"{H}/ran").read()
    ok("扩展更新换了文件夹，照样找得到", r["state"] == "connected" and editor("2.1.358") in ran and "2.1.350" not in ran, (r, ran))

    vs_code("1.151.1")
    r = found()["copilot-cli"]
    ok("VS Code 够新：能接，不用改设置", r.get("app_only") and r["name"] == "GitHub Copilot" and "unsupported" not in r and [c["path"] for c in r["changes"]] == ["~/.copilot/extensions/imbo"], r)
    r = connect("copilot-cli")
    ok("不问实验模式，直接接上，说第一次要在 VS Code 里允许", r == {"state": "connected", "allow_in": ["VS Code"]} and os.path.exists(ours) and not os.path.exists(theirs), r)
    program(f"{H}/bin/copilot", "#!/bin/sh\necho GitHub Copilot CLI was not found >&2\nexit 1\n")
    ok("PATH 上只会说没装的那个，不当命令行", found()["copilot-cli"].get("app_only"))
    program(f"{H}/bin/copilot", f"#!/bin/sh\n{SAYS['copilot']}\n")
    time.sleep(5.5)
    ok("后来装了命令行：不再是只有 App，再接要问实验模式", not found()["copilot-cli"].get("app_only") and connect("copilot-cli")["state"] == "asks", found()["copilot-cli"])
    r = connect("copilot-cli", True)
    ok("两处都要允许", r == {"state": "connected", "allow_in": ["Copilot CLI", "VS Code"]}, r)
    ok("两处都有的，名单里也叫 GitHub Copilot", found()["copilot-cli"]["name"] == "GitHub Copilot")
    ok("断开，扩展删掉，设置还原", cut("copilot-cli") == {"connected": False} and not os.path.exists(ours) and read(".copilot/settings.json") == {}, read(".copilot/settings.json"))


def case_renamed():
    """The Cursor CLI's `agent` becomes Grok Build under someone who only connected Cursor."""
    begin()
    def said():
        env = {**os.environ, "HOME": H, "IMBO_HOME": HOME, "PATH": f"{H}/bin:/usr/bin:/bin"}
        return subprocess.run([P.IMBO, "status"], env=env, capture_output=True, text=True).stdout
    marked = lambda: found().get("grok", {}).get("replaces")
    connect("cursor")
    program(f"{H}/bin/grok", "#!/bin/sh\necho 'grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]'\n")
    ok("多装了一个 Grok，Cursor 的命令没变：不提", marked() is None and "is Grok Build now" not in said())
    os.symlink(f"{H}/bin/grok", f"{H}/bin/agent")
    ok("agent 换成了 Grok：Grok 那一行标出来，状态里也说", marked() == "cursor" and "`agent` is Grok Build now" in said(), (found()["grok"], said()))
    ok("只提醒，没替他接", not found()["grok"]["connected"] and not os.path.exists(f"{H}/.grok"))
    connect("grok")
    ok("接上 Grok 以后不再说，Cursor 还接着", marked() is None and "is Grok Build now" not in said() and found()["cursor"]["connected"], (found()["grok"], said()))
    cut("grok")
    ok("断开 Grok 又提醒", marked() == "cursor")
    cut("cursor")
    ok("Cursor 也断开就不提了", marked() is None and "is Grok Build now" not in said())


def case_old():
    app = begin()
    log = f"{H}/codex-ran"
    program(f"{H}/bin/claude", '#!/bin/sh\n[ "$1" = --version ] && echo "$(cat "$HOME/claude-version") (Claude Code)" || echo ok\n')
    program(f"{H}/bin/codex", f'#!/bin/sh\n[ "$1" = --version ] && {{ cat "$HOME/codex-version"; exit; }}\necho "$*" >> {log}\n'
            '[ "$1 $2" = "mcp add" ] && { mkdir -p "$CODEX_HOME"; printf "[mcp_servers.imbo]\\ncommand = \\"%s\\"\\nargs = [\\"mcp\\"]\\n" "$HOME/imbo" > "$CODEX_HOME/config.toml"; }\n'
            '[ "$1 $2" = "mcp remove" ] && rm -f "$CODEX_HOME/config.toml"\n'
            '[ "$1" = app-server ] && { echo "Error: managed standalone Codex install not found at $CODEX_HOME/packages/standalone/current/codex" >&2; exit 1; }\nexit 0\n')

    def are(claude, codex):
        open(f"{H}/claude-version", "w").write(claude)
        open(f"{H}/codex-version", "w").write(codex)

    def offered():
        return sorted(x["tool"] for x in S.computer(app).get("spawn") or [] if x["tool"] in ("claude-code", "codex"))

    are("2.1.247", "codex-cli 0.148.0")
    t = found()
    why = {k: t[k].get("unsupported") for k in ("claude-code", "codex")}
    ok("太旧的写明现在哪一版、要哪一版", why == {"claude-code": "Claude Code 2.1.247 is too old; Imbo works with 2.1.248 or later",
                                         "codex": "Codex 0.148.0 is too old; Imbo works with 0.149.0 or later"}, why)
    r = [connect("claude-code"), connect("codex")]
    ok("接不上，说的是同一句，什么都没改", [x.get("why") for x in r] == list(why.values()) and not os.path.exists(log) and told(app) == [], r)
    are("2.1.248", "codex-cli 0.149.0")
    t = found()
    ok("换成刚够的版本，后台不用重启就认", not any(t[k].get("unsupported") for k in why), t)
    r = [connect("claude-code"), connect("codex")]
    ok("接得上", [x["state"] for x in r] == ["connected"] * 2 and until(lambda: set(told(app)) == set(why)), r)
    A.desktop(op="allow_phone", on=True)
    ok("手机上能开新会话", until(lambda: offered() == ["claude-code", "codex"]), offered())
    v = S.done(app, S.opens(app, tool="codex")[1]["id"])
    ok("这一版的 Codex 自己起不了后台：没开成，写明要哪一版", v["state"] == "failed" and v.get("detail") == "This Codex can't run in the background; update it to 0.156.0 or later.", v)
    are("2.1.247", "codex-cli 0.148.0")
    restart()
    t = found()
    ok("接过以后又变旧：照样说太旧，手机上不给开新会话", all(t[k].get("unsupported") for k in why) and until(lambda: offered() == []), f"{offered()} {[t[k] for k in why]}")
    r = cut("codex")
    ok("太旧也断得干净", r == {"connected": False} and "mcp remove imbo" in open(log).read() and until(lambda: told(app) == ["claude-code"]), r)
    os.makedirs(f"{HOME}/codex-none/packages/standalone/current")
    ok("Codex 是官方脚本装的，一样旧也不拦", not found()["codex"].get("unsupported"), found()["codex"])
    os.removedirs(f"{HOME}/codex-none/packages/standalone/current")
    are("nightly build", "codex-cli dev")
    t = found()
    ok("说不清自己哪一版的，不拦", not any(t[k].get("unsupported") for k in why), t)


def case_fails():
    app = begin()
    os.makedirs(f"{H}/.cursor")
    open(f"{H}/.cursor/mcp.json", "w").write('{"mcpServers": {,}}')
    r = connect("cursor")
    ok("配置文件写坏了：说是哪个文件，不动它", r["state"] == "failed" and r["why"].startswith("Couldn't edit ~/.cursor/mcp.json (")
       and open(f"{H}/.cursor/mcp.json").read() == '{"mcpServers": {,}}' and os.listdir(f"{H}/.cursor") == ["mcp.json"], r)
    open(f"{H}/broken", "w")
    r = connect("claude-code")
    ok("工具自己的命令没成：给它说的那一句", r["state"] == "failed" and "no such marketplace" in r["why"], r)
    ok("别的照样接得上", connect("kimi-code")["state"] == "connected")
    ok("没接上的不算接上", until(lambda: told(app) == ["kimi-code"]) and not found()["cursor"]["connected"], told(app))
    os.remove(f"{H}/broken")
    os.remove(f"{H}/.cursor/mcp.json")
    r = [connect("claude-code"), connect("cursor")]
    ok("修好再接，就接上了", all(x["state"] == "connected" for x in r), r)


def case_open():
    begin()
    ok("没开着", found()["kimi-code"]["sessions"] == 0)
    kids = []
    for _ in range(2):
        pid, fd = pty.fork()
        if pid == 0:
            os.execv(f"{H}/bin/kimi", ["kimi", "open"])
        kids.append((pid, fd))
    quiet = subprocess.Popen([f"{H}/bin/kimi", "open"], start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
    try:
        got = until(lambda: (n := found()["kimi-code"]["sessions"]) == 2 and n)
        ok("两个终端窗口算两个，它们自己起的帮手不另算，不在终端里的不算", got == 2, found()["kimi-code"])
        r = connect("kimi-code", False)
        ok("它们 Imbo 看不见，说要重开", r == {"state": "connected", "reopen": True}, r)
        for i in range(3):
            A.local(op="fake_session", tool="kimi-code", session_id=f"s{i}", title=f"会话{i}")
        ok("接上以后有后台里的会话，算多的那个数", found()["kimi-code"]["sessions"] == 3, found()["kimi-code"])
        r = connect("kimi-code", False)
        ok("都看得见了，就不用重开", r == {"state": "connected"}, r)
    finally:
        for pid, fd in kids:
            os.killpg(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
            os.close(fd)
        os.killpg(quiet.pid, signal.SIGKILL)
        quiet.wait()


def main():
    global CASE, STEP
    run, *want = sys.argv[1:] or sys.exit(__doc__)
    cases = {n[5:]: f for n, f in globals().items() if n.startswith("case_")}
    where = os.path.join(HERE, "..", "docs", "test-runs")
    for name in want or cases:
        CASE, STEP = name, 0
        OUT.clear()
        try:
            cases[name]()
        except Exception as e:  # noqa: BLE001 - the next case still runs
            line = e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else 0
            ok("没跑完", False, f"{type(e).__name__}: {e} @ line {line}")
        if os.path.isdir(where):
            head = os.environ.get("RUN_HEADER")
            open(os.path.join(where, f"{run}-tools-{name}.txt"), "w").write("\n".join(([head] if head else []) + OUT) + "\n")
    subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    sys.exit(P.FAILS > 0)


if __name__ == "__main__":
    main()
