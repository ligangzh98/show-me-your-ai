#!/usr/bin/env bash
# 一键无头双 Bot 对局（Task 22 / 设计成功标准 2、3、7）：
#   tcp_host（权威引擎） + 官方 Bot（`bots/official`，真实 TCP 公开协议）
#   + Python 第三方示例（`bots/examples/python_miner`，独立进程）
#
# 产物（缺省落到 task-22 证据目录，可用 OUT_DIR 覆盖）：
#   host.log / official.log / python.log / botmatch.ndjson / botmatch.handshake.json
#
# 退出码：宿主退出码；宿主未打印终局（`end_state: none`，ticks 用尽）时退出 2。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUT_DIR="${OUT_DIR:-$ROOT/.superpowers/sdd/2026-12-12-ra2-like-rts-implementation/task-22-evidence/e2e}"
mkdir -p "$OUT_DIR"

PORT="${PORT:-}"
if [[ -z "$PORT" ]]; then
  PORT="$(python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
)"
fi
SEED="${SEED:-7}"
TICKS="${TICKS:-24000}"
MAP="data/maps/duel_64.toml"
LOG="$OUT_DIR/botmatch.ndjson"
META="$OUT_DIR/botmatch.handshake.json"

HOST_LOG="$OUT_DIR/host.log"
OFF_LOG="$OUT_DIR/official.log"
PY_LOG="$OUT_DIR/python.log"

rm -f "$LOG" "$META" "$HOST_LOG" "$OFF_LOG" "$PY_LOG"

echo "[run_bot_match] build (release)…"
cargo build --release -q -p engine --bin tcp_host
cargo build --release -q -p official

echo "[run_bot_match] host 127.0.0.1:$PORT seed=$SEED ticks=$TICKS"
"$ROOT/target/release/tcp_host" \
  --listen "127.0.0.1:$PORT" --seats 2 --seed "$SEED" --ticks "$TICKS" \
  --log "$LOG" --map "$MAP" --fast >"$HOST_LOG" 2>&1 &
HOST_PID=$!

OFF_PID=""
PY_PID=""
cleanup() {
  for pid in "$OFF_PID" "$PY_PID" "$HOST_PID"; do
    [[ -n "$pid" ]] || continue
    kill "$pid" 2>/dev/null || true
  done
  for pid in "$OFF_PID" "$PY_PID" "$HOST_PID"; do
    [[ -n "$pid" ]] || continue
    wait "$pid" 2>/dev/null || true
  done
}
trap cleanup EXIT

# 宿主先落盘握手元数据再 bind/accept；等元数据出现后稍等绑定完成。
for _ in $(seq 1 200); do
  [[ -f "$META" ]] && break
  if ! kill -0 "$HOST_PID" 2>/dev/null; then
    echo "[run_bot_match] 宿主提前退出" >&2
    cat "$HOST_LOG" >&2 || true
    exit 1
  fi
  sleep 0.05
done
[[ -f "$META" ]] || {
  echo "[run_bot_match] 等待握手元数据超时: $META" >&2
  cat "$HOST_LOG" >&2 || true
  exit 1
}
sleep 0.3

echo "[run_bot_match] official slot 0 / python slot 1"
"$ROOT/target/release/official" \
  --addr "127.0.0.1:$PORT" --slot 0 --map "$MAP" >"$OFF_LOG" 2>&1 &
OFF_PID=$!
python3 bots/examples/python_miner/main.py \
  --addr "127.0.0.1:$PORT" --slot 1 --meta "$META" >"$PY_LOG" 2>&1 &
PY_PID=$!

set +e
wait "$HOST_PID"
HOST_STATUS=$?
# 宿主关闭后两个 Bot 应读到 EOF/reset 正常退出；等待（对局已结束，不会久等）。
wait "$OFF_PID"
OFF_STATUS=$?
wait "$PY_PID"
PY_STATUS=$?
set -e

echo "===== host.log ====="
cat "$HOST_LOG"
echo "===== official.log (tail) ====="
tail -n 5 "$OFF_LOG" || true
echo "===== python.log (tail) ====="
tail -n 5 "$PY_LOG" || true

if ! grep -q '^end_state: ' "$HOST_LOG"; then
  echo "[run_bot_match] 宿主未打印 end_state（异常）" >&2
  exit 1
fi
if grep -q '^end_state: none' "$HOST_LOG"; then
  echo "[run_bot_match] ticks 用尽仍未终局（end_state: none）；提高 TICKS 或降低软超时" >&2
  exit 2
fi
if [[ "$OFF_STATUS" -ne 0 || "$PY_STATUS" -ne 0 ]]; then
  echo "[run_bot_match] Bot 非零退出（official=$OFF_STATUS python=$PY_STATUS）" >&2
  exit 3
fi

echo "[run_bot_match] OK（host=$HOST_STATUS official=$OFF_STATUS python=$PY_STATUS）"
exit "$HOST_STATUS"
