// A small shop with a bug in it. Every error a request runs into goes to the
// monitor.

import { createServer } from "node:http";
import { add, remove, total } from "./cart.mjs";
import { report } from "./monitor.mjs";

const carts = new Map();

function handle(method, path) {
  const [, id, what, sku] = path.split("/").slice(1);
  const cart = carts.get(id) ?? [];
  carts.set(id, cart);
  if (method === "POST" && what === "items") add(cart, sku);
  else if (method === "DELETE" && what === "items") remove(cart, sku);
  return { items: cart.length, total: total(cart) };
}

const port = Number(process.env.PORT ?? 8787);
createServer((req, res) => {
  let status = 200;
  let body;
  try {
    body = handle(req.method, req.url);
  } catch (e) {
    [status, body] = [500, { error: "Something went wrong." }];
    report(e, { request: `${req.method} ${req.url}` });
  }
  res.writeHead(status, { "content-type": "application/json" }).end(`${JSON.stringify(body)}\n`);
}).listen(port, "127.0.0.1", () => console.log(`Shop on http://127.0.0.1:${port}`));
