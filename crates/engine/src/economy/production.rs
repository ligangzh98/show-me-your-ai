//! 生产队列与建筑被毁退款（Task 12）：经济闭环最后一块——
//! 「队列产出 → 完成未放置 → 放置即完成 / 出兵」。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **队列按「席位 × 类别」键控（预审修正定案）**：[`WorldState::queues`] 键 =
//!   `(PlayerId, ItemCategory)`——RA2 口径建筑/步兵/载具各一条侧栏队列、**独立
//!   并行推进**（杀电厂不取消造到 90% 的坦克）；值 = 该类别 FIFO（v1 保留
//!   逐类别 `VecDeque`，逐 tick 只推进**队首**一条）。**不变量：键存在 ⟺ 队列
//!   非空**（完成/取消清空即移除键）。
//! - **多生产建筑加速**：同类别每多一栋**已完成**的生产建筑（`produces == 类别`，
//!   在建不算），该类别队列推进速度 +50%，封顶 **4×**（1 栋 1×、2 栋 1.5×、
//!   3 栋 2×、5 栋 3×、7 栋及以上 4×）。
//!   只放大速度、不并行多条队列（队列仍按 `(席位, 类别)` 单条、FIFO）。
//! - **进度单位 = ‰资金 / 渐进扣款（RA2 口径）**：[`apply_enqueue`] 只校验
//!   「当前可负担」、**不当场扣钱**；[`tick_production`] 按进度占比逐 tick 扣款
//!   （`paid_target = cost × progress / total`，断钱即停滞）；条目
//!   `total = max(cost × 1000, 1)`、`paid` 记录已付；取消/被毁按 `paid` 退款。；[`tick_production`] 每 tick
//!   队首 `progress += production_speed_permille`（[`crate::economy::power`]，
//!   **按席位**取当 tick 电力结算值；缺席位 = 无实体 = 无需求 = 充足档），钳
//!   `total`。低电调制**含建筑生产**（电厂自身建造同罚）；防御 `.max(1)` 保证
//!   「进度永不归零」硬约束（非零下限，[`Ruleset::low_power_floor_permille`]）。
//! - **完成语义（模型定案：普通建筑无「建造中」态）**：
//!   - **建筑**（判别 = 显式 [`crate::ruleset::ItemCategory`]，`category ==
//!     Building`——**废弃 footprint > 1×1 启发式**，2×2 单位 / 1×1 建筑各自
//!     走对分支）→
//!     [`WorldState::pending_placement`] 追加 `(席位, 条目)`（完成未放置；
//!     **不是建造手段**、不否决 rout——Task 16 判定口径）→ [`apply_place`]
//!     **放置即完成**（满血、普通建筑 `deploy: None`）。放置生效的建筑自
//!     **下一次**结算计入电力（结算不追补，Task 11「下 tick 生效」确定性口径）。
//!     **移交指令（可执行方案，Task 13 直接照做）**：`Place` 在 **① 指令应用**
//!     相位生效、电力在 **⓪ 相位**结算（start-of-tick 实体集合——[`crate::engine::Engine::step`]
//!     相位序：⓪ 结算 → ① 指令应用 → ② 模拟步进 → ③ 终局评估），放置/建成都在
//!     ⓪ 之后生效，天然下一 tick 计入——只需把 `Place`/`Deploy`/`Enqueue` 接入 ①，
//!     **无需任何额外时序处理**（⓪ 先于 ① 是结构性事实，不再是接线纪律）。
//!   - **单位** → 创建 [`Entity`]：出兵点 = 席位**最小 `EntityId` 实体**锚点格
//!     （v1 占位集结点，无实体 → (0, 0)；真实出兵点/集结点随移动/寻路接线）；
//!     `miner`/`deploy` 初值走 [`initial_miner_state`]/[`initial_deploy_state`]
//!     建不变量（`Some ⟺` 条目能力有值）。
//! - **生产建筑被毁退款（设计默认规约；「队列」= 该生产建筑所产类别的队列）**：
//!   [`on_building_destroyed`] 查被毁实体条目的 [`crate::ruleset::ItemDef::produces`]
//!   → 取消**该类别**队列（该席位）并**按剩余进度比例退款**
//!   `refund = cost × (total − progress) / total`（trunc，i128 中间值防溢出、
//!   饱和收口——协议溢出纪律）；`produces == None` 的被毁实体（非生产建筑/单位）
//!   **不触碰任何队列**（杀电厂不取消造到 90% 的坦克）。**必须在实体移除前
//!   调用**（需按 `id` 解析归属席位）；实体已不在 → 防御性无操作。
//! - **第一版禁产建造手段类**（设计：数据校验禁生产项产出第二基地车/第二建造厂）：
//!   [`apply_enqueue`] 拒绝 [`crate::ruleset::BuildMethod`] 类条目
//!   （[`CmdError::NotProducible`]）；**生产前置**（裁定）：对应类别须有**已完成**
//!   生产建筑（[`CmdError::NoProductionBuilding`]，在建期间 Build/Train 语义失败
//!   拒绝、不入队不扣资金）。校验失败一律整体拒绝、绝不动世界。
//! - **`TickRecord::applied` = 注入世界的指令（含语义空转），非成功断言**（裁定）：
//!   语义失败（资金不足/地形非法/生产前置等）的指令仍按 `player_id` → `seq`
//!   规范序记入 `applied`（回放按同序重执行、同世界下同结果，确定性不受损），
//!   效果为空；「被拒反馈给 Bot」属协议增强后置。
//! - **确定性**：队列按 `(PlayerId, ItemCategory)` 键升序推进（席位按 `PlayerId`
//!   升序、同席位按类别升序）；无随机、无浮点、不读 RNG
//!   （RNG 由 `Engine::step` 独占推进）。队列（键 + item/进度/总量与 FIFO 序）、
//!   `pending_placement`（完成序）、`next_entity_id`（id 分配水位）均为权威状态、
//!   入状态哈希（[`crate::hash`]）。

use std::collections::BTreeMap;

use protocol::{EntityId, Fixed, GridPos, ItemId, PlayerId, COORD_SCALE};

use crate::deploy::{initial_deploy_state, CmdError};
use crate::economy::mining::initial_miner_state;
use crate::economy::power::{production_speed_permille, PowerState};
use crate::map::{placement_check, MapData};
use crate::ruleset::{ItemCategory, ItemDef, Ruleset};
use crate::state::{DeployState, MoveIntegrator, QueueEntry, WorldState};

/// 生产总量换算：进度单位 = ‰资金（`total = max(cost × 1000, 1)`）。
/// 全速（1000‰/tick）1 tick 推进 1 资金当量、`cost` tick 完成；下限 250‰ → 4 倍时长。
fn entry_total(cost: i64) -> u64 {
    u64::try_from(cost).unwrap_or(u64::MAX).saturating_mul(1000).max(1)
}

/// 实体 id 分配（[`WorldState::next_entity_id`] 水位只前进，防 id 复用 ABA）：
/// 取水位与「现存最大 id + 1」的较大者（防御手造世界水位落后），再前移水位。
fn alloc_entity_id(world: &mut WorldState) -> EntityId {
    let max_existing = world.entities.keys().next_back().copied().unwrap_or(0);
    let id = world.next_entity_id.max(max_existing.saturating_add(1));
    world.next_entity_id = id.saturating_add(1);
    id
}

/// 出兵点（v1 占位集结点）：席位**最小 `EntityId` 实体**的锚点格；无实体 → (0, 0)。
/// 生产建筑：该席位能产 `category` 的实体（`produces == Some(category)`）。
/// 取 **`EntityId` 最小**的一栋（确定性；同类别多栋时固定选第一栋）。
fn producer_of(world: &WorldState, rules: &Ruleset, player: PlayerId, category: ItemCategory) -> Option<EntityId> {
    let is_producer = |id: EntityId| {
        world.entities.get(&id).map_or(false, |e| {
            e.owner == player
                && rules.items.get(&e.kind).map(|d| d.produces == Some(category)).unwrap_or(false)
                && !matches!(
                    e.deploy,
                    Some(crate::state::DeployState::BuildingUnderConstruction { .. })
                )
        })
    };
    // 玩家双击指定的主生产建筑优先；失效（被卖/被拆/在建）时回退到最小 id。
    if let Some(&id) = world.primary_producer.get(&(player, category)) {
        if is_producer(id) {
            return Some(id);
        }
    }
    world
        .entities
        .values()
        .filter(|e| e.owner == player)
        .filter(|e| {
            rules
                .items
                .get(&e.kind)
                .map(|d| d.produces == Some(category))
                .unwrap_or(false)
        })
        .map(|e| e.id)
        .min()
}

/// 该格是否可放一个 `fw×fh` 的占地（不越界、可走、不与任何实体占地相交）。
fn cell_free(world: &WorldState, rules: &Ruleset, x: i64, y: i64, fw: i64, fh: i64) -> bool {
    let (w, h) = (i64::from(world.map.w), i64::from(world.map.h));
    // 宽高为 0 = 测试夹具的无界地图（与「空 cells = 全可走」同口径）
    if w > 0 && h > 0 && (x < 0 || y < 0 || x + fw > w || y + fh > h) {
        return false;
    }
    // 可走层（空 cells = 无界全可走，测试夹具口径）
    if !world.map.cells.is_empty() {
        for dy in 0..fh {
            for dx in 0..fw {
                let idx = (y + dy) as usize * world.map.w as usize + (x + dx) as usize;
                if world.map.cells.get(idx).copied().unwrap_or(0) == 0 {
                    return false;
                }
            }
        }
    }
    // 与既有实体占地相交？
    for e in world.entities.values() {
        let (efw, efh) = rules
            .items
            .get(&e.kind)
            .map(|d| (i64::from(d.footprint.0), i64::from(d.footprint.1)))
            .unwrap_or((1, 1));
        let (ex, ey) = (e.pos_x.0.div_euclid(COORD_SCALE), e.pos_y.0.div_euclid(COORD_SCALE));
        if x < ex + efw && ex < x + fw && y < ey + efh && ey < y + fh {
            return false;
        }
    }
    true
}

/// 出兵点：生产建筑旁的**第一个空位**（确定性环扫）。
///
/// v1 语义（修正「所有单位叠在建造厂身上」的旧占位）：
/// - 步兵 → 兵营旁；载具/矿车 → 战车工厂旁（`produces` 匹配的最小 `EntityId`）；
/// - 找不到对应生产建筑 → 退回该席位最小 `EntityId` 实体旁（防御性兜底）；
/// - 环扫半径 1..=`SPAWN_RADIUS`；在第一个有空格子的环上取**离地图中心最近**
///   的格（点对称地图镜像公平；等距按 `(y, x)` 确定性收口）；
/// - 全占满 → 退回生产建筑锚点格（叠放；不报错，保持旧兜底语义）。
const SPAWN_RADIUS: i64 = 6;

fn spawn_cell(
    world: &WorldState,
    rules: &Ruleset,
    player: PlayerId,
    category: ItemCategory,
    fw: i64,
    fh: i64,
) -> (i64, i64) {
    let anchor = producer_of(world, rules, player, category)
        .or_else(|| world.entities.values().filter(|e| e.owner == player).map(|e| e.id).min())
        .and_then(|id| world.entities.get(&id))
        .map(|e| {
            (
                e.pos_x.0.div_euclid(COORD_SCALE),
                e.pos_y.0.div_euclid(COORD_SCALE),
                rules
                    .items
                    .get(&e.kind)
                    .map(|d| (i64::from(d.footprint.0), i64::from(d.footprint.1)))
                    .unwrap_or((1, 1)),
            )
        });
    let Some((px, py, (pfw, pfh))) = anchor else { return (0, 0) };

    // 出兵点偏向**地图中心**：在「第一个有空格」的环上，取离地图中心最近的格
    // （等距按 (y, x) 确定性收口）。点对称地图上两家基地的出兵点因此镜像对称，
    // 不再因为「都往屏幕左上/右下扫」而产生先手差异。
    // 世界地图为 0×0（测试夹具的无界地图）时退化为旧的字典序环扫。
    for r in 1..=SPAWN_RADIUS {
        let mut best: Option<((i64, i64, i64), (i64, i64))> = None;
        for dy in -r..(pfh + r) {
            for dx in -r..(pfw + r) {
                let on_border = dx == -r || dy == -r || dx == pfw + r - 1 || dy == pfh + r - 1;
                if !on_border {
                    continue;
                }
                let (cx, cy) = (px + dx, py + dy);
                if !cell_free(world, rules, cx, cy, fw, fh) {
                    continue;
                }
                let key = center_key(world, cx, cy, fw, fh);
                let better = match best {
                    None => true,
                    Some((bk, _)) => key < bk,
                };
                if better {
                    best = Some((key, (cx, cy)));
                }
            }
        }
        if let Some((_, cell)) = best {
            return cell;
        }
    }
    (px, py)
}

/// 出兵格相对地图中心的排序键：`(距离平方, y, x)`；地图未定义（0×0）时恒 0。
fn center_key(world: &WorldState, cx: i64, cy: i64, fw: i64, fh: i64) -> (i64, i64, i64) {
    let (w, h) = (i64::from(world.map.w), i64::from(world.map.h));
    if w <= 0 || h <= 0 {
        return (0, cy, cx);
    }
    // 双倍坐标避免 /2 取整：格中心 = (2*x + fw - 1) / 2，地图中心 = (w - 1) / 2。
    let mx = 2 * cx + fw - 1 - (w - 1);
    let my = 2 * cy + fh - 1 - (h - 1);
    (mx * mx + my * my, cy, cx)
}

/// 创建实体（出兵/放置共用；`deploy`/`miner` 初值建不变量）。
fn create_entity(
    world: &mut WorldState,
    owner: PlayerId,
    item: ItemId,
    def: &ItemDef,
    gx: i64,
    gy: i64,
) -> EntityId {
    let id = alloc_entity_id(world);
    world.entities.insert(
        id,
        crate::state::Entity {
            id,
            owner,
            kind: item,
            pos_x: Fixed(gx * COORD_SCALE),
            pos_y: Fixed(gy * COORD_SCALE),
            // 放置即完成 / 满血出厂（普通建筑无「建造中」态；单位出厂满血）。
            hp: def.hp,
            move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
            order: None,
            move_target: None,
            attack_target: None,
            attack_cooldown: 0,
            auto_attack: false,
            repairing: false,
            deploy: initial_deploy_state(item, def),
            miner: initial_miner_state(def),
        },
    );
    id
}

/// 入队生产（`Build`/`Train` 指令的应用入口；队列按「席位 × 类别」键控——
/// 条目进 `(player, def.category)` 队列）。
///
/// 校验顺序写死（失败整体拒绝、绝不动世界）：席位存在 → 条目存在 →
/// **非建造手段类**（[`CmdError::NotProducible`]，第一版禁产第二基地）→
/// **生产前置**（对应类别须有**已完成**生产建筑，[`CmdError::NoProductionBuilding`]）→
/// 建筑单槽（[`CmdError::QueueBusy`]）/ 同类别队列上限
/// [`MAX_QUEUE_PER_CATEGORY`]（[`CmdError::QueueFull`]）→ 追加该类别队尾。
///
/// **不校验资金**（欠款入队）：入队不扣款，之后 `tick_production` 按进度逐 tick 扣，
/// 资金不足付不起当 tick 的进度款就停滞（不推进、不扣款），钱到继续；取消/被毁按已付退。
/// 条目 `total = max(cost × 1000, 1)`（‰资金进度单位，见模块契约）。
///
/// **生产前置（决策裁定）**：`Build`/`Train` 要求该席位存在条目所属类别的
/// **已完成**生产建筑——判别走 [`crate::ruleset::ItemDef::produces`]（建造厂
/// `→ Building`、兵营 `→ Infantry`、车厂 `→ Vehicle`），「已完成」= 不在
/// [`crate::state::DeployState::BuildingUnderConstruction`]（普通建筑放置即完成、
/// 恒满足；实际只约束建造厂链：**在建期间 Build/Train 语义失败拒绝**，不入队
/// 不扣资金，待建造厂「施工进度完成」后放行）。
pub fn apply_enqueue(
    world: &mut WorldState,
    rules: &Ruleset,
    player: PlayerId,
    item: ItemId,
) -> Result<(), CmdError> {
    let def = rules.items.get(&item).ok_or(CmdError::UnknownItem { item })?;
    if def.build_method().is_some() {
        return Err(CmdError::NotProducible { item });
    }
    if !world.players.contains_key(&player) {
        return Err(CmdError::NoSuchPlayer { player });
    }
    // 防御建筑与核心建筑同由建造厂（produces = Building）生产。
    let producer_category = if def.category == ItemCategory::Defense {
        ItemCategory::Building
    } else {
        def.category
    };
    if !has_completed_producer(world, rules, player, producer_category) {
        return Err(CmdError::NoProductionBuilding { player, item });
    }
    // 前置建筑（`requires`）：该席位须有**已完成**的前置建筑实体（例：防御建筑需兵营）。
    if let Some(requires) = def.requires {
        let ok = world.entities.values().any(|e| {
            e.owner == player
                && e.kind == requires
                && !matches!(e.deploy, Some(DeployState::BuildingUnderConstruction { .. }))
        });
        if !ok {
            return Err(CmdError::MissingPrerequisite { player, item, requires });
        }
    }
    let cost = def.cost;
    let category = def.category;
    // **建筑单槽**（用户口径）：一次只能造一栋；单位可排队多条。
    // E5（审查 B11，Q2 批准）：待放置建筑同样占用建筑槽。
    if category.is_structure() {
        let busy = world
            .queues
            .get(&(player, category))
            .map(|q| !q.is_empty())
            .unwrap_or(false)
            || world.pending_placement.iter().any(|(p, pend_item)| {
                *p == player
                    && rules
                        .items
                        .get(pend_item)
                        .map(|d| d.category == category)
                        .unwrap_or(false)
            });
        if busy {
            return Err(CmdError::QueueBusy { player, item });
        }
    }
    // **队列上限**（单位类别；建筑类单槽已在上方拦住）：防 0 元无限堆单。
    if !category.is_structure() {
        let len = world
            .queues
            .get(&(player, category))
            .map(|q| q.len())
            .unwrap_or(0);
        if len >= rules.max_queue_per_category {
            return Err(CmdError::QueueFull { player });
        }
    }
    // **欠款入队 + 渐进扣款**：入队不校验资金、也不当场扣钱；
    // `tick_production` 按进度逐 tick 扣，断钱即停滞，取消/被毁时退「已付」部分。
    world
        .queues
        .entry((player, category))
        .or_default()
        .push_back(QueueEntry { item, progress: 0, total: entry_total(cost), paid: 0 });
    Ok(())
}

/// 设置**主生产建筑**：该席位后续该类别的新单位从这栋建筑旁出兵。
/// 仅接受己方、已完成、`produces` 有值的建筑；非法目标静默忽略（返回 `false`）。
pub fn apply_set_primary(
    world: &mut WorldState,
    rules: &Ruleset,
    player: PlayerId,
    building: EntityId,
) -> bool {
    let Some(e) = world.entities.get(&building) else { return false };
    if e.owner != player {
        return false;
    }
    let Some(category) = rules.items.get(&e.kind).and_then(|d| d.produces) else {
        return false;
    };
    if matches!(
        e.deploy,
        Some(crate::state::DeployState::BuildingUnderConstruction { .. })
    ) {
        return false;
    }
    world.primary_producer.insert((player, category), building);
    true
}

/// 生产前置判定：该席位存在条目 `category` 对应的**已完成**生产建筑
///（[`crate::ruleset::ItemDef::produces`] == 类别、不在建；普通建筑放置即完成）。
/// 实体按 `EntityId` 升序遍历（`BTreeMap` 自然序，确定性）。
fn has_completed_producer(
    world: &WorldState,
    rules: &Ruleset,
    player: PlayerId,
    category: ItemCategory,
) -> bool {
    has_completed_producer_except(world, rules, player, category, None)
}

/// 同 [`has_completed_producer`]，但排除指定实体（E4：被毁钩子在移除前调用，
/// 判断是否仍有**其它**已完成同类生产建筑）。
fn has_completed_producer_except(
    world: &WorldState,
    rules: &Ruleset,
    player: PlayerId,
    category: ItemCategory,
    except: Option<EntityId>,
) -> bool {
    world.entities.values().any(|e| {
        Some(e.id) != except
            && e.owner == player
            && rules.items.get(&e.kind).and_then(|d| d.produces) == Some(category)
            && !matches!(e.deploy, Some(DeployState::BuildingUnderConstruction { .. }))
    })
}

/// 生产队列步进（`Engine::step` ② 模拟步进阶段，取 ⓪ 电力结算值调制）。
///
/// 队列按 `(PlayerId, ItemCategory)` 键升序推进（席位升序、同席位类别升序）；
/// 每条类别队列每 tick 只推进**队首**一条，`progress += production_speed_permille`
/// （钳 `total`）；达标即出队完成：建筑（`category == Building`）→
/// [`WorldState::pending_placement`] 追加；单位 → 创建 [`Entity`]
/// （出兵点 = 席位最小 `EntityId` 实体锚点格）。队列清空即移除键
/// （「键存在 ⟺ 队列非空」不变量）。条目缺失规则表属不变量违例，
/// 防御性丢弃不 panic（确定性不破坏）。
/// 历史默认全局生产速率（兼容旧引用）；引擎权威值读
/// [`Ruleset::production_rate_permille`]（P6 R1）。
pub const PRODUCTION_RATE_PERMILLE: u64 = crate::ruleset::DEFAULT_PRODUCTION_RATE_PERMILLE;
/// 历史默认同类别队列上限；引擎权威值读 [`Ruleset::max_queue_per_category`]（P6 R1）。
pub const MAX_QUEUE_PER_CATEGORY: usize = crate::ruleset::DEFAULT_MAX_QUEUE_PER_CATEGORY;

/// 多生产建筑加速倍率（‰）：该类别**已完成**的生产建筑数量 n →
/// `1000 + 500×(n−1)`，封顶 `4000`（1 栋 1×、2 栋 1.5×、3 栋 2×、7 栋及以上 4×）。
/// 在建（`BuildingUnderConstruction`）不计；确定性：只按实体表计数。
fn producer_multiplier_permille(
    world: &WorldState,
    rules: &Ruleset,
    player: PlayerId,
    category: ItemCategory,
) -> u64 {
    let n = world
        .entities
        .values()
        .filter(|e| {
            e.owner == player
                && rules.items.get(&e.kind).and_then(|d| d.produces) == Some(category)
                && !matches!(
                    e.deploy,
                    Some(crate::state::DeployState::BuildingUnderConstruction { .. })
                )
        })
        .count() as u64;
    (1000 + 500 * n.saturating_sub(1)).min(4000)
}

pub fn tick_production(
    world: &mut WorldState,
    rules: &Ruleset,
    power: &BTreeMap<PlayerId, PowerState>,
) {
    let keys: Vec<(PlayerId, ItemCategory)> = world.queues.keys().copied().collect();
    for key @ (player, category) in keys {
        // 缺席位 = 无实体 = 无需求 = 充足档（power.rs 契约）。
        let base = production_speed_permille(&power.get(&player).copied().unwrap_or_default(), rules)
            // 「进度永不归零」硬约束的防御收口（正常口径由非零下限保证）。
            .max(1) as u64;
        // 多生产建筑加速（同类别每多一栋已完成的生产建筑 +50%，封顶 4×），
        // 再乘全局生产速率（建造耗时 1/4）。
        let speed = (base
            * rules.production_rate_permille
            / 1000
            * producer_multiplier_permille(world, rules, player, category)
            / 1000)
            .max(1);
        // **渐进扣款**：按「进度占比」付款 —— paid_target = cost × progress / total。
        // 本 tick 应付 = 新旧 target 之差；资金不足 → 本条停滞（不推进、不扣款）。
        let (cost, paid_now, total, progress) = {
            let q = match world.queues.get(&key) {
                Some(q) => q,
                None => continue,
            };
            match q.front() {
                Some(e) => {
                    let cost = rules.items.get(&e.item).map(|d| d.cost).unwrap_or(0).max(0);
                    (cost, e.paid, e.total, e.progress)
                }
                None => continue,
            }
        };
        if total == 0 {
            continue;
        }
        let new_progress = progress.saturating_add(speed).min(total);
        let target_paid =
            ((i128::from(cost) * i128::from(new_progress)) / i128::from(total)) as i64;
        let pay = (target_paid - paid_now).max(0);
        {
            let funds = world.players.get(&player).map(|p| p.funds).unwrap_or(0);
            if pay > 0 && funds < pay {
                continue; // 断钱即停（RA2 口径）
            }
            if let Some(p) = world.players.get_mut(&player) {
                p.funds -= pay;
            }
        }
        let done = {
            let Some(q) = world.queues.get_mut(&key) else { continue };
            let Some(entry) = q.front_mut() else { continue };
            entry.paid = target_paid;
            entry.progress = new_progress;
            entry.progress >= entry.total
        };
        if !done {
            continue;
        }
        let (entry, empty) = {
            let q = world.queues.get_mut(&key).expect("队列已证存在");
            let entry = q.pop_front().expect("队首已证存在");
            (entry, q.is_empty())
        };
        if empty {
            world.queues.remove(&key);
        }
        complete_entry(world, rules, player, &entry);
    }
}

/// 完成语义：建筑（`category == Building`）→ 完成未放置（`pending_placement`）；
/// 单位 → 创建实体出兵（判别走显式 [`ItemCategory`]，废弃 footprint 启发式）。
fn complete_entry(world: &mut WorldState, rules: &Ruleset, player: PlayerId, entry: &QueueEntry) {
    // 条目缺失规则表属不变量违例：防御性丢弃（不生成、不退款、不 panic）。
    let Some(def) = rules.items.get(&entry.item) else { return };
    if def.is_structure() {
        // 完成未放置：不是建造手段（无 DeployState 语义、不入实体表）、不否决 rout。
        world.pending_placement.push((player, entry.item));
    } else {
        let (gx, gy) = spawn_cell(
            world,
            rules,
            player,
            def.category,
            i64::from(def.footprint.0),
            i64::from(def.footprint.1),
        );
        create_entity(world, player, entry.item, def, gx, gy);
    }
}

/// 放置已完成建筑（`Place` 指令的应用入口；「队列产出 → 完成未放置 → 放置即完成」）。
///
/// 校验顺序写死（失败整体拒绝、绝不动世界）：`pending_placement` 存在
/// `(player, item)` 条目（FIFO 消除**最早**完成的一条；[`CmdError::NoPendingPlacement`]）
/// → 地形/占地合法（[`can_place`]，[`CmdError::Placement`]）→ **建造范围**
/// （[`in_build_radius`]，距己方任意建筑 ≤ [`BUILD_RADIUS`] 格，否则
/// [`PlaceError::TooFarFromBase`]）——失败均保留条目可重试
/// → 消除条目并创建**完成**实体（满血；普通建筑 `deploy: None`）。返回新实体 id。
/// 放置生效的建筑自**下一次** `settle_power`（下一 tick ⓪ 相位）计入电力
/// （结算不追补）。
pub fn apply_place(
    world: &mut WorldState,
    map: &MapData,
    rules: &Ruleset,
    player: PlayerId,
    item: ItemId,
    at: GridPos,
) -> Result<EntityId, CmdError> {
    let idx = world
        .pending_placement
        .iter()
        .position(|&e| e == (player, item))
        .ok_or(CmdError::NoPendingPlacement { player, item })?;
    let def = rules.items.get(&item).ok_or(CmdError::UnknownItem { item })?;
    let occupants = world.entities.values().map(|e| {
        (
            e.owner,
            e.kind,
            protocol::GridPos {
                x: e.pos_x.0.div_euclid(protocol::COORD_SCALE) as i32,
                y: e.pos_y.0.div_euclid(protocol::COORD_SCALE) as i32,
            },
        )
    });
    let ore = |x: i32, y: i32| -> u32 {
        if x < 0 || y < 0 || x as u32 >= map.w || y as u32 >= map.h {
            0
        } else {
            map.ore[y as usize * map.w as usize + x as usize]
        }
    };
    placement_check(map, rules, occupants, &ore, player, item, at)
        .map_err(CmdError::Placement)?;
    world.pending_placement.remove(idx);
    let (gx, gy) = (i64::from(at.x), i64::from(at.y));
    Ok(create_entity(world, player, item, def, gx, gy))
}

/// 生产建筑被毁处置（设计默认规约）：**取消该建筑所产类别的队列 + 按剩余
/// 进度比例退款**。
///
/// 判别走显式 [`crate::ruleset::ItemDef::produces`]（建造厂→Building、
/// 兵营→Infantry、车厂→Vehicle）：取消**该类别**（该席位）队列；
/// `refund = cost × (total − progress) / total`（trunc，i128 中间值防溢出、
/// 饱和收口——协议溢出纪律），逐条目计算、总和入账 `PlayerState::funds`。
/// `produces == None` 的被毁实体（非生产建筑/单位）**不触碰任何队列**。
///
/// **必须在实体移除前调用**（按 `id` 解析归属席位与条目；击毁边在
/// [`crate::combat::apply_damage`]，本钩子不负责移除实体）；实体已不在 →
/// 防御性无操作；条目缺失规则表属不变量违例，防御性无 `produces` 处理
/// （不触碰队列）。
pub fn on_building_destroyed(world: &mut WorldState, id: EntityId, rules: &Ruleset) {
    // 被毁/被卖的生产建筑不再能当「主厂」：清掉指向它的登记（回退到最小 id）。
    world
        .primary_producer
        .retain(|_, primary| *primary != id);
    let Some(e) = world.entities.get(&id) else { return };
    let player = e.owner;
    // 只按显式 produces 触达队列：无 produces（非生产建筑/单位）→ 不触碰。
    let Some(category) = rules.items.get(&e.kind).and_then(|d| d.produces) else { return };
    // E4（审查 B14）：同席位仍有其它已完成同类生产建筑 → 只清主厂登记，不动队列。
    if has_completed_producer_except(world, rules, player, category, Some(id)) {
        return;
    }
    let Some(queue) = world.queues.remove(&(player, category)) else { return };
    // 渐进扣款口径：退款 = 各条目**已付**金额之和（未付部分本就没扣）。
    let mut refund: i64 = 0;
    for entry in &queue {
        refund = refund.saturating_add(entry.paid.max(0));
    }
    // 席位缺失属不变量违例：队列已取消（键随取消移除），退款防御性丢弃。
    if let Some(p) = world.players.get_mut(&player) {
        p.funds = p.funds.saturating_add(refund);
    }
}


/// 取消该类别队列的**最后一条**（单位可重复调用逐条撤；建筑单槽 = 取消在建）。
///
/// 退款 = **已付金额**（渐进扣款口径：入队不扣、随进度逐 tick 扣；
/// 未开打的条目 `paid == 0` → 无可退）。
/// 队列空 → [`CmdError::QueueEmpty`]（语义失败、整体拒绝，不动世界）。
pub fn apply_cancel_production(
    world: &mut WorldState,
    rules: &Ruleset,
    player: PlayerId,
    category: ItemCategory,
) -> Result<(), CmdError> {
    if !world.players.contains_key(&player) {
        return Err(CmdError::NoSuchPlayer { player });
    }
    let key = (player, category);
    let queue_empty = world.queues.get(&key).is_none_or(|q| q.is_empty());
    // E5（审查 B11，Q2 批准）：队列为空时，建筑类别可取消本席位最早的待放置条目
    // （待放置条目已完成并付清全款 → 按条目 cost 全额退款）。
    if category.is_structure() && queue_empty {
        if let Some(pos) = world.pending_placement.iter().position(|(p, pend_item)| {
            *p == player
                && rules
                    .items
                    .get(pend_item)
                    .map(|d| d.category == category)
                    .unwrap_or(false)
        }) {
            let (_, item) = world.pending_placement.remove(pos);
            let refund = rules.items.get(&item).map_or(0, |d| d.cost.max(0));
            if let Some(ps) = world.players.get_mut(&player) {
                ps.funds = ps.funds.saturating_add(refund);
            }
            return Ok(());
        }
    }
    let Some(queue) = world.queues.get_mut(&key) else {
        return Err(CmdError::QueueEmpty { player });
    };
    let entry = queue.pop_back().ok_or(CmdError::QueueEmpty { player })?;
    let empty = queue.is_empty();
    if empty {
        world.queues.remove(&key);
    }
    // 渐进扣款口径：**退已付金额**（未付部分本就没扣）
    let refund = entry.paid.max(0);
    if let Some(p) = world.players.get_mut(&player) {
        p.funds = p.funds.saturating_add(refund);
    }
    Ok(())
}
