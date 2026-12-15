# P6 规则口径、兵种平衡与地图（需用户拍板，版本批次 V2）

> 读本文件前先读 [README.md](README.md) §4、§6。**本文件每个 Task 都对应 README §6 的一个待决策项，未获用户批准的 Task 直接跳过。**
> 依赖：P1 全部完成（V1 已发布）；R1 之后 P5 的 A7、A12 要同步读取新字段。
> 本批次统一升级：engine 0.31.0 → 0.32.0；`ruleset_hash` 随规则表内容自然变化；改世界状态编码才升哈希域；改地图生成才升 `MAPGEN_VERSION`。

**冷启动只需读**：`data/factions/first.toml`（全文 ~200 行）、`crates/engine/src/ruleset.rs`（`Ruleset`、`ItemDef`、`from_toml`、`ruleset_hash`）、
`crates/engine/src/map.rs:280-360`（`BUILD_RADIUS`、`can_place`、`in_build_radius`）、`crates/engine/src/move_/path.rs`（`building_cells`）、
`crates/engine/src/economy/mining.rs`（`entry_cell`）、`crates/engine/src/mapgen.rs:30-200`。

**平衡验证统一方法**（R2、R3、R4 都用）：
```powershell
python scripts/run_multi_matches.py --seeds (1..20) --jobs 4 --speed 20 --level0 weak --level1 weak
python scripts/run_multi_matches.py --seeds (1..20) --jobs 4 --speed 20 --level0 master --level1 weak
```
每组都做"换座位"复跑（脚本若无换座参数，交换 `--level0/--level1` 再跑一遍）。记录：胜率、平均终局 tick、超时局数、双方平均军费构成。改动前先跑一次存为基线（`out/analysis/baseline_v1/`）。

---

## Task R1：建造半径与队列上限移入规则表（审查 D11 规则侧，Q6）

**问题**：`BUILD_RADIUS = 8`（`map.rs`）、`MAX_QUEUE_PER_CATEGORY = 100`（`production.rs:324`）、`PRODUCTION_RATE_PERMILLE = 4000`（`production.rs:391`）是代码常量，
而客户端（`input.rs::placement_ok`）、官方 AI（`lib.rs`）、`hybrid.py`（`BUILD_RADIUS=8`，HANDOFF §13 已记为同步债务）各自复制一份。改一处不改其他处，握手也发现不了。

**设计**：
1. `first.toml` 顶部全局区（与 `low_power_floor_permille` 同级）新增：
   ```toml
   build_radius = 8                 # 新建筑与己方建筑足迹的边到边 Chebyshev 距离上限（格）
   max_queue_per_category = 100     # 单位类别队列上限（建筑为单槽，不受此限）
   production_rate_permille = 4000  # 基准生产速度（1000 = 1×）
   ```
2. `Ruleset` 增加同名字段（`from_toml` 加载器拒绝缺字段——这是期望行为，所有规则表都必须写明）；`ruleset_hash` 覆盖这三个字段（检查 `ruleset_hash` 的实现是否按字段逐个编码，若是则手动加上）。
3. 引擎内三处常量改为读 `rules.xxx`；`map.rs` 的 `pub const BUILD_RADIUS` 删除（或改为 `#[deprecated]` 的默认值，只给测试夹具用）。
4. 观察/握手：Bot 需要知道这些值。检查握手是否已经下发规则表或 `ruleset_hash`：
   - 若握手只校验 `ruleset_hash`：Bot 侧自己加载同一份 `first.toml`（官方 AI 已这样做），`hybrid.py` 改为读规则表里的 `build_radius`（Python 侧已有读取 toml 的逻辑则复用；Python 3.11+ 用 `tomllib`，更老的版本需确认）。
   - 握手 `ruleset_hash` 不一致即拒连，这样 Python 与引擎的口径漂移会在开局时暴露，而不是对局中静默失败。
5. 客户端 `placement_ok`（P4 C7 之后已复用引擎函数）、`ui.rs::can_enqueue` 读 `rules.max_queue_per_category`。

**测试**：
- `tests/unit/production.rs`：用改小的规则表（`max_queue_per_category = 3`）验证第 4 条 `QueueFull`。
- `tests/unit/map.rs`：`build_radius = 2` 的规则表下，距离 3 的放置被拒。
- `tests/unit/deterministic.rs`：`ruleset_hash` 随 `build_radius` 改变而改变。
- 现有依赖 4× 速度、8 格半径的测试不变通过（默认值相同）。

**建议 commit**：`feat(engine): 建造半径/队列上限/生产速度移入规则表并纳入 ruleset_hash`

---

## Task R2：矿格禁建；精炼厂只开放卸货格（审查 D6，Q7）

**问题**：
- `map.rs:294 can_place` 不检查 `ore_amounts`：建筑可以压在矿上，矿被永久压住；正前往该矿格的矿车会卡在 Traveling（E3 的自愈会让它回 Idle，但矿仍被浪费）。
- `move_/path.rs::building_cells` 跳过 `is_refinery`：所有单位都能直接穿过 3×2 的精炼厂。

**设计**：
- **R2a 矿格禁建**（推荐直接做）：`placement_check`（P4 C7 导出的统一函数）对足迹内任一格 `ore_amounts > 0` 返回新错误 `PlaceError::OnOre { at }`。
  MCV 部署也走同一检查（部署压矿同样不合理）——确认初始地图的 MCV 部署位不在矿上（`tests/unit/map.rs` 加断言遍历 `data/maps/*.toml`）。
- **R2b 精炼厂挡路**（先测再定）：`building_cells` 对精炼厂只排除 `mining::entry_cell(...)` 那一格，其余足迹格视为阻挡。
  风险：所有路径都会变化（哈希、回归金标准全部要重录），矿车进出可能拥堵。必须先做 20 seed 对比：矿车平均往返 tick、每分钟收入、是否出现矿车堵死在入口（日志里同一矿车连续 200 tick 位置不变）。
  对比结果不劣于基线才保留；否则只做 R2a。

**Files**：`crates/engine/src/map.rs`、`move_/path.rs`、`economy/mining.rs`（`entry_cell` 改为 `pub(crate)` 供 path 使用）、`crates/client/src/input.rs`（错误文案"不能建在矿上"走 l10n）、`bots/official/src/lib.rs` 与 `hybrid.py` 的候选格过滤（排除矿格，否则 AI 会反复被拒）。

**测试**：
- `test_place_on_ore_rejected`：足迹覆盖 1 个矿格 → `OnOre`，pending 保留。
- `test_initial_deploy_spots_not_on_ore`：遍历仓库内所有地图，MCV 部署后的建造厂足迹不含矿格。
- R2b：`test_refinery_blocks_except_entry`：寻路从精炼厂一侧到另一侧的路径不经过除入口格外的足迹格；矿车仍能卸货（复用 `test_miner_auto_mine_when_no_override` 的经济断言）。

**建议 commit**：`feat(engine): 建筑不能压矿`；（若保留）`feat(engine): 精炼厂除卸货口外阻挡通行`

---

## Task R3：兵种性价比与克制关系（审查 D15，Q8）

**问题**（`first.toml` 步兵 id 8、载具 id 9）：

| 单位 | 造价 | hp | 每 tick 伤害 | 射程 | 速度 |
|---|---|---|---|---|---|
| 步兵 | 200 | 125 | 15/24 ≈ 0.625 | 4 | 102 |
| 载具 | 700 | 300 | 30/30 = 1.0 | 5 | 205 |

按兰彻斯特平方律的"战斗力 ∝ hp × dps ÷ 造价²"：步兵 ≈ 1.95e-3，载具 ≈ 6.1e-4，步兵约是载具的 3.2 倍。只有一种伤害类型，没有克制，载具优势只剩多 1 格射程和 2 倍速度。
官方 AI 按数量 1:1 出兵，约 78% 的军费花在效率更低的载具上；`hybrid.py` 的 `threat_score` 又把载具排在步兵前面。

**方案 A（推荐先做）：纯数值**
- 载具 `hp 300 → 550`（战斗力 ≈ 1.12e-3，步兵仍约 1.7 倍，但载具有射程/速度/抗步兵 rush 的价值）。若 20 seed 显示载具仍被步兵海碾压，再把造价 700 → 600。
- 只改数据，不改代码；引擎版本按"规则变化"升，`ruleset_hash` 自然变化。
- 同步：`crates/engine/tests` 里钉死载具 hp/伤害的断言（`Select-String -Path crates/engine/tests -Recurse -Pattern 'VEHICLE|vehicle'`）按新值更新。

**方案 B（后置，需另起设计）：护甲类型 + 伤害倍率**
- 现状：`ItemDef` 已有 `armor_permille`（目标承受伤害的千分比，`combat.rs:62-67 damage_after_armor`，默认 1000），但它对所有武器一视同仁，只能做"整体更耐打"，做不出克制。
  所以方案 A 也可以不改 hp，而是给载具 `armor_permille = 550`（承受 55% 伤害，效果约等于 hp × 1.8），二选一，推荐改 hp（更直观、不影响维修/血条显示口径）。
- 方案 B：在现有 `armor_permille` 之上增加 `armor_class`（`infantry` / `light` / `heavy` / `building`），`WeaponDef` 增加 `vs: { infantry = 1000, light = ..., ... }`（‰ 整数）。
- 伤害 = `damage × vs[armor] / 1000`，整数截断口径与现有伤害结算一致（注意 HANDOFF §3 第 16 条提过的"小增量截断吞零"，倍率后至少 1 点）。
- 改世界演进 + 规则表结构，需要新设计文档并走 brainstorming，**不在本计划内实现**。

**AI 侧连带**（无论 A/B）：官方 AI 出兵配比从"奇偶 1:1"改为读规则表计算：按 `hp × damage / cooldown / cost²` 归一化权重决定步兵:载具比例（例如权重比 1.7:1 → 每 3 个单位里 2 步兵 1 载具），实现放在 A4 的选择逻辑里，比例由 `BotRules` 推导。
`hybrid.py::threat_score` 改为同一公式。

**验收**：20 seed 换座位，弱 vs 弱镜像终局 tick 不缩短到 < 基线的 70%（防止节奏突变）；双方军费中载具占比在 30%–60% 之间。

**建议 commit**：`balance(data): 载具 hp 300→550`；`feat(official,llm): 出兵配比按规则表性价比推导`

---

## Task R4：FFA 环形等距地图与主对手选择（审查 D12，Q9）

**问题**：
- `data/maps/arena_128_{3,4,5}p.toml` 都把座位 0 放在正中心 (63,63)，`scripts/run_multi_matches.py:323-328` 的 `--mode ffa` 默认也选这些图。
  5 席图上：座位 0 到 1、3 约 32 格，到 2、4 约 43 格；外圈座位之间 45–85 格。配合主对手固定轮转环 0→1(32)、1→2(61)、2→3(45)、3→4(61)、4→0(43)，各席行军距离相差近一倍。
  HANDOFF §19 把 FFA 偏座位归因于 AI 轮转与 A* tie-break，但地图几何本身就不对称。
- 官方 AI 主对手按 slot 轮转固定（`lib.rs:906 enemy_primary_order`），形成顺时针攻击环。

**设计**：
1. **mapgen ring 模式**：`MapGenParams` 增加 `layout: Layout { CenterPlusRing, Ring }`（默认 `CenterPlusRing` 保持旧行为）。`Ring`：N 个出生点均匀分布在半径 `r = min(w,h)/2 − 20` 的圆上（整数化：用预计算的 N 边形顶点表，N ∈ {3,4,5}，坐标四舍五入到格，对 N=4 保证 90° 旋转对称、N=3/5 尽量对称并测量最大距离差）。
   `MAPGEN_VERSION` 3 → 4（仅新增模式，旧模式输出必须逐字节不变：加测试锁住旧 seed 的输出哈希）。
2. 新增 `data/maps/ring_128_{3,4,5}p.toml`（用 mapgen ring 模式生成后固化，或手工按同规则编写），净区 16×16、矿田偏移与 arena 系列一致。
3. `run_multi_matches.py`：`--mode ffa` 默认改用 `ring_*`；`1v2/1v3/1v4` 继续用 `arena_*`（真人坐中心是 1vN 的设计）。启动器菜单"自由混战"同样改用 ring 图（`menu.rs` 的地图选择逻辑）。
4. **主对手选择**（`lib.rs`）：替代固定轮转：
   - 默认目标 = 敌方建造厂中心离己方建造厂最近者；距离相同按 `(距离, (enemy_slot − my_slot) mod N)` 决胜（旋转对称，不偏向低号席位）。
   - 被攻击反击：最近 300 tick 内对己方造成伤害最多的敌方席位，若其伤害 > 0 且不是当前目标，切换过去（需要从观察里推断"谁打了我"：己方实体掉血时，射程内最近的敌方武装单位所属席位记一次）。
   - 当前目标出局后重新按规则选。

**测试**：
- mapgen：`test_ring_layout_spawn_distances_balanced`：N=3/4/5，任意两席出生点距离的最大值/最小值 ≤ 1.15；`test_center_layout_unchanged`：旧模式固定 seed 输出哈希不变。
- 官方 AI：`primary_target_is_nearest_conyard`、`primary_switches_to_attacker`。
- 平衡：5 席 FFA 全大师 20 seed，各席位胜场数的最大值 ≤ 平均值 × 2（当前是集中在 1–2 个席位）。

**建议 commit**：`feat(mapgen): ring 布局（MAPGEN_VERSION 4）与 ring_128 系列地图`；`feat(official): 主对手按距离选择并反击来袭者`

---

## 附录 P6-T：单测清单与验收标准（逐 Task）

> P6 的验收比其他阶段多一层 **D 平衡对比**：规则变更不能只看测试绿，必须用数据证明"没有把游戏改坏"。
> 基线：P6 开始前（V1 发布后）在 main 上跑一次文件开头"平衡验证统一方法"的命令，结果存 `out/analysis/baseline_v1/`，后续每个 Task 都与它比较。
> 引擎测试夹具与 P1 附录相同；`hybrid.py` 与官方 AI 的测试方式同 P5 附录。

### R1 规则常量入表

| 测试 | 位置 | 断言 |
|---|---|---|
| `test_ruleset_requires_global_fields` | `unit_production` 或 `unit_map` | 去掉 `build_radius` 的规则表 `from_toml` 返回 Err，错误信息含字段名 |
| `test_queue_cap_from_rules` | `unit_production` | `max_queue_per_category = 3` 的规则表：第 4 次 `apply_enqueue(INFANTRY)` 返回 `QueueFull` |
| `test_build_radius_from_rules` | `unit_map` | `build_radius = 2`：距离 2 可放、距离 3 返回 `TooFarFromBase{radius: 2}` |
| `test_production_rate_from_rules` | `unit_production` | `production_rate_permille = 1000`：步兵（200）需 200 tick 完成（4000 时为 50 tick） |
| `test_ruleset_hash_covers_new_fields` | `unit_deterministic` | 三个字段各改一次，`ruleset_hash` 各不相同 |
| `bot_rules_default_matches_first_toml` | `official` | 含 `build_radius`（P5 A7 测试扩展） |
| `_st_hybrid_reads_build_radius` | `llm_commander --selftest` | `commander.load_rules(...)` 返回的全局字段 `build_radius == 8`，`hybrid` 的放置半径来自它 |
| 握手漂移 | 手动 | 临时把 Python 侧规则表改成 `build_radius = 9`（若 Python 计算 `ruleset_hash`）或改宿主规则表 → 握手被拒，错误信息指向 ruleset_hash |

**B 回归**：所有依赖 8 格、100 条、4× 的既有测试原样通过（默认值未变）。**D**：不需要平衡对比（默认值不变）。

### R2a 矿格禁建

| 测试 | 断言 |
|---|---|
| `test_place_on_ore_rejected` | 足迹覆盖 1 个矿格 → `Err(PlaceError::OnOre{..})`，`pending_placement` 保留，资金不变 |
| `test_place_adjacent_to_ore_ok` | 足迹紧贴矿格但不覆盖 → 成功 |
| `test_deploy_on_ore_rejected` | MCV 部署后足迹覆盖矿格 → `CmdError::Placement(OnOre)`，MCV 不变 |
| `test_initial_deploy_spots_not_on_ore` | 遍历 `data/maps/*.toml`（`include_str!` 列表或运行时 `read_dir`），初始 MCV 按 `deploy_anchor` 计算的建造厂足迹不含矿格 |
| `test_mapgen_deploy_spots_not_on_ore` | `generate` 对 seed 1..20 × players {2,3,4,5}，同上 |
| client `test_placement_preview_rejects_ore` | 预览在矿上显示红框（C7 已复用引擎函数，自动成立；仍写一个测试锁住） |
| official `candidate_cells_skip_ore` | 候选格不含矿格 |
| `_st_find_place_cell_skips_ore` | hybrid 同上 |

**D 平衡对比**：弱 vs 弱 20 seed：AI 放置失败次数（日志 no-op/拒绝统计）不高于基线；终局 tick 变化 ≤ ±10%。

### R2b 精炼厂挡路（先测再定）

| 测试 | 断言 |
|---|---|
| `test_refinery_blocks_except_entry` | 寻路从精炼厂左侧到右侧，路径不经过除入口格外的足迹格 |
| `test_miner_unloads_at_entry_cell` | 复用 `test_miner_auto_mine_when_no_override` 的布局，经济断言（卸货 `funds +=` 满载量）通过 |
| `test_two_miners_share_entry_without_deadlock` | 两台矿车同时返回，600 tick 内都完成至少 2 次卸货 |

**D 平衡对比（决定是否保留 R2b）**：

| 指标 | 采集方式 | 保留条件 |
|---|---|---|
| 矿车平均往返 tick | 日志里矿车 Mining→卸货→Mining 的 tick 差 | ≤ 基线 × 1.1 |
| 每分钟收入 | 资金曲线（排除支出：用卸货事件累加） | ≥ 基线 × 0.9 |
| 矿车卡死次数 | 同一矿车连续 200 tick 位置不变且不在 Mining | 0 |

任一不满足 → 不合并 R2b，只保留 R2a，并在 HANDOFF 记录数据。

### R3 兵种平衡（方案 A）

| 测试 | 断言 |
|---|---|
| `test_first_toml_vehicle_stats` | `unit_production` 或新测试：`rules().items[&VEHICLE].hp == 550`（钉死数据表，防误改） |
| 既有战斗测试 | `battle_cases.rs`、`combat.rs` 里钉死载具 hp 的断言按新值更新，每处注释 `// R3：载具 hp 300→550` |
| official `train_ratio_from_rules` | 以 first.toml 计算的步兵:载具权重为 ~1.7:1 时，连续 30 次出兵决策中步兵占比 ∈ [55%, 70%] |
| `_st_threat_score_uses_formula` | `threat_score(infantry)` 与 `threat_score(vehicle)` 的比值等于 `hp×dmg/cd/cost²` 公式比值 |

**D 平衡对比**：

| 指标 | 通过标准 |
|---|---|
| 弱 vs 弱终局 tick | ≥ 基线 × 0.7（节奏不突变） |
| 双方军费中载具占比 | 30%–60% |
| 大师 vs 弱胜率 | ≥ 基线 |
| 1v1 镜像座位胜差 | 不恶化 |

不满足时先调载具造价（700 → 600）再测一轮；两轮都不满足，回退并把数据交给用户决定。

### R4 FFA ring 地图 + 主对手选择

| 测试 | 断言 |
|---|---|
| `test_ring_layout_spawn_distances_balanced` | N ∈ {3,4,5}，任意两席出生点距离 max/min ≤ 1.15；每席到地图中心距离 max/min ≤ 1.05 |
| `test_ring_layout_spawns_clear_and_connected` | 每席 16×16 净区全可走可建；任意两席出生点互相可达（`find_path`） |
| `test_ring_layout_ore_equal` | 每席矿田总储量相等 |
| `test_center_layout_unchanged` | `MAPGEN_VERSION` 升到 4 后，旧布局固定 seed（1..5 × players 2..5）输出的 `map_hash` 与升级前录制值相同 |
| `test_ring_maps_load` | `data/maps/ring_128_{3,4,5}p.toml` 可加载，席位数正确 |
| official `primary_target_is_nearest_conyard` | 三个敌方建造厂距离 30/40/50 → 选 30 |
| official `primary_tie_break_rotational` | 两个敌人距离相同 → 选 `(enemy − me) mod N` 较小者；把整个局面旋转后选择同样旋转 |
| official `primary_switches_to_attacker` | 最近 300 tick 内被席位 3 打（己方掉血且射程内最近敌单位属于 3）→ 主对手切到 3 |
| 脚本 `--self-check` | `--mode ffa` 默认地图为 `ring_128_{N}p`，`--mode 1v4` 仍为 `arena_128_5p` |

**D 平衡对比**：5 席 FFA 全大师 20 seed：
- 每个席位的胜场数 ≤ 平均值 × 2（当前集中在 1–2 个席位）；
- 超时局数 ≤ 基线；
- 3/4 席 FFA 各 10 seed 同样检查。

### P6 批次验收

| 层 | 动作 | 通过标准 |
|---|---|---|
| A | `cargo test --workspace` + 两个 Python `--selftest` | 全绿 |
| A | `cargo build --release --workspace`；官方 Bot 与宿主握手 | engine 0.32.0 一致；`ruleset_hash` 变化已同步到所有写死该值的测试 |
| D | 每个已合并 Task 的平衡对比表 | 全部满足各自通过标准，表格写进 HANDOFF |
| C | 交给用户试玩 | 不能建在矿上（红框 + 提示）；坦克更耐打；FFA 新地图开局各家距离相近 |

## P6 完成检查

- [ ] 只实现了用户批准的 Task；每个 Task 的平衡对比数据（基线 vs 修改后）写进 HANDOFF 新章节。
- [ ] engine 0.32.0；`MAPGEN_VERSION`（若 R4 做了）= 4；`docs/superpowers/specs/` 里设计文档相关条款同步（建造半径、矿格禁建、FFA 地图）。
- [ ] `cargo test --workspace` 全绿；Python `--selftest` 全绿（`hybrid.py` 读规则表新字段）。
