# Task 12 修复报告（生产队列 / 低电调制 / 被毁退款）

## Round 1/5（2026-12-12）：电力结算前移 ⓪ 相位 + 引擎级时序钉集成测试

### 评审发现与处置（两项 Important，均按控制器裁定点修）

**1. `tests/integration/tick_loop.rs` 测试交付物缺失（brief:5）**

追加两个用例（见下「覆盖测试」），穿过 `Engine::step` 覆盖 ② `tick_production`
接线与 `Engine` 新字段（`rules`/`power`）构造。

**2. 「放置生效的建筑下一 tick 计入电力」移交指令自相矛盾（跨任务地雷）**

按裁定点把电力结算挪到指令应用**之前**（⓪ 相位），让「tick 开始时的实体集合」成为
结构性事实。新相位序（写入 `engine.rs` 模块契约与 `step()` doc）：

```
⓪ settle_power（start-of-tick 实体集合）→ ① 应用已生效指令（deploy/place/生产入队…）
→ ② 模拟步进（施工推进/矿车/队列推进——队列速度用 ⓪ 的 PowerState）
→ ③ 终局评估（Task 17 填）
```

由此施工完成于 ②、`Place` 生效于 ①，都在 ⓪ 之后 → 天然下一 tick 的 ⓪ 才计入，
「步进前结算」口径机械成立，无需接线纪律。

### What changed

- `crates/engine/src/engine.rs`
  - `step()`：`settle_power` 移到指令应用之前（⓪）；`tick_production` 等消费 ⓪ 的
    `BTreeMap<PlayerId, PowerState>`；相位 doc 全部按 ⓪①②③ 更新（模块契约 + `step()`）。
  - 陈旧注释「推进按席位单队列」→「推进『席位 × 类别』队列」（评审点名的过期口径）。
  - `power` 字段 / `Engine::power` doc 同步（⓪ 相位派生）。
  - 新增 `Engine::new_with_world(cfg, world, rules)`：与 `new` 共享校验与字段构造的
    **预置世界构造**（宿主地图初始实体 / 回放起点 / 测试夹具缝合）；`new` 改为委托。
    ——集成测试需把夹具世界送进引擎（`apply_command` 仍为空壳，Task 13 才接 `Place`），
    这是让「引擎接线」可测的最小缝合，不引入运行期旁路写世界。
- `crates/engine/src/economy/production.rs`
  - 移交指令改写为**可执行方案**：「`Place` 在 ① 生效；电力在 ⓪ 结算（start-of-tick），
    放置/建成天然下一 tick 计入——Task 13 只需把 `Place`/`Deploy`/`Enqueue` 接入 ①，
    无需额外时序处理」（⓪ 先于 ① 是结构性事实，不再是接线纪律）。
  - `tick_production` / `apply_place` doc 相位编号同步（② / ⓪）。
- `crates/engine/src/economy/power.rs`、`mining.rs`：相位编号随新相位序同步
  （⓪ 结算唯一调用点；施工完成发生在 ②；矿车闭环属 ②）。
- `crates/engine/tests/unit/economy_power.rs`：5 处注释/断言消息中的相位编号
  （「阶段②」→「⓪ 相位」）随新相位序更新——**断言语义零变化**，无用例时序断言需改写。

### 覆盖测试（新增，`tests/integration/tick_loop.rs`）

- `test_step_wires_tick_production_with_power`：两席位不同 power 桌面（充足档
  1000‰/tick vs 断电地板 250‰/tick）穿过 `Engine::step` 跑 3 tick，队列进度按 ⓪ 因子
  推进（3000 vs 750，进度差 2250）；⓪ 结算值逐 tick 经 `Engine::power` 可观察，
  `power` 字段构造（`None` → `Some`）同测。
- `test_built_entity_counts_power_from_next_tick`（**时序钉**）：② 完成出兵的实体
  （+100 供电；`Place` 路线生效点同在 ⓪ 之后的 ①，Task 13 接线后天然同口径）→
  本 tick ⓪ 结算不含其供给（`supply == 100`）、下一 tick ⓪ 含（`supply == 200`）。
  穿过 `Engine::step` 逐 tick 读 `Engine::power`，不重断言不可变快照；并断言实体确已
  出现（堵永真断言的坑）。

### 命令与输出（pristine）

```
$ cargo test -p engine --test integration_tick_loop
running 13 tests
test test_engine_config_defaults ... ok
test test_commands_apply_at_next_step_not_immediately ... ok
test test_duplicate_seq_dropped_noop ... ok
test test_grace_window_command_attributed_to_current_tick ... ok
test test_role_grace_bot_vs_human ... ok
test test_resend_across_ticks_is_idempotent ... ok
test test_same_tick_multi_command_stable_sort ... ok
test test_slow_consumer_never_blocks_tick ... ok
test test_built_entity_counts_power_from_next_tick ... ok
test test_spectator_command_rejected ... ok
test test_step_leaves_overflow_flag_clean ... ok
test test_step_wires_tick_production_with_power ... ok
test test_command_cap_per_tick_drops_excess ... ok

test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

```
$ cargo test --workspace
（逐目标 test result: ok.；0 failed）
bot_sdk lib 4 passed / echo_bot 0 / engine lib 0 / headless bin 0
integration_headless 3 passed / integration_tick_loop 13 passed / regression_m0_smoke 10 passed
unit_deterministic 11 / unit_economy_power 6 / unit_map 12 / unit_mcv_state 8
unit_mine_ore 6 / unit_production 8 / protocol lib 0
protocol tests/handshake 3 / tests/serde_contract 3 / doc-tests ×3 0
```

### 移交给 Task 13（修正后口径，可执行）

`Place`/`Deploy`/`Enqueue` 接入 `Engine::step` ① 即可：电力在 ⓪ 按 start-of-tick
实体集合结算，① 放置/② 建成都自下一 tick 的 ⓪ 计入——**不需要也不允许**任何额外
时序处理（不要在 ① 后补结算）。集成时序钉已入 `integration_tick_loop`
（`test_built_entity_counts_power_from_next_tick`），接线后可按同口径扩展
「`Place` 本 tick 生效、下 tick 计入」用例。

### 备注

- 既有单测语义零弱化、零时序断言改写（`cargo test --workspace` 全绿）。
- 本仓 `docs/superpowers/plans/2026-12-12-ra2-like-rts-implementation.md` 存在一处
  **先前遗留的未提交修改**（Task 10/11 审查口径同步），非本修复范围，未纳入本次提交。
