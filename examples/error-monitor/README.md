# Error monitor

When a program of yours throws an error, an agent looks its cause up in the
code. [monitor.mjs](monitor.mjs) is the part to copy;
[shop.mjs](shop.mjs) is a small shop with a bug to try it on.

## Run it

Do the [three steps](../README.md#before-the-first-one) all examples share, then
let the monitor hand jobs to this folder and start the shop with the key you
get:

```sh
cd error-monitor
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

The last one answers `{"error":"Something went wrong."}`, and the shop's terminal
says who is on it. Half a minute later it has the cause:

```text
Shop on http://127.0.0.1:8787
[monitor] Cannot read properties of undefined (reading 'cents'): handed to an agent, job
01a2a138-5f75-713c-bcfa-a5f359ac879d
[monitor] cart.mjs:14 remove() (cart.mjs:10) deliberately replaces a removed item with the
placeholder { sku, removed: true }, which has no price, so the page can offer to put it back.
total() doesn't account for these placeholders and reads item.price.cents on every entry, so it
throws once an item has been removed.
[monitor] findings/dev-6adf654f437c.md
```

The file has the rest:

```text
## Fix

Skip removed items in total():
return cart.reduce((sum, item) => item.removed ? sum : sum + item.price.cents, 0) / 100;

## Note

Reproduced by adding and then removing "mug" with the functions in cart.mjs; the fix itself was
not run, and no files were changed. The placeholder stays in the cart, so every later request
for that cart fails too, not just the DELETE. […]
```

This is from a real run with Claude Code; yours will be worded differently.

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
