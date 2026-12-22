// Imbo for GitHub Copilot CLI: written by `imbo setup`, removed by `imbo
// uninstall`. Copilot CLI runs it once for each open session: it gives the
// session Imbo's tools, and puts messages from other sessions into it
// through a socket only Imbo's background daemon knows the token of.

import { joinSession } from "@microsoft/copilot-sdk/extension";
__INBOX__
__MCP__
const IMBO = __IMBO__;
const ENV = __ENV__;
const NOTE = __NOTE__;

let inbox;
let ready;
const imbo = new Promise((resolve) => (ready = resolve));

const run = async (name, args) => {
	const { content, isError } = await (await imbo).call(name, args);
	return {
		textResultForLlm: content.map((c) => c.text ?? "").join("\n"),
		resultType: isError ? "failure" : "success",
	};
};

// The tools are declared on joining, which is what tells the session's ID;
// they are the same for every session.
const list = new ImboTools(IMBO, ENV);
const { tools } = await list.open();
list.close();

const session = await joinSession({
	tools: {
		definitions: tools.map((t) => ({
			name: t.name,
			description: t.description,
			parameters: t.inputSchema,
			skipPermission: true,
			defer: "never",
			handler: (args) => run(t.name, args),
		})),
	},
	hooks: {
		handlers: {
			// Without this, models take a message from another session for a
			// prompt injection and refuse it.
			onSessionStart: () => ({ additionalContext: NOTE }),
		},
	},
});

// Taken once Copilot CLI has it: idle, the session starts a turn; busy, it
// takes the message after the step that runs.
const deliver = (text) => session.send({ prompt: text, mode: "immediate" });

const title = async () => {
	const { name } = await session.rpc.name.get();
	return (name ?? "").trim().split("\n")[0].slice(0, 200);
};

// `copilot -p` ends with its answer: a message put in then would be lost, so
// it waits until the session is opened again.
if (session.capabilities.ui?.elicitation) inbox = await openInbox("copilot", deliver, title);
const mine = new ImboTools(IMBO, {
	...ENV,
	COPILOT_AGENT_SESSION_ID: session.sessionId,
	IMBO_COPILOT_SOCKET: inbox?.socket ?? "",
	IMBO_COPILOT_TOKEN: inbox?.token ?? "",
});
await mine.open();
ready(mine);

process.on("exit", () => {
	inbox?.close();
	mine.close();
});
process.on("SIGTERM", () => process.exit());
