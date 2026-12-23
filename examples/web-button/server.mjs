// A support desk with a button that has an agent look into a ticket. The
// page talks to this server only; the key stays here.

import { readFile } from "node:fs/promises";
import { createServer } from "node:http";

const { IMBO_KEY, IMBO_URL = "https://api.imbo.dev", PORT = 8787 } = process.env;
const TICKETS = JSON.parse(await readFile(new URL("desk/tickets.json", import.meta.url)));
const TODAY = "2026-12-23"; // The sample orders are from then.

const TASK = `A customer wrote in; the ticket is in <input>. Suggest what to do about it.
Look the order up in desk/orders.json, on the date in \`today\`, and go by desk/policy.md.
Don't change any files.`;

// What comes back is these fields and nothing else, so the page can put each
// in its place.
const SCHEMA = {
  type: "object",
  additionalProperties: false,
  required: ["decision", "amount", "because", "reply"],
  properties: {
    decision: { enum: ["refund", "decline", "ask_customer"] },
    amount: { type: "number", minimum: 0, description: "Euros to pay back, 0 if none" },
    because: { type: "string", maxLength: 300, description: "For the colleague who decides" },
    reply: { type: "string", maxLength: 800, description: "Ready to send to the customer, in their language" },
  },
};

// Ticket → its latest job's ID. Yours would be a column next to the ticket.
const jobs = new Map();

async function handle(req) {
  const { pathname, searchParams } = new URL(req.url, "http://localhost");
  if (pathname === "/api/tickets") return TICKETS;
  const ticket = TICKETS.find((t) => pathname === `/api/tickets/${t.id}/job`);
  if (!ticket) throw oops(404, "No such page.");
  // A page of another site can make a browser send this too.
  if (req.method !== "GET" && req.headers["sec-fetch-site"] !== "same-origin") throw oops(403, "Not from this page.");

  const id = jobs.get(ticket.id);
  if (req.method === "POST") {
    // Pressed twice, or by two people: the job that is already on it.
    const open = id && (await imbo("GET", `/v1/jobs/${id}`)).job;
    if (open && !open.finished_at) return open;
    const { job } = await imbo("POST", "/v1/jobs", {
      timeout_s: 300,
      content: { task: TASK, input: { ...ticket, today: TODAY }, schema: SCHEMA },
    });
    jobs.set(ticket.id, job.id);
    return job;
  }
  if (!id) return null;
  if (req.method === "DELETE") return (await imbo("POST", `/v1/jobs/${id}/cancel`)).job;
  const rev = Number(searchParams.get("rev"));
  return (await imbo("GET", `/v1/jobs/${id}${rev ? `?wait=25&rev=${rev}` : ""}`)).job;
}

async function imbo(method, path, body) {
  const res = await fetch(IMBO_URL + path, {
    method,
    headers: { authorization: `Bearer ${IMBO_KEY}`, "content-type": "application/json" },
    body: body && JSON.stringify(body),
  });
  const answer = await res.json();
  if (!res.ok) throw oops(502, answer.detail);
  return answer;
}

const oops = (status, message) => Object.assign(new Error(message), { status });

createServer(async (req, res) => {
  if (req.url === "/") {
    const page = await readFile(new URL("page.html", import.meta.url));
    return res.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end(page);
  }
  try {
    const body = await handle(req);
    res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(body));
  } catch (e) {
    res.writeHead(e.status ?? 502, { "content-type": "application/json" }).end(JSON.stringify({ error: e.message }));
  }
}).listen(PORT, "127.0.0.1", () => console.log(`Support desk on http://127.0.0.1:${PORT}`));
