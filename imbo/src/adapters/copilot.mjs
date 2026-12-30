// Imbo for GitHub Copilot CLI: written by `imbo setup`, removed by `imbo
// uninstall`. Copilot CLI runs it once for each open session: it gives the
// session Imbo's tools, puts messages from other sessions into it through a
// socket only Imbo's background daemon knows the token of, and tells that
// daemon what the session is at and what it asks for.

import { joinSession } from "@microsoft/copilot-sdk/extension";
__INBOX__
__MCP__
__OWNER__
const IMBO = __IMBO__;
const ENV = __ENV__;
const NOTE = __NOTE__;
const REFUSED = "The user said no to this in Imbo. Don't try it another way; ask them what they want instead.";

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
	permissions: {
		// Copilot CLI tells only an extension with a handler what it asks for,
		// and takes an answer only from one. This one has no opinion: what it
		// is asked stays with the tool's own prompt.
		onRequest: () => ({ kind: "no-result" }),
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

// What the session goes on with, and what it could. The Copilot in VS Code
// runs this too, where it isn't known to work: nothing is said there.
let client;
let next;
let offers = [];

const look = async () => {
	next = await session.rpc.model.getCurrent();
};

const efforts = (m) => m?.capabilities.supports?.reasoning_effort ?? [];

const models = {
	now: () => {
		if (client !== "github/cli" || !next?.modelId) return;
		const m = offers.find((m) => m.id === next.modelId);
		return { id: next.modelId, name: m?.name, effort: efforts(m).length > 1 ? next.reasoningEffort : undefined };
	},
	list: async () => {
		offers = (await session.rpc.model.list()).list;
		return offers.map((m) => ({
			id: m.id,
			name: m.name,
			group: m.provider?.label ?? /^(.+?)\//.exec(m.id)?.[1],
			efforts: efforts(m),
		}));
	},
	// While a turn runs, another model waits for its end; another effort of
	// the same one doesn't.
	set: async (id, effort) => {
		const { deferred } = await session.rpc.model.switchTo({
			modelId: id,
			reasoningEffort: effort,
			requireAvailable: true,
			deferIfModelChangeQueued: true,
		});
		if (deferred) next = { modelId: id, reasoningEffort: effort };
		else await look();
		return deferred;
	},
};

// By request, what ends the card of each prompt that is still open.
const asked = new Map();

const ask = (requestId, request) => {
	// A message can't be put in yet, and registering without the inbox would
	// take it away.
	if (!inbox) return;
	const register = {
		tool: ENV.IMBO_HOST,
		session_id: session.sessionId,
		messaging_socket: inbox.socket,
		messaging_token: inbox.token,
		pid: process.pid,
	};
	const { tool, session_id } = register;
	const end = askOwner(
		register,
		{ tool, session_id, name: request.kind, input: request, folder: process.cwd() },
		async (allow) => {
			// The request is over before the answer to this comes.
			asked.delete(requestId);
			const result = allow ? { kind: "approve-once" } : { kind: "reject", feedback: REFUSED };
			const { success } = await session.rpc.permissions.handlePendingPermissionRequest({ requestId, result });
			return success;
		},
	);
	asked.set(requestId, end);
};

const permission = (type, { requestId, permissionRequest, promptRequest, resolvedByHook, result }) => {
	if (type === "permission.completed") {
		// Esc at the prompt is a no as well: it also stops the turn, which
		// comes back as cancelled.
		asked.get(requestId)?.(result.kind.startsWith("approved"));
		asked.delete(requestId);
	} else if (!resolvedByHook && promptRequest?.kind !== "path") {
		// The prompt for a path is about the folder, not about what is done
		// there. What a rule settles by itself is over within the wait.
		const timer = setTimeout(ask, 500, requestId, permissionRequest);
		asked.set(requestId, () => clearTimeout(timer));
	}
};

const follow = () => {
	const at = tellOwner(ENV.IMBO_HOST, session.sessionId);
	session.on(({ type, agentId, data }) => {
		if (type.startsWith("permission.")) {
			at.waits(data.requestId, type === "permission.requested" && !data.resolvedByHook);
			return permission(type, data);
		}
		// A sub-agent's turns and steps are events of this session too, and may
		// go on after its own turn is over.
		if (agentId) return;
		if (type === "session.model_change" || type === "session.idle") look().catch(() => {});
		if (type === "assistant.turn_start") at.busy(true);
		else if (type === "session.idle" || type === "abort") at.busy(false);
		else if (type === "tool.execution_start") {
			const { mcpServerName, mcpToolName, toolName } = data;
			at.begins(data.toolCallId, mcpToolName ? `${mcpServerName} · ${mcpToolName}` : toolName, data.arguments);
			if (["ask_user", "exit_plan_mode"].includes(toolName)) at.waits(data.toolCallId, true);
		} else if (type === "tool.execution_complete") {
			at.ended(data.toolCallId);
			at.waits(data.toolCallId, false);
		}
	});
};

// `copilot -p` ends with its answer: a message put in then would be lost, so
// it waits until the session is opened again.
if (session.capabilities.ui?.elicitation) {
	follow();
	inbox = await openInbox("copilot", deliver, title, undefined, models);
	const known = async () => {
		client = (await session.rpc.metadata.snapshot()).clientName;
		await look();
		await models.list();
	};
	known().catch(() => {});
}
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
