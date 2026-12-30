// Imbo for DeepSeek Harness: written by `imbo setup`, removed by `imbo uninstall`.
// Gives each session Imbo's tools, and puts messages from other sessions
// into it through a socket only Imbo's background daemon knows the token of.
// Its owner sees elsewhere what a session is at and what it asks for, and can
// say yes or no there.

import { randomBytes } from "node:crypto";
import { mkdtempSync, realpathSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
__OWNER__
const IMBO = __IMBO__;
const ENV = __ENV__;
const NOTE = __NOTE__;

export const name = "imbo";
export const inject = ["agents", "systemPrompt"];

// This file sits outside dsh's install, where dsh's own packages can't be
// found by name; they are looked up from the dsh that is running.
async function load(pkg) {
	try {
		return await import(pkg);
	} catch {
		const require = createRequire(realpathSync(process.argv[1]));
		return import(pathToFileURL(require.resolve(pkg)).href);
	}
}

export async function apply(ctx) {
	let mcpClient, createUserMessage;
	try {
		mcpClient = await load("@deepseek-ai/dsh-mcp-client");
		({ createUserMessage } = await load("@deepseek-ai/dsh-llm"));
	} catch (e) {
		console.error(`Imbo: couldn't load DeepSeek Harness's modules, so its sessions get no Imbo tools or messages (${e})`);
		return;
	}

	const token = randomBytes(24).toString("hex");
	const dir = mkdtempSync(join(tmpdir(), "imbo-dsh-"));
	const socket = join(dir, "in.sock");
	// Subagents' sessions are parts of another session's turn.
	const ours = (agent) => agent.session?.header?.origin !== "subagent";
	const servers = new Map();
	const told = new Map();

	// Each session gets its own `imbo mcp`, which knows the session from its
	// environment.
	const attach = (agent) => {
		if (!ours(agent) || servers.has(agent.id)) return;
		servers.set(agent.id, agent.ctx.plugin(mcpClient, {
			serverName: "imbo",
			transport: "stdio",
			command: IMBO,
			args: ["mcp"],
			env: { ...ENV, IMBO_DSH_SESSION: agent.id, IMBO_DSH_SOCKET: socket, IMBO_DSH_TOKEN: token },
		}));
		const at = tellOwner(ENV.IMBO_HOST, agent.id);
		at.busy(agent.status === "running");
		told.set(agent.id, at);
	};

	const detach = (id) => {
		told.get(id)?.busy(false);
		told.delete(id);
		servers.delete(id);
	};

	// The session a subagent works for, or itself.
	const rootOf = (agent) => {
		while (agent && !ours(agent)) agent = ctx.agents.get(agent.session.header.parentSession);
		return agent;
	};

	// Until `answer` is there, the session waits for someone at this computer.
	const waits = (agent, answer) => {
		const at = told.get(rootOf(agent)?.id);
		const id = Symbol();
		const over = () => at?.waits(id, false);
		at?.waits(id, true);
		Promise.resolve(answer).then(over, over);
		return answer;
	};

	// What each call that runs is given, which an approval doesn't say; by
	// agent, as two agents' calls can have the same ID.
	const calls = new WeakMap();

	// What the daemon is told of an approval, or nothing when only the page
	// can take the answer.
	const card = ({ agent, callId, reason }) => {
		const exec = calls.get(agent)?.get(callId);
		const root = rootOf(agent);
		const folder = root?.session?.header?.cwd;
		// On another machine the folder and the files are not the ones here.
		// Only the web page can take its prompt back; an editor connected over
		// ACP can't.
		if (!exec || exec.host || !folder || !ctx.get("webServer")) return;
		const cwd = ctx.get("workingDirectory")?.get(agent.session);
		return [
			{ tool: ENV.IMBO_HOST, session_id: root.id, messaging_socket: socket, messaging_token: token, pid: process.pid },
			{ tool: ENV.IMBO_HOST, session_id: root.id, name: exec.name, input: { arguments: exec.arguments, reason, cwd }, folder, now: cwd },
		];
	};

	// Ends each card whose prompt is still open.
	const open = new Set();

	// The page's own prompt shows as always, and the first answer counts:
	// `next` passes the request on to the page, which drops its prompt when
	// the request's signal is aborted.
	const approve = (req, next) => {
		const turn = req.signal;
		const page = new AbortController();
		let asked;
		try {
			asked = card(req);
			// Not put back: the page's side reads it later.
			if (asked) req.signal = AbortSignal.any(turn ? [turn, page.signal] : [page.signal]);
		} catch {
			asked = undefined;
		}
		const there = next();
		if (!asked) return there;
		return new Promise((resolve, reject) => {
			let over = false;
			let ended;
			const end = (allow) => {
				if (over) return;
				over = true;
				open.delete(end);
				clearTimeout(timer);
				ended?.(allow);
			};
			// What something else in dsh answers at once needs no card.
			const timer = setTimeout(() => {
				// Thrown here, it would end dsh.
				try {
					ended = askOwner(...asked, (allow) => {
						if (over) return false;
						over = true;
						open.delete(end);
						resolve(allow ? "allowed-once" : "rejected");
						page.abort();
						return true;
					});
				} catch {}
			}, 500);
			open.add(end);
			turn?.addEventListener("abort", () => end(), { once: true });
			Promise.resolve(there).then(
				(outcome) => {
					resolve(outcome);
					end({ "allowed-once": true, rejected: false }[outcome]);
				},
				(e) => {
					reject(e);
					end();
				},
			);
		});
	};

	// A turn only has the tools that are there when it starts, and a session
	// just opened doesn't have Imbo's yet: it couldn't answer the message,
	// which comes again later.
	const equipped = (id) => {
		const late = new Promise((_, reject) => setTimeout(reject, 20_000, new Error("Imbo's tools aren't there yet")).unref());
		return Promise.race([servers.get(id)?.await().catch(() => {}), late]);
	};

	const opened = (id) => {
		const agent = ctx.agents.get(id);
		if (!agent || !ours(agent)) throw new Error("no such session open");
		return agent;
	};

	// What its sessions can go on with: what dsh's own page offers.
	let offers;
	const list = async () => {
		const llm = ctx.get("llm");
		const of = async (provider) => {
			const all = await llm.listModels(provider.id);
			return Promise.all(all.map(async (model) => {
				const { reasoning } = await llm.resolveModelInfo(provider.id, model.id);
				return {
					id: `${provider.id}/${model.id}`,
					name: model.name,
					group: provider.name,
					efforts: reasoning?.efforts.map((e) => e.id) ?? [],
					effort: reasoning?.defaultEffort,
					route: { provider: provider.id, model: model.id },
				};
			}));
		};
		// One that can't be reached takes none of the others away.
		offers = (await Promise.all(llm.listProviders().map((p) => of(p).catch(() => [])))).flat();
		return offers;
	};

	const now = (agent) => {
		let at;
		try {
			at = agent.model.current();
		} catch {
			// Not there in an older dsh, which takes messages all the same.
		}
		if (!at) return null;
		// Nothing until it can be called by its name.
		if (!offers) {
			list().catch(() => {});
			return null;
		}
		const id = `${at.provider}/${at.model}`;
		const m = offers.find((m) => m.id === id);
		return { id, name: m?.name, effort: m?.efforts.length > 1 ? (at.reasoningEffort ?? m.effort) : undefined };
	};

	// One request per connection, one JSON line each way: `deliver` puts a
	// message into a session, `info` lists the sessions this dsh has open and
	// what they run on, `models` and `set_model` are for one of them.
	const answer = async (line) => {
		const req = JSON.parse(line);
		if (req.token !== token) throw new Error("wrong token");
		if (req.op === "deliver" && typeof req.session === "string" && typeof req.text === "string") {
			opened(req.session);
			await equipped(req.session);
			// An idle session starts a turn; a busy one takes it after the tool
			// that runs. As the user's kind it shows in full, not as a folded
			// notice.
			opened(req.session).steer(createUserMessage({ content: [{ type: "text", text: req.text }], source: { kind: "user" } }));
			return { ok: true };
		}
		if (req.op === "info") {
			const all = ctx.agents.list().filter(ours);
			return { ok: true, sessions: all.map((a) => a.id), models: Object.fromEntries(all.map((a) => [a.id, now(a)])) };
		}
		if (req.op === "models") return { ok: true, models: await list(), now: now(opened(req.session)) };
		if (req.op === "set_model") {
			const agent = opened(req.session);
			const { route } = offers.find((m) => m.id === req.model);
			// For this session alone; its page would keep it for new ones too.
			agent.model.select({ ...route, ...(req.effort && { reasoningEffort: req.effort }) });
			return { ok: true, later: false, now: now(agent) };
		}
		throw new Error("unknown request");
	};
	const server = createServer((conn) => {
		let buf = "";
		let done = false;
		conn.setEncoding("utf8");
		conn.on("error", () => {});
		conn.on("data", (chunk) => {
			buf += chunk;
			const nl = buf.indexOf("\n");
			if (done || nl < 0) return;
			done = true;
			answer(buf.slice(0, nl))
				.catch((e) => ({ ok: false, error: String(e?.message ?? e) }))
				.then((reply) => conn.end(JSON.stringify(reply) + "\n"));
		});
	});

	ctx.effect(() => {
		server.listen(socket);
		return () => {
			server.close();
			rmSync(dir, { recursive: true, force: true });
			for (const s of servers.values()) s?.dispose?.();
			for (const id of [...servers.keys()]) detach(id);
			for (const end of [...open]) end();
		};
	});

	ctx.on("agent/created", ({ agent }) => attach(agent));
	ctx.on("agent/disposed", ({ agent }) => detach(agent.id));
	ctx.on("agent/status", ({ agent, status }) => told.get(agent.id)?.busy(status === "running"));
	ctx.on("tools/pre-execute", (exec, next) => {
		const { agent, callId } = exec;
		// Thrown here, it would stop the tool.
		try {
			if (!calls.has(agent)) calls.set(agent, new Map());
			calls.get(agent).set(callId, exec);
			told.get(agent.id)?.begins(callId, exec.name, exec.arguments);
		} catch {}
		return next();
	}, { prepend: true });
	ctx.on("tools/result", ({ agent, callId }) => {
		calls.get(agent)?.delete(callId);
		told.get(agent?.id)?.ended(callId);
	});
	ctx.on("approval/request", (req, next) => waits(req.agent, approve(req, next)), { prepend: true });
	// Questions to choose an answer to, and plans to look at.
	ctx.on("user-questions/request", (req, next) => waits(req.agent, next()), { prepend: true });
	// Sessions already open when Imbo was connected to a running dsh.
	for (const agent of ctx.agents.list()) attach(agent);

	// Without this, models take a message from another session for a prompt
	// injection and refuse it. Minimal mode leaves it out; the rules at the
	// end of each message still say how to reply.
	ctx.systemPrompt.section({ name: "imbo", order: 9000, text: NOTE });
}
