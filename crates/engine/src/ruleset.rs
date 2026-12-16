//! 规则数据表：`ItemId → 条目定义` + 数值换算常量，TOML 加载与 `ruleset_hash`。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **权威数值禁浮点**：条目字段一律整数（`i64`/`u32`/`bool`）；容器用
//!   [`BTreeMap`]（`ItemId` 升序即编码序，无哈希表迭代）。
//! - **`ruleset_hash` 覆盖全部条目字段 + 数值换算常量 + 惩罚档位/下限 + 开局资金**（[`Ruleset::coord_scale`] /
//!   [`Ruleset::hp_scale`] / [`Ruleset::money_scale`] / [`Ruleset::tick_hz`] /
//!   [`Ruleset::low_power_floor_permille`] / [`Ruleset::starting_funds`] /
//!   [`ItemDef::build_time`]）：换算常量与影响胜负的惩罚数值变更
//!   即规则破坏性变更，哈希必须变——握手/日志头靠它防「Bot 按旧规则写、引擎按
//!   新规则跑」（Task 6 移交点验，测试 `test_ruleset_hash_includes_scale_constants`、
//!   `test_low_power_floor_ruleset_data_and_hash` 钉死）。
//! - **`power` 符号约定**：正 = 供电、负 = 耗电。
//! - **条目类别显式数据驱动**（[`ItemCategory`]）：`category` 是完成语义判别与
//!   队列归属的**唯一**口径（Building → 完成未放置、其余 → 出兵建实体），
//!   `produces` 标记生产建筑「我产哪类」（被毁按类别取消队列并退款）——
//!   **废弃 footprint > 1×1 启发式**；两字段均入 [`Ruleset::hash`]。
//! - **[`BuildMethod`]（建造手段枚举）是同源锚点**：地图初始实体校验
//!   （[`crate::map::validate_map`]）与击溃判定（Task 16）共用同一判定——
//!   凡 `build_method().is_some()` 即建造手段类（[`BuildMethod::DeployableFactory`]
//!   与 [`BuildMethod::Conyard`] 同计），每席位初始 ≤ 1。
//! - TOML 加载**拒绝未知字段/缺字段**（防拼写静默失效）；`name` 仅供人读，
//!   不进哈希。

use std::collections::BTreeMap;
use std::fmt;

use protocol::ItemId;

/// 占地（宽, 高），单位：格。≥ 1×1。
pub type Footprint = (u32, u32);

/// 武器条目（第一版最小集：伤害/射程/冷却，全整数；Task 15 消费）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeaponDef {
    /// 每次命中伤害（HP 原始单位，`HP_SCALE` 换算见 [`Ruleset::hp_scale`]）。
    /// `from_toml` 校验 **非负**。
    pub damage: i64,
    /// 射程（格，整数；v1 口径 = 双方 [`crate::move_::cell_at`] 格的切比雪夫距离）。
    /// `from_toml` 校验 **非负**。
    pub range: i64,
    /// 攻击冷却（tick）：开火后 `cooldown_ticks` tick 方可再开火（0 = 每 tick）。
    /// `u64` 类型保证非负。
    pub cooldown_ticks: u64,
}

/// 建造手段类别（击溃判定 Task 16 复用锚点）：能产出/即为建造厂的条目。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BuildMethod {
    /// 机动基地车类：`can_deploy && produces_conyard`，部署得建造厂。
    DeployableFactory,
    /// 建造厂本体：`is_conyard`。
    Conyard,
}

/// 生产类别（RA2 口径：建筑/步兵/载具各一条侧栏队列；队列键 = 席位 × 类别，
/// [`crate::state::WorldState::queues`]）。
///
/// - [`ItemDef::category`] = 条目**自身归属类别**（完成语义判别：Building →
///   完成未放置，其余 → 出兵创建实体；**废弃 footprint > 1×1 启发式**）；
/// - [`ItemDef::produces`] = 生产建筑「我产哪类」（建造厂→Building、
///   兵营→Infantry、车厂→Vehicle）：被毁时按该类别取消队列并退款
///   （[`crate::economy::production::on_building_destroyed`]）。
///
/// 显式数据驱动判别（规则破坏性变更）；两字段均参与 [`Ruleset::hash`]。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemCategory {
    /// 建筑（产出走「完成未放置 → 放置即完成」）。
    Building,
    /// 防御建筑（独立「防御」队列：与核心建筑队列互不阻塞）。
    Defense,
    /// 步兵。
    Infantry,
    /// 载具。
    Vehicle,
}

impl ItemCategory {
    /// 建筑类条目（核心建筑或防御建筑）：完成走「完成未放置」、可维修/出售、
    /// 占地图建筑格、计入建筑单槽与建造范围锚点。
    pub fn is_structure(self) -> bool {
        matches!(self, ItemCategory::Building | ItemCategory::Defense)
    }
}

/// 采矿能力条目（`MineOre`，Task 10）：容量 + 每 tick 采集量，全整数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MineOreDef {
    /// 载量上限（矿量单位；满载返精炼，卸货按 1 矿量 = 1 资金入账）。
    pub capacity: u32,
    /// 每 tick 采集量（矿量单位）。
    pub amount_per_tick: u32,
}

/// 单条目定义（第一版字段集；新增字段必须同步 [`Ruleset::hash`] 编码）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemDef {
    /// 占地（宽, 高）。
    pub footprint: Footprint,
    /// 满血血量（原始单位整数）。
    pub hp: i64,
    /// 造价（资金原始单位）。
    pub cost: i64,
    /// 电力（正 = 供电、负 = 耗电）。
    pub power: i64,
    /// 可执行部署指令。
    pub can_deploy: bool,
    /// 部署后得到建造厂（与 [`Self::can_deploy`] 同真 = `CanDeploy → 建造厂` 类）。
    pub produces_conyard: bool,
    /// 本体即建造厂。
    pub is_conyard: bool,
    /// 条目自身归属类别（完成语义判别与队列归属；显式数据驱动，
    /// **废弃 footprint > 1×1 启发式**）。
    pub category: ItemCategory,
    /// 生产建筑标记「我产哪类」（建造厂→Building、兵营→Infantry、车厂→Vehicle）；
    /// 非生产建筑/单位为 `None`。被毁时按该类别取消队列并退款
    /// （[`crate::economy::production::on_building_destroyed`]）；生产前置
    /// （[`crate::economy::production::apply_enqueue`]）也按它找「对应类别生产建筑」。
    pub produces: Option<ItemCategory>,
    /// 施工完成所需 tick（**部署链**消费：建造厂（在建）每 tick 进度 +1，
    /// `progress ≥ build_time` 即「施工进度完成」→ 建造厂（完成），
    /// 见 [`crate::deploy::tick_construction`]）。`from_toml` 校验 **≥ 1**
    /// （违例拒载）；非部署链条目该值不参与模拟（仍入 [`Ruleset::hash`]）。
    pub build_time: u64,
    /// 移动速度（Q10 定点「格/tick」：1024 = 1 格/tick；Task 14）。
    /// `from_toml` 校验 **0 ≤ speed ≤ 1048576**（0 = 不可动/建筑，上限防定点
    /// 溢出）；[`crate::move_::step_movement`] 消费。影响胜负的数值 → 参与
    /// [`Ruleset::hash`]。
    pub speed: i64,
    /// 武器（无则 None）：`damage`/`range`/`cooldown_ticks` 全整数，
    /// `from_toml` 校验 **damage/range 非负**（`cooldown_ticks` 为 `u64`、
    /// 类型保证非负）。[`crate::combat`] 消费（Task 15）。
    pub weapon: Option<WeaponDef>,
    /// 护甲（承受伤害千分比；Task 15）：伤害结算
    /// `damage × armor_permille / 1000`（trunc 向零，[`crate::combat::damage_after_armor`]）
    /// ——750 = 承受 75%（减伤 25%）、1000 = 无减伤、0 = 全额格杀。
    /// TOML 缺省 [`DEFAULT_ARMOR_PERMILLE`]；`from_toml` 校验 **非负**。
    /// 影响胜负的数值 → 参与 [`Ruleset::hash`]。
    pub armor_permille: i64,
    /// 精炼/回收建筑：矿车卸货点（`MineOre` 自动循环的返程目标）。
    pub is_refinery: bool,
    /// 采矿能力（`MineOre`，无则 None）：驱动矿车自动采集（[`crate::economy::mining`]）。
    pub mine_ore: Option<MineOreDef>,
    /// 前置建筑（ItemId，无则 None）：入队前该席位必须已有**已完成的**前置建筑实体。
    /// 例：机枪碉堡/反坦克炮塔 `requires = 6`（兵营）。计入 `ruleset_hash`。
    pub requires: Option<ItemId>,
}

impl ItemDef {
    /// 防御建筑：类别为 [`ItemCategory::Defense`]（自动索敌原地开火）。
    /// UI 侧栏分类与 AI 防御逻辑共用此口径。
    pub fn is_defense(&self) -> bool {
        self.category == ItemCategory::Defense
    }

    /// 建筑类（核心建筑或防御建筑）：见 [`ItemCategory::is_structure`]。
    pub fn is_structure(&self) -> bool {
        self.category.is_structure()
    }

    /// 反坦克炮塔：防御建筑中慢速高伤者（冷却 > 20 tick）；
    /// 其余防御建筑（冷却 ≤ 20 tick）为机枪碉堡。
    pub fn is_anti_tank_turret(&self) -> bool {
        self.is_defense()
            && self
                .weapon
                .as_ref()
                .map(|w| w.cooldown_ticks > 20)
                .unwrap_or(false)
    }

    /// 建造手段类别（[`BuildMethod`]）；非建造手段返回 `None`。
    pub fn build_method(&self) -> Option<BuildMethod> {
        if self.is_conyard {
            Some(BuildMethod::Conyard)
        } else if self.can_deploy && self.produces_conyard {
            Some(BuildMethod::DeployableFactory)
        } else {
            None
        }
    }
}

/// 默认逻辑 tick 速率（与 [`crate::engine::EngineConfig::default`] 同口径）。
pub const DEFAULT_TICK_HZ: u32 = 20;

/// 默认开局资金（`MONEY_SCALE` = 1 口径，RA2 标准开局；数据表 `starting_funds`
/// 可覆盖）。设计「每方开局拥有基地车（及**数据表规定的**起始单位/资金）」——
/// 影响胜负的数值 → 参与 [`Ruleset::hash`]。
pub const DEFAULT_STARTING_FUNDS: i64 = 10_000;

/// 默认护甲（承受伤害千分比 = 1000 = 无减伤）：TOML 缺省 `armor_permille` 取值。
pub const DEFAULT_ARMOR_PERMILLE: i64 = 1000;

/// 默认建造半径（格）：`first.toml` 的 `build_radius` 必填。
pub const DEFAULT_BUILD_RADIUS: i64 = 8;
/// 默认同类别队列上限：`first.toml` 的 `max_queue_per_category` 必填。
pub const DEFAULT_MAX_QUEUE_PER_CATEGORY: usize = 100;
/// 默认全局生产速率（‰）：`first.toml` 的 `production_rate_permille` 必填。
pub const DEFAULT_PRODUCTION_RATE_PERMILLE: u64 = 4000;

/// 规则集：条目表 + 数值换算常量。权威数值口径经 [`Ruleset::hash`] 对外承诺。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ruleset {
    /// 条目表（`ItemId` 升序即编码序）。
    pub items: BTreeMap<ItemId, ItemDef>,
    /// 坐标换算（每格定点单位数；默认 [`protocol::COORD_SCALE`]）。
    pub coord_scale: i64,
    /// 血量换算（默认 [`protocol::HP_SCALE`]）。
    pub hp_scale: i64,
    /// 资金换算（默认 [`protocol::MONEY_SCALE`]）。
    pub money_scale: i64,
    /// 逻辑 tick 速率（默认 [`DEFAULT_TICK_HZ`]）。
    pub tick_hz: u32,
    /// 低电惩罚**非零下限**（‰，默认 [`crate::economy::power::PRODUCTION_SPEED_FLOOR_PERMILLE`]
    /// = 250 = 1/4，设计写死）：断电方生产速度地板，**含建筑生产**。影响胜负的
    /// 数值 → 参与 [`Ruleset::hash`]（设计「惩罚档位与下限值参与规则集哈希」）。
    pub low_power_floor_permille: i64,
    /// 开局资金（每席位，数据表规定；默认 [`DEFAULT_STARTING_FUNDS`]）：
    /// 地图初始实体建立席位时入账 [`crate::state::PlayerState::funds`]。
    /// 影响胜负的数值 → 参与 [`Ruleset::hash`]。
    pub starting_funds: i64,
    /// 建造半径（格，边到边 Chebyshev，默认 [`DEFAULT_BUILD_RADIUS`] = 8）。
    pub build_radius: i64,
    /// 同类别单位队列上限（默认 [`DEFAULT_MAX_QUEUE_PER_CATEGORY`] = 100）。
    pub max_queue_per_category: usize,
    /// 基准生产速度（‰，默认 [`DEFAULT_PRODUCTION_RATE_PERMILLE`] = 4000）。
    pub production_rate_permille: u64,
}

impl Default for Ruleset {
    fn default() -> Self {
        Ruleset {
            items: BTreeMap::new(),
            coord_scale: protocol::COORD_SCALE,
            hp_scale: protocol::HP_SCALE,
            money_scale: protocol::MONEY_SCALE,
            tick_hz: DEFAULT_TICK_HZ,
            low_power_floor_permille: crate::economy::power::PRODUCTION_SPEED_FLOOR_PERMILLE,
            starting_funds: DEFAULT_STARTING_FUNDS,
            build_radius: DEFAULT_BUILD_RADIUS,
            max_queue_per_category: DEFAULT_MAX_QUEUE_PER_CATEGORY,
            production_rate_permille: DEFAULT_PRODUCTION_RATE_PERMILLE,
        }
    }
}

/// 规则表加载/校验失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesetError {
    /// TOML 解析失败或类型不符。
    Parse(String),
    /// 条目 ID 重复。
    DuplicateItem { item: ItemId },
    /// 条目定义非法（footprint < 1×1、hp ≤ 0、cost < 0 等）。
    InvalidDef { item: ItemId, reason: &'static str },
}

impl fmt::Display for RulesetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RulesetError::Parse(e) => write!(f, "规则表解析失败: {e}"),
            RulesetError::DuplicateItem { item } => write!(f, "条目 ID 重复: {item}"),
            RulesetError::InvalidDef { item, reason } => write!(f, "条目 {item} 定义非法: {reason}"),
        }
    }
}

impl std::error::Error for RulesetError {}

// ---- TOML 文件 schema（私有；拒绝未知字段/缺字段，防拼写静默失效）----

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesetFile {
    #[serde(default)]
    items: Vec<ItemFile>,
    /// 低电惩罚下限（‰）：缺省 = 设计写死默认
    ///（[`crate::economy::power::PRODUCTION_SPEED_FLOOR_PERMILLE`]）；
    /// 拼错/未知顶层字段仍由 `deny_unknown_fields` 拒载。
    #[serde(default = "default_low_power_floor_permille")]
    low_power_floor_permille: i64,
    /// 开局资金（每席位）：缺省 = [`DEFAULT_STARTING_FUNDS`]。
    #[serde(default = "default_starting_funds")]
    starting_funds: i64,
    /// R1：必填全局规则字段（缺字段拒载，防旧规则表静默失配）。
    build_radius: i64,
    max_queue_per_category: i64,
    production_rate_permille: i64,
}

/// TOML 缺省低电惩罚下限 = 设计写死 250（1/4）。
fn default_low_power_floor_permille() -> i64 {
    crate::economy::power::PRODUCTION_SPEED_FLOOR_PERMILLE
}

/// TOML 缺省开局资金 = [`DEFAULT_STARTING_FUNDS`]。
fn default_starting_funds() -> i64 {
    DEFAULT_STARTING_FUNDS
}

/// TOML 缺省护甲 = [`DEFAULT_ARMOR_PERMILLE`]（无减伤）。
fn default_armor_permille() -> i64 {
    DEFAULT_ARMOR_PERMILLE
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemFile {
    id: ItemId,
    /// 仅供人读与字段校验（缺字段/拼错即拒载），不进哈希、不消费。
    #[allow(dead_code)]
    name: String,
    footprint: (u32, u32),
    hp: i64,
    cost: i64,
    power: i64,
    #[serde(default)]
    can_deploy: bool,
    #[serde(default)]
    produces_conyard: bool,
    #[serde(default)]
    is_conyard: bool,
    /// 条目类别（必填：判别口径显式化，缺字段/拼错即拒载）。
    category: ItemCategory,
    /// 生产建筑「我产哪类」（缺省 = `None` = 非生产）。
    #[serde(default)]
    produces: Option<ItemCategory>,
    /// 施工完成所需 tick（必填，校验 ≥ 1；见 [`ItemDef::build_time`]）。
    build_time: u64,
    /// 移动速度（必填，Q10 定点「格/tick」；校验 0..=1048576，见 [`ItemDef::speed`]）。
    speed: i64,
    #[serde(default)]
    weapon: Option<WeaponFile>,
    /// 护甲（承受伤害千分比；缺省 = [`DEFAULT_ARMOR_PERMILLE`] = 无减伤）。
    #[serde(default = "default_armor_permille")]
    armor_permille: i64,
    #[serde(default)]
    is_refinery: bool,
    #[serde(default)]
    mine_ore: Option<MineOreFile>,
    /// 前置建筑条目 id（缺省 None = 无前置）；加载期校验目标存在且非自身。
    #[serde(default)]
    requires: Option<ItemId>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WeaponFile {
    damage: i64,
    range: i64,
    cooldown_ticks: u64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MineOreFile {
    capacity: u32,
    amount_per_tick: u32,
}

impl Ruleset {
    /// 从 TOML 文本加载条目表（换算常量取协议常量口径）。
    pub fn from_toml(text: &str) -> Result<Ruleset, RulesetError> {
        let file: RulesetFile =
            toml::from_str(text).map_err(|e| RulesetError::Parse(e.to_string()))?;
        let mut rules = Ruleset::default();
        rules.low_power_floor_permille = file.low_power_floor_permille;
        // 低电惩罚下限取值契约（1..=1000‰）：防 floor ≤ 0 击穿「非零下限」硬约束。
        if !(1..=1000).contains(&file.low_power_floor_permille) {
            return Err(RulesetError::Parse(format!(
                "low_power_floor_permille 取值 {} 越契约（1..=1000）",
                file.low_power_floor_permille
            )));
        }
        // 开局资金取值契约（≥ 0）：负开局资金 = 起点倒欠，直接拒载。
        if file.starting_funds < 0 {
            return Err(RulesetError::Parse(format!(
                "starting_funds 取值 {} 越契约（不得为负）",
                file.starting_funds
            )));
        }
        rules.starting_funds = file.starting_funds;
        if file.build_radius < 0 {
            return Err(RulesetError::Parse(format!(
                "build_radius 取值 {} 越契约（不得为负）",
                file.build_radius
            )));
        }
        if file.max_queue_per_category < 1 {
            return Err(RulesetError::Parse(format!(
                "max_queue_per_category 取值 {} 越契约（必须 ≥ 1）",
                file.max_queue_per_category
            )));
        }
        if file.production_rate_permille < 1 {
            return Err(RulesetError::Parse(format!(
                "production_rate_permille 取值 {} 越契约（必须 ≥ 1）",
                file.production_rate_permille
            )));
        }
        rules.build_radius = file.build_radius;
        rules.max_queue_per_category = file.max_queue_per_category as usize;
        rules.production_rate_permille = file.production_rate_permille as u64;
        for it in file.items {
            let item = it.id;
            if rules.items.contains_key(&item) {
                return Err(RulesetError::DuplicateItem { item });
            }
            if it.footprint.0 == 0 || it.footprint.1 == 0 {
                return Err(RulesetError::InvalidDef { item, reason: "footprint 必须 ≥ 1×1" });
            }
            if it.hp <= 0 {
                return Err(RulesetError::InvalidDef { item, reason: "hp 必须 > 0" });
            }
            if it.cost < 0 {
                return Err(RulesetError::InvalidDef { item, reason: "cost 不得为负" });
            }
            // 施工时长取值契约（≥ 1）：0 tick 完成 = 部署即建成，拒载。
            if it.build_time == 0 {
                return Err(RulesetError::InvalidDef { item, reason: "build_time 必须 ≥ 1" });
            }
            // 移动速度取值契约（0..=1048576，Q10 定点格/tick）：0 = 不可动（建筑）；
            // 上限 = 1024 格/tick，防积分器定点溢出。
            if it.speed < 0 {
                return Err(RulesetError::InvalidDef { item, reason: "speed 不得为负" });
            }
            if it.speed > 1_048_576 {
                return Err(RulesetError::InvalidDef { item, reason: "speed 必须 ≤ 1048576（1024 格/tick）" });
            }
            if let Some(m) = &it.mine_ore {
                if m.capacity == 0 {
                    return Err(RulesetError::InvalidDef { item, reason: "mine_ore.capacity 必须 > 0" });
                }
                if m.amount_per_tick == 0 {
                    return Err(RulesetError::InvalidDef { item, reason: "mine_ore.amount_per_tick 必须 > 0" });
                }
            }
            // 战斗字段取值契约（Task 8 审查 Minor 顺带补上；Task 15）：damage/range
            // 不得为负（cooldown_ticks 为 u64、类型保证非负，TOML 负值解析即拒）；
            // 护甲不得为负（承受伤害千分比，0 = 全额格杀合法）。
            if let Some(w) = &it.weapon {
                if w.damage < 0 {
                    return Err(RulesetError::InvalidDef { item, reason: "weapon.damage 不得为负" });
                }
                if w.range < 0 {
                    return Err(RulesetError::InvalidDef { item, reason: "weapon.range 不得为负" });
                }
            }
            if it.armor_permille < 0 {
                return Err(RulesetError::InvalidDef { item, reason: "armor_permille 不得为负" });
            }
            rules.items.insert(
                item,
                ItemDef {
                    footprint: it.footprint,
                    hp: it.hp,
                    cost: it.cost,
                    power: it.power,
                    can_deploy: it.can_deploy,
                    produces_conyard: it.produces_conyard,
                    is_conyard: it.is_conyard,
                    category: it.category,
                    produces: it.produces,
                    build_time: it.build_time,
                    speed: it.speed,
                    weapon: it.weapon.map(|w| WeaponDef {
                        damage: w.damage,
                        range: w.range,
                        cooldown_ticks: w.cooldown_ticks,
                    }),
                    armor_permille: it.armor_permille,
                    is_refinery: it.is_refinery,
                    mine_ore: it.mine_ore.map(|m| MineOreDef {
                        capacity: m.capacity,
                        amount_per_tick: m.amount_per_tick,
                    }),
                    requires: it.requires,
                },
            );
        }
        for (item, def) in &rules.items {
            if let Some(req) = def.requires {
                if req == *item || !rules.items.contains_key(&req) {
                    return Err(RulesetError::InvalidDef {
                        item: *item,
                        reason: "requires 必须指向规则表中另一存在的条目",
                    });
                }
            }
        }
        Ok(rules)
    }

    /// `ruleset_hash`（blake3 小写十六进制）：覆盖**全部条目字段 + 数值换算常量
    /// + 惩罚档位/下限 + 开局资金**（[`Self::low_power_floor_permille`] /
    /// [`Self::starting_funds`]，设计「影响胜负的数值参与规则集哈希」）。
    ///
    /// 编码与 [`crate::hash::hash_state`] 同纪律（定长大端 + 个数前缀，键序 =
    /// `BTreeMap` 自然序）；改编码结构必须同步改域分隔前缀 `RULESET_DOMAIN`。
    pub fn hash(&self) -> String {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(RULESET_DOMAIN);
        put_i64(&mut out, self.coord_scale);
        put_i64(&mut out, self.hp_scale);
        put_i64(&mut out, self.money_scale);
        put_u32(&mut out, self.tick_hz);
        put_i64(&mut out, self.low_power_floor_permille);
        put_i64(&mut out, self.starting_funds);
        put_i64(&mut out, self.build_radius);
        put_u64(&mut out, self.max_queue_per_category as u64);
        put_u64(&mut out, self.production_rate_permille);
        put_u64(&mut out, self.items.len() as u64);
        for (id, def) in &self.items {
            put_u32(&mut out, *id);
            put_u32(&mut out, def.footprint.0);
            put_u32(&mut out, def.footprint.1);
            put_i64(&mut out, def.hp);
            put_i64(&mut out, def.cost);
            put_i64(&mut out, def.power);
            put_bool(&mut out, def.can_deploy);
            put_bool(&mut out, def.produces_conyard);
            put_bool(&mut out, def.is_conyard);
            put_u8(&mut out, category_tag(def.category));
            match def.produces {
                None => put_bool(&mut out, false),
                Some(c) => {
                    put_bool(&mut out, true);
                    put_u8(&mut out, category_tag(c));
                }
            }
            put_u64(&mut out, def.build_time);
            put_i64(&mut out, def.speed);
            match &def.weapon {
                None => put_bool(&mut out, false),
                Some(w) => {
                    put_bool(&mut out, true);
                    put_i64(&mut out, w.damage);
                    put_i64(&mut out, w.range);
                    put_u64(&mut out, w.cooldown_ticks);
                }
            }
            put_i64(&mut out, def.armor_permille);
            put_bool(&mut out, def.is_refinery);
            match &def.mine_ore {
                None => put_bool(&mut out, false),
                Some(m) => {
                    put_bool(&mut out, true);
                    put_u32(&mut out, m.capacity);
                    put_u32(&mut out, m.amount_per_tick);
                }
            }
            match def.requires {
                None => put_bool(&mut out, false),
                Some(id) => {
                    put_bool(&mut out, true);
                    put_u32(&mut out, id);
                }
            }
        }
        blake3::hash(&out).to_hex().to_string()
    }
}

/// 域分隔前缀：标识 `ruleset_hash` 编码结构与版本（条目增 `is_refinery`/`mine_ore`
/// 载荷 → v2；顶层增 `low_power_floor_permille` 低电惩罚下限 → v3；条目增
/// `category`/`produces` 显式类别 → v4；顶层增 `starting_funds` 开局资金 → v5；
/// 条目增 `build_time` 施工时长 → v6；条目增 `speed` 移动速度 → v7；条目增
/// `armor_permille` 护甲减伤（战斗，Task 15）→ v8；顶层增 `build_radius` /
/// `max_queue_per_category` / `production_rate_permille`（P6 R1）→ v9；
/// 条目增 `requires` 前置建筑（防御建筑需兵营）→ v10；
/// 条目类别新增 `Defense` 独立防御队列 → v11）。
const RULESET_DOMAIN: &[u8] = b"ra2-ruleset-v11";

// ---- 规范化编码：定长大端（与 `hash.rs` 同纪律）----

fn put_bool(out: &mut Vec<u8>, v: bool) {
    out.push(u8::from(v));
}

fn put_u8(out: &mut Vec<u8>, v: u8) {
    out.push(v);
}

/// 类别编码标签（Building = 0 / Infantry = 1 / Vehicle = 2 / Defense = 3）。
fn category_tag(c: ItemCategory) -> u8 {
    match c {
        ItemCategory::Building => 0,
        ItemCategory::Infantry => 1,
        ItemCategory::Vehicle => 2,
        ItemCategory::Defense => 3,
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_i64(out: &mut Vec<u8>, v: i64) {
    out.extend_from_slice(&v.to_be_bytes());
}
