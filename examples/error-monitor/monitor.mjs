// Hands an error to Imbo once, waits for what the agent finds and writes it
// to findings/. Call report() wherever your program catches errors.

import { createHash } from "node:crypto";
import { mkdir, writeFile } from "node:fs/promises";
import { setTimeout as sleep } from "node:timers/promises";

const { IMBO_KEY, IMBO_URL = "https://api.imbo.dev", RELEASE = "dev" } = process.env;

const TASK = `The program in this folder threw the error in <input>. Find its cause in the code.
Follow the bad value back to where it comes from; the line that threw is often not the one to fix.
Don't change any files.`;

const SCHEMA = {
  type: "object",
  additionalProperties: false,
  required: ["file", "line", "cause", "fix", "sure"],
  properties: {
    file: { type: "string", description: "The file to fix, relative to this folder" },
    line: { type: "integer" },
    cause: { type: "string", description: "One or two sentences" },
    fix: { type: "string", description: "What to change, in a few lines at most" },
    sure: { type: "boolean", description: "false if this is a guess" },
  },
};

const known = new Set();

export async function report(error, context = {}) {
  const key = `${RELEASE}-${fingerprint(error)}`;
  if (known.has(key)) return;
  known.add(key);
  try {
    let job = await imbo("/v1/jobs", {
      key,
      timeout_s: 600,
      content: {
        task: TASK,
        input: { message: String(error), stack: error.stack, release: RELEASE, ...context },
        schema: SCHEMA,
      },
    });
    console.log(`[monitor] ${error.message}: handed to an agent, job ${job.id}`);
    while (!job.finished_at) {
      job = await imbo(`/v1/jobs/${job.id}?wait=60&rev=${job.rev}`).catch(async (e) => {
        if (e.status < 500) throw e; // Imbo answered, and it was a no.
        await sleep(5000);
        return job;
      });
    }
    await write(key, error, job);
  } catch (e) {
    known.delete(key); // The next error of this kind tries again.
    console.error(`[monitor] ${e.message}`);
  }
}

// The same mistake with another order number or port is the same error. The
// release is in the key too, so one that comes back after a fix is looked at
// again.
function fingerprint({ name, message, stack = "" }) {
  const at = stack.split("\n").find((l) => l.includes("file://") && !l.includes("node_modules")) ?? "";
  return createHash("sha256")
    .update(`${name} ${message.replace(/\d+/g, "#")} ${at.trim()}`)
    .digest("hex")
    .slice(0, 12);
}

async function write(key, error, job) {
  const { result: r, note, reason } = job.content;
  const text = r
    ? `**${r.file}:${r.line}**${r.sure ? "" : " (a guess)"}\n\n${r.cause}\n\n## Fix\n\n${r.fix}\n`
    : `No finding: ${job.state}, ${job.error}. ${reason ?? ""}\n`;
  await mkdir("findings", { recursive: true });
  const file = `findings/${key}.md`;
  await writeFile(file, `# ${error}\n\n${text}${note ? `\n## Note\n\n${note}\n` : ""}`);
  console.log(`[monitor] ${r ? `${r.file}:${r.line} ${r.cause}` : `${job.state}, ${job.error}`}\n[monitor] ${file}`);
}

async function imbo(path, body) {
  const res = await fetch(IMBO_URL + path, {
    method: body ? "POST" : "GET",
    headers: { authorization: `Bearer ${IMBO_KEY}`, "content-type": "application/json" },
    body: body && JSON.stringify(body),
  });
  const answer = await res.json();
  if (res.ok) return answer.job;
  throw Object.assign(new Error(`Imbo said ${res.status}: ${answer.detail}`), { status: res.status });
}
