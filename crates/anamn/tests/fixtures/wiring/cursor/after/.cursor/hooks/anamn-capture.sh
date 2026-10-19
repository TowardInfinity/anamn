#!/bin/sh
# Written by `anamn setup --install cursor`; `anamn setup --uninstall cursor`
# removes it. cursor-agent runs it after each response (`afterAgentResponse`):
# a salient turn is kept, paired with the prompt the recall hook stashed.
PATH="$HOME/.local/bin:$PATH" ANAMN_HARNESS=cursor exec anamn hook capture
