#!/usr/bin/env bash
# Runs every end-to-end suite against a freshly built dev backend and a fresh data dir each time.
# Usage: bash e2e/run-all.sh      (macOS 27 + old CLT: SDKROOT is set below if that SDK exists)
set -u
cd "$(dirname "$0")/.."
SDK=/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk
[ -d "$SDK" ] && export SDKROOT=$SDK
(cd src-tauri && cargo build --features devserver --bin devserver) || exit 1
BIN=/tmp/medipos-e2e-devserver
cp src-tauri/target/debug/devserver $BIN
pkill -f "next dev" 2>/dev/null; sleep 1
NEXT_PUBLIC_DEV_BACKEND=http://127.0.0.1:4010 npx next dev -p 3100 >/tmp/next-dev.log 2>&1 &
NEXT_PID=$!
until curl -s -o /dev/null localhost:3100/auth/login/; do sleep 1; done
fail=0
run() { # name port command...
  local name=$1 port=$2; shift 2
  local dir=/tmp/medipos-e2e-$name; rm -rf $dir
  MEDIPOS_DEV_PORT=$port MEDIPOS_DEV_DIR=$dir $BIN >/tmp/e2e-$name.log 2>&1 & local pid=$!
  sleep 1.5
  echo "=== $name"
  if "$@"; then echo "PASS $name"; else echo "FAIL $name"; fail=1; fi
  kill $pid 2>/dev/null; wait $pid 2>/dev/null
}
run rust-core 4101 node e2e/rust-core.mjs 4101
run platform 4102 node e2e/platform.mjs
run platform-ui 4102 env MEDIPOS_DEV_PORT=4102 node e2e/platform-ui.mjs
run catalog 4105 env BACKEND=http://127.0.0.1:4105 node e2e/catalog.mjs
run sales 4106 env BACKEND=http://127.0.0.1:4106 node e2e/sales.mjs
echo "=== shell (starts its own backend)"
if DEVSERVER_BIN=$BIN node e2e/shell.mjs; then echo "PASS shell"; else echo "FAIL shell"; fail=1; fi
kill $NEXT_PID 2>/dev/null; pkill -f "next dev" 2>/dev/null
exit $fail
