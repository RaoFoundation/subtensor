#!/usr/bin/env bash
# Run a command while the following steps continue, and collect it in a later
# step: composite actions have no background steps.
#   background.sh start NAME COMMAND [ARGUMENT...]
#   background.sh wait NAME    print the command's output, exit with its status
set -euo pipefail

[[ $# -ge 2 && "$2" =~ ^[a-z-]+$ ]] || { echo "usage: $0 start|wait NAME [COMMAND...]" >&2; exit 2; }
state="$RUNNER_TEMP/background-$2"

case "$1" in
  start)
    shift 2
    # The command holds the lock for as long as it lives, however it ends.
    exec 9> "$state.lock"
    flock 9
    {
      status=0
      "$@" > "$state.log" 2>&1 || status=$?
      echo "$status" > "$state.status"
    } < /dev/null > /dev/null 2>&1 &
    ;;
  wait)
    flock "$state.lock" cat "$state.log"
    exit "$(<"$state.status")"
    ;;
  *) echo "unknown command: $1" >&2; exit 2 ;;
esac
