#!/usr/bin/env bash
# 一条命令开局：增量构建 → 打开启动器菜单（选地图 / 对手 / AI 等级 / 种子 / 速度）。
#
# 用法:
#   scripts/play.sh            # 打开菜单
#   scripts/play.sh --quick    # 跳过菜单，用默认配置（第一张地图 / 官方 AI 弱版 / 1×）直接开局
#
# 说明：菜单会用子进程拉起 tcp_host 与 official（同目录二进制），端口自动挑选，
#       日志落在 out/matches/。退出对局（关窗口）后宿主与 AI 会自行收尾。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if ! cargo build --release --workspace; then
  echo "构建失败：先修编译错误再启动" >&2
  exit 1
fi

exec target/release/client "$@"
