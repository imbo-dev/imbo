import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";

// A socket for one session whose token only Imbo's background daemon knows.
// One request per connection, one JSON line each way: `deliver` puts a
// message into the session, `info` says it is still this one. `folder` is for
// a tool whose process runs elsewhere than its sessions.
async function openInbox(tool, deliver, title, folder) {
	const token = randomBytes(24).toString("hex");
	const dir = mkdtempSync(join(tmpdir(), `imbo-${tool}-`));
	const socket = join(dir, "in.sock");
	const answer = async (line) => {
		const req = JSON.parse(line);
		if (req.token !== token) throw new Error("wrong token");
		if (req.op === "deliver" && typeof req.text === "string") {
			await deliver(req.text);
			return { ok: true };
		}
		if (req.op === "info") return { ok: true, title: await title(), folder: folder?.() };
		throw new Error("unknown request");
	};
	const server = createServer((conn) => {
		let buf = "";
		let done = false;
		conn.setEncoding("utf8");
		conn.on("error", () => {});
		conn.on("data", (chunk) => {
			buf += chunk;
			const nl = buf.indexOf("\n");
			if (done || nl < 0) return;
			done = true;
			answer(buf.slice(0, nl))
				.catch((e) => ({ ok: false, error: String(e?.message ?? e) }))
				.then((reply) => conn.end(JSON.stringify(reply) + "\n"));
		});
	});
	await new Promise((resolve, reject) => {
		server.once("error", reject);
		server.listen(socket, resolve);
	});
	return {
		socket,
		token,
		close() {
			server.close();
			rmSync(dir, { recursive: true, force: true });
		},
	};
}
