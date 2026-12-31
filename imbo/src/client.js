const fakes = new Map();

export class ImboError extends Error {
  constructor(message, job = {}) {
    super(message);
    this.name = "ImboError";
    this.state = job.state;
    this.error = job.error;
    this.reason = job.content?.reason;
    this.id = job.id;
    this.key = job.state ? undefined : job.key;
  }
}

const pause = (ms, signal) =>
  new Promise((done, fail) => {
    const stop = () => {
      clearTimeout(timer);
      fail(signal.reason);
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", stop);
      done();
    }, ms);
    signal?.addEventListener("abort", stop, { once: true });
  });

// Tries again until `until` when Imbo can't be reached: a job has a key, so
// asking twice never starts it twice. `job` is what is known of it by then.
async function call(method, path, body, until, signal, job) {
  const key = process.env.IMBO_KEY;
  const at = process.env.IMBO_URL || (key ? "https://api.imbo.dev" : "http://127.0.0.1:4626");
  const text = body && JSON.stringify(body);
  for (let wait = 500; ; wait = Math.min(wait * 2, 15_000)) {
    signal?.throwIfAborted();
    let why;
    let later = wait;
    try {
      const r = await fetch(at + path, {
        method,
        signal,
        headers: {
          "content-type": "application/json",
          ...(key && { authorization: `Bearer ${key}` }),
        },
        body: text,
      });
      const said = await r.json().catch(() => ({}));
      if (r.ok) return said.job;
      why = said.detail || `Imbo answered ${r.status}.`;
      if (r.status !== 429 && r.status < 500) throw new ImboError(why, job?.id && job);
      later = Math.max(wait, 1000 * Number(r.headers.get("retry-after")) || 0);
    } catch (e) {
      if (e instanceof ImboError || signal?.aborted) throw e;
      if (!key && method === "POST") {
        throw new ImboError(
          `Nothing answers at ${at}. Run \`imbo dev\` in this project, or set IMBO_KEY to a program's key.`,
        );
      }
      why ??= `Imbo can't be reached at ${at}: ${e.cause?.message ?? e.message}`;
    }
    if (Date.now() + later > until) throw new ImboError(why, job);
    await pause(later, signal);
  }
}

// The job may have been started without the answer having come: the same
// key says which one it is.
async function end(job, post) {
  const until = Date.now() + 5000;
  job ??= await post(until);
  await call("POST", `/v1/jobs/${job.id}/cancel`, undefined, until);
}

export async function imbo(name, input, { key, signal } = {}) {
  if (!Object.hasOwn(sheets, name)) {
    throw new ImboError(`There is no task sheet imbo/${name}.md, or \`imbo tasks\` hasn't run since.`);
  }
  if (fakes.has(name)) {
    const fake = fakes.get(name);
    return typeof fake === "function" ? await fake(input) : structuredClone(fake);
  }
  if (process.env.NODE_ENV === "test") {
    throw new ImboError(`A test asked for "${name}". Say what comes back: imbo.fake("${name}", …)`);
  }
  const content = { sheet: { name, text: sheets[name] }, input };
  const start = { key: key ?? crypto.randomUUID(), content };
  const known = { key: start.key };
  const post = (until, signal) => call("POST", "/v1/jobs", start, until, signal, known);
  signal?.throwIfAborted();
  let job;
  try {
    job = await post(Date.now() + 60_000, signal);
    known.id = job.id;
    while (!job.finished_at) {
      const until = Math.max(Date.parse(job.due_at) || 0, Date.now()) + 300_000;
      job = await call("GET", `/v1/jobs/${job.id}?wait=50&rev=${job.rev}`, undefined, until, signal, known);
    }
  } catch (e) {
    if (signal?.aborted) await end(job, post).catch(() => {});
    throw e;
  }
  if (job.state !== "done") {
    const why = job.content?.reason || job.error?.replaceAll("_", " ") || job.state;
    throw new ImboError(`${name}: ${why}`, job);
  }
  return job.content?.result ?? null;
}

imbo.fake = (name, result) => void fakes.set(name, result);

export default imbo;
