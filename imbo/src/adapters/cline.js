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
			if (kind === "reply") this.asked.get(envelope.requestId)?.(envelope.payload?.session);
			else if (/^session\.(created|attached|detached)$/.test(envelope?.event)) this.check().catch(() => {});
		};
	}

	// Asks the hub now whether a window has the session open.
	async check() {
		const requestId = String(++this.last);
		const session = await new Promise((resolve, reject) => {
			this.asked.set(requestId, resolve);
			setTimeout(() => reject(new Error("Cline's hub doesn't answer")), 2000).unref?.();
			this.ws.send(
				JSON.stringify({
					kind: "command",
					envelope: { version: "v1", command: "session.get", requestId, ...this.session },
				}),
			);
		}).finally(() => this.asked.delete(requestId));
		const open = !!session?.participants?.length;
		if (open !== this.open) this.changed((this.open = open));
		return open;
	}

	close() {
		this.closed = true;
		clearTimeout(this.again);
		this.ws.close();
	}
}

export default {
	name: "imbo",
	manifest: { capabilities: ["tools", "rules"] },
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
		const inbox = await openInbox("cline", deliver, title, () => record(sessionId)?.cwd);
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
