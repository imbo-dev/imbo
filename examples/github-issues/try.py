#!/usr/bin/env python3
"""Sends the bot a new issue the way GitHub would, without GitHub."""

import hashlib
import hmac
import json
import os
import sys
import urllib.error
import urllib.request

number = int(sys.argv[1]) if len(sys.argv) > 1 else 12
body = json.dumps(
    {
        "action": "opened",
        "repository": {"full_name": os.environ["REPO"]},
        "issue": {
            "number": number,
            "title": "SAVE10 takes too much off",
            "body": "I used SAVE10 on a 24.00 order and paid 14.00. I expected 21.60. Same with other small orders, but on a 100.00 one it is right.",
            "user": {"login": "mara-k"},
        },
    }
).encode()
req = urllib.request.Request(
    f"http://127.0.0.1:{os.environ.get('PORT', 8787)}/github",
    body,
    {
        "content-type": "application/json",
        "x-github-event": "issues",
        "x-hub-signature-256": "sha256=" + hmac.new(os.environ["GITHUB_SECRET"].encode(), body, hashlib.sha256).hexdigest(),
    },
)
try:
    urllib.request.urlopen(req).close()
    print(f"The bot took issue #{number}.")
except urllib.error.HTTPError as e:
    sys.exit(f"The bot answered {e.code}; it says why where it runs.")
