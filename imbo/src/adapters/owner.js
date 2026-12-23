import { randomUUID } from "node:crypto";
import { connect } from "node:net";

const DAEMON = __DAEMON__;

// Something the session waits for a yes or no to, while the tool's own prompt
// for it stays open: `register` and `ask` are what the daemon is told.
// `answer` gets the owner's yes or no from elsewhere, tells the tool, and is
// true once the tool took it. A daemon that restarts is asked again as the
// same one. The function returned says it ended at the tool's own prompt,
// with a yes or no, or with nothing when nobody can answer any more.
function askOwner(register, ask, answer) {
	const said = [{ op: "register", ...register }, { op: "ask", ask_id: randomUUID(), beside: true, ...ask }];
	let conn;
	let over = false;
	const end = (how) => {
		if (!over) conn.end(JSON.stringify(how) + "\n");
		over = true;
	};
	const open = () => {
		if (over) return;
		let buf = "";
		let registered = false;
		conn = connect(DAEMON);
		conn.unref();
		conn.setEncoding("utf8");
		conn.on("error", () => {});
		conn.on("close", () => setTimeout(open, 2000).unref());
		conn.on("data", async (chunk) => {
			const lines = (buf + chunk).split("\n");
			buf = lines.pop();
			for (const line of lines) {
				if (!registered) {
					registered = true;
					continue;
				}
				const { allow } = JSON.parse(line);
				if (typeof allow !== "boolean") end({});
				else if (await Promise.resolve(answer(allow)).catch(() => false)) end({ heard: true });
			}
		});
		conn.write(said.map((s) => JSON.stringify(s) + "\n").join(""));
	};
	open();
	return (allow) => end({ allow });
}

// What the session is at, for its owner to see elsewhere. The daemon keeps
// what it was told last, and is told again now and then in case it restarted.
function tellOwner(tool, session_id) {
	const at = { busy: false, since: new Date().toISOString(), waits: false };
	const waiting = new Set();
	let timer;
	const tell = () => {
		const conn = connect(DAEMON);
		conn.unref();
		conn.on("error", () => {});
		conn.on("data", () => conn.end());
		conn.write(JSON.stringify({ op: "at", tool, session_id, ...at }) + "\n");
		if (at.busy) soon(30_000);
	};
	const soon = (ms = 300) => {
		clearTimeout(timer);
		timer = setTimeout(tell, ms);
		timer.unref();
	};
	const turn = (to) => {
		if (Object.keys(to).every((k) => at[k] === to[k])) return;
		Object.assign(at, to, { since: new Date().toISOString() });
		soon();
	};
	return {
		busy(busy) {
			if (busy && !at.busy) at.step = undefined;
			if (!busy) waiting.clear();
			turn({ busy, waits: waiting.size > 0 });
		},
		// Something the person has to answer, by its ID, and whether it still is.
		waits(id, on) {
			if (on) waiting.add(id);
			else waiting.delete(id);
			turn({ waits: waiting.size > 0 });
		},
		begins(id, name, input) {
			// What is written to a file is no step.
			const short = (_, v) => (typeof v === "string" ? v.slice(0, 1000) : v);
			at.step = { id, name, input: JSON.parse(JSON.stringify(input ?? {}, short)) };
			soon();
		},
		ended(id) {
			if (at.step?.id !== id) return;
			at.step.ended = new Date().toISOString();
			soon();
		},
	};
}
