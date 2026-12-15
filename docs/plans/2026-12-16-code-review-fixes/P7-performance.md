# P7 性能优化（哈希等价）

> 读本文件前先读 [README.md](README.md) §5。**本阶段最后做**：正确性修复（P1–P5）与用户批准的规则变更（P6）都完成后再开始，否则基准会反复失效。
> 铁律：引擎侧每个优化前后，PF0 的金标准哈希必须**逐 tick 相同**。哈希变了 = 行为变了 = 不是优化，回退重做。
> 唯一例外是 PF5（改协议，需 Q10 批准），它不改世界演进，PF0 仍须相同。

**测量方式**：
- 引擎：PF0 提供的 `perf_bench`（release），输出 p50/p95/max 每 tick 耗时。每个 PF 记录"之前/之后"两组数字写进 commit message。
- 客户端：`client --demo --shot-dir out/shots` 已有固定时间线；新增 `--demo --bench` 打印平均帧时间（在 PF8 里加）。不要读截图判断性能。

---

## Task PF0：金标准哈希与性能基准（最先做，V1/V2 发布后录制）

**Files**：
- Create: `crates/engine/tests/regression/golden_hash.rs`
- Create: `crates/engine/tests/regression/perf_bench.rs`
- Modify: `crates/engine/Cargo.toml`（两个 `[[test]]`：`regression_golden_hash`、`regression_perf_bench`）

**golden_hash.rs 设计**：
```rust
//! 性能优化的等价护栏：固定场景逐 tick 状态哈希的累积摘要。
//! 改动若改变了任何一个 tick 的哈希，摘要就会变化。
//! 只在"有意改变世界演进"的版本批次里更新常量，并在 commit message 写明原因。

/// (场景名, 期望摘要 hex)。首次录制：先把期望值写成 "", 跑测试打印实际值，人工确认后回填。
const GOLDEN: &[(&str, &str)] = &[
    ("duel_64_official_weak_vs_weak_seed1_3000", ""),
    ("duel_64_official_master_vs_weak_seed2_3000", ""),
    ("field_96_official_medium_vs_medium_seed3_3000", ""),
    ("arena_128_5p_official_ffa_seed4_2000", ""),
    ("synthetic_250_units_5_seats_1000", ""),
];

fn run_scenario(name: &str) -> [u8; 32] {
    // 用 engine 内存连接 + official 大脑（engine 的 dev-dependency 已有 official，参考
    // tests/integration/headless.rs 或 battle_cases.rs 的现成写法）跑指定 tick 数，
    // 每 tick 把 engine.state_hash() 喂进一个 blake3::Hasher，返回最终摘要。
    // synthetic 场景复用 tests/integration/multi_seat.rs::test_perf_five_seats_250_units 的构造。
}

#[test]
fn golden_hashes_unchanged() {
    for (name, want) in GOLDEN {
        let got = hex(run_scenario(name));
        if want.is_empty() { println!("RECORD {name} = {got}"); continue; }
        assert_eq!(&got, want, "场景 {name} 的逐 tick 哈希发生变化");
    }
    assert!(GOLDEN.iter().all(|(_, w)| !w.is_empty()), "存在未录制的金标准");
}
```
debug 下跑 3000 tick × 5 场景若超过 60 秒，把 tick 数减半或只在 release 下跑（`#[cfg_attr(debug_assertions, ignore)]`，CI 的 release 回归步骤（P3 L11）会跑它）。

**perf_bench.rs**：`#[ignore]` 测试，复用同样场景，测每 tick `step()` 耗时与 `observation()` 耗时，打印 p50/p95/max。
运行：`cargo test --release -p engine --test regression_perf_bench -- --ignored --nocapture`。

**建议 commit**：`test(engine): 金标准逐 tick 哈希与性能基准`

---

## Task PF1：`attack_slot` 预计算占用与认领（审查 O1）

**问题**：`combat.rs:366 attack_slot` 对环上每一格调用 `occupied()`（`:441`，遍历全部实体）和 `claimed_by_lower_id()`（`:456`，遍历全部实体）。
复杂度 O(追击单位数 × (2r+w)² × N)，250 单位、r=5 时约 1500 万次/tick。

**设计**：`tick_combat` 开头构造一次
```rust
struct SlotIndex {
    occupied: BTreeSet<(i32, i32)>,              // 所有实体占地格
    claimed: BTreeMap<(i32, i32), EntityId>,     // 每个追击槽格 → 认领它的最小 id
}
```
`claimed_by_lower_id(cell, me)` 改为 `claimed.get(&cell).map_or(false, |id| *id < me)`。
**等价性要点**：原实现是"按 id 升序逐个决定槽位，后面的单位看到前面单位本 tick 已认领的槽"还是"看上一 tick 的 move_target"？先读懂原语义：
- 若看的是**当前 move_target**（上一 tick 写入、本 tick 尚未更新的值），索引在 tick 开头建一次即可；
- 若本 tick 内前面单位的新选择会影响后面单位，则在循环中每次选定后 `claimed.insert`，保持同序。
PF0 金标准会验证你理解对了没有。

**建议 commit**：`perf(combat): 追击槽位判定改为每 tick 预建索引`

---

## Task PF2：索敌按格分桶（审查 O2）

**问题**：`combat.rs:194 acquire_targets` 与 `nearest_target_in_range` 每 tick 两两比较，O(N²)。

**设计**：每 tick 建 `BTreeMap<(i32, i32), Vec<EntityId>>`，桶大小 8×8 格，键 = `(gx >> 3, gy >> 3)`；查询时只扫射程覆盖的桶。
**等价性要点**：原实现的候选遍历顺序与 tie-break（距离相同取最小 id？还是遍历序第一个？）必须完全保留：从桶里收集候选后，按原实现的排序键排序再选，不依赖桶的遍历顺序。

**建议 commit**：`perf(combat): 索敌按 8×8 格分桶`

---

## Task PF3：部署校验不再克隆整个世界（审查 O4）

**问题**：`deploy.rs:203-204` `let mut probe = world.clone(); probe.entities.remove(&id);`，只是为了在碰撞检测里排除自己；每 tick 最多 256 条 Deploy 指令 = 256 次全世界克隆。

**设计**：`can_place`（或 P4 C7 之后的 `placement_check`）增加 `ignore: Option<EntityId>` 参数，占地检查跳过该实体。`apply_deploy` 传 `Some(id)`，其他调用方传 `None`。

**建议 commit**：`perf(deploy): 放置检查支持忽略自身，去掉世界克隆`

---

## Task PF4：矿车阻挡集每 tick 计算一次，可达性一次 BFS（审查 O5）

**问题**：`mining.rs:185, 389, 429` 同一 tick、同一台矿车可能重复计算 2–3 次 `building_cells`；目标不可达时，`select_ore` 对每个候选都洪泛一次，并且分"未被认领"和"全体"两轮各跑一遍。

**设计**：
1. `tick_miners` 开头 `let blocked = building_cells(world, rules);`，向下传引用（E2/E3 已经让应用阶段不再寻路，这里只剩 tick 阶段）。
2. `select_ore`：从矿车所在格做一次 BFS（与 `find_path_blocked` 同样的邻接规则与代价），得到所有可达格的距离表；候选矿格按"距离表中的距离"排序选取。
**等价性要点**：原实现用什么度量排序候选？
- 若原实现按**直线/曼哈顿距离**排序、再逐个用 A* 判可达 → 新实现保持同一排序键，只把"逐个 A* 判可达"换成"查 BFS 表是否可达"。这是等价的。
- **不要**把排序键改成 BFS 路径长度，那会改变选择结果。
PF0 金标准验证。

**建议 commit**：`perf(mining): 阻挡集每 tick 一次，可达性一次 BFS`

---

## Task PF5：观察帧矿量降频（审查 O6，Q10）

**问题**：`observe.rs:156/178` 每 tick、每个席位都带全量 `ore` 列表和全部实体。5 席、几千个矿格时 JSON 达 MB/s 量级；Python Bot 解码跟不上（P5 A15）。

**方案（Q10 默认建议，不改协议结构）**：`ore` 字段每 20 tick（1 秒）下发一次全量，其余 tick 下发空列表，并在 `Observation` 增加 `ore_tick: u64`（最近一次全量的 tick）。
这仍是协议变更（新增字段 + 语义变化），protocol 0.11.0 → 0.12.0，`ENGINE_VERSION` 升，Bot 侧（`bot_sdk`、两个 Python 解码器、客户端）都要改为"`ore` 为空时沿用缓存"。

**完整增量方案**（变化格列表 + 定期全量）作为后续项，不在本计划实现。

**测试**：`tests/integration/tick_loop.rs`：连续 40 tick 的观察中恰好 2 帧 `ore` 非空；客户端/`bot_sdk` 缓存在空帧时保留上次值。
Python：`--selftest` 覆盖同样语义。

**建议 commit**：`perf(protocol)!: 观察帧矿量每 20 tick 全量一次（protocol 0.12.0）`

---

## Task PF6：整局账本不在内存保留两份（审查 O7）

**问题**：`engine.rs:416` 的 `applied_log` 与 `log.rs:188` 的 `self.ticks.push(record.clone())` 各自在内存里保留整局账本，无上限（E11 已限制 no-op 记录量，但 applied 本身仍随局长线性增长）。

**设计**：
1. `CommandLog`（`log.rs`）在宿主路径只写不留：`ticks` 字段只在"测试/回放校验"构造方式下启用（例如 `CommandLog::create_with_memory`），宿主用 `create`（不保留）。查调用方确认谁读 `ticks`。
2. `Engine::applied_log()` 改为只保留最近一条：字段改为 `last_record: Option<TickRecord>`，提供 `last_tick_record()`；需要整局记录的测试改为自己收集（`let mut all = vec![]; loop { eng.step(); all.push(eng.last_tick_record().clone()); }`）。
   若改动面太大（测试大量依赖 `applied_log()`），退一步：加 `EngineConfig.keep_applied_log: bool`，宿主传 false，测试默认 true。

**建议 commit**：`perf(engine): 宿主路径不在内存保留整局指令账本`

---

## Task PF7：日志 flush、发送线程轮询、admit 重复计数（审查 O8）

**问题**：
- `log.rs:187` 每 tick `flush`（一次系统调用）。
- `tcp_host.rs:827` 发送线程每 1 ms 轮询一次观察队列（每席位每秒 1000 次空唤醒）。
- `intake.rs:177 admit` 每次对 pending 做 range `count()`，单 tick 最坏约 200 万步；这个检查与前面的 `note_attempt` 硬上限重复。

**设计**：
1. 日志：每 20 tick flush 一次，终局与 `Drop` 时必 flush。注意"引擎崩溃语义"（HANDOFF §3 第 21 条：日志持久化）——崩溃时最多丢 1 秒日志，这需要在设计文档"日志持久化"条款里确认可接受；不可接受就保持每 tick flush，只做 2、3。
2. `ObsQueue` 增加 `Condvar`：`push` 后 `notify_one`，发送线程 `wait_timeout(50ms)`（超时用于检查 shutdown 标志）。
3. 删除 `admit` 里与 `note_attempt` 重复的 range count；如果它还承担别的语义（例如每 tick 生效上限），先确认再删。

**建议 commit**：`perf(host): 日志批量 flush，发送线程改条件变量，去掉重复计数`

---

## Task PF8：地形网格分块缓存（审查 O9）

**问题**：`crates/client/src/render.rs:362-470` 每帧对每个顶点（最多 6.5 万）重算 `terrain_color` 与 `feature_coverage`，再 `vertices.clone()`（`:395`）送进 `draw_mesh`；随后逐格画点缀，每格 3 个 1px 矩形 + 0–1 条线或圆（每格 4–5 次绘制调用）。

**设计**（分两步，每步单独提交并测帧时间）：
1. 去掉 clone：`draw_feature_contours` 在 `draw_mesh` 之前用 `&vertices`，然后把 `vertices` move 进 Mesh。
2. 分块缓存：世界按 16×16 格分块，每块缓存一个 `Mesh`（顶点在世界坐标）；相机平移/缩放通过 `set_camera` 的变换矩阵实现，不重建顶点。矿量变化（`ore_now` 与上次不同的格所在块）标脏，下一帧重建该块。点缀并入块 Mesh 或烘焙进块纹理。
   像素化材质（HANDOFF §11 的量化 + Bayer 抖动）是屏幕空间效果，确认分块后效果不变：`--demo --shot-dir` 截图与改动前像素差（`ImageChops.difference(...).getbbox()`）为 None 或仅在已知抖动边界。

增加 `client --demo --bench`：跑完 demo 时间线后打印平均/95 分位帧时间。

**建议 commit**：`perf(client): 地形去掉每帧顶点克隆`；`perf(client): 地形按 16×16 分块缓存 Mesh`

---

## Task PF9：雷达改为纹理（审查 O10）

**问题**：`ui.rs:274-288` 每帧画 `map.w × map.h` 个矩形（128×128 = 16384 个四边形）外加每个实体一个。

**设计**：地形 + 矿层渲染到一张 `Image`（1 像素 = 1 格）→ `Texture2D`；`ore_now` 变化（按观察 tick 判断）时只改变化格的像素并 `update`。每帧画一张纹理 + 实体点 + 视口框。

**建议 commit**：`perf(client): 雷达地形改为纹理`

---

## Task PF10：观察相关计算只在新帧到达时执行（审查 O11）

**问题**（`main.rs`，P4 C10 之后在 `obs_cache.rs`）：
- `disp.retain(.. obs.entities.iter().any(..))`（约 `:1585`）O(n²)。
- 威胁圈判定（约 `:1426-1460`）O(敌方 × 己方)；受击差分 `cur` BTreeMap（约 `:1481-1488`）与朝向喂入（约 `:1545-1550`）在 60 fps 下对同一帧观察重复算约 3 次。
- 零碎分配：`pending_placement.clone()`（约 `:1293, 1318, 1344, 1638`）、`icon_rects` 每次点击算 2–3 遍、`sprites::draw` 每个实体分配 `vec![...]`（`sprites.rs:83`）。
- `seen`（约 `:1024`）、`Facings`、`Turrets`（`input.rs:128-180`）从不清理。

**设计**：
1. `ObsCache::on_new_obs` 只在 `obs.tick` 变化时调用（C10 已建立入口）；`disp.retain` 改为先建 `BTreeSet<u64>` 存活 id 再 retain。
2. 威胁判定：敌方武装单位先按 8×8 格分桶，己方实体只查附近桶（与 PF2 同思路，客户端用 `HashMap` 可以，客户端不受确定性约束）。
3. `pending_placement` 直接借用 `&o.pending_placement`；`icon_rects` 每帧算一次存进 `HudLayout`；`sprites::draw` 的 `rows` 改为 `[Option<(u8, u8)>; 2]`。
4. 新帧到达时对 `facings/turrets/seen` 做一次 `retain(存活)`。

**建议 commit**：`perf(client): 观察差分只在新帧执行，去掉每帧分配`

---

## Task PF11：AI 面板入队时折行，绘制不长时间持锁（审查 O12）

**问题**：`ui.rs:678-683 ai_panel_row_count`（`main.rs` 约 `:1666` 调用）与 `draw_ai_panel`（约 `:824-827`）各对 512 行做一次 `wrap_for_panel`，每帧上千次 String 分配；整个过程持有 `ai_lines` 锁，Bot stdout 泵线程只能等。

**设计**：缓冲区改存"已折好的显示行"（`push_ai_line` 时折行；面板宽度变化时整体重折一次）；绘制前在锁内只拷出可见窗口（≤ 面板行数）后立即释放锁。C6 的全局行号锚点按"显示行"计数。

**建议 commit**：`perf(client): AI 面板入队折行，绘制只拷可见窗口`

---

## Task PF12：程序化回退几何缓存（审查 O13）

**问题**：没有精灵时，`art::building_for`、`tank(0)` 等每个实体每帧重建 Mesh（`render.rs` 约 `:633-650`）；`art::draw_mesh` 每次分配并排序面（`art.rs:775-803`）；`draw_ghost` 每帧克隆全部实体（`render.rs` 约 `:795`）。

**设计**：
1. `BTreeMap<(ItemId, u8 /*yaw8*/, u8 /*seat 色*/), Vec<Face>>` 缓存"已构建且已按深度排好序"的面列表；等轴视角固定，同朝向的面排序结果不变。
2. `draw_ghost` 改为 `obs.map(|o| o.entities.as_slice()).unwrap_or(&[])`。

**建议 commit**：`perf(client): 程序化回退几何按 (条目, 朝向, 阵营) 缓存`

---

## 附录 P7-T：单测清单与验收标准（逐 Task）

> P7 的核心验收是**等价性**，其次才是速度。每个引擎侧 PF 必须同时满足：
> 1. `regression_golden_hash` 通过（逐 tick 哈希摘要不变）；
> 2. 所有既有测试**不改断言**通过（改了断言 = 改了行为 = 不是优化）；
> 3. `perf_bench` 的目标指标有改善，且其他指标不劣化超过 5%。
> 客户端 PF 的等价性用截图像素差（`getbbox() is None`），速度用 `client --demo --bench`。
> 性能数字记录模板见本附录末尾。

### PF0 金标准与基准

| 验收项 | 通过标准 |
|---|---|
| 首次录制 | `cargo test --release -p engine --test regression_golden_hash -- --nocapture` 打印 5 行 `RECORD <场景> = <hex>`；回填后再跑一次全绿 |
| 可复现 | 连续跑 3 次结果相同；Linux CI 与 Windows CI 结果相同（跨平台确定性） |
| 灵敏度 | 临时把 `combat.rs` 某处伤害 +1，测试失败并指出场景名；改回后通过（只做一次，不提交） |
| 基准可运行 | `cargo test --release -p engine --test regression_perf_bench -- --ignored --nocapture` 打印每个场景的 step p50/p95/max 与 observation p50/p95 |
| 耗时 | `regression_golden_hash` release 下 < 60 秒 |

### PF1 attack_slot 索引

| 测试 | 断言 |
|---|---|
| `test_slot_index_matches_naive` | `unit_combat`：随机（固定 seed LCG）生成 30 个世界，每个世界对每个追击单位比较 `attack_slot`（旧实现保留为 `attack_slot_naive`，`#[cfg(test)]`）与新实现结果相同 |
| 既有 `test_multi_unit_attack_spreads_slots_outside_target_footprint` | 原样通过 |
| PF0 | 通过 |
| 指标 | `synthetic_250_units_5_seats` 场景 step p95 下降（记录数值） |

### PF2 索敌分桶

| 测试 | 断言 |
|---|---|
| `test_bucketed_acquire_matches_naive` | 同 PF1 方法，对 `acquire_targets` 与 `nearest_target_in_range` 做新旧对拍，含"距离相同、id 不同"的平局构造 |
| `test_bucket_boundary_targets_found` | 目标恰在桶边界外 1 格、射程内 → 仍被找到 |
| 既有 `test_auto_acquire_keeps_move_orders_and_tie_break` | 原样通过 |
| PF0 | 通过 |

### PF3 部署不克隆

| 测试 | 断言 |
|---|---|
| 既有 `unit_mcv_state` 全部 | 原样通过 |
| `test_can_place_ignore_self` | MCV 自身占地与目标足迹重叠时，`ignore=Some(mcv)` 可放、`None` 不可放 |
| PF0 | 通过 |

### PF4 矿车 BFS

| 测试 | 断言 |
|---|---|
| `test_select_ore_matches_naive` | `unit_mine_ore`：在 `walk_map` 生成的 20 张随机障碍图上（固定 seed），新旧 `select_ore` 选择相同（含不可达、全部不可达、多矿车认领） |
| 既有 `mine_ore.rs` 全部 | 原样通过 |
| PF0 | 通过 |
| 指标 | `field_96` 场景（4 台矿车）tick_miners 耗时下降 |

### PF5 矿量降频（Q10 批准后）

| 测试 | 断言 |
|---|---|
| `test_ore_sent_every_20_ticks` | `integration_tick_loop`：连续 40 tick 观察中 `ore` 非空恰 2 帧，`ore_tick` 正确 |
| `test_ore_full_on_first_frame_and_after_reconnect` | 首帧与旁观新接入首帧 `ore` 非空 |
| bot_sdk / client 缓存 | 空帧时沿用上次 `ore`；单测构造"全量帧 → 空帧"序列断言缓存 |
| Python 两个解码器 | `--selftest` 同语义 |
| protocol `serde_contract` | 新字段 `ore_tick` 的整数编码契约测试 |
| PF0 | 通过（世界哈希不变） |
| 指标 | 5 席局每帧观察平均字节数（宿主打印或抓包统计）下降 ≥ 50% |

### PF6 账本不留内存

| 测试 | 断言 |
|---|---|
| 依赖 `applied_log()` 的既有测试 | 改为自行收集或开 `keep_applied_log`，断言内容不变 |
| `test_host_does_not_retain_tick_records` | 宿主配置下跑 2000 tick 后，`CommandLog` 内存条目数 == 0、`Engine` 只保留最后一条 |
| `test_log_file_unchanged` | 同一局在改动前后生成的 `.ndjson` 日志逐字节相同（用 `run_headless` 或内存宿主生成两份比对） |
| 指标 | 24 000 tick 对局宿主峰值内存（任务管理器/`/usr/bin/time -v`）下降 |

### PF7 flush/轮询/计数

| 测试 | 断言 |
|---|---|
| `test_log_flushed_on_end_and_drop` | 写 25 tick 后 drop `CommandLog`，文件包含 25 条 tick 记录 |
| `test_log_flush_interval` | 写 19 tick 时文件可能未刷（不断言），写 20 tick 后文件含 20 条 |
| `test_obs_queue_condvar_wakes_writer` | 发送线程等待中 push 一帧，50 ms 内被唤醒（用 channel 记录唤醒时刻） |
| 既有 intake 测试（`test_command_cap_per_tick_drops_excess` 等） | 原样通过（证明删除的 count 是冗余的） |
| 指标 | 空闲对局（双 Bot 不发指令）宿主 CPU 占用下降（记录百分比） |

**注意**：flush 间隔若被设计文档"日志持久化"条款否决，则 `test_log_flush_interval` 不写，只保留其余两项。

### PF8–PF12 客户端渲染

| Task | 等价性验收 | 速度验收 |
|---|---|---|
| PF8 地形 | `--demo --shot-dir` 全部截图 `getbbox()` 为 None（分块缓存引入的抖动边界差异须逐张说明并经用户确认） | `--demo --bench` 平均帧时间下降，记录 128×128 地图数值 |
| PF9 雷达 | 雷达区域截图差为 None（像素化后颜色允许 ±0，若因纹理采样插值产生差异，设置 `FilterMode::Nearest`） | 帧时间下降 |
| PF10 观察缓存 | 新增 `obs_cache` 单测：同 tick 重复调用无副作用；`retain` 后已死实体从 facings/turrets/seen 消失 | 250 单位场景帧时间下降 |
| PF11 AI 面板 | C6 的锚点测试原样通过；新增"面板宽度变化后重折行数正确" | 512 行满载时帧时间下降 |
| PF12 回退几何 | 删除全部精灵后截图与改动前（同样删除精灵）`getbbox()` 为 None | 无精灵时帧时间下降 |

`--demo --bench` 实现要求：固定时间线、固定窗口尺寸 1280×720、跑满 10 秒、输出 `avg_ms p95_ms max_ms` 一行，便于脚本解析。

### 性能记录模板（写进 HANDOFF）

| 场景 | 指标 | PF 前 | PF 后 | 变化 |
|---|---|---|---|---|
| synthetic_250_units_5_seats | step p50 / p95 / max (ms) | | | |
| arena_128_5p FFA | step p95 (ms) | | | |
| field_96 1v1 | step p95 (ms) | | | |
| 24 000 tick 宿主 | 峰值内存 (MB) | | | |
| client demo 128×128 | avg / p95 帧时间 (ms) | | | |

测量规范：release 构建；关闭其他重负载程序；每个数字取 3 次运行的中位数；注明机器（CPU 型号、OS）。

## P7 完成检查

- [ ] PF0 金标准在全部引擎 PF 之后仍通过（PF5 除外的协议字段变化不影响世界哈希）。
- [ ] `perf_bench` 数字（之前/之后）写进 HANDOFF 新章节，重点：`test_perf_five_seats_250_units` 的 p95/max。
- [ ] `client --demo --bench` 平均帧时间（之前/之后）写进 HANDOFF。
- [ ] HANDOFF §7 "性能：每 tick 每个有目标实体重算 A* + 每 tick 全量哈希"一条按实际结果更新。
