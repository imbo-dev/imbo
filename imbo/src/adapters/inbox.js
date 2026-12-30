import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";

// A socket for one session whose token only Imbo's background daemon knows.
// One request per connection, one JSON line each way: `deliver` puts a
// message into the session, `info` says it is still this one. `folder` is for
// a tool whose process runs elsewhere than its sessions, `models` for one
// whose sessions can go on with another model: `now()`, `list()`, and
// `set(id, effort)`, which says whether the turn it is at ends as it began.
async function openInbox(tool, deliver, title, folder, models) {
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
		const model = async () => {
			try {
				return (await models.now()) ?? null;
			} catch {
				// A version of the tool that lacks a call still takes messages.
				return null;
			}
		};
		if (req.op === "info")
			return { ok: true, title: await title(), folder: folder?.(), model: models && (await model()) };
		if (models && req.op === "models")
			return { ok: true, models: await models.list(), now: await model() };
		if (models && req.op === "set_model") {
			const later = await models.set(req.model, req.effort ?? undefined);
			return { ok: true, later: !!later, now: await model() };
		}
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
