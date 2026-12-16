# 官方 AI 建造速度配置实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用每档 `build_speed_permille` 平滑节流官方 AI 的 Build/Train 下单，移除工作/休息窗口，使难度更弱且观感平滑。

**Architecture:** `bots/official/src/lib.rs` 删除 `AiRhythm` 与 `work/rest` 周期；新增 `AiLevelsConfig`（四档 u64 倍率）与 `OfficialBot::with_build_speed`；`advance_stage`/`tick_train` 发单前查 `order_ready`、发单后 `note_order` 记录每类别冷却。`main.rs` 读 `data/ai/levels.toml` 或 `--ai-config` 注入。

**Tech Stack:** Rust 2021，serde derive + toml 0.8（已有依赖）。

**Spec:** `docs/superpowers/specs/2026-12-16-ai-build-speed-design.md`

## Global Constraints

- 不动引擎/协议/世界哈希/规则表/版本号。
- 配置仅 `build_speed_permille`（1..=1000 整数）；默认 rookie 300、weak 600、medium/master 1000（400/700 实测仍偏强后调低）。
- 只延迟下一单 Build/Train；Place/Attack/Move/防守/采矿不受影响；`permille=1000` 零开销跳过。
- 不自动 git commit。

## Task 1: 配置结构切换为 build_speed_permille

- [ ] 改 `data/ai/levels.toml` 为新 schema。
- [ ] `lib.rs`：删除 `AiRhythm`；`AiLevelsConfig` 改 `{rookie,weak,medium,master}: u64`，`from_toml` 用 `RawLevels/RawLevel` + 1..=1000 校验；`Default` 对应文件；更新配置单测（解析/默认/非法）。
- [ ] 单测：`ai_levels_config_parses_and_default_matches_file`、`ai_levels_config_rejects_invalid`。

## Task 2: Bot 节流与删除休息窗口

- [ ] `OfficialBot` 字段：删 `rhythm`/`cycle_start`，加 `build_speed_permille: u64`、`next_order: [u64; 4]`；构造器注入默认倍率；`with_build_speed` builder。
- [ ] 辅助：`cat_slot`、`item_production_ticks`、`order_interval_ticks`、`order_ready`、`note_order`。
- [ ] `on_observation` 去掉休息 early-return。
- [ ] `advance_stage` Build 分支与 `tick_train`（矿车 + 兵种循环）发单前 `order_ready`、发单后 `note_order`，矿车与载具共享 Vehicle 类别冷却。
- [ ] 测试替换：删 `rhythm_*`；新增 `build_speed_interval_math`、`build_speed_delays_next_order_per_category`、`build_speed_does_not_block_attack_or_other_categories`、`build_speed_full_does_not_delay`；测试夹具（`pending_refinery_bot`、`rejected_build_still_retries` 等需连续多单的）显式 `.with_build_speed(1000)`。
- [ ] `cargo test -p official` 全绿。

## Task 3: 入口、文档、金标准与压测校准

- [ ] `main.rs`：日志改「建造速度配置 …: N‰（…×）」；构造改 `.with_build_speed(build_speed)`；usage 注释同步；main 测试保持一致。
- [ ] `golden_hash`：medium/ffa 期望恢复旧值；weak 两场景重录（注释原因）。
- [ ] README §7.4/§7.5、HANDOFF 更新为新机制与默认值。
- [ ] `cargo test --workspace` 全绿、`cargo build --release --workspace`；`run_multi_matches.py` 冒烟校准默认值（比旧版更弱、无超时）。
