#!/usr/bin/env bash
# 一键无头双 Bot 对局（Task 22 / 设计成功标准 2、3、7）：
#   tcp_host（权威引擎） + 官方 Bot（`bots/official`，真实 TCP 公开协议）
#   + Python 第三方示例（`bots/examples/python_miner`，独立进程）
#
# 产物（缺省落到 `<repo>/out/botmatch`，可用 OUT_DIR 覆盖）：
#   host.log / official.log / python.log / botmatch.ndjson / botmatch.handshake.json
#
# 注意：端口就绪探测会先连一下就关（不等握手），宿主因此会打印一条
#   「拒绝连接 … 对端未发握手即关闭」
# 这是探测产生的正常噪声，不是对局错误。
#
# 失败诊断（不静默 wait）：宿主提前退出 / Bot 未连上 / Bot 提前退出 /
# 宿主未在期限内退出 / Bot 未在宿主关闭后退出，都会打印对应日志并以非零退出码结束。
# 退出码：宿主退出码；宿主未打印终局（`end_state: none`，ticks 用尽）时退出 2。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUT_DIR="${OUT_DIR:-$ROOT/out/botmatch}"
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
# AI_LEVEL=weak|medium|master：官方 AI 难度（缺省弱版）。
AI_LEVEL="${AI_LEVEL:-weak}"
# SPEED=<倍率>：按实时节拍观战（如 SPEED=6 = 6 倍速）；不设则 --fast 不限速跑完。
SPEED="${SPEED:-}"
MAP="data/maps/duel_64.toml"
LOG="$OUT_DIR/botmatch.ndjson"
META="$OUT_DIR/botmatch.handshake.json"

HOST_LOG="$OUT_DIR/host.log"
OFF_LOG="$OUT_DIR/official.log"
PY_LOG="$OUT_DIR/python.log"

rm -f "$LOG" "$META" "$HOST_LOG" "$OFF_LOG" "$PY_LOG"

# 轮询等待端口可连（宿主 bind 与元数据落盘之间有小窗口；失败不空等）。
wait_for_port() {
  local host="$1" port="$2"
  for _ in $(seq 1 200); do
    if python3 - "$host" "$port" <<'PY' >/dev/null 2>&1
import socket, sys
s = socket.create_connection((sys.argv[1], int(sys.argv[2])), timeout=0.2)
s.close()
PY
    then
      return 0
    fi
    sleep 0.05
  done
  return 1
}

# 等待宿主日志出现两个参赛席位已连接的证据；期间 Bot/宿主提前退出即显式报错。
wait_for_seats() {
  for _ in $(seq 1 300); do
    if grep -q '席位 0 已连接' "$HOST_LOG" 2>/dev/null \
      && grep -q '席位 1 已连接' "$HOST_LOG" 2>/dev/null; then
      return 0
    fi
    if ! kill -0 "$HOST_PID" 2>/dev/null; then
      echo "[run_bot_match] 宿主在 Bot 连上前退出" >&2
      cat "$HOST_LOG" >&2 || true
      return 1
    fi
    if ! kill -0 "$OFF_PID" 2>/dev/null; then
      echo "[run_bot_match] official Bot 未连上宿主即退出" >&2
      tail -n 30 "$OFF_LOG" >&2 || true
      cat "$HOST_LOG" >&2 || true
      return 1
    fi
    if ! kill -0 "$PY_PID" 2>/dev/null; then
      echo "[run_bot_match] Python Bot 未连上宿主即退出" >&2
      tail -n 30 "$PY_LOG" >&2 || true
      cat "$HOST_LOG" >&2 || true
      return 1
    fi
    sleep 0.05
  done
  echo "[run_bot_match] 等待 Bot 连上宿主超时（15s）：未见到两个席位连接日志" >&2
  tail -n 30 "$HOST_LOG" >&2 || true
  tail -n 30 "$OFF_LOG" >&2 || true
  tail -n 30 "$PY_LOG" >&2 || true
  return 1
}

# 有界等待进程退出（避免 `wait` 永久挂住）：返回 0 = 已退出，1 = 仍存活。
wait_exit() {
  local pid="$1" tries="$2"
  for _ in $(seq 1 "$tries"); do
    kill -0 "$pid" 2>/dev/null || return 0
    sleep 0.05
  done
  return 1
}

echo "[run_bot_match] build (release)…"
cargo build --release -q -p engine --bin tcp_host
cargo build --release -q -p official

echo "[run_bot_match] host 127.0.0.1:$PORT seed=$SEED ticks=$TICKS"
"$ROOT/target/release/tcp_host" \
  --listen "127.0.0.1:$PORT" --seats 2 --seed "$SEED" --ticks "$TICKS" \
  --log "$LOG" --map "$MAP" $(if [ -n "${SPEED:-}" ]; then echo "--speed $SPEED"; else echo "--fast"; fi) >"$HOST_LOG" 2>&1 &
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

# 宿主先落盘握手元数据再 bind；等元数据 + 端口可连后再启动 Bot（连接重试）。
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
if ! wait_for_port 127.0.0.1 "$PORT"; then
  echo "[run_bot_match] 宿主端口 127.0.0.1:$PORT 10s 内不可连（bind 失败？）" >&2
  cat "$HOST_LOG" >&2 || true
  exit 1
fi

echo "[run_bot_match] official slot 0 / python slot 1"
"$ROOT/target/release/official" \
  --addr "127.0.0.1:$PORT" --slot 0 --map "$MAP" --level "$AI_LEVEL" >"$OFF_LOG" 2>&1 &
OFF_PID=$!
python3 bots/examples/python_miner/main.py \
  --addr "127.0.0.1:$PORT" --slot 1 --meta "$META" >"$PY_LOG" 2>&1 &
PY_PID=$!

if ! wait_for_seats; then
  echo "[run_bot_match] Bot 连接阶段失败" >&2
  exit 1
fi

# 宿主有界等待（--fast 下 ticks 上限内应很快跑完；120s 兜底防双挂）。
if ! wait_exit "$HOST_PID" 2400; then
  echo "[run_bot_match] 宿主未在 120s 内退出（疑似挂死）" >&2
  cat "$HOST_LOG" >&2 || true
  exit 1
fi
set +e
wait "$HOST_PID"
HOST_STATUS=$?
set -e

# 宿主关闭后两个 Bot 应读到 EOF/reset 正常退出；有界等待，超时即报错。
if ! wait_exit "$OFF_PID" 200; then
  echo "[run_bot_match] 宿主已退出但 official Bot 10s 内未退出" >&2
  tail -n 30 "$OFF_LOG" >&2 || true
  exit 3
fi
if ! wait_exit "$PY_PID" 200; then
  echo "[run_bot_match] 宿主已退出但 Python Bot 10s 内未退出" >&2
  tail -n 30 "$PY_LOG" >&2 || true
  exit 3
fi
set +e
wait "$OFF_PID"
OFF_STATUS=$?
wait "$PY_PID"
PY_STATUS=$?
set -e

echo "===== host.log ====="
echo "（提示：若出现「拒绝连接 … 对端未发握手即关闭」，那是端口就绪探测，非错误）"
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
  echo "[run_bot_match] Bot 非零退出（official=${OFF_STATUS} python=${PY_STATUS}）" >&2
  exit 3
fi

echo "[run_bot_match] OK (host=${HOST_STATUS} official=${OFF_STATUS} python=${PY_STATUS})"
exit "$HOST_STATUS"
