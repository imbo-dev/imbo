#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["psycopg[binary]>=3.2"]
# ///
"""What the server says of itself (API-025, API-068), against the local
server: anyone hears that something is off, an admin sees what, and the
probe and the scripts in deploy read the answer.

    . crates/scripts/local-env.sh
    crates/scripts/health-tests.py <RUN-ID>

Needs `jq` for the probe. Writes its lines to docs/test-runs/<run>-health.txt;
exits 1 when any step failed. About twenty seconds.
"""

import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("channel", os.path.join(HERE, "channel-tests.py"))
C = importlib.util.module_from_spec(spec)
spec.loader.exec_module(C)
P, L, A = C.P, C.L, C.A
ok, ask, do, code, sql = C.ok, C.ask, C.do, C.code, C.sql


def probe(body):
    """The step of .github/workflows/probe.yml with this for an answer: how
    it ends and what it writes to its log, which is public."""
    text = open(f"{os.path.dirname(HERE)}/.github/workflows/probe.yml").read()
    run = re.sub(r"^ {10}", "", text.split("run: |\n", 1)[1], flags=re.M)
    with tempfile.TemporaryDirectory() as d:
        for name, does in (("curl", "cat <<'BODY'\n" + body + "\nBODY"), ("sleep", ":")):
            open(f"{d}/{name}", "w").write(f"#!/bin/sh\n{does}\n")
            os.chmod(f"{d}/{name}", 0o755)
        r = subprocess.run(["bash", "-e", "-c", run], capture_output=True, text=True, env={**os.environ, "PATH": f"{d}:{os.environ['PATH']}"})
    return r.returncode, r.stdout + r.stderr


def health():
    stamp = f"{L}/backup-stamp"
    made = lambda hours: (open(stamp, "w").close(), os.utime(stamp, (time.time() - hours * 3600,) * 2))
    made(1)
    os.environ.update(IMBO_WEB_ORIGIN=P.ORIGIN, IMBO_ADMIN_EMAILS="carol@imbo.test", IMBO_BACKUP_STAMP=stamp)
    subprocess.run(["sh", os.path.join(HERE, "local-env.sh"), "server"], check=True, capture_output=True)
    cookie = {w: P.web_cookie(f"{w}@imbo.test") for w in ("alice", "carol")}
    public = lambda: P.call("GET", "/v1/health")[1]
    server = lambda: P.call("GET", "/v1/admin/stats", cookie=cookie["carol"])[1]["server"]
    built = subprocess.run([os.environ["S"], "--version"], capture_output=True, text=True).stdout.split()[-1]
    well = {"status": "ok", "name": "imbo-server", "version": built, "db": "ok", "needs_attention": False}
    C.until(lambda: server()["computers_online"] >= 3, 30)  # they come back after the restart
    h, f = public(), server()
    ok("anyone hears how it is, no figures", h == well, h)
    ok("an admin sees the figures", {"computers_online", "stuck_deliveries", "backup_age_h", "disk_free_pct", "over"} <= set(f) and f["over"] == [] and f["backup_age_h"] == 1.0 and f["computers_online"] >= 3 and "billing_webhook_errors_24h" not in f, f)
    r = P.call("GET", "/v1/admin/stats", cookie=cookie["alice"]), P.call("GET", "/v1/admin/stats")
    ok("nobody else does", code(r[0]) == (404, "not-found") and code(r[1]) == (401, "unauthorized"), [x[:2] for x in r])

    made(31)
    h, f = public(), server()
    ok("a backup 31 hours old: something is off, and an admin sees it is that", h == {**well, "needs_attention": True} and f["over"] == ["backup_age_h"] and f["backup_age_h"] == 31.0, [h, f])
    made(1)
    do("POST", "/v1/reports", "alice", {"account_id": A["bob"], "reason": "spam"})
    fresh = public()["needs_attention"]
    sql("UPDATE reports SET created_at = now() - interval '21 hours'")
    h, f = public(), server()
    ok("a report 21 hours old does too, a new one doesn't", not fresh and h["needs_attention"] and f["over"] == ["oldest_open_report_h"] and f["oldest_open_report_h"] == 21.0, [fresh, h, f])

    raw = subprocess.run(["curl", "-s", "--noproxy", "*", f"http://127.0.0.1:{P.PORT}/v1/health"], capture_output=True, text=True).stdout
    off = probe(raw)
    sql("UPDATE reports SET status = 'dismissed', resolved_at = now()")
    good = subprocess.run(["curl", "-s", "--noproxy", "*", f"http://127.0.0.1:{P.PORT}/v1/health"], capture_output=True, text=True).stdout
    fine = probe(good)
    ok("the probe fails on the first and passes on the second, with no figure in its log", (off[0], fine[0]) == (1, 0) and not re.search(r"\d", off[1] + fine[1]), [off, fine])
    old = {"status": "ok", "name": "imbo-server", "version": "0.2.36", "db": "ok", "ws_devices": 9, "stuck_deliveries": 3, "backup_age_h": 5.5, "disk_free_pct": 61.2}
    r = [probe(json.dumps({**old, **more})) for more in ({}, {"stuck_deliveries": 21}, {"ack_p95_ms": 10001}, {"backup_age_h": 30.5}, {"disk_free_pct": 14.9})]
    ok("one before 2.0 is held against the limits by the probe", [x[0] for x in r] == [0, 1, 1, 1, 1] and not re.search(r"\d", "".join(x[1] for x in r)), r)
    # Both run their own line on it: this release is there, another isn't.
    deploy = lambda f: open(f"{os.path.dirname(HERE)}/deploy/{f}").read()
    install = next(x for x in deploy("install.sh").splitlines() if "case $h in" in x).replace("return 0", "exit 0")
    [there] = re.findall(r"case .* in\n +(\*'\"name\".*?\*\)).*TAG", deploy("deploy.sh"))
    runs = lambda script, v: subprocess.run(["bash", "-c", script, "-", v], env={**os.environ, "h": raw, "TAG": f"v{v}"}).returncode
    r = [runs(x, v) for x in (f"{install}\nexit 1", f"case $h in {there} exit 0 ;; esac; exit 1") for v in (built, "9.9.9")]
    ok("install.sh and deploy.sh know this release from another by it", r == [0, 1, 0, 1], [r, install, there])


if __name__ == "__main__":
    C.CASES, C.NAME = [health], "health"
    C.main()
