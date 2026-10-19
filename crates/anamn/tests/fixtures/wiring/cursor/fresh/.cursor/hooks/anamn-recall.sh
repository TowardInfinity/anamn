#!/bin/sh
# Written by `anamn setup --install cursor`; `anamn setup --uninstall cursor`
# removes it. cursor-agent runs it before each prompt (`beforeSubmitPrompt`):
# the recalled memory goes back as `additional_context`, and the prompt is
# kept for this conversation's capture. Nothing recalled prints nothing.
PATH="$HOME/.local/bin:$PATH" ANAMN_HARNESS=cursor exec anamn hook recall --payload --hook-output=flat
