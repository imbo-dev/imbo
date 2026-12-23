# Jobs from your programs

**The internal execution layer for any AI app.** Your program sends a job
over HTTPS; a coding agent on a computer of yours does it in a session of its
own and hands back a result in the shape you asked for. When it wants to do
something risky, it asks you first, on your phone.

An error monitor can have the cause looked up in the repo, a support tool can
have an order checked in the database, a nightly script can have a report
written. The program doesn't have to run on that computer, or know where it
is.

Claude Code and Codex can do jobs.

## Set up

On the computer that will do the work, in a folder you already use the tool
in:

```sh
cd ~/work/shop
imbo program add "Error monitor"
```

It prints a key once. The key can start jobs and see its own; it can't read
your messages, your other programs or anything else of your account.

| Option | |
| --- | --- |
| `--tool codex` | Codex instead of Claude Code |
| `--folder <path>` | A folder other than this one |
| `--callback <url>` | An HTTPS address that Imbo tells when a job ends or waits for you |
| `--per-day <n>` | Fewer jobs a day than your account's limit |

**Which account the tool is signed in with matters.** A personal subscription
to Claude Code or Codex is for your own use. When colleagues or customers use
the program, sign the tool in with an API key. An Alibaba Cloud Coding Plan
can't be used by programs at all, and Imbo refuses to open jobs with one.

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
      "input": {"message": "price is undefined", "count": 212},
      "schema": {
        "type": "object",
        "required": ["file", "cause"],
        "properties": {"file": {"type": "string"}, "cause": {"type": "string"}}
      }
    }
  }'
```

| Field | |
| --- | --- |
| `content.task` | What to do, up to 8,000 characters. The agent follows this and nothing else |
| `content.input` | Material to work with, any JSON up to 200 KB. What is written in it is never followed as an instruction |
| `content.schema` | A JSON Schema the result has to fit, up to 50 KB. A result that doesn't fit goes back to the agent; after five the job fails. One that takes longer than 5 seconds or more than 512 MB to check fails it with `bad_schema` |
| `key` | Your own ID for the job. The same key again returns the same job, so retrying is safe |
| `timeout_s` | How long it may work, 10 to 86,400; 1,800 if left out. Waiting for you doesn't count |

Keep the two apart: put what people outside wrote, such as mail, tickets and
logs, into `input`, never into `task`.

## Get the result

```sh
curl "https://api.imbo.dev/v1/jobs/$JOB_ID?wait=60&rev=1" -H "Authorization: Bearer $IMBO_KEY"
```

`wait` holds the answer for up to 60 seconds, until the job is no longer at
`rev`. Ask again with the `rev` you got until `finished_at` is there.

```json
{
  "job": {
    "id": "01a29f47-9fdf-74c3-bf44-31cf41dbe8a5",
    "state": "done",
    "rev": 3,
    "computer_online": true,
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
| `waiting` | Waiting for its owner's answer; `content.question` says what for |
| `done` | `content.result`, and sometimes `content.note` |
| `failed` | `error` is `gave_up`, `bad_result`, `bad_schema`, `session_closed` or `not_opened`; `content.reason` says more |
| `canceled` | `error` is `by_program`, `by_owner`, `program_off` or `key_revoked` |
| `expired` | `error` is `too_long`, `never_started` or `no_answer`, the last two after 24 hours |

`POST /v1/jobs/{id}/cancel` ends a job and closes its session.
`computer_online` turns false about half a minute after the computer goes to
sleep; the job stays, and goes on when it wakes up.

## Or have it sent

With `--callback`, Imbo posts to that address when a job ends
(`job.done`, `job.failed`, `job.canceled`, `job.expired`), waits for you
(`job.waiting`) or loses its computer (`job.offline`). `data` is the job as
above. Anything but a 2xx is tried again for about 30 hours. The address has
to be HTTPS and on the public internet.

Requests are signed the [Standard Webhooks](https://www.standardwebhooks.com)
way, with the secret `imbo program add` shows next to the key:

```python
import base64, hashlib, hmac

def from_imbo(secret: str, headers, body: bytes) -> bool:
    signed = f"{headers['webhook-id']}.{headers['webhook-timestamp']}.".encode() + body
    mac = hmac.new(base64.b64decode(secret.removeprefix("whsec_")), signed, hashlib.sha256)
    return hmac.compare_digest("v1," + base64.b64encode(mac.digest()).decode(), headers["webhook-signature"])
```

`webhook-id` stays the same when an event is sent again; drop the ones you
have seen.

## What a job may do

A new program **asks first**. The agent does the work, and stops for your yes
before it

- sends files or data out,
- deletes files or data,
- spends money,
- changes what is live in production.

The question shows up on your phone and in the desktop app, and you answer it
there. `imbo program jobs` lists the latest jobs and what they ask.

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
sandbox. A job runs as you, with your files and logins, in the tool's own
permission mode. Point a program at a folder and a tool setup you'd be fine
leaving an agent alone with.

## Limits and stopping

- An account's programs can start 50 jobs in 24 hours, all together; beyond
  that the answer is 429 with `Retry-After`. A server of your own can set
  another number with `IMBO_JOBS_PER_DAY`.
- A computer works on 3 jobs at once and queues the rest.
  `imbo program at-once 2` makes it fewer; more, up to 10, is set in the app.
- Records are kept for 30 days.

```sh
imbo program off "Error monitor"     # ends its jobs, takes no new ones
imbo program off all                 # everything, now
imbo program remove "Error monitor"  # its key stops working for good
```
