# 代码审查问题修复：实现计划（总索引）

> **给执行 agent**：按 superpowers `executing-plans`（或 `subagent-driven-development`）逐 Task 执行。
> 每个 Task 都是 TDD：先写失败测试 → 确认失败 → 最小实现 → 全绿。
> 开工前先读 `AGENTS.md` 和 `docs/AGENT_HANDOFF.md` §0.0（效率守则），本计划不重复那里的内容。

**目标**：修复 2026-12-16 代码审查清单里的全部问题（设计问题 16 条、潜在 bug 35 条、优化 17 条），
不改变已拍板的设计决策（见 HANDOFF §2）。

**架构原则**：
1. 先修"Bot 能打崩宿主"和"Windows 上跑不起来"，再修玩法 bug，再统一规则口径，最后做性能。
2. 所有改变世界演进的修改集中在**一次**引擎版本 + 哈希域升级里（见下文"版本批次"），避免多次破坏回放。
3. 性能优化必须"哈希等价"：同 seed 同指令跑出的状态哈希与优化前逐 tick 相同（Task P0 提供基准）。

**技术栈**：Rust 2021 workspace（engine / protocol / bot_sdk / client(macroquad) / bots/official）、
Python 3 标准库（`bots/llm_commander`、`bots/examples/python_miner`、`scripts/`）、GitHub Actions。

---

## 1. 文件清单

| 文件 | 范围 | 主要改动目录 |
|---|---|---|
| [P1-engine-core.md](P1-engine-core.md) | 引擎权威逻辑：指令、矿车、生产、部署、实体移除、哈希 v15 | `crates/engine/src/**`、`crates/engine/tests/**` |
| [P2-host-network.md](P2-host-network.md) | TCP 宿主：断线检测、限流、握手/收尾超时、速度权限、观察队列、宽限 | `crates/engine/src/{tcp_host,session,intake}.rs`、`crates/bot_sdk` |
| [P3-launcher-windows-ci.md](P3-launcher-windows-ci.md) | 启动器、子进程生命周期、Windows 兼容、脚本、CI | `crates/client/src/{main,menu,llm,l10n}.rs`、`scripts/`、`.github/` |
| [P4-client-gameplay.md](P4-client-gameplay.md) | 客户端输入/HUD/选择集/播报/规则复用/重构 | `crates/client/src/{input,ui,render,main,sprites}.rs` |
| [P5-bots.md](P5-bots.md) | 官方 AI、LLM Bot、Python 示例 | `bots/**`、`crates/bot_sdk` |
| [P6-rules-balance-maps.md](P6-rules-balance-maps.md) | **需用户拍板**：规则常量入数据表、矿格禁建、兵种平衡、FFA 地图 | `data/**`、`crates/engine/src/{ruleset,map,mapgen}.rs` |
| [P7-performance.md](P7-performance.md) | 引擎与客户端性能（哈希等价） | 多处 |

## 2. 审查条目 → Task 映射

审查原文在会话记录里，编号沿用：设计问题 `D1..D16`，潜在 bug `B1..B35`，优化 `O1..O17`。

| 审查条目 | Task | 审查条目 | Task |
|---|---|---|---|
| D1 哈希不覆盖移动缓存/败因集合 | E8 | B18 AI 资金未扣已承诺 | A1 |
| D2 宽限机制不生效 | H7 | B19 出兵奇偶卡死 | A4 |
| D3 Bot 可改全局速度 | H5 | B20 AI 未完成就放置/游标漂移 | A2 |
| D4 观察队列丢新帧 | H6 | B21 LLM 全权模式堆积 | A10 |
| D5 引用清理两份实现 | E9 | B22 LLM JSON 提取 | A11 |
| D6 矿格可建/精炼厂可穿 | R2 | B23 HUD 点击穿透 | C1 |
| D7 main.rs 巨型循环 | C10 | B24 选择集残留/拾取坐标 | C2 |
| D8 客户端重写引擎规则 | C7 | B25 指令要等观察帧 | C3 |
| D9 席位魔法数 | C8 | B26 基地遭攻击误报 | C4 |
| D10 精灵路径/全有全无 | C9 | B27 Windows 输入/字体/档案 | C5、L9、L10 |
| D11 AI 规则硬编码 | A7、R1 | B28 LLM 检测死锁 | L8 |
| D12 FFA 用中心布局图 | R4 | B29 端口竞态 | L7 |
| D13 多席难度抹平 | A5 | B30 python_miner 超时 | A14 |
| D14 推进手感 | A6 | B31 hybrid 无盟友 | A13 |
| D15 兵种性价比/克制 | R3 | B32 AI 面板锚点漂移 | C6 |
| D16 LLM 建造时间错 | A12 | B33 `--ticks` 预分配 | H8 |
| B1 选择集 DoS | E1 | B34 CI 关 push | L11 |
| B2 Mine 寻路 DoS | E2 | B35 debug/release 溢出不一致 | L11 |
| B3 矿车卡死 | E3 | O1 attack_slot | PF1 |
| B4 Windows 跑不起来 | L1、L2、L3 | O2 索敌 O(N²) | PF2 |
| B5 菜单检测死循环 | L4 | O3 哈希静态层 | E10（并入 v15） |
| B6 Closed 事件丢失 | H1 | O4 Deploy 克隆世界 | PF3 |
| B7 共享事件通道 | H2 | O5 矿车重复计算 | PF4 |
| B8 握手/收尾慢速攻击 | H3、H4 | O6 观察帧矿量全量 | PF5（需拍板） |
| B9 子进程泄漏 | L5 | O7 账本两份 | PF6 |
| B10 启动阻塞渲染线程 | L6 | O8 flush/轮询/count | PF7 |
| B11 重复下单/pending | E5、A3 | O9–O13 客户端渲染 | PF8–PF12 |
| B12 LLM 握手吞帧 | A8 | O14、O15 Python 热路径 | A15 |
| B13 LLM 读线程僵尸 | A9 | O16 NODELAY/批量写 | A16 |
| B14 兵营被毁清队列 | E4 | O17 批量脚本健壮性 | L12 |
| B15 部署不清移动字段 | E6 | | |
| B16 寻路预算饿死 | E7 | | |
| B17 drain no-op 无上限 | E11 | | |

## 3. 执行顺序与并行

```
PF0(金标准哈希框架, 定义在 P7; 框架可先写, 期望值在 V1/V2 发布后录制)
 │
 ├─ P1 引擎核心 ──┬─ P6 规则/平衡（等用户拍板）
 │                └─ P5 中依赖 E5 的 A3
 ├─ P2 宿主网络（可与 P1 并行：文件不重叠，版本号最后统一）
 ├─ P3 启动器/Windows/CI（可与 P1/P2 并行）
 │    └─ P4 客户端（与 P3 都改 main.rs，必须在 P3 之后）
 ├─ P5 Bot（除 A3 外可与 P1 并行）
 └─ P7 性能（最后；每项必须过 P0 哈希等价）
```

**文件所有权**（并行时避免冲突）：
- `crates/engine/src/tcp_host.rs`、`session.rs` 只归 P2。
- `crates/engine/src/hash.rs`、`state.rs` 只归 P1（E10 统一升哈希域）。
- `crates/client/src/main.rs` 先归 P3，P3 合并后归 P4。
- `bots/official/src/lib.rs` 只归 P5。

## 4. 版本批次（重要）

改动按"是否改变世界演进 / 哈希编码 / 线格式"归入批次，**一个批次只升一次版本**：

| 批次 | 包含 Task | engine 版本 | 哈希域 | protocol | LOG_FORMAT |
|---|---|---|---|---|---|
| V1 | P1 全部（E1–E11）、P2 的 H5/H7 | 0.30.0 → **0.31.0** | v14 → **v15** | 不变 | 视 E11 而定（结构不变则不升） |
| V2 | P6 中用户批准的规则变更 | → 0.32.0 | 视改动 | 视改动 | 不变 |
| V3 | PF5（观察帧矿量增量，若批准） | → 0.33.0 | 不变 | 0.11.0 → 0.12.0 | 不变 |

规则：
- 版本常量位置：`crates/engine/Cargo.toml` 的 `version`（即 `ENGINE_VERSION`）、`crates/engine/src/hash.rs:45` 的 `DOMAIN`、`crates/protocol/Cargo.toml`、`crates/engine/src/log.rs:102` 的 `LOG_FORMAT`。
- 升 engine 版本后，`Cargo.lock` 一并更新（`cargo build` 会自动改），官方 Bot 与宿主握手要求 `engine_version` 一致。
- 纯客户端、纯脚本、纯 Python Bot 改动不升引擎版本。

## 5. 全局约定

- **确定性红线**（违反即打回）：引擎内禁 `HashMap/HashSet`、禁浮点、禁墙钟；排序必须全序（多键 tie-break 写全）；新增权威字段必须进哈希。
- **测试位置**：引擎测试在 `crates/engine/tests/{unit,integration,regression}/`，新文件必须在 `crates/engine/Cargo.toml` 加 `[[test]]`；客户端/官方 AI 测试写在对应源文件的 `#[cfg(test)] mod tests`；Python 测试接入各自的 `--selftest`。
- **测试夹具**：引擎单测已有现成构造器（例如 `tests/unit/mine_ore.rs` 里的 `rules()`、`ent()`、`world()`、`tick_econ()`）。新测试优先复制同文件里的夹具，不要新造一套。
- **验证命令**（PowerShell，一次拿全部结果，不要重复跑）：
  ```powershell
  cargo test --workspace 2>&1 | Select-String -Pattern '^test result|FAILED|panicked|error\['
  ```
  单个测试：`cargo test -p engine --test unit_mine_ore test_xxx -- --nocapture`
- **AI 行为验证**：只用 `python scripts/run_multi_matches.py --seeds 1 2 3 4 --jobs 4 --speed 20`，不要 `sleep` 等真实对局（P3 的 L1–L3 修好之前，这个脚本在 Windows 上跑不起来，需在 L 批次后再做 AI 评估）。
- **提交**：按项目规则，未经用户要求不 `git commit`。每个 Task 结束时工作树应处于"可单独提交"的状态，并在 Task 末尾写好建议的 commit message。
- **文档同步**：每个批次完成后更新 `docs/AGENT_HANDOFF.md`（新增一节，写清版本号、行为变化、未做项）。

## 6. 需要用户拍板的事项（执行前确认）

| 编号 | 事项 | 默认建议 |
|---|---|---|
| Q1 | E1：`Entity.order` 改为只存摘要（不存 `units`），需升哈希域 | 同意（安全修复必需） |
| Q2 | E5：建造完成未放置的建筑占用建筑槽，且可取消并全额退款 | 同意（符合红警手感，也是文档原口径） |
| Q3 | H7：TCP 宿主的宽限机制——实现真实墙钟注入（方案 A）还是删除宽限语义（方案 B） | 方案 A（与已批准设计一致） |
| Q4 | L5：Windows 引入 `windows-sys` 依赖做 Job Object | 同意（仅 `cfg(windows)`） |
| Q5 | A6：官方 AI 集结 / 回防 / 质心选目标 | 同意，但先跑 20 seed 对比再决定是否保留 |
| Q6 | R1：`build_radius`、`max_queue_per_category` 移入 `first.toml` 并入 `ruleset_hash` | 同意 |
| Q7 | R2：矿格禁建、精炼厂只开放卸货格 | 同意矿格禁建；精炼厂挡路先做 20 seed 对比 |
| Q8 | R3：兵种平衡（护甲倍率 vs 纯数值） | 纯数值先行（载具 hp 300→550），护甲后置 |
| Q9 | R4：FFA 环形地图 + 主对手选择规则 | 同意 |
| Q10 | PF5：观察帧矿量改增量（协议破坏性变更） | 暂缓，先做"矿量每 20 tick 全量一次" |

未获批准的 Task 跳过，不要自行决定。

## 7. 完成定义（整个计划）

- `cargo test --workspace` 全绿，`cargo clippy --workspace --all-targets` 无新增告警。
- `cargo build --release --workspace` 成功；`python bots/llm_commander/main.py --selftest`、`python bots/examples/python_miner/main.py --selftest` 通过。
- Windows 上：启动器能开一局 1v1（人 vs 新手 AI）；`python scripts/run_multi_matches.py --seeds 1 2 --jobs 2 --speed 20` 能跑完并产出 `out/analysis/`。
- `run_multi_matches.py` 20 seed（弱 vs 弱、换座位）无卡死、无超时异常终局、无负资金。
- HANDOFF 已更新。

## 8. 单测与验收体系

每个阶段文件末尾都有"附录 Px-T：单测清单与验收标准"，逐 Task 列出**新增单测（名字、构造、断言）**、**需要改写的既有测试**和**验收标准**。正文 Task 里的"测试"小节是概要，与附录冲突时以附录为准。

### 8.1 验收分层

| 层 | 含义 | 谁来做 | 是否阻断合并 |
|---|---|---|---|
| A 自动 | 单测、集成测试、selftest、CI | 实现 agent 运行，reviewer 复跑 | 是 |
| B 回归 | 既有测试的处理：原样通过 / 有理由地改断言 | 实现 agent 列清单，reviewer 逐条核对理由 | 是 |
| C 指标/手动 | 性能数字、批量对局统计、需要开窗口或真机的检查 | 实现 agent 记录；"交给用户"的条目由用户试玩 | 指标是；用户试玩不阻断合并，但阻断"阶段完成" |
| D 平衡 | 规则变更前后的批量对局对比（仅 P6、P5 A6） | 实现 agent 跑数据，用户拍板 | 是 |

### 8.2 测试编写规则

1. **先失败后实现**：新增单测先在未修改的代码上运行，确认失败原因正是审查指出的问题（编译失败也算，但要写明"因 API 尚不存在而失败"）。把失败输出的关键一行贴进 commit message。
2. **复用夹具**：附录"夹具"列写的是现有辅助函数，不要新造一套世界构造器。
3. **不碰墙钟**：引擎测试只用逻辑 tick；宿主/客户端测试需要等待时用 `recv_timeout` 或注入的超时参数，单个测试 ≤ 2 秒。
4. **对拍**：性能优化与"纯重构"必须保留旧实现做对拍（`#[cfg(test)] fn xxx_naive`），对拍测试稳定后可在后续清理提交中删除旧实现，但金标准哈希（PF0）永久保留。
5. **改既有断言必须写理由**：在被改的断言旁加注释 `// <Task 编号>：<为什么行为变了>`，并在 commit message 列出所有被改的测试名。
6. **确定性测试**：随机输入一律用固定 seed 的手写 LCG（引擎禁止外部随机源），不引入 `rand` crate。

### 8.3 每个 Task 的完成记录（贴在 PR 描述或 commit message）

```
Task: E3 矿车自愈 + 无武器忽略 Attack
新增测试: test_miner_recovers_when_move_target_cleared_midway, test_miner_abandons_unreachable_target_midway,
          test_attack_order_ignored_by_unarmed_miner, test_attack_mixed_selection_only_armed_units_engage,
          test_miner_stuck_ticks_reset_on_mining
失败证明: test_miner_recovers_... 修改前 "assertion failed: 3 tick 内重写行程"
改写的既有测试: deterministic::test_miner_state_and_ore_reserves_in_state_hash（补 stuck_ticks 分支）
A: cargo test --workspace → N passed, 0 failed
B: mine_ore.rs 既有 10 个测试未改断言
C: 无
```

### 8.4 阶段门禁（进入下一阶段前）

| 阶段 | 门禁 |
|---|---|
| P1 | 附录 P1-T 的"P1 批次验收"全部通过；engine 0.31.0 / 哈希 v15 已发布；PF0 金标准已录制 |
| P2 | 附录 P2-T 批次验收；tcp_host 测试连跑 3 次无偶发失败 |
| P3 | Windows 本机三种开局可用、无残留进程；CI Linux + Windows 双绿 |
| P4 | 截图对比只剩预期差异；用户试玩清单已交付 |
| P5 | 行为评估表填写完毕且满足通过标准 |
| P6 | 每个合并的规则变更都有 D 层对比表，用户已确认 |
| P7 | 金标准始终通过；性能记录表已写入 HANDOFF |

### 8.5 Reviewer 检查清单（交给 review agent）

- [ ] 每个新增单测都能对应到附录里的一行；附录里的每一行都有对应测试（或写明跳过原因）。
- [ ] 新增测试在 `crates/engine/Cargo.toml` 有 `[[test]]` 声明（新文件时）。
- [ ] 改动的既有断言都有 `// <Task>：` 注释，且理由成立。
- [ ] 引擎改动无 `HashMap/HashSet`、无浮点、无墙钟；新权威字段进了哈希。
- [ ] 版本号只在批次收口 Task（E10、P6 末尾、PF5）里修改。
- [ ] `cargo test --workspace`、`cargo clippy --workspace --all-targets`、两个 Python `--selftest` 由 reviewer 亲自复跑通过。
- [ ] C/D 层数字有原始输出文件（`out/analysis/...`）可追溯，而不只是结论。
