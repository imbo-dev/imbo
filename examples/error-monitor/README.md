# Error monitor

When a program of yours throws an error, an agent looks its cause up in the
code. [monitor.mjs](monitor.mjs) is the part to copy;
[shop.mjs](shop.mjs) is a small shop with a bug to try it on.

## Run it

Open Claude Code once in this folder, say yes when it asks whether you trust
it, and leave again. Then let the monitor hand jobs to it, and start the shop
with the key you get:

```sh
cd examples/error-monitor
claude
imbo program add "Error monitor"

export IMBO_KEY=imbojob_…
node shop.mjs
```

In another terminal, put two things in a cart and take one out again:

```sh
curl -X POST http://127.0.0.1:8787/carts/7/items/tea
curl -X POST http://127.0.0.1:8787/carts/7/items/mug
curl -X DELETE http://127.0.0.1:8787/carts/7/items/mug
```

OUTPUT

## In your own program

```js
import { report } from "./monitor.mjs";

try {
  …
} catch (e) {
  report(e, { request: req.url });
  throw e;
}
```

- **Run `imbo program add` in the program's own repository**, with the code
  that is running checked out: that is the folder the agent reads.
- **One job per error and release.** The job's `key` is made of `RELEASE`,
  the error's name, its message without the numbers, and where it was thrown.
  A thousand of them are one job, after a restart too. Set `RELEASE` to your
  version or commit, so that an error that comes back after a fix is looked
  at again.
- **Mind what is in your errors.** Message, stack and context go to Imbo's
  server and to the model. Leave out what shouldn't, such as tokens and
  customers' data.
- An account's programs can start 50 jobs in 24 hours. Beyond that `report`
  prints Imbo's 429, and the next error of the same kind tries again.
