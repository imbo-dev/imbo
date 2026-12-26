#!/bin/sh
# Local test environment (docs/TEST.md §3).
#   . crates/scripts/local-env.sh            # variables only
#   crates/scripts/local-env.sh up [contacts] # server + seed + three daemons, e.g. up alice:bob,alice:carol
#   crates/scripts/local-env.sh server        # restart only the server, with this shell's IMBO_* variables
#   crates/scripts/local-env.sh down          # stop everything and delete $L
# $L must stay short: macOS limits Unix socket paths to 104 bytes, and
# Codex's control socket lives three levels under $L/codex-home.
# A second environment beside this one, from this checkout or another: set
# IMBO_TEST_HOME and IMBO_TEST_PORT before any of the above. parity-tests.py,
# receipt-tests.py, app-login.sh, web-login.sh, the web's inbox, send, bubbles,
# wake and receipts scripts and the App's app-ui.py (but for its cases that put
# a proxy on 18080) follow them, and so do the *-tests.py here but for
# iap-tests.py and alipay-tests.py, which keep to 18080.
ROOT=$(cd "$(dirname "${BASH_SOURCE:-$0}")/.." && pwd)
export L=${IMBO_TEST_HOME:-/tmp/imbo-t} IMBO_TEST_PORT=${IMBO_TEST_PORT:-18080}
export TH=$L/th TP=$L/tp TD=$L/td TA=$L/ta
export I="$ROOT/target/debug/imbo" S="$ROOT/target/debug/imbo-server" IMBO="$ROOT/target/debug/imbo"
export M="$ROOT/scripts/mcp-call.py"
# The caller's Claude profile stays out too: imbo setup writes into $CLAUDE_CONFIG_DIR,
# and test sessions sign in with ~/.claude like a fresh terminal. A zsh started from
# here on would read it back from ~/.zshenv, so its files are looked for in $L/zsh.
unset CLAUDE_CODE_SESSION_ID CLAUDE_CODE_MESSAGING_SOCKET CLAUDE_CODE_MESSAGING_TOKEN CLAUDECODE \
  CLAUDE_CODE_ENTRYPOINT CLAUDE_PID CLAUDE_CODE_CHILD_SESSION CODEX_THREAD_ID AI_AGENT AGENT \
  CLAUDE_CONFIG_DIR ANTHROPIC_BASE_URL ANTHROPIC_AUTH_TOKEN
export CODEX_HOME=$L/codex-home ZDOTDIR=$L/zsh

# Only bob's daemon sees the test Codex home; the others get an empty one.
# None sees the Antigravity CLI sessions open on this computer: each looks in
# an empty folder unless the caller names one in ANTIGRAVITY_APP_DATA_DIR.
start_daemon() {
  ch=$L/$1/codex-none
  [ "$1" = bob ] && ch=$CODEX_HOME
  mkdir -p "$ch"
  # The payment keys are for the server only.
  env -u IMBO_WAFFO_PRIVATE_KEY -u IMBO_ALIPAY_PRIVATE_KEY CODEX_HOME=$ch IMBO_HOME=$L/$1 \
    ANTIGRAVITY_APP_DATA_DIR="${ANTIGRAVITY_APP_DATA_DIR:-$L/$1/agy-none}" \
    nohup "$I" daemon >> "$L/$1/daemon.log" 2>&1 &
}

# Code requests skip the one-a-minute and 20-an-hour limits unless the
# shell sets IMBO_SKIP_CODE_WAIT=0, as the cases that test those limits do.
start_server() {
  # A server already there would answer for this one. curl exits 7 when
  # nothing listens.
  curl -s -m 2 --noproxy '*' -o /dev/null "http://127.0.0.1:$IMBO_TEST_PORT/"
  if [ $? -ne 7 ]; then
    echo "Port $IMBO_TEST_PORT is taken; set IMBO_TEST_PORT to a free one." >&2
    exit 1
  fi
  (cd "$L" || exit
    IMBO_DATA_DIR=$L/server IMBO_LISTEN=127.0.0.1:$IMBO_TEST_PORT IMBO_MAIL_LOG_ONLY=1 IMBO_DEV=1 \
      IMBO_SKIP_CODE_WAIT=${IMBO_SKIP_CODE_WAIT:-1} nohup "$S" >> "$L/server.log" 2>&1 &
    echo $! > "$L/server.pid")
  until curl -sf -m 2 --noproxy '*' "http://127.0.0.1:$IMBO_TEST_PORT/v1/health" >/dev/null; do sleep 0.3; still_up; done
}

# The server stops as it starts when something took its port meanwhile.
still_up() {
  kill -0 "$(cat "$L/server.pid")" 2>/dev/null && return
  echo "The server stopped; see $L/server.log." >&2
  exit 1
}

# Every process of this computer: its command, then its environment.
processes() {
  if [ "$(uname)" = Darwin ]; then ps -axwwE -o pid=,command=; else ps axwwe -o pid=,args=; fi
}

# The processes of the programs named: servers and their databases with their
# data in $L, and daemons, mcp, hook and wait processes with their Imbo home
# there. The path of the program can't tell: another environment from this
# checkout runs the same one.
own() {
  processes | awk -v l="$L/" -v names="(^|/)($1)$" '
    $2 !~ names { next }
    {
      key = $2 ~ /imbo$/ ? "IMBO_HOME" : "IMBO_DATA_DIR"; home = at = ""
      for (i = 3; i <= NF; i++) {
        if (index($i, key "=") == 1) at = substr($i, length(key) + 2)
        if (index($i, "HOME=") == 1) home = substr($i, 6)
      }
      if (at == "") at = home
      if (index(at, l) == 1) print $1
    }'
}

case "${1:-}" in
  up)
    mkdir -p "$L/work" "$CODEX_HOME"
    start_server
    if [ -n "${2:-}" ]; then
      IMBO_DATA_DIR=$L/server "$S" dev seed --homes "$L" --contacts "$2" > "$L/ids.tsv"
    else
      IMBO_DATA_DIR=$L/server "$S" dev seed --homes "$L" > "$L/ids.tsv"
    fi
    for n in alice bob carol; do start_daemon $n; done
    for n in alice bob carol; do
      until grep -q connected "$L/$n/daemon.log" 2>/dev/null; do sleep 0.2; still_up; done
    done
    cat "$L/ids.tsv"
    ;;
  daemon)
    start_daemon "$2"
    ;;
  server)
    pid=$(cat "$L/server.pid")
    kill "$pid"
    while kill -0 "$pid" 2>/dev/null; do sleep 0.2; done
    start_server
    ;;
  down)
    # The tool sessions belong to the environment in /tmp/imbo-t.
    [ "$L" = /tmp/imbo-t ] && tmux -L imbo-test kill-server 2>/dev/null
    # The fake App Store of apple-env.sh.
    [ -s "$L/apple/serve.pid" ] && kill "$(cat "$L/apple/serve.pid")" 2>/dev/null
    # The fake Alipay of alipay-env.sh.
    [ -s "$L/alipay/serve.pid" ] && kill "$(cat "$L/alipay/serve.pid")" 2>/dev/null
    # The server drains connections for up to 5 s; deleting its database
    # under it leaves it hung on the port. Its Postgres is told to stop at
    # once rather than left to it: a server killed, or not up yet, leaves it
    # running, and one that waits for it more than 10 s kills it. A Postgres
    # killed leaves its shared memory behind, and with 32 of those on a Mac no
    # new one starts. One that initdb runs isn't told: it would leave its own.
    i=0; while [ -n "$(own 'imbo|imbo-server|postgres|initdb')" ] && [ $i -lt 50 ]; do
      own 'imbo|imbo-server' | xargs kill 2>/dev/null
      [ -z "$(own initdb)" ] && own postgres | xargs kill -QUIT 2>/dev/null
      sleep 0.2; i=$((i+1))
    done
    own 'imbo|imbo-server' | xargs kill -9 2>/dev/null
    # Tools started with HOME=$TH, $TP, $TD or $TA, such as opencode's
    # background service, Hermes Agent's gateway, DeepSeek Harness and
    # Antigravity CLI.
    processes | grep -E "HOME=($TH|$TP|$TD|$TA) " | grep -v grep | awk '{print $1}' | xargs kill 2>/dev/null
    ps -ax -o pid=,command= | grep "$L/codex-home" | grep -v grep | awk '{print $1}' | xargs kill 2>/dev/null
    sleep 1
    # MiniMax Code makes its plugin hook cache read-only.
    chmod -R u+w "$L" 2>/dev/null
    rm -rf "$L"
    ;;
esac
