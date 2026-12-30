#!/usr/bin/env python3
"""TC-001, TC-061, TC-063, TC-303, TC-304, TC-305, TC-348, TC-349, TC-375 and
TC-639 (docs/TEST.md): what `imbo setup` writes for each tool, that a second
time changes nothing, and that `imbo uninstall` takes it back.

    . crates/scripts/local-env.sh
    python3 crates/scripts/setup-tests.py <RUN-ID> [001 061 ...]

One server for all; each case has a home folder of its own in $L, with its own
copy of the program, but for TC-639, which is bob's. Claude Code and Codex are
the real ones (`claude` the first on PATH or in $CLAUDE_BIN), the other tools
are programs that say their version. Sessions of Claude Code run on the model
in claude-tests.py: no sign-in, no cost.

Each case writes its lines to docs/test-runs/<run>-tc-NNN.txt; exits 1 when
any step failed. Steps that can't run here are printed as SKIP.
"""

import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import time
import tomllib

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), f"{HERE}/{name}.py")
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


C, I = load("claude-tests"), load("install-tests")
P, L, OUT, check, line, until = C.P, C.L, C.OUT, C.check, I.line, C.until
C.TMUX = ["tmux", "-L", f"imbo-setup-{P.PORT}"]
RULE = "mcp__plugin_imbo_imbo"
CLAUDE = shutil.which("claude", path=f"{os.environ.get('CLAUDE_BIN', '')}:{os.environ['PATH']}")


# ---- a computer, and `imbo setup` on it

def computer(tc, name=None, *tools, **env):
    """A new home folder, signed in as the new account `name`. `claude` and
    `codex` in `tools` are the real ones."""
    pc = I.Computer(f"home-{tc}", *[t for t in tools if t != "claude"], DISABLE_AUTOUPDATER="1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", **env)
    if "claude" in tools:
        os.symlink(CLAUDE, f"{pc.bin}/claude")
    if "codex" in tools:
        pc.env["CODEX_HOME"] = pc.at(".codex")
        os.makedirs(pc.at(".codex"))
    if name:
        account(pc, tc, name)
        pc.put()
    return pc


def account(pc, tc, name):
    I.people(tc, name)
    pc.sign_in_as(f"{L}/s{tc}/{name}")


def stub(pc, name, does=""):
    """A program called `name` that does what the shell lines `does` say."""
    open(f"{pc.bin}/{name}", "w").write(f"#!/bin/sh\n{does}\n")
    os.chmod(f"{pc.bin}/{name}", 0o755)


def setup(pc, keys=None):
    """`imbo setup` in a terminal, up to the tools it asks about, or past them
    with `keys`: the terminal, and the tools with whether each was ticked."""
    t = I.Terminal([pc.imbo, "setup"], pc.env, pc.home)
    asked = I.tools_asked(t)
    if keys:
        t.type(keys)
    return t, asked


def changing(said):
    """The lines of what setup is about to change."""
    rows = []
    for l in said.partition("without asking each time:")[2].splitlines()[1:]:
        l = l.strip(" │")
        if not l:
            break
        rows.append(l)
    return rows


def ordered(said, *parts):
    """Whether `parts` are all in `said`, in this order."""
    at = [said.find(p) for p in parts]
    return -1 not in at and at == sorted(at)


def green(t, words):
    """Whether `words` came with a green check mark before them."""
    return re.search(rf"\x1b\[38;2;91;204;128m✓\x1b\[0m\s+{re.escape(words)}", t.raw.decode(errors="replace"))


def data(pc, path):
    return json.loads(pc.read(path) or "{}")


def codex(pc):
    """Imbo's table in the settings of Codex."""
    return tomllib.loads(pc.read(".codex/config.toml") or "").get("mcp_servers", {}).get("imbo")


def there(pc, *paths):
    return [p for p in paths if os.path.exists(pc.at(p))]


# ---- sessions of Claude Code

def session(w, *args):
    """alice's Claude Code in the window `w`, with Imbo from a plugin folder
    and none of the settings of this computer."""
    if not C.ENV:
        C.sign_in()
        C.settings(C.CONFIG)
    P.imbo("alice", "dev", "write-plugin", f"{L}/alice/plugin")
    subprocess.run([*C.TMUX, "new-session", "-d", "-s", w, "-x", "170", "-y", "50", "-c", C.WORK, "-e", f"IMBO_HOME={L}/alice",
                    "claude", "--plugin-dir", f"{L}/alice/plugin", "--setting-sources", "project,local", *args], env=C.ENV, check=True)

    def ready():
        s = C.screen(w)
        if "Yes, I accept" in s:  # the user said so once, in settings it doesn't read here
            C.tmux("send-keys", "-t", w, "Down", "Enter")
            return None
        return re.search(r"^\s*❯", s, re.M)
    if not until(ready, 40, 1):
        raise RuntimeError(f"Claude Code didn't start in {w}:\n{C.screen(w)}")


def shown(w, *parts):
    """The lines of `w` with any of `parts`."""
    return " / ".join(l.strip(" │") for l in C.screen(w).splitlines() if any(p in l for p in parts))


# ---- the cases

def tc001():
    pc = computer("001", None, "claude", "codex")
    del pc.env["CODEX_HOME"]
    email = "new1@imbo.test"
    t = pc.install(I.THIS, "--server", I.URL)
    asks = t.see("Email")
    bar = re.search(r"#+ *100\.0%", t.said)
    check("001", 1, "the platform, the download and its checksum, in this order; the program is there",
          asks and bar and ordered(t.said, "platform ", "downloading ", bar[0], "checksum ok", f"installed {pc.imbo}") and os.access(pc.imbo, os.X_OK),
          [line(t.said, "platform "), bar and bar[0][-12:], line(t.said, "checksum ok"), line(t.said, "installed ")])
    t.type(f"{email}\r")
    sent = t.see(f"Code sent to {email}") and t.see("Code from the email")
    code = I.code_for(email)
    check("001", 2, "a code is sent, and the server's log has it", sent and re.fullmatch(r"\d{6}", code), line(t.said, "Code sent to"))
    t.type(f"{code}\r")
    check("001", 3, "a new account: asks for a name", t.see("New here. Pick a name") and t.see("Your name"), line(t.said, "New here"))
    t.type("newbie\r")
    t.see("Account created")
    t.see("ID")
    until(lambda: t.more() or re.search(r"ID \d{8}", t.said), 5)
    made = re.search(r"Account created +newbie +ID (\d{8})\b", t.said)
    check("001", 4, "the name and an account ID of 8 digits", made, made and made[0])
    asked = I.tools_asked(t)
    check("001", 5, "the daemon runs, with a green check mark; both tools are listed and ticked", green(t, "Background daemon running") and asked == {"Claude Code": True, "Codex": True},
          f"{line(t.said, 'Background daemon running')}; {asked}")
    seen = len(t.said)
    t.type("\r")
    rc, said = t.end(), t.said[seen:]
    rows = changing(said)
    last = [l.strip(" │└") for l in said.splitlines() if l.strip(" │└")][-1]
    check("001", 6, "the two files it changes, then both connected with a green check mark, and the account ID last",
          rc == 0 and len(rows) == 2 and "~/.claude/settings.json" in rows[0] and RULE in rows[0] and "~/.codex/config.toml" in rows[1] and '[mcp_servers.imbo]' in rows[1]
          and 'default_tools_approval_mode = "approve"' in rows[1] and ordered(said, rows[1], "Claude Code connected", "Codex connected")
          and green(t, "Claude Code connected") and green(t, "Codex connected") and made and made[1] in last and "imbo whoami" in last, f"exit {rc}; {rows}; {last}")
    rc, said = pc.do("status")
    check("001", 7, "status: signed in, the daemon runs and is connected", rc == 0 and "Signed in as newbie" in said and "daemon running" in said and f"Connected to {I.URL}" in said, said.splitlines()[:3])
    plugins = json.loads(pc.run("claude", "plugin", "list", "--json")[1])
    ours = [p for p in plugins if p["id"].startswith("imbo@")]
    allow = data(pc, ".claude/settings.json").get("permissions", {}).get("allow", [])
    table = codex(pc) or {}
    check("001", 8, "the plugin is on, its tools are allowed, and Codex has the server", len(ours) == 1 and ours[0]["enabled"] is True and RULE in allow
          and table.get("command") == pc.imbo and table.get("default_tools_approval_mode") == "approve", f"{[(p['id'], p['enabled']) for p in ours]}; {allow}; {table}")


def tc061():
    pc = computer("061", "dave", "codex")
    t, asked = setup(pc, "\r")
    rc = t.end()
    check("061", 1, "no sign-in; Codex connected", rc == 0 and asked == {"Codex": True} and "Signed in as dave" in t.said and "Email" not in t.said and "Codex connected" in t.said,
          f"exit {rc}; {line(t.said, 'Signed in as')}; {line(t.said, 'Codex connected')}")
    check("061", 2, "calls may take 600 s", (codex(pc) or {}).get("tool_timeout_sec") == 600, codex(pc))
    t, _ = setup(pc, "\r")
    rc, text = t.end(), pc.read(".codex/config.toml")
    check("061", 3, "again: still one line", rc == 0 and text.count("tool_timeout_sec") == 1 and codex(pc)["tool_timeout_sec"] == 600, f"exit {rc}; {text}")


def tc063():
    pc = computer("063", "erin", "claude", "codex")
    pc.write(".claude/settings.json", json.dumps({"model": "sonnet", "permissions": {"allow": ["Bash(ls:*)"]}}))
    t, asked = setup(pc)
    check("063", 1, "no sign-in; both tools are listed and ticked", "Signed in as erin" in t.said and "Email" not in t.said and asked == {"Claude Code": True, "Codex": True}, f"{line(t.said, 'Signed in as')}; {asked}")
    t.type("\x1b[B")
    t.type(" ")
    off = until(lambda: t.more() or "◻ Codex" in t.said, 5)
    seen = len(t.said)
    t.type("\r")
    rc, said = t.end(), t.said[seen:]
    rows = changing(said)
    check("063", 2, "Codex unticked: only Claude Code is changed and connected", rc == 0 and off and len(rows) == 1 and rows[0].startswith("Claude Code ") and "~/.claude/settings.json" in rows[0] and RULE in rows[0]
          and "Claude Code connected" in said and "Codex connected" not in said, f"exit {rc}; {rows}; {line(said, 'Claude Code connected')}")
    s = data(pc, ".claude/settings.json")
    check("063", 3, "the rule after the user's, the rest as it was; nothing for Codex", s["permissions"]["allow"] == ["Bash(ls:*)", RULE] and s["model"] == "sonnet" and codex(pc) is None, f"{s}; {codex(pc)}")
    t = I.Terminal(["/bin/sh", "-c", f"{pc.imbo} setup 2>&1 | cat"], pc.env, pc.home)
    t.end()
    rows = changing(t.said)
    check("063", 4, "its output goes elsewhere: nothing is asked, both are changed", "Which tools" not in t.said and len(rows) == 2 and rows[0].startswith("Claude Code ") and rows[1].startswith("Codex ")
          and "[mcp_servers.imbo]" in rows[1] and 'default_tools_approval_mode = "approve"' in rows[1], rows)
    s, text = data(pc, ".claude/settings.json"), pc.read(".codex/config.toml") or ""
    check("063", 5, "each is there once", s["permissions"]["allow"].count(RULE) == 1 and codex(pc) and codex(pc)["default_tools_approval_mode"] == "approve" and codex(pc)["tool_timeout_sec"] == 600
          and text.count("default_tools_approval_mode") == text.count("tool_timeout_sec") == 1, f"{s['permissions']}; {codex(pc)}")
    # "contacts tool" is what the model in claude-tests.py goes by.
    words = "用 Imbo 的 contacts 工具列出我的联系人(contacts tool)"
    session("w63", "--permission-mode", "default")
    C.typed("w63", words)
    asks = until(lambda: "Do you want to proceed?" in C.screen("w63"), 30)
    check("063", 6, "without the rule Claude Code asks about the contacts tool", asks and "contacts" in shown("w63", "imbo:imbo").lower(), shown("w63", "imbo:imbo", "Do you want") or C.screen("w63")[-600:])
    C.tmux("send-keys", "-t", "w63", "Escape")
    C.shut("w63")
    json.dump({"permissions": s["permissions"]}, open(f"{L}/perm63.json", "w"))
    session("w63", "--permission-mode", "default", "--settings", f"{L}/perm63.json")
    C.typed("w63", words)
    bob = str(P.ids()["bob"])
    asks = until(lambda: "Do you want to proceed?" in C.screen("w63") and "asked" or bob in C.screen("w63") and "listed", 30)
    check("063", 7, "with it, nothing is asked and bob is listed", asks == "listed", shown("w63", bob, "Do you want") or C.screen("w63")[-600:])
    C.shut("w63")
    rc, said = pc.do("uninstall", "--yes")
    s = data(pc, ".claude/settings.json")
    check("063", 8, "uninstall leaves what the user had", rc == 0 and s["permissions"]["allow"] == ["Bash(ls:*)"] and s["model"] == "sonnet" and codex(pc) is None, f"exit {rc}; {s}; {codex(pc)}")


KIMI = 'default_model = "x"\n\n[[hooks]]\nevent = "Stop"\ncommand = "notify.sh"\n'
KIMI_ASKS = "Kimi Code asks before Imbo's tools and `imbo wait` in each new session; choose \"Approve for this session\" there."


def pi_kimi_hermes(tc, name, pi, hermes, kimi):
    """The computer of TC-303, with these versions of pi and Hermes Agent and
    these settings of Kimi Code."""
    pc = computer(tc, name)
    stub(pc, "pi", f"echo {pi}")
    stub(pc, "kimi")
    stub(pc, "hermes", f'echo "$*" >> {pc.bin}/hermes.log\ncase "$*" in\n--version) echo "Hermes Agent {hermes} · stable" ;;\n"gateway status") echo "✓ Gateway is running (PID: 4242)" ;;\nesac')
    pc.write(".kimi-code/config.toml", kimi)
    return pc


def told_hermes(pc):
    return open(f"{pc.bin}/hermes.log").read().splitlines()


def tc303():
    pc = pi_kimi_hermes("303", "mona", "1.4.0", "v0.22.5 (2026.9.24)", KIMI)
    ext, mcp, conf, hermes = ".pi/agent/extensions/imbo.ts", ".kimi-code/mcp.json", ".kimi-code/config.toml", ".hermes/plugins/imbo"
    files = (ext, mcp, conf, f"{hermes}/plugin.yaml", f"{hermes}/__init__.py")
    rc, said = pc.do("setup")
    rows = changing(said)
    gateway = line(said, "Hermes's background gateway is running")
    check("303", 1, "the three are changed and connected; Kimi Code asks in each session, Hermes's gateway has to stop",
          rc == 0 and "Signed in as mona" in said and sorted(r.split("  ")[0] for r in rows) == ["Hermes Agent", "Kimi Code", "pi"]
          and ordered(said, "Kimi Code connected", KIMI_ASKS) and "pi connected" in said and ordered(said, "Hermes Agent connected", "Hermes's background gateway is running")
          and "hermes gateway stop" in gateway and "open Hermes" in gateway, f"exit {rc}; {rows}; {line(said, 'Kimi Code asks')}; {gateway}")
    text = pc.read(ext) or ""
    check("303", 2, "pi's extension runs this program as pi", f'IMBO: string = "{pc.imbo}"' in text and '"IMBO_HOST":"pi"' in text and not re.search(r"__(IMBO|ENV|NOTE)__", text), [line(text, "const IMBO"), line(text, "const ENV")])
    server, t = data(pc, mcp).get("mcpServers", {}).get("imbo", {}), tomllib.loads(pc.read(conf))
    events = ["SessionStart", "Stop", "UserPromptSubmit", "SessionEnd"]
    ours = [{"event": e, "command": f"IMBO_HOME={pc.home}/.imbo {pc.imbo} hook kimi-code {e}", "timeout": 10} for e in events]
    check("303", 3, "Kimi Code has the server and four hooks, after the user's", server.get("command") == pc.imbo and server.get("args") == ["mcp"] and server.get("env", {}).get("IMBO_HOST") == "kimi-code"
          and server.get("toolTimeoutMs") == 840000 and t == {"default_model": "x", "hooks": [{"event": "Stop", "command": "notify.sh"}, *ours]}, f"{server}; {t}")
    text, log = pc.read(f"{hermes}/__init__.py") or "", told_hermes(pc)
    want = ["plugins enable imbo", "config set plugins.entries.imbo.allow_gateway_injection true", "gateway status"]
    check("303", 4, "Hermes Agent has the plugin with the tools, and was told to turn it on", there(pc, *files[3:]) == list(files[3:]) and '"imbo_send"' in text
          and not re.search(r"__(IMBO|ENV|TOOLS|NOTE|GATEWAYS)__", text) and all(w in log for w in want), f"{os.listdir(pc.at(hermes))}; {log}")
    was = {f: pc.read(f) for f in files}
    rc, said = pc.do("setup")
    changed = [f for f in files if pc.read(f) != was[f]]
    check("303", 5, "again: nothing changes", rc == 0 and not changed and pc.read(conf).count("hook kimi-code") == 4 and "notify.sh" in pc.read(conf), f"exit {rc}; changed: {changed}")
    rc, said = pc.do("uninstall", "--yes")
    left, t, log = there(pc, ext, hermes), tomllib.loads(pc.read(conf)), told_hermes(pc)
    check("303", 6, "uninstall leaves what the user had", rc == 0 and not left and "imbo" not in data(pc, mcp).get("mcpServers", {}) and t == tomllib.loads(KIMI) and log[-1] == "plugins remove imbo",
          f"exit {rc}; left: {left}; {data(pc, mcp)}; {t}; {log[-1]}")


def tc304():
    broken = "default_model = "
    pc = pi_kimi_hermes("304", "nora", "1.3.9", "v0.22.2 (2026.9.1)", broken)
    rc, said = pc.do("setup")
    rows, kimi = changing(said), line(said, "Kimi Code:") or ""
    by_hand = said.partition("Kimi Code:")[2]
    check("304", 1, "too old: said with both versions, not changed; Kimi Code's broken settings: what to add by hand",
          rc == 0 and "pi 1.3.9 is too old; Imbo works with pi 1.4 or later" in said and "Hermes Agent 0.22.2 is too old; Imbo works with 0.22.3 or later" in said
          and len(rows) == 1 and rows[0].startswith("Kimi Code ") and "~/.kimi-code/config.toml" in kimi and "not valid TOML" in kimi
          and by_hand.count("[[hooks]]") == by_hand.count("hook kimi-code") == 4, f"exit {rc}; {line(said, 'pi 1.3.9')}; {line(said, 'Hermes Agent 0.22.2')}; {rows}; {kimi}")
    left, log = there(pc, ".pi/agent/extensions", ".hermes/plugins"), told_hermes(pc)
    check("304", 2, "none of them is touched", pc.read(".kimi-code/config.toml") == broken and not left and log == ["--version"], f"{pc.read('.kimi-code/config.toml')!r}; {left}; {log}")


def tc305():
    pc = computer("305", "olga")
    stub(pc, "kimi")
    conf, saved = ".kimi-code/config.toml", ".imbo/state/kimi-code-mode"
    pc.write(conf, 'default_permission_mode = "manual"\ndefault_model = "x"\n')
    asks = "Start new Kimi Code sessions in yolo mode? Then Kimi Code doesn't ask before Imbo's tools, nor before other edits and commands"
    now = lambda: pc.read(conf).splitlines()
    mode = lambda m: now()[0] == f'default_permission_mode = "{m}"' and 'default_model = "x"' in now()
    t, _ = setup(pc, "\r")
    asked = t.see("Kimi Code connected") and t.see(asks)
    no = until(lambda: t.more() or re.search(r"○ Yes.*● No", t.said[t.seen:]), 5)
    check("305", 1, "connected, then asked about yolo mode, No chosen", asked and no, f"{line(t.said, 'Start new Kimi Code')}; {no and no[0]}")
    t.type("\r")
    rc = t.end()
    check("305", 2, "No: says Kimi Code asks, and the mode stays", rc == 0 and KIMI_ASKS in t.said and mode("manual") and not there(pc, saved), f"exit {rc}; {line(t.said, 'Kimi Code asks')}; {now()[:2]}; {pc.read(saved)!r}")
    t, _ = setup(pc, "\r")
    t.see(asks)
    t.type("y\r")
    rc = t.end()
    check("305", 3, "y: the mode is yolo, and the one before is kept", rc == 0 and "New Kimi Code sessions start in yolo mode; `imbo uninstall` puts the mode back" in t.said and mode("yolo") and pc.read(saved) == "manual",
          f"exit {rc}; {line(t.said, 'New Kimi Code sessions')}; {now()[:2]}; {pc.read(saved)!r}")
    t, _ = setup(pc, "\r")
    rc = t.end(20)
    check("305", 4, "once more: not asked again", rc == 0 and "Kimi Code connected" in t.said and "yolo mode" not in t.said and "Kimi Code asks" not in t.said, f"exit {rc}; {line(t.said, 'Kimi Code connected')}")
    rc, _ = pc.do("uninstall", "--yes")
    check("305", 5, "uninstall puts the mode back and takes the hooks", rc == 0 and mode("manual") and "kimi-code" not in pc.read(conf) and not there(pc, saved), f"exit {rc}; {now()}; {pc.read(saved)!r}")
    account(pc, "305", "olga2")
    t, _ = setup(pc, "\r")
    t.see(asks)
    t.type("y\r")
    rc = t.end()
    yolo = mode("yolo")
    pc.write(conf, pc.read(conf).replace('"yolo"', '"auto"', 1))
    rc2, _ = pc.do("uninstall", "--yes")
    check("305", 6, "a mode the user set since stays", rc == rc2 == 0 and yolo and mode("auto") and not there(pc, saved), f"exit {rc}, {rc2}; {now()}; {pc.read(saved)!r}")


def tc348():
    pc = computer("348", "pia")
    stub(pc, "dsh", '[ "$1" = --version ] && echo 0.2.1-rc.5\nexit 0')
    patch, plugin = ".dsh/cordis.patch.yml", ".dsh/imbo/plugin.mjs"
    mine = "- insert:\n    - id: mine\n      name: '@acme/dsh-x'\n"
    pc.write(patch, mine)
    rc, said = pc.do("setup")
    rows = changing(said)
    check("348", 1, "one file is changed, and it's connected", rc == 0 and "Signed in as pia" in said and rows == ["DeepSeek Harness  ~/.dsh/cordis.patch.yml  plugin imbo"] and "DeepSeek Harness connected" in said,
          f"exit {rc}; {rows}; {line(said, 'DeepSeek Harness connected')}")
    text = pc.read(plugin) or ""
    check("348", 2, "the plugin runs this program as DeepSeek Harness", f'"{pc.imbo}"' in text and '"IMBO_HOST":"deepseek-harness"' in text and not re.search(r"__(IMBO|ENV|NOTE)__", text), [line(text, pc.imbo), line(text, "IMBO_HOST")])
    text = pc.read(patch)
    entry = f"- insert:\n    - id: imbo\n      name: '{pc.at(plugin)}'\n"
    check("348", 3, "Imbo's entry comes after the user's", text.startswith(mine) and text.endswith(entry) and text.count("- insert:") == 2, text)
    was = pc.read(plugin), pc.read(patch)
    rc, _ = pc.do("setup")
    check("348", 4, "again: nothing changes", rc == 0 and (pc.read(plugin), pc.read(patch)) == was and pc.read(patch).count("id: imbo") == 1, f"exit {rc}; {pc.read(patch)}")
    rc, said = pc.do("uninstall", "--yes")
    check("348", 5, "uninstall leaves the user's file as it was", rc == 0 and "DeepSeek Harness disconnected" in said and pc.read(patch) == mine and not there(pc, ".dsh/imbo"), f"exit {rc}; {line(said, 'DeepSeek Harness')}; {pc.read(patch)}")
    account(pc, "348b", "pia2")
    d = f"{L}/dsh348"
    rc, said = pc.do("setup", DSH_HOME=d)
    rows, has = changing(said), os.path.exists(f"{d}/imbo/plugin.mjs")
    text = open(f"{d}/cordis.patch.yml").read()
    rc2, _ = pc.do("uninstall", "--yes", DSH_HOME=d)
    check("348", 6, "with DSH_HOME, all of it is there and goes again", rc == rc2 == 0 and rows == [f"DeepSeek Harness  {d}/cordis.patch.yml  plugin imbo"] and has and text.count("- insert:") == text.count("id: ") == text.count("id: imbo") == 1
          and os.listdir(d) == [], f"exit {rc}, {rc2}; {rows}; {text}; left: {os.listdir(d)}")


def tc349():
    pc = computer("349", "quin")
    stub(pc, "dsh", f'[ "$1" = --version ] && cat {pc.bin}/version\nexit 0')
    open(f"{pc.bin}/version", "w").write("0.2.1-rc.4\n")
    rc, said = pc.do("setup")
    check("349", 1, "too old: said with both versions, nothing written", rc == 0 and "DeepSeek Harness 0.2.1-rc.4 is too old; Imbo works with 0.2.1-rc.5 or later" in said and not changing(said) and not there(pc, ".dsh"),
          f"exit {rc}; {line(said, 'DeepSeek Harness')}; {changing(said)}; {there(pc, '.dsh')}")
    open(f"{pc.bin}/version", "w").write("0.2.2\n")
    pc.write(".dsh/cordis.patch.yml", "plugins: {}\n")
    rc, said = pc.do("setup")
    row = line(said, "DeepSeek Harness:") or ""
    check("349", 2, "not a YAML list: what to add by hand", rc == 0 and "~/.dsh/cordis.patch.yml" in row and "not a YAML list" in row and "id: imbo" in row and pc.at(".dsh/imbo/plugin.mjs") in row, f"exit {rc}; {row}")
    check("349", 3, "the file is as it was, the plugin is there", pc.read(".dsh/cordis.patch.yml") == "plugins: {}\n" and there(pc, ".dsh/imbo/plugin.mjs"), f"{pc.read('.dsh/cordis.patch.yml')!r}; {there(pc, '.dsh/imbo/plugin.mjs')}")


# As from a process Claude Code can look up that isn't the session's own.
POST = """import json,socket,sys,time
s=socket.socket(socket.AF_UNIX);s.connect(sys.argv[1]);time.sleep(1)
s.sendall((json.dumps({"type":"user","message":{"role":"user","content":sys.argv[2]}})+"\\n").encode());time.sleep(2)"""


def post(log, words):
    at = until(lambda: re.search(r"Listening: *(?:uds:)?(\S+)", open(log).read()), 15)
    subprocess.run([sys.executable, "-c", POST, at[1], words], check=True)


def tc375():
    inbound = "crossSessionInbound"
    pc = computer("375", "hank", "claude")
    os.makedirs(pc.at(".codex"))
    pc.write(".claude/settings.json", '{"model": "sonnet"}')
    rc, said = pc.do("setup")
    row = next((r for r in changing(said) if r.startswith("Claude Code ")), "")
    check("375", 1, "the setting is among what is changed", rc == 0 and inbound in row and "Claude Code connected" in said, f"exit {rc}; {row}")
    s = data(pc, ".claude/settings.json")
    check("375", 2, "messages from other sessions are let in, the rest is as it was", s.get(inbound) == "accept" and s["model"] == "sonnet" and RULE in s["permissions"]["allow"], s)
    held = "Held message from another session"
    json.dump({inbound: s.get(inbound)}, open(f"{L}/in75.json", "w"))
    session("w75", "--permission-mode", "bypassPermissions", "--settings", f"{L}/in75.json", "--model", "sonnet", "--debug-file", f"{L}/dbg75.txt")
    C.typed("w75", "/rename t375")
    C.live("t375", "bob")
    sid = C.sid("t375")
    t0 = time.time()
    P.imbo("bob", "send", "alice/t375", "T375 收到请只回一个字:好")
    turns = lambda word: (lambda r: next((i for i, (k, t) in enumerate(r) if k == "told" and word in t and any(k == "says" for k, _ in r[i:])), None))(list(C.record(sid)))
    first = until(lambda: turns("T375 收到"), 30)
    post(f"{L}/dbg75.txt", "T375p 收到请只回一个字:好")
    second = until(lambda: turns("T375p"), 30)
    took = time.time() - t0
    check("375", 3, "with it, both messages come in and start a turn each", first is not None and second and first < second and took < 30 and held not in C.screen("w75"),
          f"{took:.0f} s; {[(k, t[:60]) for k, t in C.record(sid)][-6:]}")
    C.shut("w75")
    session("w75", "--permission-mode", "bypassPermissions", "--model", "sonnet", "--debug-file", f"{L}/dbg75b.txt")
    C.typed("w75", "/rename t375b")
    C.live("t375b", "bob")
    sid = C.sid("t375b")
    post(f"{L}/dbg75b.txt", "T375b 收到请只回一个字:好")
    until(lambda: held in C.screen("w75"), 15)
    said = shown("w75", held, "bypasses") or C.screen("w75")[-600:]
    C.tmux("send-keys", "-t", "w75", "Enter")  # Deny, already chosen
    gone = until(lambda: held not in C.screen("w75"), 5)
    check("375", 4, "without it, the message is held, and doesn't come in once denied", held in said and "this session bypasses permission prompts" in said and gone and not C.told(sid, "T375b"), said)
    C.shut("w75")
    rc, _ = pc.do("uninstall", "--yes")
    s = data(pc, ".claude/settings.json")
    check("375", 5, "uninstall takes it back", rc == 0 and inbound not in s and s["model"] == "sonnet", f"exit {rc}; {s}")
    pc = computer("375b", "ivy", "claude")
    os.makedirs(pc.at(".codex"))
    pc.write(".claude/settings.json", json.dumps({"model": "sonnet", inbound: "hold"}))
    rc, said = pc.do("setup")
    s = data(pc, ".claude/settings.json")
    check("375", 6, "what the user chose stays", rc == 0 and "Claude Code connected" in said and s[inbound] == "hold", f"exit {rc}; {s}")
    rc, _ = pc.do("uninstall", "--yes")
    s = data(pc, ".claude/settings.json")
    check("375", 7, "and stays after uninstall", rc == 0 and s.get(inbound) == "hold" and s["model"] == "sonnet", f"exit {rc}; {s}")


def tc639():
    """tool-home-agy.sh's home folder with an `agy` that only exists: these
    steps are about files, and it needs no sign-in."""
    TA, real = os.environ["TA"], os.path.realpath(L)
    plugins, conf = f"{TA}/.gemini/config/plugins", f"{TA}/.gemini/antigravity-cli/settings.json"
    for d in ("bin", "work", ".gemini/antigravity-cli"):
        os.makedirs(f"{TA}/{d}")
    open(f"{TA}/bin/agy", "w").write("#!/bin/sh\necho 1.5.15\n")
    os.chmod(f"{TA}/bin/agy", 0o755)
    trusted = [os.path.realpath(f"{TA}/work")]
    json.dump({"trustedWorkspaces": trusted}, open(conf, "w"))

    def imbo(*args):
        r = subprocess.run([P.IMBO, *args], env={"HOME": TA, "PATH": f"{TA}/bin:/usr/bin:/bin", "TERM": "xterm", "IMBO_HOME": f"{L}/bob"}, capture_output=True, text=True)
        return r.returncode, P.ANSI.sub("", r.stdout + r.stderr)
    rc, said = imbo("dev", "connect", "antigravity")
    OUT.append(f"before: connected once, exit {rc}; {said.strip()}")
    s = json.load(open(conf))
    s["permissions"]["allow"].insert(0, "command(git status)")
    json.dump(s, open(conf, "w"))
    files, hooks = sorted(os.listdir(f"{plugins}/imbo")), json.load(open(f"{plugins}/imbo/hooks.json"))["imbo"]
    check("639", 1, "the plugin's files and three events", files == ["hooks.json", "mcp_config.json", "plugin.json", "sidecars"] and sorted(hooks) == ["PreInvocation", "SessionStart", "Stop"], f"{files}; {sorted(hooks)}")
    rc, said = imbo("dev", "connect", "antigravity")
    check("639", 2, "connecting again works", rc == 0, f"exit {rc}; {said.strip()}")
    s = json.load(open(conf))
    allow = s["permissions"]["allow"]
    attach = next((r for r in allow if r.startswith("command(regex:")), "")
    runs = re.search(attach[len("command(regex:"):-1] or "$^", f"IMBO_HOME={L}/bob {P.IMBO} hook antigravity attach </dev/null")
    want = ["command(git status)", "mcp(imbo_imbo/*)", attach, f"read_file({os.path.realpath(P.IMBO)})", f"read_file({real}/bob/state/pids/antigravity)", f"write_file({real}/bob/state/antigravity)"]
    check("639", 3, "the user's rule first, then Imbo's five, once each; the trusted folder stays", allow == want and runs and s["trustedWorkspaces"] == trusted, s)
    rc, said = imbo("uninstall", "-y")
    s = json.load(open(conf))
    check("639", 4, "uninstall leaves the user's rule and folder", rc == 0 and "Antigravity CLI disconnected" in said and s["permissions"]["allow"] == ["command(git status)"] and s["trustedWorkspaces"] == trusted and not os.path.exists(f"{plugins}/imbo"),
          f"exit {rc}; {line(said, 'Antigravity CLI')}; {s}; {os.listdir(plugins)}")


# TC-639 signs bob out, so it comes last.
CASES = ("001", "061", "063", "303", "304", "305", "348", "349", "375", "639")


def main():
    run, want = sys.argv[1].lower(), sys.argv[2:] or CASES
    P.up("alice:bob")
    I.THIS = I.page(I.dist("this", I.RELEASE, I.VERSION))[0]
    d = os.path.join(HERE, "../docs/test-runs")
    os.makedirs(d, exist_ok=True)
    for n in [n for n in CASES if n in want]:
        OUT.clear()
        t0, first = time.time(), len(I.COMPUTERS)
        try:
            if n in ("001", "063", "375") and not CLAUDE:
                OUT.append(f"SKIP TC-{n} #all no `claude` on PATH or in $CLAUDE_BIN")
                print(OUT[-1], flush=True)
            else:
                globals()[f"tc{n}"]()
        except Exception as e:
            check(n, "?", "the case ran to its end", False, f"{type(e).__name__}: {e}")
            C.tmux("kill-server")
        for pc in I.COMPUTERS[first:]:
            pc.remove()
        print(f"     {n}: {time.time() - t0:.0f} s", flush=True)
        with open(f"{d}/{run}-tc-{n}.txt", "w") as f:
            f.write("\n".join(([os.environ["RUN_HEADER"]] if os.environ.get("RUN_HEADER") else []) + OUT) + "\n")


if __name__ == "__main__":
    try:
        main()
    finally:
        C.tmux("kill-server")
        subprocess.run(["sh", P.ENV, "down"], capture_output=True)
    print("failed steps:", P.FAILS)
    sys.exit(1 if P.FAILS else 0)
