#!/bin/sh
# A stand-in for the `claude` binary in tests: it replays canned stream-json lines and
# never calls a model. Its scenario lives in $FAKE_CLAUDE_DIR. Invocation N (1, 2, ...)
# records its arguments (N.argc and N.arg.1 ...), its stdin (N.stdin), its environment
# (N.env) and its pid (N.pid), then prints N.jsonl (or default.jsonl) on stdout and
# N.stderr on stderr, sleeps when N.hang exists, and exits with the code in N.exit.
dir=${FAKE_CLAUDE_DIR:?FAKE_CLAUDE_DIR is not set}
n=$(( $(cat "$dir/count" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$dir/count"
echo "$$" > "$dir/$n.pid"
i=0
for arg in "$@"; do
  i=$((i + 1))
  printf '%s' "$arg" > "$dir/$n.arg.$i"
done
echo "$i" > "$dir/$n.argc"
cat > "$dir/$n.stdin"
env > "$dir/$n.env"
if [ -f "$dir/$n.jsonl" ]; then
  cat "$dir/$n.jsonl"
elif [ -f "$dir/default.jsonl" ]; then
  cat "$dir/default.jsonl"
fi
if [ -f "$dir/$n.stderr" ]; then cat "$dir/$n.stderr" >&2; fi
if [ -f "$dir/$n.hang" ]; then sleep 600; fi
if [ -f "$dir/$n.exit" ]; then exit "$(cat "$dir/$n.exit")"; fi
exit 0
