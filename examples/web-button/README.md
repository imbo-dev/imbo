# A button in your web app

A support desk where a button has an agent look into a ticket. It reads the
order and the refund policy, and what it suggests fills the page: a decision,
an amount, a reason and a reply to edit.

## Run it

Open Claude Code once in this folder, say yes when it asks whether you trust
it, and leave again. Then:

```sh
cd examples/web-button
claude
imbo program add "Support desk"

export IMBO_KEY=imbojob_…
node server.mjs
```

Open <http://127.0.0.1:8787> and press *Look into it*.

OUTPUT

## How it works

- **The key stays on the server.** The page asks [server.mjs](server.mjs),
  and that asks Imbo. Whoever has the key can start jobs on your computer.
- **You set the shape.** `SCHEMA` in `server.mjs` names the fields; Imbo
  hands a result that doesn't fit back to the agent. That is why
  [page.html](page.html) can put each field in its place without checking.
- **The page hears of changes as they happen.** `?wait=25&rev=…` holds the
  answer until the job has moved on.
- **What the customer wrote is `input`,** not `task`. The third ticket tries
  to give the agent orders.

## In your own app

- Put the button behind your sign-in. As it is, whoever can open the page can
  start a job; the server only listens on this computer.
- Keep the job's ID in your database next to the ticket. Here it is in
  memory, and gone after a restart.
- When colleagues or customers press the button, sign Claude Code in with an
  API key: a personal subscription is for your own use.
- An account's programs can start 50 jobs in 24 hours, and a computer works
  on 3 at once.
