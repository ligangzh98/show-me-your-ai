//! 核心消息与世界量类型。
//!
//! 名字与字段为协议契约（后续任务全部依赖），勿改。
//! 所有 `i64` / `u64` / `Option<u64>` / `Vec<u64>` 字段走 [`crate::serde_int::strict_int`]
//! 严格整数通道（`Vec` 元素逐个过通道，见 `strict_int::vec_u64`）。

use serde::{Deserialize, Serialize};

pub type PlayerId = u8;

/// 单局最多参赛席位数（1 真人 + 4 AI）。席位号连续 `0..MAX_SEATS-1`。
pub const MAX_SEATS: u8 = 5;
pub type EntityId = u64;
pub type ItemId = u32;

/// 定点数（底层 `i64`）。换算比例见 [`COORD_SCALE`] / [`HP_SCALE`] / [`MONEY_SCALE`]。
/// 算术 impl 见 `fixed.rs`（后续任务），本任务只定结构与常量。
#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Debug, Clone, Copy)]
pub struct Fixed(#[serde(with = "crate::serde_int::strict_int")] pub i64);

/// 坐标定点换算：每格的定点单位数。
pub const COORD_SCALE: i64 = 1024;
/// 生命值定点换算。
pub const HP_SCALE: i64 = 256;
/// 资金定点换算。
pub const MONEY_SCALE: i64 = 1;

/// 逻辑格坐标。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone, Copy)]
pub struct GridPos {
    pub x: i32,
    pub y: i32,
}

/// 席位角色：参赛或旁观。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub enum Role {
    Player,
    Spectator,
}

/// 指令种类。
///
/// # 实体寻址定案（Task 13 协议变更）
///
/// 单位类指令携带**选择集** [`CommandKind::Move::units`]（`Vec<EntityId>`），
/// 席位级指令（`Build`/`Train`/`Place`/`SetRally`/`Resign`）不变；
/// 部署链为单实体指令（`Deploy`/`CancelDeploy` 携带 `unit`）。
/// `units` 元素走 [`crate::serde_int::strict_int::vec_u64`] 严格整数通道
/// （±2^53、拒浮点），**缺键 = 空选择集 = 无操作**（`#[serde(default)]`，
/// 跨语言对手写 JSON 友好）。引擎应用阶段只对**归属 `player` 席位**的实体生效
/// （越权/不存在的 id 静默跳过，绝不冒充他人单位）。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub enum CommandKind {
    Move {
        #[serde(default, with = "crate::serde_int::strict_int::vec_u64")]
        units: Vec<EntityId>,
        to: GridPos,
    },
    Attack {
        #[serde(default, with = "crate::serde_int::strict_int::vec_u64")]
        units: Vec<EntityId>,
        #[serde(with = "crate::serde_int::strict_int")]
        target: EntityId,
    },
    Stop {
        #[serde(default, with = "crate::serde_int::strict_int::vec_u64")]
        units: Vec<EntityId>,
    },
    Deploy {
        #[serde(with = "crate::serde_int::strict_int")]
        unit: EntityId,
    },
    CancelDeploy {
        #[serde(with = "crate::serde_int::strict_int")]
        unit: EntityId,
    },
    Build { item: ItemId },
    Place { item: ItemId, at: GridPos },
    Train { item: ItemId },
    /// 取消该类别生产队列的**最后一条**（单位可多次点）；按剩余进度比例退款。
    /// 建筑类别 v1 只有一条（单槽），等价于取消在建建筑。
    CancelProduction { category: ProductionCategory },
    /// **调整宿主实时节拍倍速**（RA 的「游戏速度」）：`permille` = 相对 1× 的
    /// 千分比（1000 = 常规、2000 = 2×）。宿主 clamp 到 [250, 5000]（0.25×–5×）。
    /// 这不是世界状态：引擎收到后**无世界效果**（与 `SetRally` 同口径，只占用
    /// seq 与日志位），真正生效在宿主 pacing（`tcp_host`）。本地内嵌宿主同口径。
    SetSpeed {
        #[serde(with = "crate::serde_int::strict_int")]
        permille: u64,
    },
    /// **设为主生产建筑**：该席位后续该类别（步兵/载具）的新单位从这栋
    /// `produces` 建筑旁出兵，而不是永远从最早那栋。
    SetPrimaryProducer {
        #[serde(with = "crate::serde_int::strict_int")]
        building: EntityId,
    },
    /// **维修建筑**：`on = true` 开始/继续维修，`false` 取消。
    /// 每 tick 修复少量 HP 并按修复量扣款（资金不足则暂停）；满血自动结束。
    Repair {
        #[serde(with = "crate::serde_int::strict_int")]
        building: EntityId,
        on: bool,
    },
    /// **出售建筑**：立即移除并按「造价 × 当前血量比例 × 50%」退款。
    Sell {
        #[serde(with = "crate::serde_int::strict_int")]
        building: EntityId,
    },
    /// 出兵集结点（设计预留）。**协议 v1 未实现**：引擎收到后无世界效果
    /// （不视为违规），M4/debt——勿在 v1 期待其生效。
    SetRally { at: GridPos },
    Mine {
        #[serde(default, with = "crate::serde_int::strict_int::vec_u64")]
        units: Vec<EntityId>,
        // `target`：`Some(cell)` = 指定矿区（即使已在自动也重设目标）；
        // `None` = 恢复/继续自动寻矿（已自动时幂等不打断）。
        // 缺键与显式 null 均为 None（跨语言对手写 JSON 友好，与 serde 标准 Option 语义一致）。
        #[serde(default)]
        target: Option<GridPos>,
    },
    Resign,
}

/// 席位指令。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct PlayerCommand {
    pub player: PlayerId,
    #[serde(with = "crate::serde_int::strict_int")]
    pub seq: u64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub tick: u64,
    pub kind: CommandKind,
}

/// 握手消息：连接时先交换，元数据不符拒连。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct Handshake {
    pub engine_version: String,
    pub ruleset_hash: String,
    pub map_hash: String,
    pub coord_scale: u32,
    pub hp_scale: u32,
    pub money_scale: u32,
    pub tick_hz: u32,
    /// 席位 → 队伍映射（长度 = 席位数；规范化 `0..K-1`）。空 = 旧式「每席一队」。
    /// 宿主总是显式下发（M0 空图可为空）；不符即拒连。
    #[serde(default)]
    pub teams: Vec<PlayerId>,
    pub slot: PlayerId,
    pub role: Role,
}

/// **在建进度**（施工过渡态）：MCV 部署成建造厂期间 `progress < total`，
/// 建成即从实体观察里消失（实体本身进入完成态）。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone, Copy)]
pub struct ConstructionView {
    /// 已施工 tick（单调递增）。
    #[serde(with = "crate::serde_int::strict_int")]
    pub progress: u64,
    /// 施工总 tick（= 条目 `build_time`）。
    #[serde(with = "crate::serde_int::strict_int")]
    pub total: u64,
}

/// 单实体观察（过滤管线输出的空壳字段，后续任务扩充）。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct EntityView {
    #[serde(with = "crate::serde_int::strict_int")]
    pub id: EntityId,
    pub owner: PlayerId,
    pub kind: u32,
    #[serde(with = "crate::serde_int::strict_int")]
    pub pos_x: i64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub pos_y: i64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub hp: i64,
    /// 是否处于**维修中**（己方建筑；渲染层据此显示状态）。
    #[serde(default)]
    pub repairing: bool,
    /// 是否是本席位的**主生产建筑**（渲染层画「主厂」标记）。
    #[serde(default)]
    pub primary: bool,
    /// 在建进度：`Some` = **正在施工未被使用**（MCV → 建造厂过渡态）；
    /// `None` = 完成态 / 普通单位。客户端据此禁产并显示施工进度条
    /// （施工中的建造厂**不能**作为生产前置——引擎侧同口径拒绝）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constructing: Option<ConstructionView>,
    /// 炮塔朝向（[`facing8`] 口径：0=e, 1=se, …, 7=ne）。
    ///
    /// **只在有攻击目标时下发**（`None` = 没有瞄准谁，客户端沿用上一次朝向）。
    /// 渲染层用它单独转炮塔层：车体朝向仍由位置差推导（[`crate::facing8`]），
    /// 于是「车体赶路、炮塔索敌」这个 RA2 手感不需要引擎存状态——
    /// 炮塔角度是**观察期派生**、不入状态哈希（不破坏确定性契约）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turret: Option<u8>,
    /// 当前攻击目标（`None` = 未交战）。渲染层：炮塔朝向/开火特效目标。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attack_target: Option<EntityId>,
    /// 攻击冷却（tick；开火当 tick 重置为武器 `cooldown_ticks`，随后递减）。
    /// 客户端据此识别「本 tick 刚开火」并绘制枪口焰/曳光弹（观察期派生，不入哈希）。
    #[serde(default)]
    pub attack_cooldown: u64,
}

/// 位移向量 → 8 方向下标（0=+x 东、1=+x+y 东南、2=+y 南、…、7=+x-y 东北）。
///
/// 与精灵图集的列号**一一对应**（`assets/sprites/<item>/f*.png` 的第 d 列画的就是
/// 朝这个方向的车头），也与客户端 `Facings` 同口径 —— 三个地方必须用同一个函数，
/// 否则车体会横着走、炮塔会指错人。
///
/// 纯整数：把 `atan2` 的 8 个 45° 扇区换算成 `|短轴| / |长轴|` 与 22.5° 的比较
/// （`tan 22.5° = √2 - 1 ≈ 0.41421356`，取 `4142/10000`）。
pub fn facing8(dx: i64, dy: i64) -> u8 {
    if dx == 0 && dy == 0 {
        return 0;
    }
    let (ax, ay) = (dx.abs(), dy.abs());
    // near_x：与 x 轴夹角 < 22.5°；near_y：与 y 轴夹角 < 22.5°；两者都否 = 对角。
    // 阈值 tan 22.5° = √2 − 1 ≈ 0.41421，取 4142/10000（误差 < 1e-5）。
    let near_x = ay * 10_000 < ax * 4_142;
    let near_y = ax * 10_000 < ay * 4_142;
    let k: i64 = match (dx >= 0, dy >= 0) {
        (true, true) => {
            if near_x {
                0
            } else if near_y {
                2
            } else {
                1
            }
        }
        (false, true) => {
            if near_x {
                4
            } else if near_y {
                2
            } else {
                3
            }
        }
        (false, false) => {
            if near_x {
                4
            } else if near_y {
                6
            } else {
                5
            }
        }
        (true, false) => {
            if near_x {
                0
            } else if near_y {
                6
            } else {
                7
            }
        }
    };
    k as u8
}

/// 一格矿脉的剩余储量（**地形数据**，不是单位/经济聚合）。
///
/// 观察面（[`Observation::ore`]）按稀疏列表下发：只列 `amount > 0` 的格。
/// 客户端据此渲染矿脉与「采空枯竭」；Bot 可忽略。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone, Copy)]
pub struct OreCellView {
    pub x: u32,
    pub y: u32,
    #[serde(with = "crate::serde_int::strict_int")]
    pub amount: u64,
}

/// 经济摘要（**经济类字段只填己方**，见 [`Observation`] 字段级信息分级）。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct EconomySummary {
    #[serde(with = "crate::serde_int::strict_int")]
    pub funds: i64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub power_supply: i64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub power_demand: i64,
}

/// 生产类别（协议视图；与规则数据表条目 `category` 同口径）。
///
/// `building`/`defense` → 完成进「完成未放置」、`infantry`/`vehicle` → 完成出兵。
/// `defense` 为独立防御建筑队列（与核心建筑 `building` 互不阻塞）。
#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum ProductionCategory {
    Building,
    Infantry,
    Vehicle,
    Defense,
}

/// 己方生产队列条目（[`Observation::production`] 元素）。
///
/// 进度单位 = ‰资金（引擎口径）：`progress <= total`，
/// `total = max(cost × 1000, 1)`；全速 1000‰/tick、低电下限 250‰。
#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone)]
pub struct QueueItemView {
    pub item: ItemId,
    pub category: ProductionCategory,
    #[serde(with = "crate::serde_int::strict_int")]
    pub progress: u64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub total: u64,
}

/// 终局单席位结果（`win` / `lose` / `draw`）。
#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum VerdictView {
    Win,
    Lose,
    Draw,
}

/// 终局原因（`rout` / `timeout` / `resign` / `disconnect`）。
#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum ReasonView {
    Rout,
    Timeout,
    Resign,
    Disconnect,
}

/// 终局单席位结果视图（[`EndStateView::detail`] 值）。
#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone, Copy)]
pub struct PlayerResultView {
    pub verdict: VerdictView,
    pub reason: ReasonView,
}

/// 终局顶层摘要视图：`winner(slot)` 或 `draw`。
#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum OutcomeView {
    Winner(PlayerId),
    Draw,
}

/// 终局帧视图（[`Observation::end_state`]）：顶层摘要 + 每席位结果。
///
/// `detail` 是 `(席位, 该席位 result)` 的数组（**对局席位升序**；
/// 与 [`Observation::spectator_economy`] 同序风格，跨语言手写解码友好）。
#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone)]
pub struct EndStateView {
    pub outcome: OutcomeView,
    pub detail: Vec<(PlayerId, PlayerResultView)>,
}

/// 观察增量帧占位（**协议 schema 预留，M4 后置**）：v1 恒 `None`、不序列化。
/// 只定字段位，**不实现增量逻辑**（debt/M4）；扩展时保持向后兼容。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct ObservationDelta {
    /// 预留：增量基 tick（M4）。
    #[serde(default, with = "crate::serde_int::strict_int")]
    pub base_tick: u64,
}

/// 观察消息。
///
/// # 字段级信息分级（Task 18，公平性红线；Task 22 补生产面）
///
/// - [`Self::entities`]：**战况信息**——可见实体的 id/归属/条目/位置/血量
///   （[`EntityView`]）；敌方实体的这些字段可见（可被打的都看得见）。
/// - [`Self::economy`]：**经济信息**——只填**己方**（资金/电力/产量），
///   **永不**包含敌方资金/电力/产量（设计明文）。
/// - [`Self::production`] / [`Self::pending_placement`]：**己方生产面**——
///   只填**己方**生产队列（类别/FIFO 序/进度）与完成未放置建筑（完成序）；
///   参赛席位只看己方，**敌方生产队列/待放置永不外泄**；旁观无己方概念 →
///   恒空（全图战况与全场经济分别走 `entities` / `spectator_economy`）。
/// - [`Self::spectator_economy`]：**旁观特权**（角色权限，不是过滤开关的
///   副作用）——Spectator 上帝视角的全场经济（每席位一份，`PlayerId` 升序）；
///   参赛席位恒 `None`（`skip_serializing_if`：线上不出现该键）。
/// - [`Self::end_state`]：**终局帧**——仅对局终局时 `Some`（宿主随最后一条
///   观察下发；未终局恒 `None`、不序列化该键），客户端可显示胜负/平与
///   每席位 `reason`，不必只看到连接关闭。
/// - [`Self::delta`]：**协议 schema 预留（M4/debt）**——观察增量帧字段位，
///   v1 恒 `None`、不序列化；只占位，不实现增量逻辑。
/// - **绝无小地图/空间聚合数据**（设计明文）：本结构只有实体列表 + 经济摘要 +
///   己方生产面，无 occupancy/minimap/grid 等聚合面字段——Bot 想聚合只能自己算。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct Observation {
    #[serde(with = "crate::serde_int::strict_int")]
    pub tick: u64,
    pub you: PlayerId,
    pub entities: Vec<EntityView>,
    pub economy: EconomySummary,
    /// 己方生产队列（按类别升序、类别内 FIFO 序；参赛席位只看己方，
    /// 旁观恒空）。缺键 = 空（旧宿主兼容；新宿主总是序列化该键）。
    #[serde(default)]
    pub production: Vec<QueueItemView>,
    /// 己方完成未放置建筑（完成序，参赛席位只看己方，旁观恒空）。
    /// 缺键 = 空（旧宿主兼容；新宿主总是序列化该键）。
    #[serde(default)]
    pub pending_placement: Vec<ItemId>,
    /// **矿脉剩余储量（稀疏地形面）**：只列 `amount > 0` 的格，键序 `(x, y)` 升序。
    /// 与静态地图不同——矿车采集会逐 tick 递减、采空即从列表消失（客户端擦掉矿）。
    /// 这是**地形**数据（谁都能看见的矿），不是小地图/占领聚合面。
    /// PF5：每 20 tick 全量下发一次，其余 tick 为空列表（消费方沿用缓存）。
    #[serde(default)]
    pub ore: Vec<OreCellView>,
    /// 最近一次全量 `ore` 下发的 tick（PF5）。旧宿主缺键默认 0。
    #[serde(default, with = "crate::serde_int::strict_int")]
    pub ore_tick: u64,
    /// Spectator 全场经济（每席位一份 = `(席位, 该席位经济摘要)`，`PlayerId`
    /// 升序）；参赛席位恒 `None`。缺省 = `None`（跨语言对手写 JSON 友好；
    /// `None` 不序列化该键，旧线格式逐字节兼容）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectator_economy: Option<Vec<(PlayerId, EconomySummary)>>,
    /// 终局帧（仅终局时 `Some`；未终局不序列化该键，旧线格式兼容）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_state: Option<EndStateView>,
    /// **协议 schema 预留：观察增量**（M4 后置，v1 恒 `None`、不序列化该键）。
    /// 只占字段位，不实现增量逻辑（debt/M4）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<ObservationDelta>,
    /// 同队其他席位（升序，不含自己）；参赛 FFA/1v1 为空，旁观恒空。
    /// **宿主总是序列化该键**（空数组也发）。
    #[serde(default)]
    pub allies: Vec<PlayerId>,
    /// 尚未出局的席位（升序）。**宿主总是序列化该键**。
    #[serde(default)]
    pub alive_players: Vec<PlayerId>,
    /// 已出局席位及各自结果（按出局 tick、席位升序）。**宿主总是序列化该键**。
    #[serde(default)]
    pub eliminated: Vec<(PlayerId, PlayerResultView)>,
}

