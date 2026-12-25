#!/bin/sh
# Stand-in for the Claude CLI: runs the script that a test passes in FAKE_CLI_SCRIPT.
eval "$FAKE_CLI_SCRIPT"
