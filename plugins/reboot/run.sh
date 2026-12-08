#!/bin/sh
# `reboot`: one row; Enter restarts the Mac. Apps quit normally first, so one with
# unsaved changes can still stop it. Goes through System Events, so macOS asks for
# Automation permission once.
cat <<'JSON'
{"items":[{"title":"Restart Mac","subtitle":"Quits all apps, then restarts","verb":"Restart","icon":{"symbol":"restart"},"action":{"type":"run","cmd":"/usr/bin/osascript","args":["-e","tell application \"System Events\" to restart"]}}]}
JSON
