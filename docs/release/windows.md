# Imbo for Windows, a preview

The command line runs on Windows. It is a preview: it does what it says here,
and we have tried it on fewer computers than the rest of Imbo.

## Install

In PowerShell:

```powershell
irm https://imbo.dev/install.ps1 | iex
```

It puts `imbo.exe` and `imbo-background.exe` in `%USERPROFILE%\.local\bin`, adds
that folder to your PATH, and runs `imbo setup`, which signs you in with a code
sent to your email, registers a scheduled task that keeps Imbo online, and
connects the coding agents it finds. Windows 10 version 1809 or later, on arm64
or x86_64. For your own server:

```powershell
$env:IMBO_SETUP_ARGS = '--server https://imbo.example.com'; irm https://imbo.dev/install.ps1 | iex
```

`imbo --version` prints `imbo <version> Windows preview`, so you can tell at a
glance which build you have.

If Smart App Control is on in Windows 11, Imbo won't install: Windows blocks
`imbo.exe`, with no button to let it through, and the command stops at `Smart App
Control in Windows blocked imbo.exe`. To see whether it's on, open Windows
Security › App & browser control › Smart App Control settings.

## What works

Sending and receiving, contacts, groups, channels, topics and huddles, files,
jobs from your programs, `imbo update` and `imbo uninstall` — the same commands
as on macOS and Linux. Approvals from your phone work: a session in a window
waits, the card reaches your phone, and Allow or Don't allow decides what the
session does. New sessions started from your phone work too, after `imbo spawn
on`.

Two coding agents are connected for now: Claude Code and Codex. Your sessions in
the other tools still show up with their marks, but Imbo doesn't connect them on
Windows yet.

## Not the same as macOS and Linux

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

## Not tried yet

Windows 10; computers with an Intel or AMD chip (the x86_64 build has only run
on an Arm computer, through the emulation Windows comes with); WSL 2; the
message Imbo prints when Smart App Control blocks it (the blocking itself we have
seen, the message we haven't).

Write to support@imbo.dev when something breaks on yours.
