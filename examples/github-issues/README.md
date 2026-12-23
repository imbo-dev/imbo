# GitHub issues

Someone opens an issue; an agent reads the code it is about and writes a
first answer. You get the comment on your phone, and it goes on GitHub if you
say yes. [bot.py](bot.py) is all of it, plain Python.

## Try it without GitHub

[sample](sample) stands in for your repository, `try.py` for GitHub's webhook
and `fake-gh` for the `gh` command, so nothing is posted anywhere.

Do the [three steps](../README.md#before-the-first-one) all examples share, then:

```sh
cd github-issues
imbo program add "Issues" --folder sample
export IMBO_KEY=imbojob_… GITHUB_SECRET=anything REPO=acme/shop GH="$PWD/fake-gh"
python3 bot.py
```

In another terminal with the same `GITHUB_SECRET` and `REPO`, open an issue:

```sh
python3 try.py
```

About twenty seconds later Imbo asks you, on your phone, in the web app and
in the desktop app:

> Post this comment on issue #12 ("SAVE10 takes too much off", from mara-k) in
> acme/shop?
>
> ---
> Thanks for the report. I can reproduce this: a 24.00 order with SAVE10 comes
> to 14.00 instead of 21.60.
>
> The cause is `percent()` in `coupons.py`. It takes at least 10.00 off (never
> more than the order total), so every order under 100.00 gets too large a
> discount. An order of 10.00 or less becomes free. From 100.00 up, the result
> is a correct 10%. `checkout.py` only subtracts what it is given.
>
> A code comment says the minimum is deliberate ("so that a coupon is worth
> using"), so I'm not sure whether it's a mistake or an intended rule that
> isn't explained to customers.
>
> Next step: decide whether the minimum should stay. If not, remove it from
> `percent()` and add a test for small orders.

Say yes, and what `gh` would have posted is in `comments.log`. Then open
another issue with `python3 try.py 13` and say no: nothing is posted. The bot
hears of the answers once it has an address Imbo can reach; until then
`imbo program jobs` shows how each job went. With one, it prints this:

```text
Issues of acme/shop on http://127.0.0.1:8787/github
#12 handed to an agent, job 01a2a138-5c8d-756a-8168-65ab6d6e69ef
#12 waiting for your answer on your phone
#12 bug, comment posted
#13 handed to an agent, job 01a2a139-16e5-71f9-9f24-1099b7d433cc
#13 waiting for your answer on your phone
#13 bug, comment not posted
```

This is from a real run with Claude Code; yours will be worded differently.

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
- **The job's `key` is the issue,** `acme/shop#12`, and comes back with every
  event: the bot doesn't have to note which job is for which issue.
- **Events can come twice, or late.** A job's `rev` only goes up, so the bot
  keeps the newest it heard of and skips the rest.
- GitHub doesn't send an event again by itself. When the bot was down or
  couldn't reach Imbo, press *Redeliver* in the webhook's settings; the same
  key is the same job, so none is done twice.
