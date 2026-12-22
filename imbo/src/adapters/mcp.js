import { spawn } from "node:child_process";

// Imbo's MCP server for one session, for tools that can't tell a server they
// start which session it is for: the extension runs it and offers its tools
// itself. Started again by the next call if it went away.
class ImboTools {
	constructor(command, env) {
		this.command = command;
		this.env = { ...process.env, ...env };
		this.waiting = new Map();
		this.last = 0;
	}

	// Its instructions and tools.
	open() {
		this.opened ??= this.start();
		return this.opened;
	}

	async call(name, args) {
		await this.open();
		return this.request("tools/call", { name, arguments: args ?? {} });
	}

	close() {
		this.child?.stdin.end();
		this.child?.kill();
	}

	async start() {
		const child = spawn(this.command, ["mcp"], { env: this.env, stdio: ["pipe", "pipe", "ignore"] });
		this.child = child;
		const gone = (e) => {
			if (this.child !== child) return;
			this.opened = undefined;
			for (const { reject } of this.waiting.values()) reject(e);
			this.waiting.clear();
		};
		child.on("error", gone);
		child.on("exit", () => gone(new Error("imbo mcp ended")));
		child.stdin.on("error", () => {});
		let buf = "";
		child.stdout.setEncoding("utf8");
		child.stdout.on("data", (chunk) => {
			const lines = (buf + chunk).split("\n");
			buf = lines.pop();
			for (const line of lines) this.answered(line);
		});
		const { instructions } = await this.request("initialize", {
			protocolVersion: "2025-11-25",
			capabilities: {},
			clientInfo: { name: "imbo-extension", version: "1" },
		});
		this.write({ method: "notifications/initialized" });
		const { tools } = await this.request("tools/list", {});
		return { instructions, tools };
	}

	answered(line) {
		if (!line.trim()) return;
		const m = JSON.parse(line);
		const wait = this.waiting.get(m.id);
		if (!wait) return;
		this.waiting.delete(m.id);
		if (m.error) wait.reject(new Error(m.error.message));
		else wait.resolve(m.result);
	}

	request(method, params) {
		const id = ++this.last;
		return new Promise((resolve, reject) => {
			this.waiting.set(id, { resolve, reject });
			this.write({ id, method, params });
		});
	}

	write(message) {
		this.child.stdin.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
	}
}
