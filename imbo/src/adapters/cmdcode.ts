// Imbo for Command Code: written by `imbo setup`, removed by `imbo uninstall`.
// Command Code loads it as a mod: it gives each session Imbo's tools, and puts
// messages from other sessions into it through a socket only Imbo's background
// daemon knows the token of.

import { execFile, execFileSync } from "node:child_process";
import { readdirSync, readFileSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { dirname } from "node:path";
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

// What can be picked, as the tool prints it: by group, IDs in lower case and
// without their date. It may ask its server first, so it runs ahead of anyone
// asking, and what it said stands for five minutes; no answer, for half of one.
let printed: Promise<string> | undefined;
const print = () =>
	(printed ??= new Promise((resolve, reject) => {
		const args = [process.argv[1], "--no-auto-update", "--list-models"];
		execFile(process.execPath, args, (e, out) => {
			setTimeout(() => (printed = undefined), e ? 30_000 : 300_000).unref();
			e ? reject(e) : resolve(out);
		});
	}));

// What isn't printed, by the ID as printed: from the table the tool comes
// with, the catalog it fetched since, and the user's own models.
function details(): Map<string, any> {
	const all = new Map<string, any>();
	const add = (id: string, name: string, efforts?: string[]) =>
		all.set(id.replace(/[-@]\d{8}$/, "").toLowerCase(), { id, name, efforts: efforts ?? [] });
	const home = join(homedir(), ".commandcode");
	const catalogs = join(home, "cache/model-catalog/v1");
	const sources = [
		() => {
			const table = join(dirname(realpathSync(process.argv[1])), "bundled/command-code-knowledge/reference/models.md");
			for (const [, id, name, , efforts] of readFileSync(table, "utf8").matchAll(/^\| `(\S+)` \| (.+?) \| (.+?) \| (.+?) \|/gm))
				add(id, name, efforts === "—" ? [] : efforts.split(", "));
		},
		() => {
			for (const file of readdirSync(catalogs).filter((f) => f.endsWith(".json")))
				for (const m of JSON.parse(readFileSync(join(catalogs, file), "utf8")).body.data) add(m.id, m.name, m.reasoningEfforts);
		},
		() => {
			const own = JSON.parse(readFileSync(join(home, "providers.json"), "utf8"));
			for (const [provider, p] of Object.entries<any>(own.provider ?? own.providers))
				for (const [id, m] of Object.entries<any>(p?.models ?? {}))
					add(`${provider}/${id}`, m.name ?? id, m.reasoningEfforts ?? (m.reasoning ? ["low", "medium", "high"] : []));
		},
	];
	for (const read of sources) {
		// None of them has to be there.
		try {
			read();
		} catch {}
	}
	return all;
}

export default function (cmd: ModApi) {
	let inbox: any;
	let imbo: any;
	let offers: any[] | undefined;

	const models = {
		now: () => {
			// Nothing until it can be called by its name.
			if (!offers) return void models.list().catch(() => {});
			const id = cmd.getModel();
			const m = offers.find((m) => m.id === id);
			return id && { id, name: m?.name, effort: m?.efforts.length > 1 ? cmd.getEffort() : undefined };
		},
		list: async () => {
			const text = await print();
			const all = details();
			offers = [];
			for (const [, group, rows] of text.matchAll(/(?<=\n\n)(.+)\n\n((?:\S+ {2,}.+\n)+)/g))
				for (const row of rows.trim().split("\n")) {
					if (row.includes("(update required)")) continue;
					const id = row.split(" ")[0];
					offers.push({ ...(all.get(id) ?? { id, name: id, efforts: [] }), group: group.replace(/ \(byok\)$/, "") });
				}
			return offers;
		},
		set: (id: string, effort?: string) => {
			cmd.setModel(id);
			if (effort) cmd.setEffort(effort as any);
		},
	};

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
			inbox = await openInbox("cmdcode", deliver, title, undefined, models);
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
