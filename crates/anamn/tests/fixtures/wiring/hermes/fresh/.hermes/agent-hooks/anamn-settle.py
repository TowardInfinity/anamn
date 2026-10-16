#!/usr/bin/env python3
# Written by `anamn setup --install hermes`; `anamn setup --uninstall hermes`
# removes it. Hermes runs this once when a session closes: it starts
# `anamn hook settle` (maintenance proposals, never applied, and a sync round
# when sync is on) in the background and returns at once, printing nothing.
import os
import subprocess
import sys


def main():
    try:
        sys.stdin.read()
    except Exception:
        pass
    env = dict(os.environ)
    env["ANAMN_HARNESS"] = "hermes"
    # A gateway run by launchd or systemd has a minimal PATH; the installer
    # puts anamn in ~/.local/bin.
    env["PATH"] = os.path.expanduser("~/.local/bin") + os.pathsep + env.get("PATH", "")
    try:
        subprocess.Popen(
            ["anamn", "hook", "settle"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
            env=env,
        )
    except Exception:
        pass


if __name__ == "__main__":
    main()
