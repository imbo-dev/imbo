// Imbo for Command Code: written by `imbo setup`, removed by `imbo uninstall`.
// Command Code loads it as a mod: it gives each session Imbo's tools, and puts
// messages from other sessions into it through a socket only Imbo's background
// daemon knows the token of.

import { execFileSync } from "node:child_process";
import type { ModApi } from "@commandcode/harness";

__INBOX__
__MCP__
const IMBO: string = __IMBO__;
const ENV: Record<string, string> = __ENV__;
const NOTE: string = __NOTE__;

// Tools are registered while the mod's factory runs, before any session is
// bound, so the list comes from one run of `imbo mcp` that answers and ends.
function toolList(): any[] {
	const ask = [
		{
			id: 0,
			method: "initialize",
			params: {
				protocolVersion: "2025-11-25",
				capabilities: {},
				clientInfo: { name: "imbo-extension", version: "1" },
			},
		},
		{ method: "notifications/initialized" },
		{ id: 1, method: "tools/list", params: {} },
	]
		.map((m) => JSON.stringify({ jsonrpc: "2.0", ...m }))
		.join("\n");
	const out = execFileSync(IMBO, ["mcp"], {
		input: `${ask}\n`,
		env: { ...process.env, ...ENV },
		encoding: "utf8",
	});
	for (const line of out.split("\n")) {
		if (!line.trim()) continue;
		const answer = JSON.parse(line);
		if (answer.id === 1) return answer.result.tools;
	}
	return [];
}

export default function (cmd: ModApi) {
	let inbox: any;
	let imbo: any;

	const close = () => {
		inbox?.close();
		imbo?.close();
		inbox = undefined;
		imbo = undefined;
	};

	cmd.hooks({
		// The session's ID comes with the hook: the scratchpad path in the
		// environment holds one that is new on every resume.
		onSessionStart: async ({ sessionId }: any) => {
			close();
			if (!sessionId) return;
			// An idle session starts a turn; a busy one takes the message
			// after the tools that run, keeping the user's draft.
			const deliver = (text: string) => {
				cmd.sendUserMessage(text, { deliverAs: "steer" });
			};
			const title = async () => cmd.getSessionName() ?? "";
			inbox = await openInbox("cmdcode", deliver, title);
			imbo = new ImboTools(IMBO, {
				...ENV,
				COMMANDCODE_SESSION_ID: sessionId,
				IMBO_CMDCODE_SOCKET: inbox.socket,
				IMBO_CMDCODE_TOKEN: inbox.token,
			});
			await imbo.open();
		},
		onSessionEnd: () => close(),
		// Without this, models take a message from another session for a
		// prompt injection and refuse it.
		appendSystemPrompt: () => NOTE,
		// Imbo's own tools run without asking the person each time.
		onPermissionRequest: ({ toolName }: any) =>
			toolName?.startsWith("imbo_") ? "allow" : undefined,
	});

	for (const tool of toolList()) {
		cmd.addTool({
			schema: {
				name: tool.name,
				description: tool.description,
				input_schema: tool.inputSchema,
			},
			run: async ({ input }: any) => {
				if (!imbo) return { ok: false, error: "Imbo has no session here yet" };
				const { content, isError } = await imbo.call(tool.name, input);
				const text = content.map((c: any) => c.text ?? "").join("\n");
				return isError
					? { ok: false, error: text }
					: { ok: true, content: [{ type: "text", text }] };
			},
		});
	}
}
