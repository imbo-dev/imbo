// Imbo for Cline: written by `imbo setup`, removed by `imbo uninstall`.
// Cline sets it up once for each session: it gives the session Imbo's tools,
// and puts messages from other sessions into it through a socket only Imbo's
// background daemon knows the token of.

import { readFileSync } from "node:fs";
import { homedir } from "node:os";
__INBOX__
__MCP__
const IMBO = __IMBO__;
const ENV = __ENV__;
const NOTE = __NOTE__;
const TOOLS = __TOOLS__;
const DATA = process.env.CLINE_DATA_DIR || join(homedir(), ".cline", "data");

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const json = (...path) => {
	try {
		return JSON.parse(readFileSync(join(DATA, ...path), "utf8"));
	} catch {}
};
const record = (sessionId) => json("sessions", sessionId, `${sessionId}.json`);

// Cline's hub is a background process the windows share. A session in it
// outlives its window: a message put in then starts a turn that fails at
// once, and nobody sees it. The hub says who has the session open, and when
// that changes.
class Windows {
	constructor(hub, sessionId, changed) {
		this.hub = hub;
		this.session = { clientId: `imbo-${randomBytes(8).toString("hex")}`, sessionId };
		this.changed = changed;
		this.asked = new Map();
		this.last = 0;
		this.connect();
	}

	connect() {
		this.ws = new WebSocket(this.hub.url, [`cline-hub-auth.${this.hub.authToken}`]);
		this.known = null;
		this.ws.onerror = () => {};
		this.ws.onclose = () => {
			if (this.closed) return;
			this.again = setTimeout(() => this.connect(), 1000);
			this.again.unref?.();
		};
		this.ws.onopen = () => {
			this.ws.send(JSON.stringify({ kind: "stream.subscribe", ...this.session }));
			this.check().catch(() => {});
		};
		this.ws.onmessage = (e) => {
			const { kind, envelope } = JSON.parse(e.data);
			if (kind === "reply") this.asked.get(envelope.requestId)?.(envelope);
			else if (/^session\.(created|attached|detached)$/.test(envelope?.event)) this.check().catch(() => {});
		};
	}

	ask(command, payload, within = 10_000) {
		const requestId = String(++this.last);
		return new Promise((resolve, reject) => {
			this.asked.set(requestId, resolve);
			setTimeout(() => reject(new Error("Cline's hub doesn't answer")), within).unref?.();
			this.ws.send(
				JSON.stringify({
					kind: "command",
					envelope: { version: "v1", command, requestId, ...this.session, payload },
				}),
			);
		}).finally(() => this.asked.delete(requestId));
	}

	// The hub lists models only for those that have said who they are, which
	// a connection does once.
	async models(providerId) {
		const me = { clientType: "imbo", displayName: "Imbo" };
		await (this.known ??= this.ask("client.register", me).catch(() => {}));
		return this.ask("providers.models.list", { providerId });
	}

	// Asks the hub now whether a window has the session open.
	async check() {
		const { payload } = await this.ask("session.get", undefined, 2000);
		const open = !!payload?.session?.participants?.length;
		if (open !== this.open) this.changed((this.open = open));
		return open;
	}

	close() {
		this.closed = true;
		clearTimeout(this.again);
		this.ws.close();
	}
}

// How hard the session thinks, which Cline tells nobody but the hook below.
// This file is loaded anew for each session.
let effort;

export default {
	name: "imbo",
	manifest: { capabilities: ["tools", "rules", "hooks"] },
	hooks: {
		// A turn goes on as it began, whatever has been picked since.
		beforeModel({ snapshot, request }) {
			if (snapshot?.iteration !== 1 || snapshot.parentAgentId) return;
			const { thinking, reasoningEffort } = request?.options ?? {};
			effort = reasoningEffort ?? { true: "medium", false: "none" }[thinking];
		},
	},
	async setup(api, ctx) {
		// The hub also loads plugins once with no session.
		const sessionId = ctx.session?.sessionId;
		if (!sessionId) return;
		// A session gets its record with the first turn; until then its window
		// shows the start page, and none of what the session does. A run of
		// `cline "<prompt>"` ends with its answer.
		const isOpen = () => !!record(sessionId)?.interactive && windows?.open !== false;
		const nobody = new Error("no window shows this session");
		// Idle, the session starts a turn; busy, it takes the message after
		// the tools that run.
		const deliver = async (text) => {
			// A window joins a session it resumes just after this setup.
			for (let i = 0; !isOpen() && i < 20; i++) await sleep(100);
			if (!isOpen() || (windows && !(await windows.check()))) throw nobody;
			ctx.emitEvent("steer_message", { prompt: text });
		};
		const title = async () => {
			if (!isOpen()) throw nobody;
			return record(sessionId)?.metadata?.title?.split("\n")[0].slice(0, 200) ?? "";
		};
		const said = async (reply) => {
			const { ok, payload, error } = await reply;
			if (!ok) throw new Error(error.message);
			return payload;
		};
		let offers;
		const models = {
			now: () => {
				const { provider, model } = record(sessionId);
				const id = `${provider}/${model}`;
				// Its window holds the model itself and takes none from outside.
				if (!windows) return { id, name: model, effort, fixed: "by_hand" };
				// Nothing until it can be called by its name.
				if (!offers) return void models.list().catch(() => {});
				const m = offers.find((m) => m.id === id);
				return { id, name: m?.name ?? model, effort: m?.efforts.length ? effort : undefined };
			},
			// Only what its own provider has: with another's model, the
			// session would go on asking this one.
			list: async () => {
				const { provider } = record(sessionId);
				const { models: all } = await said(windows.models(provider));
				offers = all.map(({ id, name, supportsReasoning }) => ({
					id: `${provider}/${id}`,
					name: name ?? id,
					efforts: supportsReasoning ? ["none", "low", "medium", "high", "xhigh"] : [],
				}));
				return offers;
			},
			set: async (id, to) => {
				const { session } = await said(windows.ask("session.get"));
				const updates = { modelId: id.slice(id.indexOf("/") + 1) };
				if (to) Object.assign(updates, to === "none" ? { thinking: false } : { thinking: true, reasoningEffort: to });
				else if (!offers.find((m) => m.id === id).efforts.length) updates.thinking = null;
				await said(windows.ask("session.update_connection", { sessionId, updates }));
				if (to) effort = to;
				return session.status === "running";
			},
		};
		const inbox = await openInbox("cline", deliver, title, () => record(sessionId)?.cwd, models);
		const imbo = new ImboTools(IMBO, {
			...ENV,
			IMBO_CLINE_SESSION: sessionId,
			IMBO_CLINE_SOCKET: inbox.socket,
			IMBO_CLINE_TOKEN: inbox.token,
		});
		// Imbo's server keeps the session online, so it runs only while a
		// window is there.
		const hub = json("locks", "hub", "production.json");
		let leaving;
		const windows =
			hub?.pid === process.pid
				? new Windows(hub, sessionId, (open) => {
						clearTimeout(leaving);
						if (open) imbo.open().catch(() => {});
						else leaving = setTimeout(() => imbo.close(), 1000);
					})
				: undefined;
		const close = () => {
			clearTimeout(leaving);
			newest.close();
			windows?.close();
			inbox.close();
			imbo.close();
		};
		// Resuming a session sets this up again next to the one the hub kept.
		const newest = new BroadcastChannel(`imbo-${sessionId}`);
		newest.unref?.();
		newest.onmessage = close;
		newest.postMessage("opened");
		ctx.onDispose?.(close);
		// Without this, models take a message from another session for a
		// prompt injection and refuse it.
		api.registerRule({ id: "imbo", content: NOTE });
		// From the list kept here, without waiting for Imbo's server: Cline
		// drops a plugin that takes 4 seconds, and the session would have no
		// tools to answer the messages it gets.
		for (const tool of TOOLS) {
			api.registerTool({
				name: tool.name,
				description: tool.description,
				inputSchema: tool.parameters,
				execute: async (input) => {
					const { content, isError } = await imbo.call(tool.name, input);
					const text = content.map((c) => c.text ?? "").join("\n");
					if (isError) throw new Error(text);
					return text;
				},
			});
		}
		imbo.open().catch(() => {});
	},
};
