#!/usr/bin/env python3
# Written by `anamn setup --install hermes`; `anamn setup --uninstall hermes`
# removes it. Hermes runs this after every successful turn (post_llm_call):
# it passes the user message and the reply to `anamn hook capture`, which
# keeps only what the user asked to last or corrected and serves it from the
# next turn, unless `[hooks] capture = false` in anamn's config.toml turns
# capture off. Any failure is silent, so a turn never breaks.
import json
import os
import subprocess
import sys


def text(value):
    # A multimodal user_message is the list of content parts as sent: keep
    # its text parts.
    if isinstance(value, list):
        value = "\n".join(
            p.get("text", "") for p in value
            if isinstance(p, dict) and p.get("type") == "text" and isinstance(p.get("text"), str)
        )
    return value.strip() if isinstance(value, str) else ""


def main():
    try:
        payload = json.load(sys.stdin)
    except Exception:
        return
    if not isinstance(payload, dict):
        return
    extra = payload.get("extra")
    extra = extra if isinstance(extra, dict) else {}
    user = text(extra.get("user_message"))
    if not user:
        return
    turn = {"user": user, "assistant": text(extra.get("assistant_response"))}
    context = text(extra.get("agent_context"))
    if context:
        turn["agent_context"] = context
    env = dict(os.environ)
    env["ANAMN_HARNESS"] = "hermes"
    # A gateway run by launchd or systemd has a minimal PATH; the installer
    # puts anamn in ~/.local/bin.
    env["PATH"] = os.path.expanduser("~/.local/bin") + os.pathsep + env.get("PATH", "")
    session = payload.get("session_id")
    if isinstance(session, str) and session:
        turn["session"] = session
    try:
        subprocess.run(
            ["anamn", "hook", "capture"],
            input=json.dumps(turn),
            capture_output=True,
            text=True,
            timeout=5,
            env=env,
        )
    except Exception:
        pass


if __name__ == "__main__":
    main()
