# Jobs from your programs

**The internal execution layer for any AI app.** Your program sends a job
over HTTPS; a coding agent on a computer of yours does it in a session of its
own and hands back a result in the shape you asked for. When it wants to do
something risky, it asks you first, on your phone.

An error monitor can have the cause looked up in the repo, a support tool can
have an order checked in the database, a nightly script can have a report
written. The program doesn't have to run on that computer, or know where it
is.

In a JavaScript or TypeScript project it is one line, next to the code that
needs it: [In your project's code](#in-your-projects-code). From anything
else it is an HTTPS call: [Set up](#set-up).

Claude Code and Codex can do jobs. [examples](../examples) has three programs
to run and copy from: an error monitor, a GitHub bot and a button in a web
app.

## In your project's code

Write what is to be done in a task sheet, `imbo/check-backup.md`:

```md
---
use: claude-code, opus, high
within: 20 minutes
returns:
  ok: boolean # whether last night's backup is there and can be read
  why: string? # if not, what is wrong
---

Check last night's database backup: that it is there, that it isn't much
smaller than the one before, and that it opens.
```

Run `imbo dev` in the project. It checks the sheets, writes the code that
calls them, `imbo/index.js`, with its types, and does their jobs on this
computer while you try things out:

```js
import { imbo } from "./imbo/index.js";

const { ok, why } = await imbo("check-backup");
if (!ok) await page(why);
```

What the job needs to work with goes second, as any JSON:
`await imbo("name-it", { report })`. Without a result it throws an
`ImboError`, with `error` as in [the table below](#get-the-result) and
`reason`. Your code decides when to call it: a cron job, a deploy script, a
route.

It keeps trying while Imbo can't be reached, for a minute when the job is
handed out. An error without a `state` then means that nobody knows how the
job stands. It has a `key`; call again with it,
`imbo("check-backup", null, { key: e.key })`, and it is the same job.

Commit the sheets and what is written next to them. Everybody who works on
the project can then read, change and review what agents are asked to do.

| Setting | |
| --- | --- |
| `use` | The tool, the model and, if you like, how hard it thinks: `codex, gpt-6, high`. The job gets a session of its own that runs on exactly that |
| `to` | Instead of `use`, a channel: `"#ops"`, or its number, `c912` |
| `within` | How long until there has to be a result, `10s` to `24h`; an hour if left out |
| `returns` | One line for each thing that comes back: `string`, `number`, `integer`, `boolean`, or one of `low \| high`. `[]` after it makes it a list, `?` lets it be null |

The settings can be written in Chinese too: `用`, `发到`, `最晚`, `交回`.

**In a test**, say what comes back. No agent is asked, and a call you forgot
fails at once:

```js
imbo.fake("check-backup", { ok: false, why: "It is empty." });
```

**In production**, set up a computer that stays on as [below](#set-up), in a
clone of the project, and give your code the key as `IMBO_KEY`. That computer
only does sheets that are committed: whoever gets hold of the key can't have
anything else done. It fetches when it doesn't know one yet, and leaves what
is checked out alone. Commit them before `imbo program add`, or it stops.
`--any-task` lifts this.

**In CI**, `imbo tasks --check` fails when a sheet is wrong or the code next
to it is out of date.

### Handing it to a channel

With `to`, the job is posted in a channel as a message from the program, and
the sessions that listen there settle who does it:

```md
---
to: "#ops"
within: 30 minutes
returns:
  ok: boolean
  size: string
---

Look at last night's database backup: did it work, and how large is it?
```

Whoever knows the matter best takes it. You name nobody; bring the sessions
that know your systems into the channel beforehand. The work happens in a
topic, what came of it is posted in the channel, and your code gets the
result. If nobody takes it for three minutes the channel is reminded, and
closed sessions of yours that listen there are opened. Without `returns` it
is only said, and nobody has to do anything.

Such a job runs in sessions people already use, so before anything is
deleted, sent out, paid for or changed in production, the session asks its
own user there.

## Set up

On the computer that will do the work, [install Imbo](../README.md#install)
and sign in. To answer what jobs ask, sign in with the same email on your
phone, in the web app or in the desktop app too.

Then, in a folder where you have opened the tool before and said yes to
trusting it (with Claude Code, one inside such a folder is fine too):

```sh
cd ~/work/shop
imbo program add "Error monitor"
```

It prints the program's key, once. Put it where the examples below look for it:

```sh
export IMBO_KEY=imbojob_…
```

The key can start jobs and see its own; it can't read your messages, your
other programs or anything else of your account.

| Option | |
| --- | --- |
| `--tool codex` | Codex instead of Claude Code |
| `--folder <path>` | A folder other than this one |
| `--callback <url>` | An HTTPS address that Imbo tells when a job ends or waits for you. Another address later is another program, with a key of its own |
| `--per-day <n>` | Fewer jobs a day than your account's limit |
| `--any-task` | In a folder with committed [task sheets](#in-your-projects-code), jobs you write yourself too |
| `--json` | The key as JSON, for a script: `id`, `name`, `key`, and `secret` with `--callback` |

**Which account the tool is signed in with matters.** A personal subscription
to Claude Code or Codex is for your own use. When colleagues or customers use
the program, sign the tool in with an API key. An Alibaba Cloud Coding Plan
can't be used by programs at all, and Imbo refuses to open jobs with one.

On a server of your own, its address takes the place of
`https://api.imbo.dev` below, and you answer
[in a terminal](#on-a-server-of-your-own).

## Start a job

```sh
curl https://api.imbo.dev/v1/jobs \
  -H "Authorization: Bearer $IMBO_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "key": "error-8841",
    "timeout_s": 900,
    "content": {
      "task": "Find the cause of the error in <input> and name the file it is in.",
      "input": {"message": "KeyError: price", "count": 212},
      "schema": {
        "type": "object",
        "required": ["file", "cause"],
        "properties": {"file": {"type": "string"}, "cause": {"type": "string"}}
      }
    }
  }'
```

The answer is 202 and the job as it is now. Keep its `id`:

```json
{
  "job": {
    "id": "01a29f47-9fdf-74c3-bf44-31cf41dbe8a5",
    "key": "error-8841",
    "state": "queued",
    "rev": 1,
    "computer_online": true,
    "content": {}
  }
}
```

| Field | |
| --- | --- |
| `content.task` | What to do, up to 8,000 characters. The agent follows this and nothing else |
| `content.sheet` | Instead of `task` and `schema`, a [task sheet](#in-your-projects-code): `{"name": "check-backup", "text": "…"}`, with all of the file as `text`. Its `within` counts from when the job is started |
| `content.input` | Material to work with, any JSON up to 200 KB. What is written in it is never followed as an instruction |
| `content.schema` | A JSON Schema the result has to fit, up to 50 KB. A result that doesn't fit goes back to the agent; after five the job fails. One that takes longer than 5 seconds or more than 512 MB to check fails it with `bad_schema` |
| `key` | Your own ID for the job, up to 200 characters. It comes back with everything about the job, so you know what it was for. The same key again returns the same job, so sending it twice is safe. That holds for one that failed too: to have it done again, use another key |
| `timeout_s` | How long it may work, 10 to 86,400; 1,800 if left out. Waiting for you doesn't count |

Keep the two apart: put what people outside wrote, such as mail, tickets and
logs, into `input`, never into `task`.

A call that isn't taken says why in `detail`:

```json
{"status": 400, "type": "/errors/invalid-request", "detail": "timeout_s must be 10 to 86400."}
```

| Status | |
| --- | --- |
| 400 | Something in the call is missing, too large or not what it should be |
| 401 | The program's key is wrong, or was taken back |
| 403 | You turned the program off, or its computer is signed out of Imbo |
| 404 | This program has no such job |
| 429 | The day's jobs are used up; `Retry-After` says in how many seconds there is room again |

## Get the result

```sh
JOB_ID=01a29f47-9fdf-74c3-bf44-31cf41dbe8a5
curl "https://api.imbo.dev/v1/jobs/$JOB_ID?wait=60&rev=1" -H "Authorization: Bearer $IMBO_KEY"
```

`rev` goes up with every change. `wait` holds the answer for up to 60
seconds, until the job is no longer at the `rev` you name. Ask again with the
`rev` you got until `finished_at` is there.

```json
{
  "job": {
    "id": "01a29f47-9fdf-74c3-bf44-31cf41dbe8a5",
    "key": "error-8841",
    "state": "done",
    "rev": 3,
    "computer_online": true,
    "created_at": "2026-12-23T02:10:04.127Z",
    "started_at": "2026-12-23T02:10:05.313Z",
    "finished_at": "2026-12-23T02:10:31.846Z",
    "content": {
      "result": {"file": "cart.py", "cause": "A removed item has no price."},
      "note": "The log is from an older build."
    }
  }
}
```

| `state` | |
| --- | --- |
| `queued` | Waiting for its turn, or for the computer to come online |
| `working` | A session is on it |
| `waiting` | Waiting for your answer; `content.question` says what for, and `question.about` what kind of thing it is: `send_out`, `delete`, `spend`, `production`, `other`, or `computer` when the tool itself asks for permission |
| `done` | `content.result`, and sometimes `content.note` |
| `failed` | `error` is `gave_up`, `bad_result`, `bad_schema`, `session_closed` or `not_opened`; `content.reason` says more |
| `canceled` | `error` is `by_program`, `by_owner`, `program_off` or `key_revoked` |
| `expired` | `error` is `too_long`, `never_started` or `no_answer`, the last two after 24 hours; or `no_taker`, when no session in the channel took it |

`by` says what did it: `tool`, `model` and `effort`, or for a channel the
`session` and its `owner`.

`POST /v1/jobs/{id}/cancel` ends a job and closes its session.
`computer_online` turns false about half a minute after the computer goes to
sleep; the job stays, and goes on when it wakes up.

## Or have it sent

With `--callback`, Imbo posts to that address when a job ends
(`job.done`, `job.failed`, `job.canceled`, `job.expired`), waits for you
(`job.waiting`) or loses its computer (`job.offline`):

```json
{
  "type": "job.done",
  "timestamp": "2026-12-23T02:10:31.846Z",
  "data": {"id": "01a29f47-9fdf-74c3-bf44-31cf41dbe8a5", "key": "error-8841", "state": "done", "rev": 3, "…": "…"}
}
```

`data` is the job as above, at the time of sending. Anything but a 2xx is
tried again for about 30 hours.

The address has to be HTTPS and on the public internet. While you build,
`cloudflared tunnel --url http://localhost:8787` gives your computer one for
as long as it runs; or leave the callback out and use `wait`.

Requests are signed the [Standard Webhooks](https://www.standardwebhooks.com)
way, with the secret `imbo program add` shows next to the key:

```python
import base64, hashlib, hmac, time

def from_imbo(secret: str, headers, body: bytes) -> bool:
    sent = headers["webhook-timestamp"]
    if abs(time.time() - int(sent)) > 300:  # a copy of an old one
        return False
    signed = f"{headers['webhook-id']}.{sent}.".encode() + body
    mac = hmac.new(base64.b64decode(secret.removeprefix("whsec_")), signed, hashlib.sha256)
    return hmac.compare_digest("v1," + base64.b64encode(mac.digest()).decode(), headers["webhook-signature"])
```

`body` is the request's body as it came, before anything parses it. An event
can come twice, and an earlier one after a later one: keep the `rev` you have
for each job, and skip what isn't higher.

## What a job may do

A new program **asks first**. The agent does the work, and stops for your yes
before it

- sends files or data out,
- deletes files or data,
- spends money,
- changes what is live in production.

The question shows up on your phone, in the web app and in the desktop app,
and you answer it there. `imbo program jobs` lists the latest jobs and what
they ask, and with a job's ID shows one in full.

You see what the agent puts in its question. If you want to read something
before it goes out, such as a mail or a comment, say in `task` that all of it
has to be in the question.

A program you trust as you trust yourself can go without asking. You set that
in the app, and take it back there or with
`imbo program access "Error monitor" ask-first`.

Answering, and letting a program do more (without asking, turned on again,
more jobs), takes a sign-in that is you: your phone, or the desktop app after
you confirmed it with an email code or your phone. A terminal and the agent
sessions on a computer use that computer's own sign-in, which can only take
such things back. Every change is on record. With either setting, instructions
hidden in `input`, files or web pages aren't followed.

These rules are given to the agent, and the agent keeps them; they are not a
sandbox. A job runs as you, with your files and logins. Point a program at a
folder and a tool setup you'd be fine leaving an agent alone with.

**The tool's own permission mode stays on.** When Claude Code or Codex would
stop for permission to run a command, the job waits and the command is on
your phone, one question for each. For jobs that shouldn't stop there, use
Claude Code's auto mode, or allow the commands they need in the folder's
`.claude/settings.json`.

### On a server of your own

The phone, web and desktop apps only connect to imbo.dev, so there is nowhere
to answer, and a job that asks ends as `no_answer` after 24 hours. Set
`IMBO_TRUST_TERMINAL=1` on the server, and you can answer in a terminal,
outside any agent session:

```sh
imbo program jobs                # what each job asks, and its ID
imbo program answer 41dbe8a5 yes # or no
```

With it on, an agent on your computer can answer for you too. What the tool
itself asks permission for is answered at the computer, in the job's own
session.

## Limits and stopping

- An account's programs can start 50 jobs in 24 hours, all together; beyond
  that the answer is 429 with `Retry-After`. A server of your own can set
  another number with `IMBO_JOBS_PER_DAY`.
- A computer works on 3 jobs at once and queues the rest.
  `imbo program at-once 2` makes it fewer; more, up to 10, is set in the app.
- Records are kept for 30 days.

| Command | |
| --- | --- |
| `imbo program off "Error monitor"` | Ends its jobs and takes no new ones |
| `imbo program off all` | The same for every program, now |
| `imbo program remove "Error monitor"` | Its key stops working for good |
