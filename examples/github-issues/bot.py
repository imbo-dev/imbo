#!/usr/bin/env python3
"""Has an agent look at every new issue of a repository and draft a comment,
which goes on GitHub once you said yes on your phone.

GitHub sends new issues to /github, and Imbo sends what became of them to
/imbo. Both are signed, and neither is believed without checking. Needs
nothing but Python 3.9.
"""

import base64
import hashlib
import hmac
import json
import os
import sqlite3
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer

IMBO_URL = os.environ.get("IMBO_URL", "https://api.imbo.dev")
IMBO_KEY = os.environ["IMBO_KEY"]
IMBO_SECRET = os.environ.get("IMBO_SECRET", "")
GITHUB_SECRET = os.environ["GITHUB_SECRET"]
REPO = os.environ["REPO"]
GH = os.environ.get("GH", "gh")
PORT = int(os.environ.get("PORT", 8787))

# Nothing from the issue goes in here but its number: anyone can open one.
TASK = """\
Someone opened issue #{number} in {repo}; it is in <input>. This folder is a clone of that repository.

1. Read the code the issue is about. Don't change any files.
2. Write a comment for the issue, 120 words at most: what you found, in which files, and what to do next. Say what you are not sure of.
3. Ask the owner whether to post it. Put the whole comment in the question, because they read it on a phone.
4. After a yes, write the comment to a temporary file and post it with
   {gh} issue comment {number} --repo {repo} --body-file <the file>
   After a no, don't post it; you are still done."""

SCHEMA = {
    "type": "object",
    "additionalProperties": False,
    "required": ["kind", "files", "comment", "posted"],
    "properties": {
        "kind": {"enum": ["bug", "feature", "question", "unclear"]},
        "files": {"type": "array", "items": {"type": "string"}},
        "comment": {"type": "string"},
        "posted": {"type": "boolean"},
    },
}


# Imbo's events carry the job, not the issue it was for.
db = sqlite3.connect("issues.db", isolation_level=None)
db.execute("CREATE TABLE IF NOT EXISTS jobs (id TEXT PRIMARY KEY, issue INTEGER, rev INTEGER, state TEXT, content TEXT)")


def start(issue):
    n = issue["number"]
    body = {
        # GitHub sends an issue again when you press Redeliver; the same key
        # is the same job.
        "key": f"{REPO}#{n}",
        "content": {
            "task": TASK.format(number=n, repo=REPO, gh=GH),
            "input": {"title": issue["title"], "body": issue["body"], "from": issue["user"]["login"]},
            "schema": SCHEMA,
        },
    }
    req = urllib.request.Request(
        f"{IMBO_URL}/v1/jobs",
        json.dumps(body).encode(),
        {"authorization": f"Bearer {IMBO_KEY}", "content-type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=8) as r:
        job = json.load(r)["job"]
    db.execute("INSERT OR IGNORE INTO jobs VALUES (?, ?, 0, 'queued', '{}')", (job["id"], n))
    print(f"#{n} handed to an agent, job {job['id']}", flush=True)


def heard(event):
    """What became of a job. Events can come twice or out of order; `rev`
    only goes up."""
    job = event["data"]
    content = job["content"]
    row = db.execute("SELECT issue FROM jobs WHERE id = ? AND rev < ?", (job["id"], job["rev"])).fetchone()
    if not row:
        return
    db.execute(
        "UPDATE jobs SET rev = ?, state = ?, content = ? WHERE id = ?",
        (job["rev"], job["state"], json.dumps(content), job["id"]),
    )
    if job["state"] == "done":
        r = content["result"]
        said = f"{r['kind']}, {'comment posted' if r['posted'] else 'comment not posted'}"
    elif job["state"] == "waiting":
        said = "waiting for your answer on your phone"
    elif event["type"] == "job.offline":
        said = "the computer is offline; it goes on when it is back"
    else:
        said = f"{job['state']}, {job.get('error')}: {content.get('reason', '')}"
    print(f"#{row[0]} {said}", flush=True)


def from_github(headers, body):
    want = "sha256=" + hmac.new(GITHUB_SECRET.encode(), body, hashlib.sha256).hexdigest()
    return hmac.compare_digest(want, headers.get("x-hub-signature-256", ""))


def from_imbo(headers, body):
    at = headers.get("webhook-timestamp", "")
    # An old one is somebody's copy: Imbo signs every try anew.
    if not IMBO_SECRET or not at.isdecimal() or abs(time.time() - int(at)) > 300:
        return False
    signed = f"{headers.get('webhook-id', '')}.{at}.".encode() + body
    key = base64.b64decode(IMBO_SECRET.removeprefix("whsec_"))
    want = "v1," + base64.b64encode(hmac.new(key, signed, hashlib.sha256).digest()).decode()
    return hmac.compare_digest(want, headers.get("webhook-signature", ""))


class Bot(BaseHTTPRequestHandler):
    timeout = 10

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length", 0)))
        check = {"/github": from_github, "/imbo": from_imbo}.get(self.path)
        if not check:
            return self.answer(404)
        if not check(self.headers, body):
            return self.answer(401)
        event = json.loads(body)
        if self.path == "/imbo":
            heard(event)
        elif self.headers.get("x-github-event") == "issues" and event["action"] == "opened":
            if event["repository"]["full_name"] != REPO:
                return self.answer(403)
            try:
                start(event["issue"])
            except urllib.error.HTTPError as e:
                print(f"#{event['issue']['number']} not taken, {e.code}: {json.load(e).get('detail')}", flush=True)
                return self.answer(502)
            except OSError as e:
                print(f"#{event['issue']['number']} not taken: {e}", flush=True)
                return self.answer(502)
        self.answer(204)

    def answer(self, status):
        self.send_response(status)
        self.send_header("content-length", "0")
        self.end_headers()

    def log_message(self, *_):
        pass


if __name__ == "__main__":
    print(f"Issues of {REPO} on http://127.0.0.1:{PORT}/github", flush=True)
    HTTPServer(("127.0.0.1", PORT), Bot).serve_forever()
