// Imbo for Oh My Pi: written by `imbo setup`, removed by `imbo uninstall`.
// Gives each session Imbo's tools, and puts messages from other sessions
// into it through a socket only Imbo's background daemon knows the token of.

__INBOX__
__MCP__
const IMBO = __IMBO__;
const ENV = __ENV__;
const NOTE = __NOTE__;

export default function (pi: any) {
	// pi loads this too when PI_CODING_AGENT_DIR sends both to one folder;
	// it has its own extension.
	if (typeof pi.registerMcpServer === "function") return;

	let session: string | undefined;
	let inbox: any;
	let imbo: ImboTools | undefined;
	const offered = new Set<string>();

	const close = () => {
		inbox?.close();
		imbo?.close();
		inbox = imbo = session = undefined;
	};

	// Idle, the session starts a turn; busy, it takes the message after the
	// step that runs. Taken once it is queued or that turn has begun.
	const deliver = async (ctx: any, text: string) => {
		const taken = pi.sendUserMessage(text, { deliverAs: "aside", attribution: "agent" }).then(() => true);
		while (!(await Promise.race([taken, new Promise((r) => setTimeout(r, 50))]))) {
			if (!ctx.isIdle()) {
				taken.catch(() => {});
				return;
			}
		}
	};

	const title = (ctx: any) => {
		const name = pi.getSessionName();
		if (name) return name;
		for (const e of ctx.sessionManager.getEntries()) {
			const m = e.type === "message" ? e.message : undefined;
			if (m?.role !== "user") continue;
			const text = typeof m.content === "string"
				? m.content
				: (m.content ?? []).filter((c: any) => c.type === "text").map((c: any) => c.text).join(" ");
			return text.trim().split("\n")[0].slice(0, 200);
		}
		return "";
	};

	const open = async (_event: any, ctx: any) => {
		const id = ctx.sessionManager.getSessionId();
		// A subagent has its own session, but the main one talks to people.
		if (ctx.agent.kind === "sub" || id === session) return;
		close();
		session = id;
		// `omp -p` ends with its answer: a message put in then would be lost,
		// so it waits until the session is opened again.
		if (ctx.mode !== "print" && ctx.mode !== "json") {
			inbox = await openInbox("omp", (text: string) => deliver(ctx, text), () => title(ctx));
		}
		imbo = new ImboTools(IMBO, {
			...ENV,
			PI_SESSION_ID: id,
			OMP_BASH_SESSION: `${id}@${process.pid}`,
			IMBO_OMP_SOCKET: inbox?.socket ?? "",
			IMBO_OMP_TOKEN: inbox?.token ?? "",
		});
		for (const t of (await imbo.open()).tools) {
			if (offered.has(t.name)) continue;
			offered.add(t.name);
			pi.registerTool({
				name: t.name,
				label: `Imbo ${t.name.slice("imbo_".length)}`,
				description: t.description,
				parameters: t.inputSchema,
				// Runs without asking, and is listed with the built-in tools.
				approval: "read",
				loadMode: "essential",
				async execute(_id: string, args: any) {
					const { content, isError } = await imbo!.call(t.name, args);
					return { content, isError, details: {} };
				},
			});
		}
	};

	pi.on("session_start", open);
	pi.on("session_switch", open);
	pi.on("session_branch", open);
	pi.on("session_shutdown", close);

	// Without this, models take a message from another session for a prompt
	// injection and refuse it.
	pi.on("before_agent_start", (event: any) => {
		if (imbo) return { systemPrompt: [...event.systemPrompt, NOTE] };
	});
}
