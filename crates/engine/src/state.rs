//! 权威世界状态：确定性模拟的唯一真源。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - 权威状态**禁浮点**：字段一律整数或 [`Fixed`]（底层 `i64`）。
//! - 容器**禁 `HashMap`/`HashSet`**：键序稳定用 [`BTreeMap`]；序列用 `Vec`（编码序即写入序）。
//! - **每个字段都进状态哈希**（见 [`crate::hash::hash_state`]）；新增字段必须同步
//!   补哈希覆盖测试（`tests/unit/deterministic.rs` 穷举解构会强制你来）。
//! - **日志游标不是世界状态**：本文件任何结构都没有该字段；指令日志的回放游标
//!   属日志侧，绝不序列化进哈希。
//! - 本文件只放状态字段；模拟逻辑由后续任务在别处实现。

use std::collections::{BTreeMap, VecDeque};

use protocol::{CommandKind, EntityId, Fixed, GridPos, ItemId, PlayerId};
use serde::{Deserialize, Serialize};

use crate::rng::RngState;
use crate::ruleset::ItemCategory;

/// 部署链生命周期状态（设计「部署过渡态」**状态转移表**的代码化，Task 9）。
///
/// 挂 [`Entity::deploy`]，取值对应设计三分类：
/// - `None` = **其它**（非部署链实体：普通单位/普通建筑——它们从不进转移表，
///   也**绝不**取 `BuildingComplete`，否则击溃判定会把兵营误当建造厂）；
/// - `Some(_)` = 部署链实体（建造手段类），**必属三态之一**，任意稳定状态
///   无「两者皆非」真空 tick。
///
/// **不变量**：`Some(_)` ⟺ 实体 `kind` 条目的 `ItemDef::build_method().is_some()`
/// （[`crate::ruleset::BuildMethod`] 建造手段类）。由
/// [`crate::deploy::initial_deploy_state`] 在实体创建时建立，由
/// [`crate::deploy`] 状态机转移保持。**部署是身份翻转，不是「MCV 套个状态」**：
/// [`crate::deploy::apply_deploy`] 校验通过后 `kind` 原子换成建造厂条目
/// （footprint/满血/电力/生产语义自然随条目），`from_item` 记住来源 MCV 条目；
/// [`crate::deploy::apply_cancel_deploy`] 按 `from_item` 还原。细化不变量：
/// `McvMobile` 的 `kind` 为 `DeployableFactory` 条目；`BuildingUnderConstruction`
/// / `BuildingComplete` 的 `kind` 为 `Conyard` 条目。血量绝对值保留、只**钳制**
/// 到翻转后条目的 `hp` 上限（≥ 1 约束不变，0 血走击毁边）。
///
/// 转移表（唯一入口 [`crate::deploy`]，只在 `step()` 指令应用阶段发生）：
/// 可机动 --部署--> 在建（progress 0）；在建 --施工完成--> 完成；
/// 在建 --玩家取消--> 可机动（带当前血量回退）；在建或完成 --血量归零-->
/// 实体消失（**不生成 MCV**）；完成态**无回退边**。
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DeployState {
    /// 可机动 MCV（建造手段）。
    McvMobile,
    /// 建造厂（在建）：带血量与施工进度，可被攻击。
    BuildingUnderConstruction {
        /// 施工进度（整数；[`crate::deploy::tick_construction`] 每 tick +1、
        /// 饱和不回绕；达条目 [`crate::ruleset::ItemDef::build_time`] 转完成态）。
        progress: u32,
        /// 来源 MCV 条目 id（部署前的 `kind`）：取消回退用它还原条目。
        from_item: ItemId,
        /// E6（审查 B15）：部署前 MCV 左上角格；取消部署时还原位置。
        orig: GridPos,
    },
    /// 建造厂（完成）：第一版无回退边（不可变回 MCV）。
    BuildingComplete {
        /// 来源 MCV 条目 id（部署前的 `kind`）；直接创建的建造厂 = 自身条目 id
        /// （无来源 MCV，完成态无回退边，该值不参与还原，仅保持编码完整）。
        from_item: ItemId,
    },
}

/// 移动积分器：路径参数 + 每 tick 位移积分余数（Task 14 语义写死）。
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct MoveIntegrator {
    /// 当前 leg（一次 `Move` 设目标 → 到达/换目标）沿路径累计消耗的推进量
    /// （整数，定点长度单位；每 tick 按实际消费的推进量记账，到达清零）。
    pub path_param: u64,
    /// 积分余数（[`Fixed`]）：亚单位（1/1024 定点单位）推进积余——
    /// 每 tick 结转 `speed × 方向因子` 乘积的截断余数（**小增量吞零**由它
    /// 累积解决，见 [`crate::move_::integrator`]），到达/换 leg 时**严格保留**
    /// 、永不重置——丢它 = 回放分叉。速度非负故恒非负；类型取有符号以宽容
    /// 后续负向语义。
    pub remainder: Fixed,
}

/// 矿车工作阶段（[`MinerState::phase`]；Task 10，真实行程版）。
///
/// **真实行程**：往返由通用移动积分器 [`crate::move_::step_movement`] 驱动
/// （沿 [`crate::move_::find_path`] 路径、余数积分、到达停），矿车位置
/// [`Entity::pos_x`]/[`Entity::pos_y`] 随行程真实推进——不再使用阶段计时占位。
/// 阶段本身只表达状态（目标格/目标精炼厂分别记在
/// [`MinerState::target_ore`]/[`MinerState::target_refinery`]，`move_target`
/// 承载当前 leg 的到达判定；见 `economy::mining` 模块契约）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MinerPhase {
    /// 空闲（无矿可采 / 无精炼可卸 / 被接管后复位）：每 tick 重新评估恢复条件
    /// 并选目标；选目标 = 本 tick 唯一一次 A*（见模块性能契约）。
    Idle,
    /// 前往 `target_ore` 格（由 `move_target` 驱动，位置落在该格后转
    /// [`Self::Mining`]）。
    TravelingToOre,
    /// 矿格采集中（逐 tick 采入 [`MinerState::load`]；位置不动）。
    Mining,
    /// 满载返 `target_refinery`（由 `move_target` 驱动，到达卸货
    /// `funds += load` 并回矿）。
    TravelingToRefinery,
}

/// 矿车自动采集状态（`MineOre` 能力，Task 10；挂 [`Entity::miner`]）。
///
/// **不变量**：`Some(_)` ⟺ 实体 `kind` 条目的 [`crate::ruleset::ItemDef::mine_ore`]
/// 有值（与 [`DeployState`] 的 `Some(_)` ⟺ 建造手段类同构）。由
/// [`crate::economy::mining::initial_miner_state`] 在实体创建时建立，
/// 由 [`crate::economy::mining`] 状态机与干预边界保持。
///
/// **全部字段都是权威状态、入状态哈希**（override 标志/载量/目标矿格/
/// 目标精炼厂/工作阶段）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MinerState {
    /// 干预边界（方案 A，`miner_override` 标志）：true = 显式 `Move`/`Stop`
    /// **暂时接管**中，[`crate::economy::mining::tick_miners`] 自动行为完全冻结。
    pub override_active: bool,
    /// 当前载量（矿量单位；卸货按 1 矿量 = 1 资金入账，`MONEY_SCALE` = 1 口径）。
    pub load: u32,
    /// 目标矿格（与 [`MapState::ore_amounts`] 同键；`None` = 无目标）。
    pub target_ore: Option<(i32, i32)>,
    /// 目标精炼厂（[`Self::phase`] = `TravelingToRefinery` 时有效；`None` =
    /// 无目标）。到达判定取该实体锚点格；实体消失/非精炼厂 = 目标失效。
    pub target_refinery: Option<EntityId>,
    /// 工作阶段。
    pub phase: MinerPhase,
    /// E3：行程自愈计数（`move_target` 被外因清空且未到达时 +1；
    /// 达到 3 次回 Idle 防抖；进入 Mining / 卸货时清零）。权威字段、入哈希。
    pub stuck_ticks: u8,
}

/// 单位当前指令的摘要（权威字段、入哈希）。只记"做什么"，不记"同批还有谁"。
/// E1：避免 `Entity.order` 克隆并保存完整选择集（Bot 可放大分配/哈希开销）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OrderSummary {
    Move { to: GridPos },
    Attack { target: EntityId },
    Stop,
    Mine { target: Option<GridPos> },
}

impl OrderSummary {
    /// 只对单位类指令返回 Some；其余指令不会写进 order。
    pub fn from_command(k: &CommandKind) -> Option<Self> {
        match k {
            CommandKind::Move { to, .. } => Some(Self::Move { to: *to }),
            CommandKind::Attack { target, .. } => Some(Self::Attack { target: *target }),
            CommandKind::Stop { .. } => Some(Self::Stop),
            CommandKind::Mine { target, .. } => Some(Self::Mine { target: *target }),
            _ => None,
        }
    }
}

/// 世界实体。字段随任务增长；每加字段必须同步哈希覆盖测试。
#[derive(Clone, PartialEq, Debug)]
pub struct Entity {
    pub id: EntityId,
    pub owner: PlayerId,
    pub kind: u32,
    pub pos_x: Fixed,
    pub pos_y: Fixed,
    pub hp: i64,
    pub move_int: MoveIntegrator,
    /// 当前指令摘要（None = 无）。E1：只存 `OrderSummary`，不存完整选择集。
    pub order: Option<OrderSummary>,
    /// 移动目标格（Task 14；权威字段、入状态哈希）：`Move` 指令设之、
    /// `Stop` 清之（矿车自动行程由 [`crate::economy::mining::tick_miners`] 在
    /// `TravelingTo*` 阶段设之/到达清之）；`Attack` 先清、由
    /// [`crate::combat::tick_combat`] 逐 tick 按目标当前位置重设——接敌移动 Task 15；
    /// [`crate::move_::step_movement`] 沿 [`crate::move_::find_path`] 结果推进、
    /// 到达目标格锚点即清（「到达停」）。`order` 只记指令原文不动，
    /// 移动驱动以本字段为唯一权威。
    pub move_target: Option<GridPos>,
    /// 攻击目标（Task 15；权威字段、入状态哈希）：`Attack` 指令设之、
    /// `Stop`/`Move`/`Mine` 清之；目标死亡/丢失由 [`crate::combat::tick_combat`]
    /// 清之（连同追击 [`Self::move_target`]，防悬空引用——确定性红线）。
    /// 与 [`Self::move_target`] 并列：交战驱动（射程/冷却/开火/追击）以本字段
    /// 为唯一权威，[`Self::order`] 只记指令原文。
    pub attack_target: Option<EntityId>,
    /// 攻击冷却剩余 tick（Task 15；权威字段、入状态哈希）：开火置
    /// `武器 cooldown_ticks`，交战中（有 [`Self::attack_target`]）每 tick 递减 1、
    /// 归零方可再开火（脱离交战冻结）。
    pub attack_cooldown: u64,
    /// **维修中**（建筑；权威字段、入状态哈希）：`true` = 每 tick 修复少量 HP
    /// 并按修复量扣款（资金不足则暂停维修；满血自动结束）。
    pub repairing: bool,
    /// 攻击目标来自**守备自动索敌**（而非玩家 `Attack` 指令）。
    /// `true` → 只在本方射程内开火，**不追击、不离开原位**；目标走出射程即放弃。
    /// `Attack` 指令设 `false`（有序追击）；`Move`/`Stop`/目标死亡清目标时一并清零。
    pub auto_attack: bool,
    /// 部署链生命周期状态（见 [`DeployState`]；`None` = 非部署链「其它」类）。
    pub deploy: Option<DeployState>,
    /// 矿车自动采集状态（见 [`MinerState`]；`None` = 非矿车「其它」类）。
    pub miner: Option<MinerState>,
}

/// 生产队列条目（权威状态；[`WorldState::queues`] 元素，Task 12）。
///
/// 进度单位 = **‰资金**：`total = max(cost × 1000, 1)`（入队时按规则表造价定格），
/// 每 tick 队首 `progress += production_speed_permille`（低电调制，按席位取电力
/// 结算值），钳 `total`——全速 1 tick 推进 1 资金当量、`cost` tick 完成。
/// **全部字段都是权威状态、入状态哈希**（item/进度/总量）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct QueueEntry {
    /// 生产条目 id。
    pub item: ItemId,
    /// 已推进进度（‰资金；`0 ≤ progress ≤ total`）。
    pub progress: u64,
    /// 生产总量（‰资金；≥ 1）。
    pub total: u64,
    /// **已支付**资金（渐进扣款：RA2 口径，随进度条逐 tick 扣）。
    /// 取消/被毁时按此金额退款（已付多少退多少）。
    pub paid: i64,
}

/// 玩家权威状态（本任务最小字段，后续任务扩充）。
#[derive(Clone, PartialEq, Debug)]
pub struct PlayerState {
    /// 资金（整数，`MONEY_SCALE` = 1）。
    pub funds: i64,
}

/// 地图权威状态（可走层 + 矿脉储量；`w`/`h`/`cells` 三者自洽）。
#[derive(Clone, PartialEq, Debug)]
pub struct MapState {
    /// 可走层宽（格）。
    pub w: u32,
    /// 可走层高（格）。
    pub h: u32,
    /// 可走层（每格一字节；行主序，索引 = `y * w + x`；0 = 不可走、1 = 可走，
    /// 非 0 视同可走）。初值取静态 [`crate::map::MapData::walk`] 副本
    /// （[`crate::map::MapData::initial_state`]）；**空 `cells` = 无界全可走**
    /// （测试夹具口径）。寻路（[`crate::move_::find_path`]）只读本层。
    pub cells: Vec<u8>,
    /// 矿脉储量（**权威可变状态**，入哈希；稀疏：只存 > 0 的矿格）。
    ///
    /// 初值取静态 [`crate::map::MapData::ore`]（[`crate::map::MapData::initial_state`]，
    /// 0 = 无矿不入表）；采集逐 tick 递减、**采空即移除键**（「0 = 无矿」语义）、
    /// **不再生**（设计：矿脉储量数据驱动、默认不再生）。
    /// 键序 = `(x, y)` 字典序（`BTreeMap` 自然序，编码序稳定）。
    pub ore_amounts: BTreeMap<(i32, i32), u32>,
    /// E10（审查 O3）：`cells` 的 blake3 摘要缓存（非序列化派生缓存，入哈希用）。
    /// 构造时经 [`MapState::new`] 计算；若运行期改 `cells` 必须调用
    /// [`MapState::recompute_cells_digest`] 保持 `cells` 相同 ⇔ 摘要相同。
    pub cells_digest: [u8; 32],
}

impl MapState {
    /// 构造地图状态并计算 `cells` 摘要缓存（唯一正确构造入口）。
    pub fn new(
        w: u32,
        h: u32,
        cells: Vec<u8>,
        ore_amounts: BTreeMap<(i32, i32), u32>,
    ) -> Self {
        let cells_digest = Self::digest_cells(&cells);
        MapState { w, h, cells, ore_amounts, cells_digest }
    }

    /// 重算 `cells` 摘要（运行期改动 `cells` 后调用；构造后 `cells` 不应变）。
    pub fn recompute_cells_digest(&mut self) {
        self.cells_digest = Self::digest_cells(&self.cells);
    }

    fn digest_cells(cells: &[u8]) -> [u8; 32] {
        *blake3::hash(cells).as_bytes()
    }
}

/// 权威世界状态：状态哈希与回放确定性的比对对象。
#[derive(Clone, PartialEq, Debug)]
pub struct WorldState {
    /// 逻辑 tick 序号。
    pub tick: u64,
    /// 确定性 RNG 状态（含在哈希内）。
    pub rng: RngState,
    /// 玩家表（`BTreeMap` 自然键序，稳定）。
    pub players: BTreeMap<PlayerId, PlayerState>,
    /// 生产队列（Task 12 修正：**按「席位 × 类别」键控**，RA2 口径建筑/步兵/
    /// 载具各一条侧栏队列，独立推进）：键 = `(PlayerId, ItemCategory)`，
    /// 值 = 该类别 FIFO（v1 保留逐类别 `VecDeque`，引擎逐 tick 只推进**队首**
    /// 一条）。**不变量：键存在 ⟺ 队列非空**（完成/取消清空即移除键）。
    /// 语义契约见 [`crate::economy::production`]；键、条目与 FIFO 序都是
    /// 权威状态、入状态哈希。
    pub queues: BTreeMap<(PlayerId, ItemCategory), VecDeque<QueueEntry>>,
    /// 实体表（`BTreeMap` 按 `EntityId` 排序，稳定）。
    pub entities: BTreeMap<EntityId, Entity>,
    pub map: MapState,
    /// 完成但未放置的建筑（Task 12；`(席位, 条目)`，**完成序即写入序**）：
    /// 「队列产出 → 完成未放置 → 放置即完成」的中间账（[`crate::economy::production`]）。
    /// **不是建造手段**（无 [`DeployState`] 语义、不入实体表），不否决 rout
    /// （Task 16 判定口径）；权威状态，入哈希。
    pub pending_placement: Vec<(PlayerId, ItemId)>,
    /// **主生产建筑**：键 = `(席位, 类别)`，值 = 该类别出兵/出训练单位的建筑。
    /// 未设置/已失效时回退到 `EntityId` 最小的一栋（旧口径）。权威状态，入哈希。
    pub primary_producer: BTreeMap<(PlayerId, ItemCategory), EntityId>,
    /// 实体 id 分配水位（只前进；出兵/放置创建实体用，防 id 复用 ABA）。
    /// 权威状态，入哈希。
    pub next_entity_id: EntityId,
}
