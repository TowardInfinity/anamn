#!/usr/bin/env python3
# Written by `anamn setup --install hermes`; `anamn setup --uninstall hermes`
# removes it. Hermes runs this on every pre_llm_call: the hook payload arrives
# as JSON on stdin and {"context": "..."} on stdout is injected into the next
# turn (Hermes "Shell Hooks"). Any failure prints {} so a turn never breaks.
import json
import os
import subprocess
import sys

BUDGET = "1200"


def prompt_of(payload):
    extra = payload.get("extra")
    if isinstance(extra, dict):
        for key in ("user_message", "prompt", "message"):
            value = extra.get(key)
            if isinstance(value, str) and value.strip():
                return value.strip()
    value = payload.get("message")
    return value.strip() if isinstance(value, str) else ""


def main():
    try:
        payload = json.load(sys.stdin)
    except Exception:
        payload = {}
    if not isinstance(payload, dict):
        payload = {}
    prompt = prompt_of(payload)
    if not prompt:
        print("{}")
        return
    env = dict(os.environ)
    env["ANAMN_HARNESS"] = "hermes"
    # A gateway run by launchd or systemd has a minimal PATH; the installer
    # puts anamn in ~/.local/bin.
    env["PATH"] = os.path.expanduser("~/.local/bin") + os.pathsep + env.get("PATH", "")
    session = payload.get("session_id")
    if isinstance(session, str) and session:
        env["ANAMN_SESSION"] = session
    try:
        done = subprocess.run(
            ["anamn", "hook", "recall", "--budget", BUDGET, "--", prompt],
            capture_output=True,
            text=True,
            timeout=10,
            env=env,
        )
    except Exception:
        print("{}")
        return
    context = done.stdout.strip() if done.returncode == 0 else ""
    print(json.dumps({"context": context}) if context else "{}")


if __name__ == "__main__":
    main()
