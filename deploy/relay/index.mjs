// Passes on what Imbo tells Dot, for a server in a region OpenAI takes no
// requests from. An AWS Lambda behind a function URL; `node index.mjs` runs
// it by itself on PORT. Needs Node 20 or later and nothing else.
//
// KEY     what the server sends as `Authorization: Bearer …`
// HOSTS   for tests only: other hosts to pass things on to, over http as well
import { createHash, timingSafeEqual } from "node:crypto"
import { createServer } from "node:http"
import { pathToFileURL } from "node:url"

const HOSTS = ["openai.com", "chatgpt.com", "oaiusercontent.com"]
const TAKES = ["content-type", "webhook-id", "webhook-timestamp", "webhook-signature", "x-mcp-subscription-id"]

const hash = (s) => createHash("sha256").update(s).digest()
const known = (said) => !!process.env.KEY && timingSafeEqual(hash(said ?? ""), hash(`Bearer ${process.env.KEY}`))

function goes(to) {
  const u = URL.canParse(to) ? new URL(to) : null
  if (!u) return false
  if (process.env.HOSTS) return process.env.HOSTS.split(",").includes(u.hostname)
  return u.protocol === "https:" && !u.port && HOSTS.some((h) => u.hostname === h || u.hostname.endsWith(`.${h}`))
}

// Only an answer with `x-relay-status` came from over there: that is what it
// answered with. All others are the relay's own.
export async function handler({ requestContext, headers, body, isBase64Encoded }) {
  if (requestContext.http.method !== "POST") return { statusCode: 405 }
  if (!known(headers.authorization)) return { statusCode: 401 }
  const to = headers["x-relay-to"]
  if (!goes(to)) return { statusCode: 403 }
  try {
    const r = await fetch(to, {
      method: "POST",
      redirect: "manual",
      signal: AbortSignal.timeout(10_000),
      headers: Object.fromEntries(TAKES.filter((h) => headers[h]).map((h) => [h, headers[h]])),
      // As it came: the signature is over these bytes.
      body: isBase64Encoded ? Buffer.from(body, "base64") : body,
    })
    const said = (await r.text()).slice(0, 10_000)
    return { statusCode: 200, headers: { "x-relay-status": String(r.status), "content-type": "text/plain" }, body: said }
  } catch (e) {
    return { statusCode: e.name === "TimeoutError" ? 504 : 502 }
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  createServer(async (req, res) => {
    let body = ""
    for await (const c of req.setEncoding("utf8")) body += c
    const r = await handler({ requestContext: { http: { method: req.method } }, headers: req.headers, body })
    res.writeHead(r.statusCode, r.headers).end(r.body)
  }).listen(Number(process.env.PORT), process.env.HOST ?? "127.0.0.1")
}
