# Agents

**接续本项目前，先读 [`docs/AGENT_HANDOFF.md`](docs/AGENT_HANDOFF.md)**
（会话上下文 / 已拍板决策 / 效率守则 / 已知债务 / 下一步）。

设计真源：[`docs/superpowers/specs/2026-12-12-ra2-like-rts-design.md`](docs/superpowers/specs/2026-12-12-ra2-like-rts-design.md)
—— **已批准并实现（M0–M3 已合并）**，不要重开设计讨论。

## 开工前必守三条（细节见 HANDOFF §0.0）

1. **别用 `sleep` 等实时对局**：AI/引擎行为用 `scripts/run_multi_matches.py` 并行跑，
   客户端逻辑抽纯函数写单测；`--fast` 只能冒烟，不能评估 AI。
2. **一条命令拿全部结果**：别为了不同 grep 条件重复跑 `cargo test --workspace`。
3. **看截图先降采样**：长边 ≤ 720，一轮最多读 1~2 张；能用像素差/bbox 判断就别读图。

按任务类型该先读哪几个文件 → HANDOFF §0.0.0 的冷启动表（不用通读仓库）。
