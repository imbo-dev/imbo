# Imbo for Windows, a preview

The app and the command line run on Windows 10 version 1809 or later, on Intel,
AMD and Arm chips. They are a preview: they do what it says here, and we have
tried them on fewer computers than the rest of Imbo.

## Install the app

Download the installer: [Intel or AMD chip](https://github.com/imbo-dev/imbo/releases/latest/download/Imbo-windows-x86_64.exe) ·
[Arm chip](https://github.com/imbo-dev/imbo/releases/latest/download/Imbo-windows-aarch64.exe).

It isn't signed yet, so Windows warns you before it runs:

1. In Edge's downloads, point at the file, click "…" and choose "Keep". On the
   card that opens, click the small arrow next to "Delete" and choose "Keep
   anyway".
2. Double-click the file. In the blue window, click "More info", then "Run
   anyway".

It installs for you alone, without administrator rights, in
`%LOCALAPPDATA%\Programs\Imbo`, and opens. Sign in with the code sent to your
email, then connect your coding agents. The app brings the command line
with it, in `%USERPROFILE%\.local\bin`. To type `imbo` in PowerShell, run the
command below once: it adds that folder to your PATH.

## Install the command line alone

In PowerShell:

```powershell
irm https://imbo.dev/install.ps1 | iex
```

It puts `imbo.exe` and `imbo-background.exe` in `%USERPROFILE%\.local\bin`, adds
that folder to your PATH, and runs `imbo setup`, which signs you in with a code
sent to your email, registers a scheduled task that keeps Imbo online, and
connects the coding agents it finds. For your own server:

```powershell
$env:IMBO_SETUP_ARGS = '--server https://imbo.example.com'; irm https://imbo.dev/install.ps1 | iex
```

`imbo --version` prints `imbo <version> Windows preview`, so you can tell at a
glance which build you have.

## Smart App Control

If Smart App Control is on in Windows 11, neither the app nor the command line
installs: Windows blocks them, with no button to let them through, and the
command stops at `Smart App Control in Windows blocked imbo.exe`. To see whether
it's on, open Windows Security › App & browser control › Smart App Control
settings. If it goes on after you installed the app, the app still opens, but it
can't update.

## What works

The app does what the Mac app does: chats, search, photos and videos, approvals,
sessions on all your computers, `imbo://` links, light and dark. Close the window
and it stays in the tray. You can reply from a notification, and it updates
itself. Shortcuts use Ctrl where the Mac uses ⌘: search is Ctrl+K.

The command line has the same commands as on macOS and Linux: sending and
receiving, contacts, groups, channels, topics and huddles, files, jobs from your
programs, `imbo update` and `imbo uninstall`.

Approvals from your phone work: a session in a window waits, the card reaches
your phone, and Allow or Don't allow decides what the session does. New sessions
started from your phone work too, after `imbo spawn on`.

Three coding agents are connected for now: Claude Code, Codex and the Antigravity
app. Your sessions in the other tools still show up with their marks, but Imbo
doesn't connect them on Windows yet; that includes `agy`, Antigravity's command
line. Of Claude Code and Codex we tried the command lines; the ones inside the
Claude and ChatGPT apps, and the extensions in editors, we haven't.

## WSL 2

Agents you run inside WSL 2 need Imbo in there too. Install it with the Linux
command, in your Linux window:

```sh
curl -fsSL https://imbo.dev/install | sh
```

WSL shuts down about 15 seconds after you close its last window, and Imbo goes
offline with it. To keep it online:

1. Open WSL Settings from the Start menu, turn on Optional Features › Keep WSL
   running, and choose "Shutdown WSL now". If the switch isn't there, run
   `wsl --update` first.
2. Open your Linux window once. You can close it again. Do the same after you
   restart Windows.

## Not the same as macOS and Linux

- **iPhone photos in HEIC need two extensions from the Microsoft Store**: HEIF
  Image Extensions, which is free, and HEVC Video Extensions, which isn't.
- **Ending a session from your phone only works for the ones Imbo opened.** A
  session you started in a window yourself keeps running, and your phone says to
  end it at that computer. Windows has no way to ask a console program to close.
- **Close your sessions before deleting the program.** `imbo uninstall` stops the
  background daemon and signs this computer out, then prints the command that
  deletes the program and `~/.imbo`. Windows won't delete a program that is
  running, and an open Claude Code or Codex session is running `imbo.exe` as its
  MCP server.
- **`imbo update` goes by the proxy set in Windows**, as the installer does, and
  by `http_proxy` and `https_proxy` when you set them yourself. Imbo's own
  connection to the server doesn't use a proxy, on any system.

## Uninstall

1. In the app, open Settings › Account and sign out with "Also delete the messages
   on this device" ticked.
2. In Windows, open Settings › Apps › Installed apps and uninstall Imbo. If the
   app brought the command line, your coding agents are disconnected and the
   background daemon stops within about 10 minutes.
3. To delete the command line too, close your sessions and run
   `& "$HOME\.local\bin\imbo.exe" uninstall` in PowerShell, then the command it
   prints.

## Tried on

- **The app**, on Windows 11 with an Arm chip: installing, signing in, chats,
  photos, videos, notifications and updating itself. On Windows Server 2025 with
  an Intel or AMD chip, only installing, opening, updating and uninstalling.
- **The command line**, on Windows 11 with an Arm chip and on Windows Server 2025
  with Intel and AMD chips: all that What works says about it.
- **The Antigravity app** 2.43.1, on Windows Server 2025 with an Intel chip:
  connecting, messages both ways, reopening it and disconnecting.
- **In WSL 2**, with Ubuntu 26.04 on Windows Server 2025: installing, messages,
  files and Claude Code.

Not tried yet: Windows 10, and Windows 11 on an Intel or AMD chip.

Write to support@imbo.dev when something breaks on yours.
