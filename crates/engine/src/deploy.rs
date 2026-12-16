//! MCV 部署状态机：设计「部署过渡态」**状态转移表**的逐边代码化（Task 9）。
//!
//! # 转移表（设计写死，逐边实现）
//!
//! | 从 | 触发 | 到 | 入口 |
//! |----|------|----|------|
//! | 可机动基地车 | 部署指令生效（tick 边界） | 建造厂（在建） | [`apply_deploy`] |
//! | 建造厂（在建） | 施工进度完成（每 tick +1，达 `build_time`） | 建造厂（完成） | [`tick_construction`] → [`complete_construction`] |
//! | 建造厂（在建） | 玩家取消（非致命中断） | 可机动基地车（带当前血量回退） | [`apply_cancel_deploy`] |
//! | 建造厂（在建）或（完成） | 血量归零（被击毁） | 实体消失 | [`crate::combat::apply_damage`] |
//! | 建造厂（完成） | —— | 第一版**无**回退边 | （边不存在） |
//!
//! # 语义契约
//!
//! - **状态迁移只发生在 `step()` 的指令应用阶段（tick 边界原子性）**：
//!   本模块的 `apply_*` 是唯一状态迁移入口，禁止在 tick 中间调用；每次调用
//!   **要么完整生效、要么整体拒绝**（`Err` 路径绝不改动世界）——tick 中间
//!   不得出现第三种状态。
//! - **部署是身份翻转（kind 随部署改变），不是「MCV 套个状态」**：`apply_deploy`
//!   校验通过后 `entity.kind` 原子换成**建造厂条目**（footprint/满血/电力/生产
//!   语义自然随条目），`from_item` 记住来源 MCV 条目；`apply_cancel_deploy` 按
//!   `from_item` 还原。血量**绝对值保留、钳制**到翻转后条目的 `hp` 上限
//!   （部署钳到建造厂上限、取消钳回 MCV 上限；≥ 1 约束不变，0 血走击毁边）。
//! - **取消 ≠ 击毁，两条边分开写死**：取消（[`apply_cancel_deploy`]）是玩家
//!   主动操作，回退 MCV 且**带当前血量**、不销毁实体；被击毁
//!   （[`crate::combat::apply_damage`]）是致命中断，`entities.remove` **直接
//!   消失**（死亡处置单点在 [`crate::combat`]：移除前 `on_building_destroyed`
//!   退款 + 死亡引用清理）——不存在「被击毁后带血复活」，
//!   「打断」一词不存在于语义中。
//! - **完成态无回退边**：对完成建造厂取消/重复部署一律 [`CmdError::WrongState`]。
//! - 校验口径（[`apply_deploy`]）：实体存在 → 归属由调用方保证（指令应用阶段按
//!   `player_id` → `seq` 序派发）→ 转移表源态 `McvMobile`（「其它」类
//!   [`CmdError::NotDeployable`]、在建/完成 [`CmdError::WrongState`]）→
//!   `BuildMethod::DeployableFactory` 类（与 [`crate::map::validate_map`] /
//!   击溃判定 Task 16 同源锚点）→ 地形/占地合法（复用 [`crate::map::can_place`]，
//!   按**建造厂条目** footprint 校验，排除自身碰撞）。
//! - 权威状态禁浮点；施工进度整数**饱和不回绕**。

use std::fmt;

use protocol::{EntityId, Fixed, GridPos, ItemId, PlayerId, COORD_SCALE};

use crate::map::{can_place_ignoring, MapData, PlaceError};
use crate::ruleset::{BuildMethod, ItemDef, Ruleset};
use crate::state::{DeployState, WorldState};

/// 指令应用失败（状态机转移被拒的原因）。
#[derive(Debug, Clone, PartialEq)]
pub enum CmdError {
    /// 实体不存在。
    NoSuchEntity { id: EntityId },
    /// 席位不存在（生产/放置指令指向未开局席位）。
    NoSuchPlayer { player: PlayerId },
    /// 条目不在规则表中。
    UnknownItem { item: ItemId },
    /// 实体条目非 [`BuildMethod::DeployableFactory`] 类（不具部署资格）。
    NotDeployable { id: EntityId },
    /// 转移表源态不符（如对完成态取消 / 对在建重复部署）。
    WrongState { id: EntityId },
    /// 地形/占地校验失败（复用 [`PlaceError`]）。
    Placement(PlaceError),
    /// 规则表无唯一 [`BuildMethod::Conyard`] 条目，部署目标（建造厂条目）不可解析。
    NoDeployTarget { id: EntityId },
    /// 条目属建造手段类（[`BuildMethod`]），第一版禁产第二基地车/第二建造厂。
    NotProducible { item: ItemId },
    /// 生产前置失败：该席位无条目所属类别的**已完成**生产建筑（在建不计，
    /// 见 [`crate::economy::production::apply_enqueue`]）。
    NoProductionBuilding { player: PlayerId, item: ItemId },
    /// 同类别队列已达上限（[`crate::economy::production::MAX_QUEUE_PER_CATEGORY`] 条）。
    QueueFull { player: PlayerId },
    /// 该席位无此条目的完成未放置建筑（`pending_placement` 无匹配条目）。
    NoPendingPlacement { player: PlayerId, item: ItemId },
    /// 建筑类别是**单槽**：已有在建/待放置条目时拒绝再次入队。
    QueueBusy { player: PlayerId, item: ItemId },
    /// 该类别队列为空（取消无对象）。
    QueueEmpty { player: PlayerId },
    /// 缺少条目 `requires` 指定的已完成前置建筑（例：防御建筑需兵营）。
    MissingPrerequisite { player: PlayerId, item: ItemId, requires: ItemId },
}

impl fmt::Display for CmdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CmdError::NoSuchEntity { id } => write!(f, "实体不存在: {id}"),
            CmdError::NoSuchPlayer { player } => write!(f, "席位不存在: {player}"),
            CmdError::UnknownItem { item } => write!(f, "条目不在规则表: {item}"),
            CmdError::NotDeployable { id } => write!(f, "实体 {id} 条目非可部署建造手段类"),
            CmdError::WrongState { id } => write!(f, "实体 {id} 不在转移表该边的源态"),
            CmdError::Placement(e) => write!(f, "部署地形/占地校验失败: {e}"),
            CmdError::NoDeployTarget { id } => {
                write!(f, "实体 {id} 部署目标不可解析：规则表无唯一建造厂条目")
            }
            CmdError::NotProducible { item } => {
                write!(f, "条目 {item} 属建造手段类，第一版禁产第二基地")
            }
            CmdError::NoProductionBuilding { player, item } => {
                write!(f, "席位 {player} 无条目 {item} 所属类别的已完成生产建筑（在建不计）")
            }
            CmdError::QueueFull { player } => {
                write!(f, "席位 {player} 该类别队列已满（上限 100 条）")
            }
            CmdError::QueueBusy { player, item } => {
                write!(f, "席位 {player} 建筑队列已占用（单槽），拒绝条目 {item}")
            }
            CmdError::QueueEmpty { player } => write!(f, "席位 {player} 该类别队列为空"),
            CmdError::MissingPrerequisite { player, item, requires } => {
                write!(f, "席位 {player} 建造条目 {item} 需要已完成的前置建筑 {requires}")
            }
            CmdError::NoPendingPlacement { player, item } => {
                write!(f, "席位 {player} 无完成未放置的条目 {item}")
            }
        }
    }
}

impl std::error::Error for CmdError {}

/// 实体创建时的部署态初值（不变量 `Some(_)` ⟺ 建造手段类的建立点）：
/// [`BuildMethod::DeployableFactory`] → [`DeployState::McvMobile`]；
/// [`BuildMethod::Conyard`] → [`DeployState::BuildingComplete { from_item: item }`]；
/// 其余 → `None`（其它类）。
///
/// 直接创建的建造厂（如放置产出）无来源 MCV，`from_item` = 自身条目 id
/// （完成态无回退边，该值不参与还原，仅保持编码完整）。
pub fn initial_deploy_state(item: ItemId, def: &ItemDef) -> Option<DeployState> {
    match def.build_method() {
        Some(BuildMethod::DeployableFactory) => Some(DeployState::McvMobile),
        Some(BuildMethod::Conyard) => Some(DeployState::BuildingComplete { from_item: item }),
        None => None,
    }
}

/// 解析部署目标条目：规则表中**唯一**的 [`BuildMethod::Conyard`] 条目。
///
/// 部署是身份翻转（MCV 条目 → 建造厂条目），目标条目必须唯一可解析；
/// 0 个或多个 `is_conyard` 条目 = 规则表无法给出确定的建造厂条目 → 整体拒绝
/// （[`CmdError::NoDeployTarget`]）。`BTreeMap` 遍历即稳定键序，判定确定性。
fn conyard_target(rules: &Ruleset) -> Option<ItemId> {
    let mut found = None;
    for (id, def) in &rules.items {
        if def.build_method() == Some(BuildMethod::Conyard) {
            if found.is_some() {
                return None;
            }
            found = Some(*id);
        }
    }
    found
}

/// 边 1：可机动 MCV --部署指令生效（tick 边界）--> 建造厂（在建）。
///
/// 校验（失败整体拒绝，世界不变）：实体存在 → 转移表源态 [`DeployState::McvMobile`]
/// （「其它」类 → [`CmdError::NotDeployable`]；在建/完成无部署边 →
/// [`CmdError::WrongState`]）→ `BuildMethod::DeployableFactory` 类 →
/// 部署目标可解析（唯一 [`BuildMethod::Conyard`] 条目）→ 地形/占地合法
/// （[`can_place`]，按**建造厂条目** footprint 校验）。
///
/// 生效即原子**身份翻转**：`kind` 换成建造厂条目（footprint/满血/电力/生产语义
/// 自然随条目），`deploy` 转 [`DeployState::BuildingUnderConstruction`]（
/// `progress: 0`、`from_item` = 来源 MCV 条目）；位置/积分器原样携带，血量
/// **绝对值保留并钳制**到建造厂条目 `hp` 上限。
pub fn apply_deploy(
    map: &MapData,
    world: &mut WorldState,
    rules: &Ruleset,
    id: EntityId,
) -> Result<(), CmdError> {
    let e = world.entities.get(&id).ok_or(CmdError::NoSuchEntity { id })?;
    // 转移表源态：仅「可机动 MCV」有部署边（在建/完成均无；「其它」类不具部署资格）。
    match e.deploy {
        Some(DeployState::McvMobile) => {}
        Some(_) => return Err(CmdError::WrongState { id }),
        None => return Err(CmdError::NotDeployable { id }),
    }
    // 建造手段类锚点：源条目须为 `DeployableFactory` 类（与地图校验/击溃判定同源）。
    let from_item = e.kind;
    let is_deployable_factory = rules
        .items
        .get(&from_item)
        .map(|d| d.build_method() == Some(BuildMethod::DeployableFactory))
        .unwrap_or(false);
    if !is_deployable_factory {
        return Err(CmdError::NotDeployable { id });
    }
    // 部署目标：身份翻转到建造厂条目，规则表须能唯一解析。
    let target = conyard_target(rules).ok_or(CmdError::NoDeployTarget { id })?;
    // 地形/占地合法：新条目 footprint @ pos 左上角格须可建且无碰撞。
    // 自碰撞排除：把自身移出探针世界后调 Task 8 同源校验（只读探针，失败即整体拒绝）。
    let orig = GridPos {
        x: e.pos_x.0.div_euclid(COORD_SCALE) as i32,
        y: e.pos_y.0.div_euclid(COORD_SCALE) as i32,
    };
    // 部署 2×2 MCV → 3×2 建造厂时宽度差 1 格：把建造厂尽量居中于 MCV，
    // 平局朝地图中心偏半格（点对称/镜像地图上两侧部署结果保持镜像，避免
    // 旧口径「统一向右多占一格」造成的座位优势）。首选格不可放时回退旧锚点。
    let from_def = rules.items.get(&from_item);
    let to_def = rules.items.get(&target);
    let preferred = match (from_def, to_def) {
        (Some(fd), Some(td)) => deploy_anchor(
            map,
            orig,
            fd.footprint.0 as i32,
            td.footprint.0 as i32,
        ),
        _ => orig,
    };
    let mut at = preferred;
    if let Err(err) = can_place_ignoring(map, world, rules, target, at, Some(id)) {
        if at == orig {
            return Err(CmdError::Placement(err));
        }
        at = orig;
        can_place_ignoring(map, world, rules, target, at, Some(id))
            .map_err(CmdError::Placement)?;
    }

    // 原子转移：校验全过才动状态（唯一写点）——kind 翻转 + hp 钳制 + 部署态同一写点。
    let conyard_hp = rules.items.get(&target).map(|d| d.hp).unwrap_or(i64::MAX);
    let e = world.entities.get_mut(&id).expect("实体已存在");
    e.kind = target;
    e.hp = e.hp.min(conyard_hp);
    e.pos_x = Fixed(at.x as i64 * COORD_SCALE);
    e.pos_y = Fixed(at.y as i64 * COORD_SCALE);
    // E6（审查 B15）：部署 = 静止建筑，清空移动/攻击态（否则速度 0 的建造厂
    // 永久认领槽位，且取消后会继续走旧目标）。
    e.move_target = None;
    e.attack_target = None;
    e.auto_attack = false;
    e.order = None;
    e.move_int.path_param = 0;
    e.move_int.remainder = Fixed(0);
    e.deploy = Some(DeployState::BuildingUnderConstruction { progress: 0, from_item, orig });
    Ok(())
}

/// 部署锚点：目标占地宽度 `tw` 与源宽度 `sw` 不同（通常 3 vs 2）时，选
/// 让新占地中心最接近旧中心的一侧；两侧偏移等距（`tw-sw` 为奇数）时朝地图
/// 中心偏半格，保证点对称/左右镜像地图两侧结果互为镜像。
pub fn deploy_anchor(map: &MapData, orig: GridPos, sw: i32, tw: i32) -> GridPos {
    let diff = tw - sw;
    if diff == 0 {
        return orig;
    }
    let mut best: Option<(i64, i32)> = None;
    // 候选：floor(diff/2) 与 ceil(diff/2) 两个偏移（含符号）。
    let lo = diff.div_euclid(2);
    let hi = diff - lo;
    let map_center2 = i64::from(map.w); // 地图中心 ×2
    for shift in [lo, hi] {
        let nx = orig.x - shift;
        let new_center2 = 2 * i64::from(nx) + i64::from(tw);
        let d = (new_center2 - map_center2).abs();
        let better = match best {
            None => true,
            Some((bd, _)) => d < bd,
        };
        if better {
            best = Some((d, nx));
        }
    }
    let nx = best.map(|(_, x)| x).unwrap_or(orig.x);
    GridPos { x: nx, y: orig.y }
}

/// 边 3：建造厂（在建） --玩家取消（非致命中断）--> 可机动 MCV，**带当前血量回退**。
///
/// 身份翻转还原：`kind` 回 `from_item`（来源 MCV 条目）、`deploy` 回
/// [`DeployState::McvMobile`]；血量**绝对值保留并钳制**到 MCV 条目 `hp` 上限
/// （hp = min(取消前绝对值, MCV 上限)）。仅在建态可取消；完成态无回退边、
/// 机动态无自环，一律 [`CmdError::WrongState`]。
pub fn apply_cancel_deploy(
    world: &mut WorldState,
    rules: &Ruleset,
    id: EntityId,
) -> Result<(), CmdError> {
    let e = world.entities.get_mut(&id).ok_or(CmdError::NoSuchEntity { id })?;
    let (from_item, orig) = match e.deploy {
        Some(DeployState::BuildingUnderConstruction { from_item, orig, .. }) => (from_item, orig),
        _ => return Err(CmdError::WrongState { id }),
    };
    // 回退边与击毁边严格分开：取消不销毁实体；击毁不复活。
    e.kind = from_item;
    // E6：位置还原到部署前左上角格。
    e.pos_x = Fixed(orig.x as i64 * COORD_SCALE);
    e.pos_y = Fixed(orig.y as i64 * COORD_SCALE);
    // hp 绝对值保留、钳制到来源条目上限（条目缺失属不变量违例，防御性不钳）。
    if let Some(def) = rules.items.get(&from_item) {
        e.hp = e.hp.min(def.hp);
    }
    e.deploy = Some(DeployState::McvMobile);
    Ok(())
}

/// 施工进度推进（单一写点供 [`tick_construction`] 调用：每 tick +`amount`）。
///
/// 仅在建态可推进；进度**饱和不回绕**（确定性整数），返回推进后的新进度。
/// 「施工完成」是独立边（[`complete_construction`]），本函数不做完成判定。
pub fn advance_construction(
    world: &mut WorldState,
    id: EntityId,
    amount: u32,
) -> Result<u32, CmdError> {
    let e = world.entities.get_mut(&id).ok_or(CmdError::NoSuchEntity { id })?;
    match &mut e.deploy {
        Some(DeployState::BuildingUnderConstruction { progress, .. }) => {
            *progress = progress.saturating_add(amount);
            Ok(*progress)
        }
        _ => Err(CmdError::WrongState { id }),
    }
}

/// 施工驱动（`Engine::step` ② 模拟步进阶段每 tick 一次，唯一时钟供给方）：
/// 在建实体（[`DeployState::BuildingUnderConstruction`]）进度 **每 tick +1**
///（饱和），`progress ≥` 所在条目 [`crate::ruleset::ItemDef::build_time`] 即触发
/// 「施工进度完成」边（[`complete_construction`] → [`DeployState::BuildingComplete`]，
/// `from_item` 原样保留、`kind` 已是建造厂条目不变）。
///
/// 完成的建造厂自**下一 tick** 的 ⓪ 计入电力（⓪ 先于 ② = 结构性事实，
/// 结算不追补）；生产前置（[`crate::economy::production::apply_enqueue`]）
/// 在 ① 判「已完成」——同 tick ① 先于 ②，故完成当 tick 的 ① 仍见在建（拒绝）。
/// 条目缺失属不变量违例，防御性不完成（确定性不破坏）。
pub fn tick_construction(world: &mut WorldState, rules: &Ruleset) {
    let ids: Vec<EntityId> = world.entities.keys().copied().collect();
    for id in ids {
        let (progress, kind) = {
            let Some(e) = world.entities.get_mut(&id) else { continue };
            let Some(DeployState::BuildingUnderConstruction { progress, .. }) = &mut e.deploy
            else {
                continue;
            };
            *progress = progress.saturating_add(1);
            (*progress, e.kind)
        };
        let Some(def) = rules.items.get(&kind) else { continue };
        if u64::from(progress) >= def.build_time {
            let _ = complete_construction(world, id);
        }
    }
}

/// 边 2：建造厂（在建） --施工进度完成--> 建造厂（完成）。
///
/// 完成判定（`progress ≥` 条目 [`crate::ruleset::ItemDef::build_time`]）由
/// [`tick_construction`] 每 tick 供给推进并触发；本函数只做转移，
/// `from_item`（来源 MCV 条目）随变体**原样保留**。
/// 完成态无回退边（对完成态调用一律 [`CmdError::WrongState`]）。
pub fn complete_construction(world: &mut WorldState, id: EntityId) -> Result<(), CmdError> {
    let e = world.entities.get_mut(&id).ok_or(CmdError::NoSuchEntity { id })?;
    let from_item = match e.deploy {
        Some(DeployState::BuildingUnderConstruction { from_item, .. }) => from_item,
        _ => return Err(CmdError::WrongState { id }),
    };
    e.deploy = Some(DeployState::BuildingComplete { from_item });
    Ok(())
}
