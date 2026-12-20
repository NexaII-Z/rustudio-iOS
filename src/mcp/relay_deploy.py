#!/usr/bin/env python3
"""Deploys your RuStudio relay to your own Cloudflare account (free plan).

What you need (once):
  1. A Cloudflare account (free).
  2. An API token: dash.cloudflare.com > My Profile > API Tokens > Create Token >
     the "Edit Cloudflare Workers" template > Continue > Create. Copy the token.
  3. Your Account ID: dash.cloudflare.com > Workers & Pages (shown on the right).

Run this file with Python 3 (no packages needed). It asks for the token and
the account ID (or reads CF_API_TOKEN and CF_ACCOUNT_ID), uploads the relay as
the Worker "rustudio-relay" with a Durable Object, turns on its workers.dev
address and prints it. Paste that address into RuStudio (MCP > Connect >
Public address). Running it again updates the same Worker.

The key below is the one RuStudio shows; the relay only lets a RuStudio that
has this key connect. Make a new key in RuStudio and run this again to change it.
"""
import getpass
import json
import os
import sys
import time
import urllib.error
import urllib.request
import uuid

AGENT_KEY = "__AGENT_KEY__"
WORKER_NAME = "rustudio-relay"
API = "https://api.cloudflare.com/client/v4"
WORKER_JS = r'''__WORKER_JS__'''


def call(method, path, token, body=None, content_type="application/json"):
    data = body
    if body is not None and not isinstance(body, bytes):
        data = json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method=method)
    req.add_header("Authorization", "Bearer " + token)
    req.add_header("User-Agent", "rustudio-relay-deploy/1")
    if data is not None:
        req.add_header("Content-Type", content_type)
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            text = r.read().decode()
    except urllib.error.HTTPError as e:
        text = e.read().decode()
    except Exception as e:
        return {"success": False, "errors": [{"message": str(e)}]}
    try:
        return json.loads(text)
    except ValueError:
        return {"success": False, "errors": [{"message": text[:300]}]}


def problems(reply):
    errs = reply.get("errors") or []
    return "; ".join(str(e.get("message", e)) for e in errs) or "unknown error"


def multipart(parts):
    boundary = "----rustudio" + uuid.uuid4().hex
    body = b""
    for name, filename, ctype, content in parts:
        disp = 'form-data; name="%s"' % name
        if filename:
            disp += '; filename="%s"' % filename
        body += ("--%s\r\nContent-Disposition: %s\r\nContent-Type: %s\r\n\r\n" % (boundary, disp, ctype)).encode()
        body += content.encode() + b"\r\n"
    body += ("--%s--\r\n" % boundary).encode()
    return body, "multipart/form-data; boundary=" + boundary


def upload(account, token, migrations):
    meta = {
        "main_module": "worker.js",
        "compatibility_date": "2025-06-01",
        "bindings": [
            {"type": "durable_object_namespace", "name": "RELAY", "class_name": "Relay"},
            {"type": "secret_text", "name": "AGENT_KEY", "text": AGENT_KEY},
        ],
    }
    if migrations is not None:
        meta["migrations"] = migrations
    body, ctype = multipart([
        ("metadata", None, "application/json", json.dumps(meta)),
        ("worker.js", "worker.js", "application/javascript+module", WORKER_JS),
    ])
    return call("PUT", "/accounts/%s/workers/scripts/%s" % (account, WORKER_NAME), token, body, ctype)


def main():
    token = os.environ.get("CF_API_TOKEN") or getpass.getpass("Cloudflare API token: ").strip()
    account = os.environ.get("CF_ACCOUNT_ID") or input("Cloudflare Account ID: ").strip()
    if not token or not account:
        sys.exit("A token and an account ID are needed.")

    print("Uploading the relay ...")
    # The Durable Object's first deploy needs a migration; the API has taken
    # more than one spelling, and a later deploy needs none.
    variants = [
        {"new_tag": "v1", "new_sqlite_classes": ["Relay"]},
        [{"tag": "v1", "new_sqlite_classes": ["Relay"]}],
        None,
    ]
    reply = None
    notes = []
    for migrations in variants:
        reply = upload(account, token, migrations)
        if reply.get("success"):
            break
        notes.append(problems(reply))
    if not reply or not reply.get("success"):
        print("The upload failed:")
        for n in notes:
            print("  -", n)
        print("Check that the token has the 'Workers Scripts: Edit' permission for this account.")
        sys.exit(1)
    print("Uploaded.")

    reply = call("GET", "/accounts/%s/workers/subdomain" % account, token)
    sub = (reply.get("result") or {}).get("subdomain")
    if not sub:
        sub = "rustudio-" + AGENT_KEY[:8]
        reply = call("PUT", "/accounts/%s/workers/subdomain" % account, token, {"subdomain": sub})
        if not reply.get("success"):
            print("Couldn't create your workers.dev name:", problems(reply))
            print("Open Workers & Pages > rustudio-relay > Settings > Domains & Routes and turn on workers.dev.")
            sys.exit(1)
    reply = call("POST", "/accounts/%s/workers/scripts/%s/subdomain" % (account, WORKER_NAME), token,
                 {"enabled": True, "previews_enabled": False})
    if not reply.get("success"):
        print("Couldn't turn the address on:", problems(reply))
        print("Open Workers & Pages > rustudio-relay > Settings > Domains & Routes and turn on workers.dev.")

    url = "https://%s.%s.workers.dev" % (WORKER_NAME, sub)
    ok = False
    for _ in range(6):
        try:
            req = urllib.request.Request(url + "/", headers={"User-Agent": "rustudio-relay-deploy/1"})
            with urllib.request.urlopen(req, timeout=15) as r:
                ok = b"relay is running" in r.read()
        except Exception:
            ok = False
        if ok:
            break
        time.sleep(4)
    print()
    print("Your relay address:", url)
    print("It answers:" , "yes" if ok else "not yet (give it a minute; the address can take a while to start)")
    print("Paste it into RuStudio: MCP > Connect > Public address.")


if __name__ == "__main__":
    main()
