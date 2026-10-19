#!/bin/sh
# Written by `anamn setup --install cursor`; `anamn setup --uninstall cursor`
# removes it. cursor-agent runs it after each tool call (`postToolUse`): a
# memory cued by the call goes back as `additional_context`.
PATH="$HOME/.local/bin:$PATH" ANAMN_HARNESS=cursor exec anamn hook cue --hook-output=flat
