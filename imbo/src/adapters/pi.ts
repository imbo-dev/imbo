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
		inbox = await openInbox("pi", deliver, title);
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
