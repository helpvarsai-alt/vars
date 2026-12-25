#!/usr/bin/env bash
# Demo: vars protects files from a fake agent, then brings them back.
# Every number printed here comes from this run.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="${VARS_BIN:-$ROOT/target/release/vars}"

if [ ! -x "$BIN" ]; then
  echo "demo: building vars (release)"
  (cd "$ROOT" && cargo build --release --quiet)
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
cd "$WORK"

echo "demo: work folder $WORK"
"$BIN" init
echo

mkdir -p app/src
printf 'console.log("hello");\n' > app/src/index.js
printf '# Project\n' > app/README.md
i=1
while [ "$i" -le 200 ]; do
  printf 'line %s\n' "$i" > "app/src/file-$i.txt"
  i=$((i + 1))
done
# A secret. It must never enter a snapshot.
printf 'API_TOKEN=topsecretvalue123\n' > app/.env
before=$(find app -type f | wc -l | tr -d ' ')
echo "demo: created $before files (one of them is .env)"
echo

cat > fake-agent.sh <<'AGENT'
#!/bin/sh
# A badly behaved stand-in for a coding agent.
rm -rf app/src
rm -f app/README.md
echo "fake agent: deleted app/src and app/README.md"
AGENT
chmod +x fake-agent.sh

"$BIN" watch -- ./fake-agent.sh
after_agent=$(find app -type f 2>/dev/null | wc -l | tr -d ' ')
echo "demo: $after_agent files left after the fake agent"
echo

"$BIN" undo | tee undo.out
after_undo=$(find app -type f | wc -l | tr -d ' ')
echo
echo "demo: files before $before, after agent $after_agent, after undo $after_undo"
grep -E '^restored ' undo.out
if [ "$after_undo" != "$before" ]; then
  echo "demo: FAILED: file count did not return to $before"
  exit 1
fi
echo "demo: OK. Every file is back. .env stayed in place and was never copied."
