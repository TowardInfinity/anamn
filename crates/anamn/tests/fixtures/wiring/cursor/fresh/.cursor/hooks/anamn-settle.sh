#!/bin/sh
# Written by `anamn setup --install cursor`; `anamn setup --uninstall cursor`
# removes it. cursor-agent runs it when a session ends (`sessionEnd`): it
# starts `anamn hook settle` in the background and returns at once.
cat >/dev/null
PATH="$HOME/.local/bin:$PATH" ANAMN_HARNESS=cursor nohup anamn hook settle </dev/null >/dev/null 2>&1 &
