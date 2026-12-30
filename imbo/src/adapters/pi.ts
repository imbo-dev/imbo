// Imbo for pi: written by `imbo setup`, removed by `imbo uninstall`.
// Gives each session Imbo's tools, and puts messages from other sessions
// into it through a socket only Imbo's background daemon knows the token of.

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

__INBOX__
const IMBO: string = __IMBO__;
const ENV: Record<string, string> = __ENV__;
const NOTE: string = __NOTE__;

export default function (pi: ExtensionAPI) {
	// Oh My Pi, a fork, loads this too when PI_CODING_AGENT_DIR sends both to
	// one folder; it has its own extension.
	if (typeof pi.registerMcpServer !== "function") return;

	let inbox: any;

	const close = () => {
		inbox?.close();
		inbox = undefined;
	};

	pi.on("session_start", async (_event, ctx) => {
		close();
		const title = () => {
			const name = pi.getSessionName();
			if (name) return name;
			for (const e of ctx.sessionManager.getEntries() as any[]) {
				const m = e.type === "message" ? e.message : undefined;
				if (m?.role !== "user") continue;
				const text = typeof m.content === "string"
					? m.content
					: (m.content ?? []).filter((c: any) => c.type === "text").map((c: any) => c.text).join(" ");
				return text.trim().split("\n")[0].slice(0, 200);
			}
			return "";
		};
		// An idle session starts a turn; a busy one takes it after the tool
		// that runs, keeping the user's draft.
		const deliver = (text: string) => {
			pi.sendUserMessage(text, { deliverAs: "steer" });
		};
		// pi takes any level and keeps to what the model can.
		const { getSupportedThinkingLevels } = (await import("@earendil-works/pi-ai/models").catch(() => ({}))) as any;
		const efforts = (m: any): string[] => getSupportedThinkingLevels?.(m) ?? [];
		const known = (m: any) => ({ id: `${m.provider}/${m.id}`, name: m.name });
		const available = (): any[] => ctx.modelRegistry.getAvailable();
		const models = {
			now: () => {
				const m = ctx.model as any;
				return m && { ...known(m), effort: efforts(m).length > 1 ? pi.getThinkingLevel() : undefined };
			},
			list: () => available().map((m) => ({ ...known(m), group: ctx.modelRegistry.getProviderDisplayName(m.provider), efforts: efforts(m) })),
			set: async (id: string, effort?: string) => {
				const m = available().find((m) => known(m).id === id);
				if (!m || !(await pi.setModel(m))) throw new Error(`pi has no key for ${id}`);
				if (effort) pi.setThinkingLevel(effort as any);
			},
		};
		inbox = await openInbox("pi", deliver, title, undefined, models);
		pi.registerMcpServer("imbo", {
			command: IMBO,
			args: ["mcp"],
			env: {
				...ENV,
				PI_SESSION_ID: ctx.sessionManager.getSessionId(),
				IMBO_PI_SOCKET: inbox.socket,
				IMBO_PI_TOKEN: inbox.token,
			},
			exposure: "direct",
		});
	});

	pi.on("session_shutdown", () => close());

	// Without this, models take a message from another session for a
	// prompt injection and refuse it.
	pi.on("before_agent_start", (event) => ({ systemPrompt: `${event.systemPrompt}\n\n${NOTE}` }));
}
