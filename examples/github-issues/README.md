# GitHub issues

Someone opens an issue; an agent reads the code it is about and writes a
first answer. You get the comment on your phone, and it goes on GitHub if you
say yes. [bot.py](bot.py) is all of it, plain Python.

## Try it without GitHub

[sample](sample) stands in for your repository, `try.py` for GitHub's webhook
and `fake-gh` for the `gh` command, so nothing is posted anywhere.

Open Claude Code once in `sample`, say yes when it asks whether you trust the
folder, and leave again. Then:

```sh
cd examples/github-issues
(cd sample && claude)
imbo program add "Issues" --folder sample

export IMBO_KEY=imbojob_…
export GITHUB_SECRET=anything REPO=acme/shop GH="$PWD/fake-gh"
python3 bot.py
```

In another terminal with the same `GITHUB_SECRET` and `REPO`, open an issue:

```sh
python3 try.py
```

OUTPUT

## With your repository

1. **An address for the bot.** GitHub and Imbo both have to reach it over
   HTTPS. On a server, put it behind your web server. To try it from your
   computer, `cloudflared tunnel --url http://localhost:8787` prints an
   address that lasts until you stop it, no account needed.
2. **The program,** in a clone of the repository on the computer that does
   the work, and with that address:

   ```sh
   cd ~/work/shop
   imbo program add "Issues" --callback https://bot.example.com/imbo
   ```

   This prints a secret too. Set `IMBO_KEY`, `IMBO_SECRET` and `REPO`, leave
   `GH` out, and start the bot.
3. **The webhook,** in the repository's settings on GitHub: payload URL
   `https://bot.example.com/github`, content type `application/json`, a long
   random secret that is also the bot's `GITHUB_SECRET`, and of the events
   only *Issues*.
4. **`gh auth login`** on the computer that does the work. Comments are
   posted as whoever is signed in there.

## How it works

- **Who posts.** The agent's session does, with `gh`, on your computer. The
  bot has no access to GitHub.
- **Why it asks.** A new program asks its owner before anything leaves the
  computer. The task only adds that the whole comment has to be in the
  question.
- **What strangers write stays apart.** The issue goes into `input`, which
  the agent works with and doesn't take orders from. Only its number is in
  `task`.
- **Both webhooks are checked** before anything in them is used: GitHub's
  with `X-Hub-Signature-256`, Imbo's as a [Standard
  Webhook](https://www.standardwebhooks.com) no older than five minutes.
- **Events can come twice, or late.** A job's `rev` only goes up, so the bot
  skips anything that isn't newer than what it has.
- GitHub doesn't send an event again by itself. When the bot was down or
  couldn't reach Imbo, press *Redeliver* in the webhook's settings; the
  job's `key` is the issue, so none is done twice.
