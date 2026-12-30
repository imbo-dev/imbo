// Imbo for Oh My Pi: written by `imbo setup`, removed by `imbo uninstall`.
// Gives each session Imbo's tools, and puts messages from other sessions
// into it through a socket only Imbo's background daemon knows the token of.
// Its owner sees elsewhere what the session is at and what it asks for, and
// can say yes or no there.

__INBOX__
__MCP__
__OWNER__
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
	let at: any;
	const offered = new Set<string>();
	let equipped: Promise<unknown> = Promise.resolve();

	// What each call that runs is given: a prompt shows only some of it.
	const calls = new Map<string, any>();
	// The prompts that are open, by approval, and how to end their cards.
	const asks = new Map<string, { approval: any; end?: (allow?: boolean) => void }>();
	let unwatch = () => {};

	const ask = (ctx: any, { approvalId, toolCallId, toolName, reason, prompt }: any) => {
		const of = { tool: ENV.IMBO_HOST, session_id: session };
		const cwd = ctx.sessionManager.getCwd();
		const input = { arguments: calls.get(toolCallId), command: prompt.shellCommand, prompt: prompt.full, reason, cwd };
		return askOwner(
			{ ...of, messaging_socket: inbox.socket, messaging_token: inbox.token, pid: process.pid },
			{ ...of, name: toolName, input, folder: ctx.sessionManager.getRecordedCwd(), now: cwd },
			async (allow: boolean) => {
				const taken = ctx.resolveToolApproval(approvalId, allow ? "once" : "deny");
				// omp only says that an extension denied the call, and the model
				// tries it again. This reaches it along with that.
				if (taken && !allow) {
					const content = `The user said no to that ${toolName} call in Imbo. Don't try it again or another way; ask them what they want instead.`;
					pi.sendMessage({ customType: "imbo-refused", content, display: false }, { deliverAs: "aside" });
				}
				return taken;
			},
		);
	};

	// The answer given at omp's own prompt, which its journal keeps; none when
	// the turn was stopped instead.
	const answered = (ctx: any, { toolCallId, signal }: any) => {
		if (signal?.aborted) return;
		const is = (e: any) => e.customType === "tool_approval_resolved" && e.data.toolCallId === toolCallId;
		return ctx.sessionManager.getEntries().findLast(is)?.data.approved;
	};

	const look = (ctx: any) => {
		const open = new Map<string, any>(ctx.getPendingToolApprovals().map((a: any) => [a.approvalId, a]));
		for (const [id, approval] of open) {
			const known = asks.get(id);
			// Seen for the first time, something else may still answer it at once.
			if (!known) asks.set(id, { approval });
			else if (!known.end) {
				known.end = ask(ctx, approval);
				at.waits(id, true);
			}
		}
		for (const [id, { approval, end }] of asks) {
			if (open.has(id)) continue;
			asks.delete(id);
			at.waits(id, false);
			end?.(answered(ctx, approval));
		}
	};

	// omp has an event for approvals, but starts subagents later for everyone
	// once an extension listens to it: the open ones are looked at instead.
	const work = (ctx: any) => {
		if (!at) return;
		at.busy(true);
		unwatch();
		const timer = ctx.setInterval(() => look(ctx), 500);
		unwatch = () => ctx.clearTimer(timer);
	};

	const rest = () => {
		unwatch();
		for (const { end } of asks.values()) end?.();
		asks.clear();
		calls.clear();
		at?.busy(false);
	};

	const close = () => {
		rest();
		inbox?.close();
		imbo?.close();
		inbox = imbo = session = at = undefined;
	};

	// Idle, the session starts a turn; busy, it takes the message after the
	// step that runs. Taken once it is queued or that turn has begun.
	const deliver = async (ctx: any, text: string) => {
		// A turn only has the tools that are there when it starts: read before
		// Imbo's are, a message couldn't be answered. It comes again later.
		await Promise.race([equipped, new Promise((_, no) => setTimeout(no, 20_000, new Error("Imbo's tools aren't there yet")).unref())]);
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

	// What omp's own picker offers for a model: off where it can stop thinking.
	const efforts = ({ reasoning, thinking }: any): string[] => {
		const levels = (reasoning && thinking?.efforts) || [];
		const stops = levels.length && (!thinking.requiresEffort || thinking.suppressWhenOff);
		return stops ? ["off", ...levels] : [...levels];
	};
	const known = (m: any) => ({ id: `${m.provider}/${m.id}`, name: m.name });
	const models = (ctx: any) => {
		const available = (): any[] => ctx.modelRegistry.getAvailable();
		return {
			now: () => {
				const m = ctx.model;
				return m && { ...known(m), effort: efforts(m).length > 1 ? pi.getThinkingLevel() : undefined };
			},
			list: async () => {
				// omp puts its own copy here only for a bare literal; with a cast
				// inside the brackets, Bun would download one.
				const { providerDisplayName } = (await import("@oh-my-pi/pi-catalog/compat/auth").catch(() => ({}))) as any;
				const group = (m: any) => providerDisplayName?.(m.provider) ?? m.provider;
				return available().map((m) => ({ ...known(m), group: group(m), efforts: efforts(m), effort: m.thinking?.defaultLevel }));
			},
			set: async (id: string, effort?: string) => {
				const m = available().find((m) => known(m).id === id);
				if (!m || !(await pi.setModel(m))) throw new Error(`omp has no key for ${id}`);
				if (effort) pi.setThinkingLevel(effort);
			},
		};
	};

	const open = async (_event: any, ctx: any) => {
		const id = ctx.sessionManager.getSessionId();
		// A subagent has its own session, but the main one talks to people.
		if (ctx.agent.kind === "sub") return;
		// Opening the same one again stops its turn without a word.
		if (id === session) return rest();
		close();
		session = id;
		// `omp -p` ends with its answer: a message put in then would be lost,
		// so it waits until the session is opened again.
		if (ctx.mode !== "print" && ctx.mode !== "json") {
			inbox = await openInbox("omp", (text: string) => deliver(ctx, text), () => title(ctx), undefined, models(ctx));
			at = tellOwner(ENV.IMBO_HOST, id);
			// omp may load extensions after the first turn began.
			if (!ctx.isIdle()) work(ctx);
		}
		imbo = new ImboTools(IMBO, {
			...ENV,
			PI_SESSION_ID: id,
			IMBO_OMP_SESSION: `${id}@${process.pid}`,
			IMBO_OMP_SOCKET: inbox?.socket ?? "",
			IMBO_OMP_TOKEN: inbox?.token ?? "",
		});
		const offer = imbo.open().then(({ tools }: any) => tools.forEach(add));
		equipped = offer.catch(() => {});
		await offer;
	};

	const add = (t: any) => {
		if (offered.has(t.name)) return;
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
	};

	pi.on("session_start", open);
	pi.on("session_switch", open);
	pi.on("session_branch", open);
	pi.on("session_shutdown", close);

	pi.on("agent_start", (_event: any, ctx: any) => work(ctx));
	pi.on("agent_end", (event: any) => {
		if (!event.willContinue) rest();
	});
	pi.on("tool_execution_start", ({ toolCallId, toolName, args }: any) => {
		calls.set(toolCallId, args);
		at?.begins(toolCallId, toolName, args);
		if (toolName === "ask") at?.waits(toolCallId, true);
	});
	pi.on("tool_execution_end", ({ toolCallId }: any) => {
		calls.delete(toolCallId);
		at?.ended(toolCallId);
		at?.waits(toolCallId, false);
	});
	// omp stops the turn to have its plan looked at.
	pi.on("plan_review_requested", ({ reviewId }: any) => {
		at?.busy(true);
		at?.waits(reviewId, true);
	});
	pi.on("plan_review_resolved", ({ reviewId }: any, ctx: any) => {
		at?.waits(reviewId, false);
		if (ctx.isIdle()) at?.busy(false);
	});

	// Without this, models take a message from another session for a prompt
	// injection and refuse it.
	pi.on("before_agent_start", (event: any) => {
		if (imbo) return { systemPrompt: [...event.systemPrompt, NOTE] };
	});
}
