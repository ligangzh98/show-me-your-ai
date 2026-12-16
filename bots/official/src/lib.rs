//! `official` —— 官方 AI（**弱水平：能采能造能推**）与进程外 Bot 入口。
//!
//! # 公平性红线（设计反目标「官方在引擎内开挂」）
//!
//! - **大脑 [`OfficialBot`] 零 `engine` 依赖**：只消费 [`protocol::Observation`]
//!   过滤观察、只产出 [`protocol::PlayerCommand`]——与第三方 Bot 同一公开面，
//!   绝无内部世界状态入口。
//! - **入口 `src/main.rs` 走 [`bot_sdk::connect`] 真实 TCP 公开协议**（NDJSON
//!   线格式 + 握手逐字段校验）；`engine` 只用于握手元数据（`ENGINE_VERSION` /
//!   `load_data` → `ruleset_hash` / `map_hash`，与 `bot_sdk` echo_bot 同口径），
//!   不触碰模拟内部。
//! - 同权限验证见 `tests/third_party_api.rs`
//!   （`test_third_party_bot_follows_public_observation_api`）。
//!
//! # AI 水平（决议 1：弱但完整）
//!
//! 简单状态机，无寻路脑、无微操：**部署基地车 → 按序建造
//! （电厂→精炼→兵营→战车工厂）→ 出矿车（自动采矿）→ 步兵/载具攒一队后
//! `Attack` 推向敌方**（敌方实体坐标来自观察）。生产语义遵守指令纪律：
//! `seq` 严格递增、选择集只放己方单位、发数一律协议整数。

use protocol::{
    CommandKind, EntityId, EntityView, GridPos, ItemId, Observation, PlayerCommand, PlayerId,
    ProductionCategory, COORD_SCALE,
};

mod rules;
pub use rules::{BotItem, BotRules};

/// 条目 id（`data/factions/first.toml` 第一阵营数据表；弱 AI 按表硬编码）。
pub mod items {
    use protocol::ItemId;

    pub const MCV: ItemId = 1;
    pub const CONYARD: ItemId = 2;
    pub const POWER_PLANT: ItemId = 3;
    pub const REFINERY: ItemId = 4;
    pub const MINER: ItemId = 5;
    pub const BARRACKS: ItemId = 6;
    pub const WAR_FACTORY: ItemId = 7;
    pub const INFANTRY: ItemId = 8;
    pub const VEHICLE: ItemId = 9;
    pub const BUNKER: ItemId = 10;
    pub const ANTI_TANK_TURRET: ItemId = 11;
}

use items::*;

/// 官方 AI 难度。默认 [`AiLevel::Weak`]；菜单 / `official --level` 可选。
///
/// 四档共享同一套「观察 → 指令」公开协议，只改**建造序 / 经济目标 / 推线阈值 /
/// 目标选择 / 出兵节奏**，不碰引擎、不额外读状态——公平性红线不破。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiLevel {
    /// 新手：不主动远征、常备陆军上限 3、更慢建造速度（仍正常造 2 台矿车与步兵/坦克交替）
    /// ——给不懂规则的真人留出摸索生存空间。
    Rookie,
    Weak,
    Medium,
    Master,
}

impl Default for AiLevel {
    fn default() -> Self {
        AiLevel::Weak
    }
}

impl AiLevel {
    /// 命令行 / 菜单 ID（`rookie` / `weak` / `medium` / `master`）。
    pub fn id(self) -> &'static str {
        match self {
            AiLevel::Rookie => "rookie",
            AiLevel::Weak => "weak",
            AiLevel::Medium => "medium",
            AiLevel::Master => "master",
        }
    }

    /// 解析命令行值。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "rookie" => Some(AiLevel::Rookie),
            "weak" => Some(AiLevel::Weak),
            "medium" => Some(AiLevel::Medium),
            "master" => Some(AiLevel::Master),
            _ => None,
        }
    }

    /// 建造序（条目, 造价, **累计需要多少栋**）。顺序串行：前一栋放置完成才发
    /// 下一个 `Build`（建筑队列单槽，串行发令不损失吞吐）。
    ///
    /// 弱/中/大师共享核心建造序：两座电厂（在车厂耗电落地前补第二座）、精炼、兵营、
    /// 车厂、第三座冗余电厂；**新手**只用两座电厂。难度差异不靠“多盖房子拖死自己”，
    /// 而是：矿车数量（2/2/3/4）、推线阈值（2/3/4/4）、是否优先打敌方作战单位，
    /// 以及各档可配置的建造速度（`data/ai/levels.toml`，见 [`AiLevelsConfig`]）。
    fn build_order(self) -> &'static [(ItemId, u64)] {
        // 新手：两座电厂就够（精炼 60 + 兵营 30 + 车厂 60 = 150 ≤ 200），
        // 不建第三座冗余电厂。
        const ROOKIE: &[(ItemId, u64)] = &[
            (POWER_PLANT, 1),
            (REFINERY, 1),
            (BARRACKS, 1),
            (POWER_PLANT, 2),
            (WAR_FACTORY, 1),
        ];
        const STANDARD: &[(ItemId, u64)] = &[
            (POWER_PLANT, 1),
            (REFINERY, 1),
            (BARRACKS, 1),
            (POWER_PLANT, 2),
            (WAR_FACTORY, 1),
            // 冗余一座：被对手打掉一座电厂后仍不至于低电拖慢生产。
            (POWER_PLANT, 3),
        ];
        match self {
            AiLevel::Rookie => ROOKIE,
            _ => STANDARD,
        }
    }

    /// 矿车目标数量（经济底线；训练优先于军备）。新手与弱版同为 2 台，
    /// 保证它会持续采矿/发展，而不是靠“不造矿车”变弱。
    fn miner_target(self) -> usize {
        match self {
            AiLevel::Rookie | AiLevel::Weak => 2,
            AiLevel::Medium => 3,
            AiLevel::Master => 4,
        }
    }

    /// 攒够多少陆军才推线。
    fn push_min(self) -> usize {
        match self {
            AiLevel::Rookie => 2,
            AiLevel::Weak => 3,
            AiLevel::Medium => 4,
            AiLevel::Master => 4,
        }
    }

    /// 中/大师优先把敌人的**作战单位**作为 Attack 目标（弱/新手只打最近实体）。
    fn prefer_units(self) -> bool {
        matches!(self, AiLevel::Medium | AiLevel::Master)
    }

    /// 守家防御建筑上限：新手/弱 1 座，中/大师 2 座（每种各 1）。
    fn defense_cap(self) -> u64 {
        match self {
            AiLevel::Rookie | AiLevel::Weak => 1,
            AiLevel::Medium | AiLevel::Master => 2,
        }
    }

    /// 是否主动远征进攻。新手档只守家（不在家中囤大军，也不跨图压倒还在摸索的玩家）：
    /// 不主动发 Attack/Move，靠引擎自动索敌与受击反击防守；被打后残军仍会自动还击。
    fn initiates_attacks(self) -> bool {
        !matches!(self, AiLevel::Rookie)
    }

    /// 常备作战单位上限（含在生产队列/待确认指令里的陆军）。新手档封顶 3，
    /// 避免不主动进攻后在家无限囤兵；其它档不设上限。
    fn army_cap(self) -> Option<u64> {
        match self {
            AiLevel::Rookie => Some(3),
            _ => None,
        }
    }
}

/// 满速建造（不节流）：`build_speed_permille == 1000`。
pub const BUILD_SPEED_NORMAL_PERMILLE: u64 = 1000;

/// 四档官方 AI 的建造速度配置（`data/ai/levels.toml` 的解析结果）。
///
/// 单位 ‰：`1000` = 满速不节流；`800` = 0.8×（同类下一条 Build/Train 间隔 ×1.25）。
/// 只影响官方 Bot 的**下单节奏**，不改引擎内单条生产的进度速度，不影响进攻/移动/采矿。
/// 默认值与仓库内 `data/ai/levels.toml` 一致（测试锁住）；`official` 入口从文件加载
/// 并支持 `--ai-config` 覆盖。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiLevelsConfig {
    pub rookie: u64,
    pub weak: u64,
    pub medium: u64,
    pub master: u64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLevelSpeed {
    build_speed_permille: u64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLevels {
    rookie: RawLevelSpeed,
    weak: RawLevelSpeed,
    medium: RawLevelSpeed,
    master: RawLevelSpeed,
}

impl Default for AiLevelsConfig {
    fn default() -> Self {
        // 新手档配合“不主动远征 + 常备陆军上限 3”，建造速度再降到 200‰；
        // 弱 600、中/大师 1000（满速）。数值可只改 data/ai/levels.toml 微调。
        AiLevelsConfig { rookie: 200, weak: 600, medium: 1000, master: 1000 }
    }
}

impl AiLevelsConfig {
    /// 解析并校验 TOML：四档必填、拒绝未知字段，每档 `build_speed_permille` 必须是
    /// `1..=1000` 的整数（0、>1000、浮点均报错）。
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let raw: RawLevels =
            toml::from_str(text).map_err(|e| format!("解析 AI 建造速度配置失败: {e}"))?;
        let entries = [
            ("rookie", raw.rookie.build_speed_permille),
            ("weak", raw.weak.build_speed_permille),
            ("medium", raw.medium.build_speed_permille),
            ("master", raw.master.build_speed_permille),
        ];
        for (name, speed) in entries {
            cfg_validate_build_speed(name, speed)?;
        }
        Ok(AiLevelsConfig {
            rookie: entries[0].1,
            weak: entries[1].1,
            medium: entries[2].1,
            master: entries[3].1,
        })
    }

    /// 取指定难度档的 `build_speed_permille`。
    pub fn get(&self, level: AiLevel) -> u64 {
        match level {
            AiLevel::Rookie => self.rookie,
            AiLevel::Weak => self.weak,
            AiLevel::Medium => self.medium,
            AiLevel::Master => self.master,
        }
    }
}

fn cfg_validate_build_speed(name: &str, speed: u64) -> Result<(), String> {
    if !(1..=BUILD_SPEED_NORMAL_PERMILLE).contains(&speed) {
        return Err(format!(
            "AI 建造速度配置 [{name}]: build_speed_permille 必须在 1..=1000 之间（当前 {speed}）"
        ));
    }
    Ok(())
}

/// `Build` 探测间隔（tick）：发令后资金未按价扣除（前置未就绪/资金不足被拒）
/// 就按此间隔重试。
const PROBE_EVERY: u64 = 20;
/// 放置试投间隔（tick）与次数上限。
/// A3：用尽后扩大候选环重试（最多 `PLACE_RING_MAX` 圈），仍失败才取消待放置条目。
const PLACE_EVERY: u64 = 10;
const PLACE_MAX: u32 = 40;
const PLACE_RING_MAX: i32 = 3;
/// Train 节流（tick/条）。
const TRAIN_EVERY: u64 = 20;
/// 推进刷新间隔（tick）。
const PUSH_REFRESH: u64 = 250;
/// 中/大师：资金高于此值且单位队列忙时，扩建生产建筑（把闲钱转成产能）。
const EXPAND_FUNDS: i64 = 2_500;
/// 扩建前的安全队容：早期先保证能防守，再花钱扩产能。
const EXPAND_MIN_ARMY: u64 = 5;
/// 大师第二车厂更贵：至少有 6 个陆军后才上，兼顾早期防守与中期产能。
const EXPAND_FACTORY2_ARMY: u64 = 6;
/// 部署重试间隔（tick；部署被地形拒时重试）。
const DEPLOY_RETRY: u64 = 40;
/// 守家防御：敌方武装单位进入己方建筑边缘多少格内算「来袭」。
pub const DEFENSE_THREAT_RADIUS: i64 = 10;
/// 威胁迟滞（tick）：最后一次看到敌人/挨打后维持威胁态多久（20Hz → 10 秒）。
pub const DEFENSE_HOLD: u64 = 200;
/// 两次守家防御建造之间的冷却（tick），防止威胁下连续铺满防御。
pub const DEFENSE_COOLDOWN: u64 = 300;
/// 单个防御建造阶段的超时（tick）：资金被拒/建造厂丢失等异常时强制收敛，避免卡住正常建造序。
pub const DEFENSE_STAGE_TIMEOUT: u64 = 600;

/// 守家威胁摘要：来袭圈内敌方武装单位按兵种计数 + 相对己方建造厂的方向（-1/0/1）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefenseThreat {
    pub infantry: u32,
    pub vehicles: u32,
    pub dir: (i64, i64),
}

/// 纯函数威胁判定：己方任意建筑边到边切比雪夫距离 ≤ [`DEFENSE_THREAT_RADIUS`]
/// 内的敌方带武器单位（只算步兵/载具等作战单位；无武器单位/建筑/友军不计）。
pub fn defense_threat(
    obs: &Observation,
    rules: &BotRules,
    player: PlayerId,
) -> Option<DefenseThreat> {
    let buildings: Vec<(i32, i32, i32, i32)> = obs
        .entities
        .iter()
        .filter(|e| {
            e.owner == player
                && rules
                    .item(e.kind)
                    .map(|it| !it.is_unit)
                    .unwrap_or(false)
        })
        .map(|e| {
            let (x, y) = grid_of(e);
            let (w, h) = rules.footprint(e.kind);
            (x, y, w, h)
        })
        .collect();
    if buildings.is_empty() {
        return None;
    }
    let mut infantry = 0u32;
    let mut vehicles = 0u32;
    let mut sx = 0i64;
    let mut sy = 0i64;
    for e in obs.entities.iter().filter(|e| is_enemy(obs, player, e.owner)) {
        let Some(it) = rules.item(e.kind) else { continue };
        if !it.is_unit || it.damage <= 0 {
            continue;
        }
        let (ex, ey) = grid_of(e);
        let near = buildings.iter().any(|&(bx, by, bw, bh)| {
            rects_within_radius(ex, ey, 1, 1, bx, by, bw, bh, DEFENSE_THREAT_RADIUS)
        });
        if !near {
            continue;
        }
        if it.category == ProductionCategory::Infantry {
            infantry += 1;
        } else {
            vehicles += 1;
        }
        sx += i64::from(ex);
        sy += i64::from(ey);
    }
    let n = i64::from(infantry + vehicles);
    if n == 0 {
        return None;
    }
    let dir = match conyard_anchor(obs, player) {
        Some((cx, cy)) => {
            let bx = cx + i64::from(cw_of(rules)) / 2;
            let by = cy + i64::from(ch_of(rules)) / 2;
            ((sx - n * bx).signum(), (sy - n * by).signum())
        }
        None => (0, 0),
    };
    Some(DefenseThreat { infantry, vehicles, dir })
}

/// 单阶段建造状态（官方 AI 的局部生产模型——观察面已含己方生产队列/完成未放置，
/// 但状态机仍按「确认入队 → pending 出现即放置 → 实体出现收敛」推进）。
#[derive(Debug)]
struct BuildStage {
    /// 已发 `Build` 的 tick（`None` = 未发/被拒已清零）。
    sent_at: Option<u64>,
    /// 扣款已被观察到 = 生产中。
    confirmed: bool,
    /// A2：本阶段放置候选游标（阶段内推进，阶段重置时归零）。
    cursor: usize,
    /// A3：放置失败后候选环扩展圈数（0..=PLACE_RING_MAX）。
    ring_extra: i32,
    /// 放置试投计数与下次试投 tick。
    place_attempts: u32,
    next_action: u64,
    /// 放置彻底失败（扩圈用尽并已发 CancelProduction）标记：防御分支据此收敛放弃。
    failed: bool,
}

impl BuildStage {
    fn fresh() -> Self {
        BuildStage {
            sent_at: None,
            confirmed: false,
            cursor: 0,
            ring_extra: 0,
            place_attempts: 0,
            next_action: 0,
            failed: false,
        }
    }
}

/// 已发出但尚未在观察面确认的扣款类指令（Build/Train）：
/// 线上 Bot 可能基于尚未反映该指令的旧观察继续决策；若不做本地记账，
/// 同一笔钱会被建筑队列与单位队列重复承诺，导致矿车/建筑双双卡在 0 资金。
#[derive(Debug)]
struct PendingSpend {
    item: ItemId,
    category: ProductionCategory,
    cost: i64,
    sent_tick: u64,
    base_count: u64,
}

/// 未确认扣款的最长保留 tick（超过视为指令被拒/丢失，释放预留）。
const SPEND_CONFIRM_TIMEOUT: u64 = 100;

/// 官方 AI 大脑（**零 `engine` 依赖**：只看 [`Observation`]、只发 [`PlayerCommand`]）。
pub struct OfficialBot {
    player: PlayerId,
    level: AiLevel,
    /// 地图宽高（0 = 未知/测试夹具；放置时退回旧的「离基地近」排序）。
    map_w: u32,
    map_h: u32,
    seq: u64,
    /// 建造阶段游标（`0..BUILD_ORDER.len()`；全部落地后只出兵推进）。
    stage: usize,
    st: BuildStage,
    /// 低电应急补电厂（独立于正常建造序；只在建筑队列空闲时触发）。
    power_st: Option<BuildStage>,
    /// 本次应急的目标累计电厂数（触发时固定，不能每 tick 随计数上移）。
    power_need: u64,
    /// 核心建造序完成后的动态扩建（第二兵营/车厂/补电厂）。
    expand_st: Option<BuildStage>,
    expand_item: ItemId,
    expand_need: u64,
    /// 中/大师：核心经济建筑被毁后的应急重建（精炼厂 → 车厂 → 兵营）。
    rebuild_st: Option<BuildStage>,
    rebuild_item: ItemId,
    /// 守家防御：威胁触发、独立于正常建造序的防御建造阶段。
    defense_st: Option<BuildStage>,
    defense_item: ItemId,
    defense_need: u64,
    defense_until: u64,
    defense_started: u64,
    next_defense: u64,
    defense_seen: Option<DefenseThreat>,
    /// Train / 部署 / 推进节流。
    next_train: u64,
    next_deploy: u64,
    next_push: u64,
    /// 上次推进的目标与队容（变化才重发 `Attack`，日志不刷屏）。
    push_target: Option<EntityId>,
    push_army_len: usize,
    /// A2：可走/可建层（main.rs 注入；测试夹具默认 None）。
    walk_mask: Option<Vec<u8>>,
    build_mask: Option<Vec<u8>>,
    /// 建造速度倍率（‰，1000=满速不节流；只限制 Build/Train 下单节奏）。
    build_speed_permille: u64,
    /// 四个生产类别（Building/Defense/Infantry/Vehicle）各自下一次允许下单的 tick。
    next_order: [u64; 4],
    /// 最后一次见到的敌方格位（无敌可见时的推进退路；第一版全图可见少走）。
    last_enemy: Option<(i32, i32)>,
    /// 主对手顺序（按 slot 轮转的确定性排列；开局构建一次）。
    primary_order: Vec<PlayerId>,
    /// 当前主对手；出局后切下一个。
    primary: Option<PlayerId>,
    /// R1/R3：由规则表注入的 AI 数值子集。
    rules: BotRules,
    /// R4：上一帧己方实体血量（用于推断来袭席位）。
    last_own_hp: std::collections::BTreeMap<EntityId, i64>,
    /// R4：最近 300 tick 内敌方席位造成的伤害（(tick, damage) 列表）。
    damage_taken: std::collections::BTreeMap<PlayerId, Vec<(u64, i64)>>,
    /// 已发出、尚未在观察面确认的扣款（防同一笔资金重复承诺）。
    pending_spend: Vec<PendingSpend>,
}

impl OfficialBot {
    /// 默认弱版（保持既有调用点 / 默认开局手感）。
    pub fn new(player: PlayerId) -> OfficialBot {
        OfficialBot::with_level(player, AiLevel::Weak)
    }

    /// 指定难度构造（菜单 / `official --level` 用；地图尺寸未知）。
    pub fn with_level(player: PlayerId, level: AiLevel) -> OfficialBot {
        OfficialBot::with_level_and_map(player, level, 0, 0)
    }

    /// 指定难度 + 地图尺寸（放置候选偏向地图中心，修正 AI 对局座位偏差）。
    pub fn with_level_and_map(
        player: PlayerId,
        level: AiLevel,
        map_w: u32,
        map_h: u32,
    ) -> OfficialBot {
        OfficialBot::with_level_map_and_rules(
            player,
            level,
            map_w,
            map_h,
            BotRules::first_faction_default(),
        )
    }

    /// 指定难度 + 地图尺寸 + 规则子集（main.rs 由 engine::Ruleset 转换后注入）。
    pub fn with_level_map_and_rules(
        player: PlayerId,
        level: AiLevel,
        map_w: u32,
        map_h: u32,
        rules: BotRules,
    ) -> OfficialBot {
        let build_speed_permille = AiLevelsConfig::default().get(level);
        OfficialBot {
            player,
            level,
            build_speed_permille,
            next_order: [0; 4],
            map_w,
            map_h,
            seq: 0,
            stage: 0,
            st: BuildStage::fresh(),
            power_st: None,
            power_need: 0,
            expand_st: None,
            expand_item: 0,
            expand_need: 0,
            rebuild_st: None,
            rebuild_item: 0,
            defense_st: None,
            defense_item: 0,
            defense_need: 0,
            defense_until: 0,
            defense_started: 0,
            next_defense: 0,
            defense_seen: None,
            next_train: 0,
            next_deploy: 0,
            next_push: 0,
            push_target: None,
            push_army_len: 0,
            walk_mask: None,
            build_mask: None,
            last_enemy: None,
            primary_order: Vec::new(),
            primary: None,
            rules,
            last_own_hp: std::collections::BTreeMap::new(),
            damage_taken: std::collections::BTreeMap::new(),
            pending_spend: Vec::new(),
        }
    }

    /// 观察面确认（或超时释放）已发出的扣款类指令。
    fn reconcile_spends(&mut self, obs: &Observation, counts: &Counts) {
        self.pending_spend.retain(|p| {
            if counts.get(p.item) > p.base_count {
                return false;
            }
            if obs
                .production
                .iter()
                .any(|q| q.item == p.item && q.category == p.category)
            {
                return false;
            }
            if matches!(
                p.category,
                ProductionCategory::Building | ProductionCategory::Defense
            ) && obs.pending_placement.iter().any(|&i| i == p.item)
            {
                return false;
            }
            obs.tick <= p.sent_tick.saturating_add(SPEND_CONFIRM_TIMEOUT)
        });
    }

    /// 可支配资金（扣除已入队未付款 + 已发出未确认的 Build/Train）。
    fn available_funds(&self, obs: &Observation) -> i64 {
        let reserved: i64 = self.pending_spend.iter().map(|p| p.cost).sum();
        free_funds(obs, |id| self.rules.cost(id)).saturating_sub(reserved)
    }

    fn note_spend(
        &mut self,
        obs: &Observation,
        counts: &Counts,
        item: ItemId,
        category: ProductionCategory,
        cost: i64,
    ) {
        self.pending_spend.push(PendingSpend {
            item,
            category,
            cost,
            sent_tick: obs.tick,
            base_count: counts.get(item),
        });
    }

    /// 前两台矿车保底：车厂已起、矿车队列空闲且钱够时，先让矿车下单，
    /// 建筑建造让路一帧（否则同一笔资金被建筑与矿车重复承诺）。
    fn miner_buyable_now(&self, obs: &Observation, counts: &Counts) -> bool {
        let target = (self.level.miner_target() as u64).min(2);
        counts.get(MINER) < target
            && counts.get(REFINERY) > 0
            && counts.get(WAR_FACTORY) > 0
            && !obs
                .production
                .iter()
                .any(|q| q.category == ProductionCategory::Vehicle)
            && self.available_funds(obs) >= self.rules.cost(MINER) + 200
    }

    /// 注入地图 walk/build 两层（A2：放置候选预过滤与集结点最近可走格）。
    /// 长度不匹配时忽略（测试夹具常见无地图层）。
    pub fn with_map_layers(mut self, walk: Vec<u8>, build: Vec<u8>) -> Self {
        let n = (self.map_w as usize).saturating_mul(self.map_h as usize);
        if n > 0 && walk.len() == n {
            self.walk_mask = Some(walk);
        }
        if n > 0 && build.len() == n {
            self.build_mask = Some(build);
        }
        self
    }

    /// 注入本档建造速度倍率（‰；`main.rs` 读 `data/ai/levels.toml` 后传入；测试可自定义）。
    pub fn with_build_speed(mut self, permille: u64) -> Self {
        self.build_speed_permille = permille.max(1).min(BUILD_SPEED_NORMAL_PERMILLE);
        self.next_order = [0; 4];
        self
    }

    /// 生产类别 → `next_order` 槽位。
    fn cat_slot(category: ProductionCategory) -> usize {
        match category {
            ProductionCategory::Building => 0,
            ProductionCategory::Defense => 1,
            ProductionCategory::Infantry => 2,
            ProductionCategory::Vehicle => 3,
        }
    }

    /// 条目在引擎里的基准生产耗时（tick）= ceil(cost × 1000 / production_rate_permille)。
    fn item_production_ticks(&self, item: ItemId) -> u64 {
        let cost = self.rules.cost(item).max(1) as u128;
        let rate = u128::from(self.rules.production_rate_permille.max(1));
        let ticks = (cost * 1000 + rate - 1) / rate;
        ticks.max(1).min(u128::from(u64::MAX)) as u64
    }

    /// `build_speed_permille < 1000` 时，同类别两次下单的最小间隔（tick）：
    /// `ceil(base_ticks × 1000 / permille)`；满速不节流。
    fn order_interval_ticks(&self, item: ItemId) -> u64 {
        if self.build_speed_permille >= BUILD_SPEED_NORMAL_PERMILLE {
            return 0;
        }
        let base = u128::from(self.item_production_ticks(item));
        let speed = u128::from(self.build_speed_permille.max(1));
        let interval = (base * 1000 + speed - 1) / speed;
        interval.min(u128::from(u64::MAX)) as u64
    }

    /// 该生产类别当前是否已过下单冷却（满速时恒为 true）。
    fn order_ready(&self, category: ProductionCategory, tick: u64) -> bool {
        self.build_speed_permille >= BUILD_SPEED_NORMAL_PERMILLE
            || tick >= self.next_order[Self::cat_slot(category)]
    }

    /// 发出 Build/Train 后记录该类别下一次允许下单的 tick。
    fn note_order(&mut self, category: ProductionCategory, item: ItemId, tick: u64) {
        if self.build_speed_permille >= BUILD_SPEED_NORMAL_PERMILLE {
            return;
        }
        let interval = self.order_interval_ticks(item);
        let slot = Self::cat_slot(category);
        self.next_order[slot] = tick.saturating_add(interval);
    }

    /// 收一帧观察，产出本 tick 要发的指令（可多条；`seq` 严格递增）。
    pub fn on_observation(&mut self, obs: &Observation) -> Vec<PlayerCommand> {
        // 已出局（多席位模式）：不再发指令（引擎也会忽略，双保险）。
        if !obs.alive_players.is_empty() && !obs.alive_players.contains(&self.player) {
            return Vec::new();
        }
        self.record_incoming_damage(obs);
        if self.primary_order.is_empty() {
            self.primary_order = enemy_primary_order(obs, self.player);
        }
        self.refresh_primary(obs);
        self.apply_retaliation(obs);
        let mut out = Vec::new();
        let counts = own_counts(obs, self.player);
        self.reconcile_spends(obs, &counts);
        self.tick_deploy(obs, &counts, &mut out);
        self.tick_build(obs, &counts, &mut out);
        self.tick_train(obs, &counts, &mut out);
        self.tick_push(obs, &counts, &mut out);
        out
    }

    fn cmd(&mut self, tick: u64, kind: CommandKind) -> PlayerCommand {
        self.seq += 1;
        PlayerCommand { player: self.player, seq: self.seq, tick, kind }
    }

    /// 部署链：有 MCV 且无建造厂 → `Deploy`（被地形拒则按间隔重试）。
    fn tick_deploy(&mut self, obs: &Observation, counts: &Counts, out: &mut Vec<PlayerCommand>) {
        if counts.get(CONYARD) > 0 {
            return;
        }
        if obs.tick < self.next_deploy {
            return;
        }
        let Some(mcv) = obs
            .entities
            .iter()
            .find(|e| e.owner == self.player && e.kind == MCV)
        else {
            return;
        };
        out.push(self.cmd(obs.tick, CommandKind::Deploy { unit: mcv.id }));
        self.next_deploy = obs.tick + DEPLOY_RETRY;
    }

    /// 刷新守家威胁态：看到来袭单位或最近 200 tick 己方建筑掉血 → 延续威胁窗口。
    fn refresh_defense_threat(&mut self, obs: &Observation) {
        if let Some(t) = defense_threat(obs, &self.rules, self.player) {
            self.defense_seen = Some(t);
            self.defense_until = self.defense_until.max(obs.tick.saturating_add(DEFENSE_HOLD));
            return;
        }
        let damaged = self.damage_taken.values().any(|v| {
            v.iter().any(|&(t, dmg)| {
                dmg > 0 && t.saturating_add(DEFENSE_HOLD) >= obs.tick
            })
        });
        if damaged {
            if self.defense_seen.is_none() {
                self.defense_seen = Some(DefenseThreat { infantry: 0, vehicles: 0, dir: (0, 0) });
            }
            self.defense_until = self.defense_until.max(obs.tick.saturating_add(DEFENSE_HOLD));
        }
    }

    /// 按来袭兵种选克制防御：只造**当前威胁里实际存在**的兵种对应的防御；
    /// 无载具威胁不浪费钱造反坦克炮塔，无步兵威胁不造碉堡；两者都有且都未建时
    /// 先造数量占优的一类（平手先碉堡）。总数达等级上限或对应防御已建 → None。
    /// 仅收到掉血但看不到来袭单位（构成未知 0/0）时退回机枪碉堡。
    fn pick_defense_item(&self, counts: &Counts, threat: &DefenseThreat) -> Option<ItemId> {
        if counts.get(BUNKER) + counts.get(ANTI_TANK_TURRET) >= self.level.defense_cap() {
            return None;
        }
        let want_bunker = threat.infantry > 0;
        let want_at = threat.vehicles > 0;
        let has_bunker = counts.get(BUNKER) > 0;
        let has_at = counts.get(ANTI_TANK_TURRET) > 0;
        if !want_bunker && !want_at {
            return if has_bunker { None } else { Some(BUNKER) };
        }
        let prefer_at = threat.vehicles > threat.infantry;
        if want_at && !has_at && (prefer_at || !want_bunker) {
            return Some(ANTI_TANK_TURRET);
        }
        if want_bunker && !has_bunker {
            return Some(BUNKER);
        }
        if want_at && !has_at {
            return Some(ANTI_TANK_TURRET);
        }
        None
    }

    /// 建造链：探测 `Build`（资金按价扣除确认）→ 到点环绕基地试 `Place`
    /// （实体出现收敛进下一阶段）；另含**低电应急补电厂**分支。
    fn tick_build(&mut self, obs: &Observation, counts: &Counts, out: &mut Vec<PlayerCommand>) {
        self.refresh_defense_threat(obs);
        let order = self.level.build_order();
        let low_power = obs.economy.power_supply < obs.economy.power_demand;
        let pending_in = |cat: ProductionCategory| {
            obs.pending_placement.iter().any(|&item| {
                self.rules
                    .item(item)
                    .map(|it| it.category == cat)
                    .unwrap_or(false)
            })
        };
        let building_busy = obs.production.iter().any(|q| {
            q.category == ProductionCategory::Building
        }) || pending_in(ProductionCategory::Building);
        let defense_busy = obs.production.iter().any(|q| {
            q.category == ProductionCategory::Defense
        }) || pending_in(ProductionCategory::Defense);
        let in_power_stage = order
            .get(self.stage)
            .map(|(item, _)| *item == POWER_PLANT)
            .unwrap_or(false);

        // 低电应急：没有建筑在生产/待放置、当前也不是电厂阶段时，独立补一座电厂。
        // 不推进 `stage`，不吞掉正常建造序；补完仍低电会下一轮继续补。
        // 新手不做应急补电（被打掉电厂就让它低电，给真人更多空间）。
        if self.level != AiLevel::Rookie
            && self.power_st.is_none()
            && low_power
            && !building_busy
            && !in_power_stage
        {
            // 目标在触发时固定：若每 tick 都按「当前计数 +1」，放下一座后
            // 目标会跟着上移，永远修不完（会无限补电厂）。
            self.power_need = counts.get(POWER_PLANT).saturating_add(1);
            self.power_st = Some(BuildStage::fresh());
        }
        if let Some(mut st) = self.power_st.take() {
            let need = self.power_need;
            let cost = self.rules.cost(POWER_PLANT);
            let done = self.advance_stage(
                &mut st, POWER_PLANT, cost, need, true, obs, counts, out,
            );
            if done {
                self.power_st = None;
                self.power_need = 0;
            } else {
                self.power_st = Some(st);
                return; // 应急期间暂停正常建造序（建筑队列单槽）
            }
        }

        // 守家防御：有威胁且建筑槽空闲时插队一栋（不推进正常建造序游标）。
        // 正常发展阶段没有威胁 → 永远不会触发，不拖慢经济节奏。
        if self.defense_st.is_none()
            && !defense_busy
            && self.stage >= order.len()
            && counts.get(MINER) > 0
            && obs.tick < self.defense_until
            && obs.tick >= self.next_defense
        {
            if let Some(threat) = self.defense_seen {
                if let Some(item) = self.pick_defense_item(counts, &threat) {
                    let cost = self.rules.cost(item);
                    let req_ok = self
                        .rules
                        .item(item)
                        .and_then(|it| it.requires)
                        .map(|req| {
                            obs.entities.iter().any(|e| {
                                e.owner == self.player
                                    && e.kind == req
                                    && e.constructing.is_none()
                            })
                        })
                        .unwrap_or(true);
                    if cost > 0 && req_ok && self.available_funds(obs) >= cost {
                        self.defense_item = item;
                        self.defense_need = counts.get(item) + 1;
                        self.defense_started = obs.tick;
                        self.defense_st = Some(BuildStage::fresh());
                    }
                }
            }
        }
        if let Some(mut st) = self.defense_st.take() {
            let item = self.defense_item;
            let cost = self.rules.cost(item);
            let need = self.defense_need;
            let has_conyard = obs.entities.iter().any(|e| {
                e.owner == self.player && e.kind == CONYARD && e.constructing.is_none()
            });
            let threat_expired = obs.tick >= self.defense_until;
            let timed_out = obs.tick.saturating_sub(self.defense_started) >= DEFENSE_STAGE_TIMEOUT;
            if st.failed || threat_expired || !has_conyard || timed_out {
                // 放置耗尽 / 威胁消失 / 建造厂丢失 / 超时：收敛放弃防御阶段并按需取消排队，
                // 让正常建造序恢复，绝不无限重试卡死。
                let in_queue = obs.pending_placement.iter().any(|i| *i == item)
                    || obs.production.iter().any(|q| q.item == item);
                if (threat_expired || timed_out) && in_queue {
                    out.push(self.cmd(
                        obs.tick,
                        CommandKind::CancelProduction {
                            category: ProductionCategory::Defense,
                        },
                    ));
                }
                self.defense_st = None;
                self.next_defense = obs.tick.saturating_add(DEFENSE_COOLDOWN);
            } else {
                let done = self.advance_stage(
                    &mut st, item, cost, need, false, obs, counts, out,
                );
                if done {
                    self.defense_st = None;
                    self.next_defense = obs.tick.saturating_add(DEFENSE_COOLDOWN);
                } else if st.failed {
                    self.defense_st = None;
                    self.next_defense = obs.tick.saturating_add(DEFENSE_COOLDOWN);
                } else {
                    self.defense_st = Some(st);
                    // 防御队列独立于核心建筑队列：不 return，继续推进其它阶段。
                }
            }
        }

        if self.stage < order.len() {
            let (item, need) = order[self.stage];
            let cost = self.rules.cost(item);
            let mut st = std::mem::replace(&mut self.st, BuildStage::fresh());
            let done = self.advance_stage(&mut st, item, cost, need, true, obs, counts, out);
            if done {
                self.stage += 1;
                self.st = BuildStage::fresh();
            } else {
                self.st = st;
            }
            return;
        }

        // 中/大师：核心经济建筑被毁后重建（精炼厂被毁 → 矿车无法卸货、收入永久断绝）。
        // 弱/新手保持「不重建」的弱化设定。
        if matches!(self.level, AiLevel::Medium | AiLevel::Master)
            && self.rebuild_st.is_none()
            && !building_busy
        {
            let missing = if counts.get(REFINERY) == 0 {
                Some(REFINERY)
            } else if counts.get(WAR_FACTORY) == 0 {
                Some(WAR_FACTORY)
            } else if counts.get(BARRACKS) == 0 {
                Some(BARRACKS)
            } else {
                None
            };
            if let Some(item) = missing {
                self.rebuild_item = item;
                self.rebuild_st = Some(BuildStage::fresh());
            }
        }
        if let Some(mut st) = self.rebuild_st.take() {
            let item = self.rebuild_item;
            let cost = self.rules.cost(item);
            let done = self.advance_stage(&mut st, item, cost, 1, true, obs, counts, out);
            if done {
                self.rebuild_st = None;
            } else {
                self.rebuild_st = Some(st);
                return;
            }
        }

        // 核心建造序完成后的动态扩建：高资金 + 单位队列忙 + 有基本队容，
        // 就把钱转成「第二兵营/第二车厂/补电厂」，避免钱躺在账上。
        if self.expand_st.is_none() {
            if let Some((item, need)) = self.next_expansion(obs, counts, low_power, building_busy) {
                self.expand_item = item;
                self.expand_need = need;
                self.expand_st = Some(BuildStage::fresh());
            }
        }
        if let Some(mut st) = self.expand_st.take() {
            let item = self.expand_item;
            let cost = self.rules.cost(item);
            let done = self.advance_stage(&mut st, item, cost, self.expand_need, true, obs, counts, out);
            if done {
                self.expand_st = None;
            } else {
                self.expand_st = Some(st);
            }
        }
    }

    /// 选下一个扩建项（返回 true 时由调用方创建 BuildStage）。
    /// 先补兵营/车厂；若新增 demand 会顶穿供电，先补电厂。上限按等级：
    /// 中 2 兵营/1 车厂，大师 2 兵营/2 车厂。
    fn next_expansion(
        &self,
        obs: &Observation,
        counts: &Counts,
        low_power: bool,
        building_busy: bool,
    ) -> Option<(ItemId, u64)> {
        if matches!(self.level, AiLevel::Weak | AiLevel::Rookie)
            || low_power
            || building_busy
            || self.available_funds(obs) < EXPAND_FUNDS
            || !obs.production.iter().any(|q| {
                q.category == ProductionCategory::Infantry
                    || q.category == ProductionCategory::Vehicle
            })
        {
            return None;
        }
        let army = counts.get(INFANTRY) + counts.get(VEHICLE);
        if army < EXPAND_MIN_ARMY {
            return None;
        }
        let (cap_b, cap_f) = match self.level {
            AiLevel::Medium => (2, 1),
            AiLevel::Master => (2, 2),
            AiLevel::Weak | AiLevel::Rookie => return None,
        };
        let power_demand = |id: ItemId| -> i64 {
            self.rules
                .item(id)
                .map(|it| (-it.power).max(0))
                .unwrap_or(0)
        };
        let (candidate, demand) = if counts.get(BARRACKS) < cap_b {
            (BARRACKS, power_demand(BARRACKS))
        } else if counts.get(WAR_FACTORY) < cap_f {
            // 大师第二车厂至少等陆军 6 个；中档没有第二车厂。
            if self.level == AiLevel::Master
                && counts.get(WAR_FACTORY) >= 1
                && army < EXPAND_FACTORY2_ARMY
            {
                return None;
            }
            (WAR_FACTORY, power_demand(WAR_FACTORY))
        } else {
            return None;
        };
        if obs.economy.power_supply < obs.economy.power_demand + demand {
            return Some((POWER_PLANT, counts.get(POWER_PLANT).saturating_add(1)));
        }
        Some((candidate, counts.get(candidate).saturating_add(1)))
    }

    /// 推进单个建造阶段（正常建造序 / 低电应急共用）。
    /// 返回 `true` = 已达到累计 `need` 栋（调用方推进/清空阶段）。
    fn advance_stage(
        &mut self,
        st: &mut BuildStage,
        item: ItemId,
        cost: i64,
        need: u64,
        reserve_miner: bool,
        obs: &Observation,
        counts: &Counts,
        out: &mut Vec<PlayerCommand>,
    ) -> bool {
        if counts.get(item) >= need {
            return true;
        }
        // 生产前置：该席位须有**已完成**建造厂。观察面现在带 `constructing`
        // （MCV 刚部署的施工过渡态），必须排除——否则 Build 会被引擎静默拒、
        // 白等一个 probe 间隔。
        let has_conyard = counts.get(CONYARD) > 0
            && obs
                .entities
                .iter()
                .any(|e| e.owner == obs.you && e.kind == CONYARD && e.constructing.is_none());
        // A1：可支配资金 = 余额 − 已入队条目尚未支付部分 − 已发出未确认指令。
        let funds = self.available_funds(obs);
        let category = self
            .rules
            .item(item)
            .map(|it| it.category)
            .unwrap_or(ProductionCategory::Building);
        match (st.sent_at, st.confirmed) {
            (None, _) => {
                // 这笔建筑花完后就不够买保底矿车时，让矿车先下单；
                // 两笔都买得起则正常并行推进（守卫防重复承诺）。
                let starves_miner = reserve_miner
                    && self.miner_buyable_now(obs, counts)
                    && funds.saturating_sub(cost) < self.rules.cost(MINER) + 200;
                if obs.tick >= st.next_action
                    && has_conyard
                    && funds >= cost
                    && !starves_miner
                    && self.order_ready(category, obs.tick)
                {
                    out.push(self.cmd(obs.tick, CommandKind::Build { item }));
                    self.note_spend(obs, counts, item, category, cost);
                    self.note_order(category, item, obs.tick);
                    st.sent_at = Some(obs.tick);
                    st.next_action = obs.tick + PROBE_EVERY;
                }
            }
            (Some(_), false) => {
                // 确认口径（渐进扣款后）：**看自己的生产队列/待放置**，而不是看扣款。
                // 观察面的 `production` / `pending_placement` 是服务端权威字段。
                let pending_now = obs.pending_placement.iter().any(|i| *i == item);
                let seen = obs.production.iter().any(|q| q.item == item)
                    || pending_now
                    || counts.get(item) >= need;
                if seen {
                    // A2：不再估算完工 tick；只有 pending_placement 出现后才放置。
                    st.confirmed = true;
                } else if obs.tick >= st.next_action {
                    // 视为被拒（建造厂在建/资金不足）→ 重新探测。
                    st.sent_at = None;
                    st.next_action = obs.tick + PROBE_EVERY;
                }
            }
            (Some(_), true) => {
                let pending_now = obs.pending_placement.iter().any(|i| *i == item);
                if st.place_attempts >= PLACE_MAX {
                    if pending_now {
                        // A3：条目仍在待放置 → 扩圈重试；扩到上限才取消退款。
                        if st.ring_extra < PLACE_RING_MAX {
                            st.ring_extra += 1;
                            st.cursor = 0;
                            st.place_attempts = 0;
                        } else {
                            let category = self
                                .rules
                                .item(item)
                                .map(|it| it.category)
                                .unwrap_or(ProductionCategory::Building);
                            out.push(self.cmd(
                                obs.tick,
                                CommandKind::CancelProduction { category },
                            ));
                            *st = BuildStage::fresh();
                            st.next_action = obs.tick + PROBE_EVERY;
                            st.failed = true;
                        }
                    } else {
                        // 不在待放置中（被引擎拒绝）→ 回到探测态重试。
                        *st = BuildStage::fresh();
                        st.next_action = obs.tick + PROBE_EVERY;
                    }
                } else if pending_now && obs.tick >= st.next_action {
                    // A2：仅当条目已进入待放置，按阶段内游标取预过滤后的候选格。
                    let anchor = self.base_anchor(obs);
                    let at = self.candidate_at(
                        obs,
                        anchor,
                        item,
                        st.cursor,
                        st.ring_extra,
                    );
                    out.push(self.cmd(obs.tick, CommandKind::Place { item, at }));
                    st.cursor = st.cursor.wrapping_add(1);
                    st.place_attempts += 1;
                    st.next_action = obs.tick + PLACE_EVERY;
                }
            }
        }
        false
    }

    /// 训练：前 2 台矿车优先保经济；之后按“当前是否卡钱”决定：
    /// - 卡钱（资金低于矿车造价 + 缓冲）→ 优先补矿车；
    /// - 不卡钱 → 优先作战单位；额外矿车等经济压力出现再补。
    ///
    /// 这样中/大师不会因为盲目补第 3/4 台矿车而把早期部队拖空，也不会在
    /// 资金紧绷时只出兵、经济永远起不来。
    fn tick_train(&mut self, obs: &Observation, counts: &Counts, out: &mut Vec<PlayerCommand>) {
        if obs.tick < self.next_train {
            return;
        }
        // A1：门槛使用可支配资金（扣除队列中未支付部分与已发未确认指令），避免重复承诺。
        let funds = self.available_funds(obs);
        // 队列非空时不再下单：渐进扣款下排队条目会持续扣钱，弱 AI 若狂点会把资金
        // 排空（队列停滞），连「先出矿车」都做不到——一次只造一个最稳。
        let infantry_busy =
            obs.production.iter().any(|q| q.category == ProductionCategory::Infantry);
        let vehicle_busy =
            obs.production.iter().any(|q| q.category == ProductionCategory::Vehicle);
        let miner_target = self.level.miner_target() as u64;
        // 经济压力阈值：低于“一台矿车 + 一点训练余量”就视为卡钱。
        // 与等级无关——弱版目标本身就是 2 台，不会触发额外矿车。
        let miner_cost = self.rules.cost(MINER).max(0);
        let infantry_cost = self.rules.cost(INFANTRY).max(0);
        let vehicle_cost = self.rules.cost(VEHICLE).max(0);
        let cash_tight = funds < miner_cost + 400;
        let early_miner_goal = miner_target.min(2);
        let want_miner = counts.get(MINER) < early_miner_goal
            || (counts.get(MINER) < miner_target && cash_tight);

        // ① 矿车（Train Vehicle：战车工厂产载具类）。
        if counts.get(WAR_FACTORY) > 0
            && want_miner
            && !vehicle_busy
            && funds >= miner_cost + 200
            && self.order_ready(ProductionCategory::Vehicle, obs.tick)
        {
            out.push(self.cmd(obs.tick, CommandKind::Train { item: MINER }));
            self.note_order(ProductionCategory::Vehicle, MINER, obs.tick);
            self.next_train = obs.tick + TRAIN_EVERY;
            return;
        }
        // 新手档常备陆军上限：存活 + 队列中 + 已发未确认的作战单位合计达到上限就停练，
        // 避免“不主动远征”导致在家无限囤兵。矿车（上面分支）不受此上限影响。
        if let Some(cap) = self.level.army_cap() {
            let queued_army = obs
                .production
                .iter()
                .filter(|q| {
                    matches!(
                        q.category,
                        ProductionCategory::Infantry | ProductionCategory::Vehicle
                    ) && q.item != MINER
                })
                .count() as u64;
            let pending_army = self
                .pending_spend
                .iter()
                .filter(|p| {
                    matches!(
                        p.category,
                        ProductionCategory::Infantry | ProductionCategory::Vehicle
                    ) && p.item != MINER
                })
                .count() as u64;
            let army = counts.get(INFANTRY) + counts.get(VEHICLE) + queued_army + pending_army;
            if army >= cap {
                return;
            }
        }
        // ② 军备：正在等矿车钱时留出预算，避免把最后一点钱拿去出兵；
        //    不卡钱时正常攒兵（额外矿车让位给作战单位）。
        let reserve = if want_miner { miner_cost + 200 } else { 800 };
        // R3：出兵配比按规则表性价比公式（weight ∝ hp×damage/cooldown/cost²）推导。
        let want_infantry = self
            .rules
            .next_army_is_infantry(counts.get(INFANTRY), counts.get(VEHICLE));
        // A4：首选不可造（建筑被毁/队列忙）时改选另一种；两个队列允许并行各一单。
        let inf = (
            INFANTRY,
            infantry_cost,
            counts.get(BARRACKS) > 0 && !infantry_busy,
        );
        let veh = (
            VEHICLE,
            vehicle_cost,
            counts.get(WAR_FACTORY) > 0 && !vehicle_busy,
        );
        let (first, second) = if want_infantry { (inf, veh) } else { (veh, inf) };
        for (item, cost, ok) in [first, second] {
            let category = if item == INFANTRY {
                ProductionCategory::Infantry
            } else {
                ProductionCategory::Vehicle
            };
            if ok
                && funds >= cost + reserve
                && self.order_ready(category, obs.tick)
            {
                out.push(self.cmd(obs.tick, CommandKind::Train { item }));
                self.note_spend(obs, counts, item, category, cost);
                self.note_order(category, item, obs.tick);
                self.next_train = obs.tick + TRAIN_EVERY;
                return;
            }
        }
    }

    /// R4：根据己方实体掉血推断「谁打了我」——掉血时射程内最近的敌方武装单位所属席位。
    fn record_incoming_damage(&mut self, obs: &Observation) {
        let mut newly: Vec<(PlayerId, i64)> = Vec::new();
        for e in obs.entities.iter().filter(|e| e.owner == self.player) {
            if let Some(&prev) = self.last_own_hp.get(&e.id) {
                if e.hp < prev {
                    let dmg = prev - e.hp;
                    let attacker = obs
                        .entities
                        .iter()
                        .filter(|x| {
                            is_enemy(obs, self.player, x.owner)
                                && (x.kind == INFANTRY || x.kind == VEHICLE)
                        })
                        .filter_map(|x| {
                            let d = cheb_between(
                                e.pos_x.div_euclid(COORD_SCALE) as i64,
                                e.pos_y.div_euclid(COORD_SCALE) as i64,
                                x.pos_x.div_euclid(COORD_SCALE) as i64,
                                x.pos_y.div_euclid(COORD_SCALE) as i64,
                            );
                            if d <= 6 {
                                Some((d, x.id, x.owner))
                            } else {
                                None
                            }
                        })
                        .min_by_key(|&(d, id, _)| (d, id))
                        .map(|(_, _, owner)| owner);
                    if let Some(owner) = attacker {
                        newly.push((owner, dmg));
                    }
                }
            }
        }
        for e in obs.entities.iter().filter(|e| e.owner == self.player) {
            self.last_own_hp.insert(e.id, e.hp);
        }
        let cutoff = obs.tick.saturating_sub(300);
        for list in self.damage_taken.values_mut() {
            list.retain(|&(t, _)| t >= cutoff);
        }
        for (owner, dmg) in newly {
            self.damage_taken
                .entry(owner)
                .or_default()
                .push((obs.tick, dmg));
        }
        self.damage_taken.retain(|_, v| !v.is_empty());
    }

    /// R4：最近 300 tick 造成伤害最多的敌方席位（> 0；等量按席位号小者优先）。
    fn top_recent_attacker(&self, obs: &Observation) -> Option<PlayerId> {
        let cutoff = obs.tick.saturating_sub(300);
        let mut best: Option<(PlayerId, i64)> = None;
        for (&owner, list) in &self.damage_taken {
            if !is_enemy(obs, self.player, owner) {
                continue;
            }
            let alive = obs.alive_players.is_empty() || obs.alive_players.contains(&owner);
            if !alive {
                continue;
            }
            let total: i64 = list
                .iter()
                .filter(|&&(t, _)| t >= cutoff)
                .map(|&(_, d)| d)
                .sum();
            if total <= 0 {
                continue;
            }
            match best {
                None => best = Some((owner, total)),
                Some((bo, bd)) if total > bd || (total == bd && owner < bo) => {
                    best = Some((owner, total))
                }
                _ => {}
            }
        }
        best.map(|(o, _)| o)
    }

    /// R4：被攻击反击——最近 300 tick 伤害最多的敌方席位不是当前主对手时切过去。
    fn apply_retaliation(&mut self, obs: &Observation) {
        let Some(attacker) = self.top_recent_attacker(obs) else { return };
        if self.primary != Some(attacker) {
            self.primary = Some(attacker);
            self.last_enemy = None;
            self.push_target = None;
        }
    }

    /// 主对手出局/无实体 → 切到顺序里的下一个（清掉旧目标/锚点）。
    fn refresh_primary(&mut self, obs: &Observation) {
        loop {
            let current = match self.primary {
                Some(p) => p,
                None => {
                    self.primary = self.primary_order.first().copied();
                    if self.primary.is_none() {
                        return;
                    }
                    continue;
                }
            };
            let alive = obs.alive_players.is_empty()
                || obs.alive_players.contains(&current);
            let has_entities = obs.entities.iter().any(|e| e.owner == current);
            if alive && has_entities {
                return;
            }
            // 当前主对手没了：从顺序里取它的下一个。
            let pos = self.primary_order.iter().position(|&p| p == current).unwrap_or(0);
            self.primary = self.primary_order.get(pos + 1).copied();
            self.last_enemy = None;
            self.push_target = None;
            if self.primary.is_none() {
                return;
            }
        }
    }

    /// A5：多席位推线阈值按敌人数缩放，保留难度梯度（盟友不计入）。
    fn push_threshold(&self, obs: &Observation) -> usize {
        let enemies = obs
            .alive_players
            .iter()
            .filter(|p| is_enemy(obs, self.player, **p))
            .count();
        let base = self.level.push_min();
        if enemies >= 2 {
            base.saturating_sub(1).max(2)
        } else {
            base
        }
    }

    /// 经济断绝：没有存活矿车、也没有在造矿车，且车厂没了或买不起矿车。
    /// 此时攒兵阈值永远凑不满（没有收入），残军应全部压上争取打掉敌方建筑，
    /// 否则双方残军/建筑互望直到 24k tick 软超时。
    fn economy_dead(&self, obs: &Observation, counts: &Counts) -> bool {
        // 基地已成型后，精炼厂没了且没有在造/待放置（或者付不起余款）：
        // 即使还有矿车存活也无法卸货，收入已经断绝。
        let developed = counts.get(REFINERY) > 0
            || counts.get(BARRACKS) > 0
            || counts.get(WAR_FACTORY) > 0;
        if !developed {
            return false;
        }
        if counts.get(REFINERY) == 0
            && !obs.pending_placement.iter().any(|&i| i == REFINERY)
        {
            let refinery_cost = self.rules.cost(REFINERY);
            let queued: Vec<_> = obs
                .production
                .iter()
                .filter(|q| q.item == REFINERY)
                .collect();
            if queued.is_empty() {
                return true;
            }
            let remaining: i64 = queued
                .iter()
                .map(|q| {
                    let total = q.total.max(1) as i64;
                    let paid = refinery_cost.saturating_mul(q.progress as i64) / total;
                    (refinery_cost - paid).max(0)
                })
                .sum();
            if obs.economy.funds < remaining {
                return true;
            }
        }
        if counts.get(MINER) > 0 {
            return false;
        }
        let miner_cost = self.rules.cost(MINER);
        let queued_miners: Vec<_> = obs
            .production
            .iter()
            .filter(|q| q.item == MINER)
            .collect();
        if counts.get(WAR_FACTORY) == 0 {
            // 没有车厂：已入队的矿车也造不出来；除非仍在开局建造期（下面再判）。
            if obs.economy.funds >= miner_cost {
                return false;
            }
        } else if queued_miners.is_empty() {
            // 没有在造矿车：买不起新的就是经济断绝。
            if obs.economy.funds >= miner_cost {
                return false;
            }
        } else {
            // 有在造矿车：只有余额够付清剩余款时才不算断绝（无矿车就无收入，
            // 付不起剩余款会永远卡在队列里）。
            let remaining: i64 = queued_miners
                .iter()
                .map(|q| {
                    let total = q.total.max(1) as i64;
                    let paid = miner_cost.saturating_mul(q.progress as i64) / total;
                    (miner_cost - paid).max(0)
                })
                .sum();
            if obs.economy.funds >= remaining {
                return false;
            }
        }
        // 开局建造期（连精炼厂/兵营/车厂都还没起）不算经济断绝。
        counts.get(REFINERY) > 0 || counts.get(BARRACKS) > 0 || counts.get(WAR_FACTORY) > 0
    }

    /// 推进：攒队后向**观察到的**最近敌方实体 `Attack`（交战系统自行追击开火）；
    /// 目标死亡/队容变化才重发（刷新间隔兜底）。新手档不走这里（只守家，不主动远征）。
    fn tick_push(&mut self, obs: &Observation, counts: &Counts, out: &mut Vec<PlayerCommand>) {
        if !self.level.initiates_attacks() {
            return;
        }
        let army: Vec<EntityId> = obs
            .entities
            .iter()
            .filter(|e| e.owner == self.player && (e.kind == INFANTRY || e.kind == VEHICLE))
            .map(|e| e.id)
            .collect();
        let push_min = if self.economy_dead(obs, counts) {
            1
        } else {
            self.push_threshold(obs) as u64
        };
        if (army.len() as u64) < push_min {
            self.push_target = None;
            return;
        }
        if self.primary_order.is_empty() {
            self.primary_order = enemy_primary_order(obs, self.player);
        }
        self.refresh_primary(obs);
        let Some(primary) = self.primary else {
            self.push_target = None;
            return;
        };
        let anchor = self.last_enemy.unwrap_or_else(|| self.base_anchor(obs));
        let enemies: Vec<&EntityView> = obs
            .entities
            .iter()
            .filter(|e| e.owner == primary && is_enemy(obs, self.player, e.owner))
            .collect();
        let army_enemies: Vec<&EntityView> = enemies
            .iter()
            .copied()
            .filter(|e| e.kind == INFANTRY || e.kind == VEHICLE)
            .collect();
        let pool: &[&EntityView] = if self.level.prefer_units() && !army_enemies.is_empty() {
            &army_enemies
        } else {
            &enemies
        };
        let enemy = pool
            .iter()
            .min_by_key(|e| {
                (e.pos_x - i64::from(anchor.0) * COORD_SCALE).abs()
                    + (e.pos_y - i64::from(anchor.1) * COORD_SCALE).abs()
            })
            .map(|e| (e.id, grid_of(e)));
        match enemy {
            Some((target, cell)) => {
                self.last_enemy = Some(cell);
                let army_len = army.len();
                let target_alive = self.push_target == Some(target)
                    || self
                        .push_target
                        .map(|t| obs.entities.iter().any(|e| e.id == t))
                        .unwrap_or(false);
                let changed = !target_alive || self.push_army_len != army_len;
                if (changed || obs.tick >= self.next_push) && !army.is_empty() {
                    out.push(self.cmd(
                        obs.tick,
                        CommandKind::Attack { units: army, target },
                    ));
                    self.push_target = Some(target);
                    self.push_army_len = army_len;
                    self.next_push = obs.tick + PUSH_REFRESH;
                }
            }
            None => {
                if let Some((x, y)) = self.last_enemy {
                    if obs.tick >= self.next_push && !army.is_empty() {
                        out.push(self.cmd(
                            obs.tick,
                            CommandKind::Move {
                                units: army,
                                to: GridPos { x, y },
                            },
                        ));
                        self.next_push = obs.tick + PUSH_REFRESH;
                    }
                }
            }
        }
    }

    /// 基地锚点格（己方建造厂；无则首个己方实体）：放置格序列环绕它生成。
    fn base_anchor(&self, obs: &Observation) -> (i32, i32) {
        let pick = |kinds: &[ItemId]| {
            obs.entities
                .iter()
                .find(|e| e.owner == self.player && kinds.contains(&e.kind))
                .map(grid_of)
        };
        pick(&[CONYARD])
            .or_else(|| pick(&[MCV]))
            .unwrap_or((0, 0))
    }

    /// 放置候选格（A2）：以建造厂**中心**为原点、按建筑占地中心偏移生成对称候选
    /// 网格，按「建筑中心到地图中心距离」排序；平局用朝向地图中心的归一化偏移
    /// `(oy, ox)` 决胜——点对称/左右镜像地图上两侧会选出互为镜像的候选。
    /// 预过滤：矿格、与观察中任意实体重叠、越界、地图 build/walk 不可建格、
    /// 超出己方建筑建造半径（R1 `build_radius`）的格全部跳过。
    #[cfg(test)]
    fn candidate_cells(&self, obs: &Observation, anchor: (i32, i32), item: ItemId) -> Vec<GridPos> {
        self.candidate_cells_ring(obs, anchor, item, 0)
    }

    /// A3：`ring_extra` 扩大候选环（每圈向四周多扩 2 步×2 坐标）。
    fn candidate_cells_ring(
        &self,
        obs: &Observation,
        (ax, ay): (i32, i32),
        item: ItemId,
        ring_extra: i32,
    ) -> Vec<GridPos> {
        let (fw, fh) = self.rules.footprint(item);
        let ore: std::collections::BTreeSet<(i32, i32)> =
            obs.ore.iter().map(|c| (c.x as i32, c.y as i32)).collect();
        let on_ore = |x: i32, y: i32| -> bool {
            (0..fh).any(|dy| (0..fw).any(|dx| ore.contains(&(x + dx, y + dy))))
        };
        let occupied: Vec<(i32, i32, i32, i32)> = obs
            .entities
            .iter()
            .map(|e| {
                let (x, y) = grid_of(e);
                let (w, h) = self.rules.footprint(e.kind);
                (x, y, w, h)
            })
            .collect();
        let buildings: Vec<(i32, i32, i32, i32)> = obs
            .entities
            .iter()
            .filter(|e| {
                e.owner == self.player
                    && self
                        .rules
                        .item(e.kind)
                        .map(|it| matches!(it.category, ProductionCategory::Building | ProductionCategory::Defense))
                        .unwrap_or(false)
            })
            .map(|e| {
                let (x, y) = grid_of(e);
                let (w, h) = self.rules.footprint(e.kind);
                (x, y, w, h)
            })
            .collect();
        let valid = |x: i32, y: i32| -> bool {
            if on_ore(x, y) {
                return false;
            }
            if occupied.iter().any(|&(ox, oy, ow, oh)| {
                rects_overlap(x, y, fw, fh, ox, oy, ow, oh)
            }) {
                return false;
            }
            if self.map_w > 0 && self.map_h > 0 {
                let w = self.map_w as i32;
                let h = self.map_h as i32;
                if x < 0 || y < 0 || x + fw > w || y + fh > h {
                    return false;
                }
                for dy in 0..fh {
                    for dx in 0..fw {
                        let idx = ((y + dy) * w + (x + dx)) as usize;
                        if let Some(build) = &self.build_mask {
                            if build.get(idx).copied().unwrap_or(0) == 0 {
                                return false;
                            }
                        }
                        if let Some(walk) = &self.walk_mask {
                            if walk.get(idx).copied().unwrap_or(0) == 0 {
                                return false;
                            }
                        }
                    }
                }
            }
            if !buildings.is_empty() {
                let radius = i64::from(self.rules.build_radius);
                let within = buildings.iter().any(|&(bx, by, bw, bh)| {
                    rects_within_radius(x, y, fw, fh, bx, by, bw, bh, radius)
                });
                if !within {
                    return false;
                }
            }
            true
        };
        if self.map_w == 0 || self.map_h == 0 {
            // 地图尺寸未知的夹具退化：锚点周围 ±6 步长 2 的候选（A3 可扩圈）。
            let mut cells: Vec<(i32, i32)> = Vec::new();
            let span = 3 + ring_extra.max(0);
            for dy in -span..=span {
                for dx in -span..=span {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    cells.push((ax + dx * 2, ay + dy * 2));
                }
            }
            cells.sort_by_key(|&(x, y)| ((x - ax).abs() + (y - ay).abs(), y, x));
            return cells
                .into_iter()
                .filter(|&(x, y)| valid(x, y))
                .map(|(x, y)| GridPos { x, y })
                .collect();
        }
        let bcx2 = 2 * i64::from(ax) + i64::from(cw_of(&self.rules));
        let bcy2 = 2 * i64::from(ay) + i64::from(ch_of(&self.rules));
        let w = i64::from(self.map_w);
        let h = i64::from(self.map_h);
        // 候选中心相对建造厂中心的偏移（×2 坐标）：奇偶性与 footprint 宽度差一致，
        // 范围对称，保证镜像格总是成对出现；A3 ring_extra 向外扩圈。
        let extra = 2 * i64::from(ring_extra.max(0));
        let offs = |diff: i64| -> Vec<i64> {
            let p = diff.rem_euclid(2);
            let hi = if p == 0 { 16 } else { 15 };
            let hi = hi + extra;
            let mut v = Vec::new();
            let mut d = -hi;
            while d <= hi {
                v.push(d);
                d += 2;
            }
            v
        };
        let x_offs = offs(i64::from(fw - cw_of(&self.rules)));
        let y_offs = offs(i64::from(fh - ch_of(&self.rules)));
        let mut cells: Vec<(i32, i32, i64, i64)> = Vec::new();
        for &oy in &y_offs {
            for &ox in &x_offs {
                // 由「目标中心 = 建造厂中心 + 偏移」反推锚点。
                let cx2 = bcx2 + ox;
                let cy2 = bcy2 + oy;
                let nx = (cx2 - i64::from(fw)).div_euclid(2);
                let ny = (cy2 - i64::from(fh)).div_euclid(2);
                if nx < 0 || ny < 0 || nx + i64::from(fw) > w || ny + i64::from(fh) > h {
                    continue;
                }
                cells.push((nx as i32, ny as i32, ox, oy));
            }
        }
        let sx = if w >= bcx2 { 1 } else { -1 };
        let sy = if h >= bcy2 { 1 } else { -1 };
        cells.sort_by_key(|&(x, y, ox, oy)| {
            let cx2 = 2 * i64::from(x) + i64::from(fw);
            let cy2 = 2 * i64::from(y) + i64::from(fh);
            let mx = cx2 - w;
            let my = cy2 - h;
            (mx * mx + my * my, oy * sy, ox * sx)
        });
        cells
            .into_iter()
            .filter(|&(x, y, _, _)| valid(x, y))
            .map(|(x, y, _, _)| GridPos { x, y })
            .collect()
    }

    /// 取候选列表里第 `cursor` 个合法格（无候选时退回锚点让引擎拒绝重试）。
    fn candidate_at(
        &self,
        obs: &Observation,
        anchor: (i32, i32),
        item: ItemId,
        cursor: usize,
        ring_extra: i32,
    ) -> GridPos {
        let mut cells = self.candidate_cells_ring(obs, anchor, item, ring_extra);
        if cells.is_empty() {
            return GridPos { x: anchor.0, y: anchor.1 };
        }
        // 防御建筑：候选按「靠近基地 + 偏向来袭方向」排序（威胁方向优先）。
        let is_defense = self
            .rules
            .item(item)
            .map(|it| !it.is_unit && it.damage > 0)
            .unwrap_or(false);
        if is_defense {
            let bcx2 = 2 * i64::from(anchor.0) + i64::from(cw_of(&self.rules));
            let bcy2 = 2 * i64::from(anchor.1) + i64::from(ch_of(&self.rules));
            let (fw, fh) = self.rules.footprint(item);
            let dir = self.defense_seen.map(|t| t.dir).unwrap_or((0, 0));
            cells.sort_by_key(|p| {
                let ox = 2 * i64::from(p.x) + i64::from(fw) - bcx2;
                let oy = 2 * i64::from(p.y) + i64::from(fh) - bcy2;
                let dist = ox.abs() + oy.abs();
                let dot = dir.0 * ox + dir.1 * oy;
                (dist * 4 - 4 * dot, p.y, p.x)
            });
        }
        cells[cursor % cells.len()]
    }
}

/// A1：可自由支配资金 = 余额 − 各生产队列条目尚未支付的部分。
/// 队列条目 total = cost × 1000（‰ 进度单位），progress 为已推进量；
/// 已付 ≈ cost × progress / total，未付 = cost − 已付。
/// 观察面 `production` 给出每类别全部条目（含队列中/生产中），逐条扣除未付部分。
pub fn free_funds(obs: &Observation, cost_of: impl Fn(ItemId) -> i64) -> i64 {
    let committed: i64 = obs
        .production
        .iter()
        .map(|q| {
            let cost = cost_of(q.item).max(0);
            let total = q.total.max(1) as i64;
            let paid = cost.saturating_mul(q.progress as i64) / total;
            (cost - paid).max(0)
        })
        .fold(0i64, |acc, v| acc.saturating_add(v));
    obs.economy.funds.saturating_sub(committed)
}

/// 建造厂默认占地宽/高（规则表缺失时的保守回退）。
fn cw_of(rules: &BotRules) -> i32 {
    rules.footprint(CONYARD).0
}
fn ch_of(rules: &BotRules) -> i32 {
    rules.footprint(CONYARD).1
}

/// 己方各类实体计数（`kind` = 条目 id）。
struct Counts(std::collections::BTreeMap<ItemId, u64>);

impl Counts {
    fn get(&self, item: ItemId) -> u64 {
        self.0.get(&item).copied().unwrap_or(0)
    }
}

/// 敌我判定：不同 owner 且不在 `allies` 里（同队不互相索敌）。
fn is_enemy(obs: &Observation, player: PlayerId, owner: PlayerId) -> bool {
    owner != player && !obs.allies.contains(&owner)
}

fn cheb_between(ax: i64, ay: i64, bx: i64, by: i64) -> i64 {
    (ax - bx).abs().max((ay - by).abs())
}

fn rects_overlap(ax: i32, ay: i32, aw: i32, ah: i32, bx: i32, by: i32, bw: i32, bh: i32) -> bool {
    ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah
}

/// 与引擎 `map::rects_within_radius` 同口径：边到边 Chebyshev 距离 ≤ radius。
#[allow(clippy::too_many_arguments)]
fn rects_within_radius(
    ax: i32,
    ay: i32,
    aw: i32,
    ah: i32,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
    radius: i64,
) -> bool {
    let ax = i64::from(ax);
    let ay = i64::from(ay);
    let aw = i64::from(aw);
    let ah = i64::from(ah);
    let bx = i64::from(bx);
    let by = i64::from(by);
    let bw = i64::from(bw);
    let bh = i64::from(bh);
    let dx = (bx - (ax + aw - 1)).max(ax - (bx + bw - 1)).max(0);
    let dy = (by - (ay + ah - 1)).max(ay - (by + bh - 1)).max(0);
    dx.max(dy) <= radius
}

/// 席位 `owner` 的建造厂锚点（没有建造厂时退回其任意实体；再无 → None）。
fn conyard_anchor(obs: &Observation, owner: PlayerId) -> Option<(i64, i64)> {
    let conyard = obs
        .entities
        .iter()
        .find(|e| e.owner == owner && e.kind == CONYARD)
        .or_else(|| obs.entities.iter().find(|e| e.owner == owner));
    conyard.map(|e| grid_of(e)).map(|(x, y)| (i64::from(x), i64::from(y)))
}

/// 敌方主对手顺序（R4）：按「距己方建造厂最近」升序；等距按
/// `(enemy_slot - my_slot) mod N` 决胜（旋转对称，不偏向低号席位）。
fn enemy_primary_order(obs: &Observation, player: PlayerId) -> Vec<PlayerId> {
    let mut seats: std::collections::BTreeSet<PlayerId> = if obs.alive_players.is_empty() {
        obs.entities.iter().map(|e| e.owner).collect()
    } else {
        obs.alive_players.iter().copied().collect()
    };
    seats.remove(&player);
    for ally in &obs.allies {
        seats.remove(ally);
    }
    let my_anchor = conyard_anchor(obs, player).unwrap_or((0, 0));
    let mut n_seats = u32::from(player) + 1;
    for &s in &seats {
        n_seats = n_seats.max(u32::from(s) + 1);
    }
    if !obs.alive_players.is_empty() {
        for &s in &obs.alive_players {
            n_seats = n_seats.max(u32::from(s) + 1);
        }
    }
    let dist_of = |s: PlayerId| -> i64 {
        conyard_anchor(obs, s)
            .map(|(x, y)| cheb_between(my_anchor.0, my_anchor.1, x, y))
            .unwrap_or(i64::MAX)
    };
    let mut out: Vec<PlayerId> = seats.into_iter().collect();
    let dmin = out.iter().map(|&s| dist_of(s)).min().unwrap_or(i64::MAX);
    // 整数化环形/多边形地图上相邻席距离可能差 1–2 格（舍入）；5% 容差内视为
    // 等距并交给旋转对称 tie-break，避免 1 格舍入打破 FFA 的环形对称。
    let tol = (dmin / 20).max(1);
    out.sort_by_key(|&s| {
        let dist = dist_of(s);
        let coarse = if dist <= dmin.saturating_add(tol) { dmin } else { dist };
        let rel = (u32::from(s) + n_seats - u32::from(player)) % n_seats;
        (coarse, rel, s)
    });
    out
}

fn own_counts(obs: &Observation, player: PlayerId) -> Counts {
    let mut map = std::collections::BTreeMap::new();
    for e in obs.entities.iter().filter(|e| e.owner == player) {
        *map.entry(e.kind).or_insert(0u64) += 1;
    }
    Counts(map)
}

/// 实体 → 逻辑格（坐标定点：`COORD_SCALE` 定点单位/格；`div_euclid` = **向下取整**
/// （floor，负数向 -∞），与引擎格判定同口径）。
fn grid_of(e: &EntityView) -> (i32, i32) {
    (
        (e.pos_x.div_euclid(COORD_SCALE)) as i32,
        (e.pos_y.div_euclid(COORD_SCALE)) as i32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{EconomySummary, QueueItemView};

    fn ev(id: EntityId, owner: PlayerId, kind: ItemId, x: i64, y: i64) -> EntityView {
        EntityView {
            id,
            owner,
            kind,
            pos_x: x * COORD_SCALE,
            pos_y: y * COORD_SCALE,
            hp: 1000,
            repairing: false,
            primary: false,
            constructing: None,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,        }
    }

    fn obs_at(tick: u64, entities: Vec<EntityView>, funds: i64) -> Observation {
        Observation {
            tick,
            you: 0,
            entities,
            economy: EconomySummary { funds, power_supply: 200, power_demand: 150 },
            production: Vec::new(),
            pending_placement: Vec::new(),
            ore: Vec::new(),
            ore_tick: 0,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![],
            alive_players: vec![0, 1],
            eliminated: vec![],
        }
    }

    /// 三档都必须在本方建筑需求超过供电前补到足够电厂（弱版也不得长期低电）。
    #[test]
    fn all_levels_build_enough_power() {
        let rules = BotRules::first_faction_default();
        for level in [AiLevel::Rookie, AiLevel::Weak, AiLevel::Medium, AiLevel::Master] {
            let mut supply = 0i64;
            let mut demand = 0i64;
            for (item, _) in level.build_order() {
                let power = rules.item(*item).map(|it| it.power).unwrap_or(0);
                if power > 0 {
                    supply += power;
                } else {
                    demand += -power;
                }
            }
            assert!(
                supply >= demand,
                "{} 档建造序供电不足：supply={supply} demand={demand}",
                level.id()
            );
        }
    }

    #[test]
    fn primary_target_is_nearest_conyard() {
        let mut obs = obs_at(
            0,
            vec![
                ev(0, 0, CONYARD, 10, 10),
                ev(1, 1, CONYARD, 40, 10),
                ev(2, 2, CONYARD, 50, 10),
                ev(3, 3, CONYARD, 60, 10),
            ],
            0,
        );
        obs.alive_players = vec![0, 1, 2, 3];
        assert_eq!(enemy_primary_order(&obs, 0)[0], 1, "最近建造厂（距离 30）为主对手");
    }

    #[test]
    fn primary_tie_break_rotational() {
        let build = |me: PlayerId, e1: PlayerId, e2: PlayerId, flip: bool| {
            let p = |x: i64, y: i64| if flip { (63 - y, x) } else { (x, y) };
            let (x0, y0) = p(10, 10);
            let (x1, y1) = p(10, 40);
            let (x2, y2) = p(40, 10);
            let mut o = obs_at(
                0,
                vec![
                    ev(0, me, CONYARD, x0, y0),
                    ev(1, e1, CONYARD, x1, y1),
                    ev(2, e2, CONYARD, x2, y2),
                ],
                0,
            );
            o.alive_players = vec![0, 1, 2, 3, 4];
            o
        };
        let base = build(0, 1, 2, false);
        assert_eq!(enemy_primary_order(&base, 0)[0], 1, "(2-0) mod N 更小");
        let rot = build(1, 2, 3, true);
        assert_eq!(enemy_primary_order(&rot, 1)[0], 2, "旋转后选择同样旋转");
    }

    #[test]
    fn primary_switches_to_attacker() {
        let mut bot = OfficialBot::with_level(0, AiLevel::Weak);
        let obs1 = Observation {
            tick: 10,
            you: 0,
            entities: vec![
                ev(0, 0, CONYARD, 10, 10),
                ev(1, 0, INFANTRY, 20, 20),
                ev(2, 1, CONYARD, 12, 10),
                ev(3, 3, CONYARD, 30, 30),
                ev(4, 3, INFANTRY, 22, 20),
            ],
            economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
            production: vec![],
            pending_placement: vec![],
            ore: vec![],
            ore_tick: 0,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![],
            alive_players: vec![0, 1, 2, 3],
            eliminated: vec![],
        };
        bot.on_observation(&obs1);
        assert_eq!(bot.primary, Some(1), "初始主对手 = 最近建造厂席位 1");
        let mut obs2 = obs1.clone();
        obs2.tick = 12;
        obs2.entities[1].hp = 900;
        bot.on_observation(&obs2);
        assert_eq!(bot.primary, Some(3), "被席位 3 攻击 → 主对手切到 3");
    }

    #[test]
    fn candidate_cells_skip_ore() {
        let mut obs = obs_at(0, vec![ev(0, 0, CONYARD, 20, 20)], 0);
        obs.ore = vec![protocol::OreCellView { x: 26, y: 20, amount: 4000 }];
        let bot = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64);
        let cells = bot.candidate_cells(&obs, (20, 20), BARRACKS);
        assert!(!cells.is_empty());
        for c in &cells {
            let on_ore = (0..2).any(|dy| (0..2).any(|dx| {
                c.x + dx == 26 && c.y + dy == 20
            }));
            assert!(!on_ore, "候选格不得覆盖矿格：{c:?}");
        }
    }

    #[test]
    fn train_ratio_from_rules() {
        let rules = BotRules::first_faction_default();
        let (mut inf, mut veh) = (0u64, 0u64);
        for _ in 0..30 {
            if rules.next_army_is_infantry(inf, veh) {
                inf += 1;
            } else {
                veh += 1;
            }
        }
        let pct = inf * 100 / (inf + veh);
        assert!((55..=70).contains(&pct), "步兵占比应 55%–70%：{pct}% ({inf}/{veh})");
    }

    #[test]
    fn test_official_bot_skips_allies() {
        let obs = Observation {
            tick: 1,
            you: 0,
            entities: vec![],
            economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
            production: vec![],
            pending_placement: vec![],
            ore: vec![],
            ore_tick: 0,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![2],
            alive_players: vec![0, 1, 2],
            eliminated: vec![],
        };
        assert!(is_enemy(&obs, 0, 1), "非同队席位是敌人");
        assert!(!is_enemy(&obs, 0, 2), "盟友不是目标");
        assert!(!is_enemy(&obs, 0, 0), "自己不是目标");
    }

    #[test]
    fn test_official_bot_stops_after_elimination() {
        let mut bot = OfficialBot::with_level(0, AiLevel::Master);
        let obs = Observation {
            tick: 1,
            you: 0,
            entities: vec![],
            economy: EconomySummary { funds: 10_000, power_supply: 0, power_demand: 0 },
            production: vec![],
            pending_placement: vec![],
            ore: vec![],
            ore_tick: 0,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![],
            alive_players: vec![1, 2],
            eliminated: vec![],
        };
        assert!(bot.on_observation(&obs).is_empty(), "已出局席位不再发指令");
    }

    /// 低电应急：正常建造序已走完、建筑队列空闲时，应独立发 Build 电厂。
    #[test]
    fn low_power_rebuilds_power_plant() {
        let mut bot = OfficialBot::with_level(0, AiLevel::Weak);
        bot.stage = bot.level.build_order().len();
        let conyard = EntityView {
            id: 0,
            owner: 0,
            kind: CONYARD,
            pos_x: 12 * COORD_SCALE,
            pos_y: 12 * COORD_SCALE,
            hp: 1000,
            repairing: false,
            primary: false,
            constructing: None,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,        };
        let obs = Observation {
            tick: 1000,
            you: 0,
            entities: vec![conyard],
            economy: EconomySummary {
                funds: 10_000,
                power_supply: 100,
                power_demand: 150,
            },
            production: Vec::new(),
            pending_placement: Vec::new(),
            ore: Vec::new(),
            ore_tick: 0,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![],
            alive_players: vec![],
            eliminated: vec![],
        };
        let cmds = bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == POWER_PLANT)),
            "低电且队列空闲时必须补电厂：{cmds:?}"
        );
        assert_eq!(bot.power_need, 1, "应急目标应固定为触发时计数 +1");

        // 补上的电厂落地后供电恢复：应急阶段必须结束，不能把目标跟着上移。
        let power = EntityView {
            id: 1,
            owner: 0,
            kind: POWER_PLANT,
            pos_x: 18 * COORD_SCALE,
            pos_y: 15 * COORD_SCALE,
            hp: 750,
            repairing: false,
            primary: false,
            constructing: None,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,        };
        let obs2 = Observation {
            tick: 1020,
            you: 0,
            entities: vec![
                EntityView { hp: 1000, ..obs.entities[0].clone() },
                power,
            ],
            economy: EconomySummary {
                funds: 9_000,
                power_supply: 200,
                power_demand: 150,
            },
            production: Vec::new(),
            pending_placement: Vec::new(),
            ore: Vec::new(),
            ore_tick: 0,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![],
            alive_players: vec![],
            eliminated: vec![],
        };
        let cmds = bot.on_observation(&obs2);
        assert!(bot.power_st.is_none(), "低电恢复后应急阶段必须结束");
        assert!(
            !cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == POWER_PLANT)),
            "低电恢复后不得继续补电厂：{cmds:?}"
        );
    }

    /// 经济决策：有 2 台矿车时，卡钱优先补矿车；不卡钱优先作战单位。
    #[test]
    fn medium_trains_miner_when_cash_tight_else_army() {
        let view = |id: u64, kind: u32| EntityView {
            id,
            owner: 0,
            kind,
            pos_x: 10 * COORD_SCALE,
            pos_y: 10 * COORD_SCALE,
            hp: 1000,
            repairing: false,
            primary: false,
            constructing: None,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,        };
        let obs = |funds: i64| Observation {
            tick: 1000,
            you: 0,
            entities: vec![
                view(0, BARRACKS),
                view(1, WAR_FACTORY),
                view(2, MINER),
                view(3, MINER),
            ],
            economy: EconomySummary {
                funds,
                power_supply: 200,
                power_demand: 150,
            },
            production: Vec::new(),
            pending_placement: Vec::new(),
            ore: Vec::new(),
            ore_tick: 0,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![],
            alive_players: vec![],
            eliminated: vec![],
        };
        let mut bot = OfficialBot::with_level(0, AiLevel::Medium);
        bot.stage = bot.level.build_order().len();

        let cmds = bot.on_observation(&obs(1_700));
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == MINER)),
            "卡钱时优先补矿车：{cmds:?}"
        );

        let mut bot = OfficialBot::with_level(0, AiLevel::Medium);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs(5_000));
        assert!(
            !cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == MINER)),
            "不卡钱时不应继续补矿车：{cmds:?}"
        );
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == INFANTRY)),
            "不卡钱时优先作战单位：{cmds:?}"
        );
    }

    /// 高资金 + 队列忙 + 有基本队容 → 扩建第二兵营；供电不够先补电厂。
    #[test]
    fn rich_bot_expands_production_or_power() {
        let view = |id: u64, kind: u32| EntityView {
            id,
            owner: 0,
            kind,
            pos_x: 10 * COORD_SCALE,
            pos_y: 10 * COORD_SCALE,
            hp: 1000,
            repairing: false,
            primary: false,
            constructing: None,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,        };
        let obs = |supply: i64, demand: i64| Observation {
            tick: 6000,
            you: 0,
            entities: vec![
                view(0, CONYARD),
                view(1, BARRACKS),
                view(2, WAR_FACTORY),
                view(3, INFANTRY),
                view(4, INFANTRY),
                view(5, INFANTRY),
                view(6, INFANTRY),
                view(7, INFANTRY),
                view(8, REFINERY),
            ],
            economy: EconomySummary { funds: 5_000, power_supply: supply, power_demand: demand },
            production: vec![QueueItemView {
                item: INFANTRY,
                category: ProductionCategory::Infantry,
                progress: 1,
                total: 200_000,
            }],
            pending_placement: Vec::new(),
            ore: Vec::new(),
            ore_tick: 0,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![],
            alive_players: vec![],
            eliminated: vec![],
        };
        let mut bot = OfficialBot::with_level(0, AiLevel::Medium);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs(200, 150));
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == BARRACKS)),
            "高资金 + 队列忙时应扩第二兵营：{cmds:?}"
        );

        let mut bot = OfficialBot::with_level(0, AiLevel::Medium);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs(200, 180));
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == POWER_PLANT)),
            "扩建会顶穿供电时应先补电厂：{cmds:?}"
        );
    }

    /// 大师第二车厂要等陆军 6 个；中档不会走到第二车厂分支。
    #[test]
    fn master_second_factory_waits_for_six_army_units() {
        let view = |id: u64, kind: u32| EntityView {
            id,
            owner: 0,
            kind,
            pos_x: 10 * COORD_SCALE,
            pos_y: 10 * COORD_SCALE,
            hp: 1000,
            repairing: false,
            primary: false,
            constructing: None,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,        };
        let observation = |army_size: usize| {
            let mut entities = vec![
                view(0, CONYARD),
                view(1, POWER_PLANT),
                view(2, POWER_PLANT),
                view(3, POWER_PLANT),
                view(4, REFINERY),
                view(5, BARRACKS),
                view(6, BARRACKS),
                view(7, WAR_FACTORY),
            ];
            entities.extend((0..army_size).map(|i| view(8 + i as u64, INFANTRY)));
            Observation {
                tick: 8000,
                you: 0,
                entities,
                economy: EconomySummary {
                    funds: 5_000,
                    power_supply: 300,
                    power_demand: 180,
                },
                production: vec![QueueItemView {
                    item: INFANTRY,
                    category: ProductionCategory::Infantry,
                    progress: 1,
                    total: 200_000,
                }],
                pending_placement: Vec::new(),
                ore: Vec::new(),
                ore_tick: 0,
                spectator_economy: None,
                end_state: None,
                delta: None,
                allies: vec![],
                alive_players: vec![],
                eliminated: vec![],
            }
        };
        let bot = OfficialBot::with_level(0, AiLevel::Master);
        assert_eq!(
            bot.next_expansion(&observation(5), &own_counts(&observation(5), 0), false, false),
            None,
            "5 个陆军时不应扩第二车厂"
        );
        assert_eq!(
            bot.next_expansion(&observation(6), &own_counts(&observation(6), 0), false, false),
            Some((WAR_FACTORY, 2)),
            "6 个陆军且资金充裕时可扩第二车厂"
        );
    }

    #[test]
    fn levels_increase_economy_and_army_thresholds() {
        assert_eq!(
            AiLevel::Rookie.miner_target(),
            AiLevel::Weak.miner_target(),
            "新手也要正常采矿（不再是 1 台矿车）"
        );
        assert!(AiLevel::Weak.miner_target() < AiLevel::Medium.miner_target());
        assert!(AiLevel::Medium.miner_target() < AiLevel::Master.miner_target());
        assert_eq!(AiLevel::Rookie.push_min(), 2);
        assert!(AiLevel::Weak.push_min() < AiLevel::Medium.push_min());
        assert!(AiLevel::Medium.push_min() <= AiLevel::Master.push_min());
        assert!(!AiLevel::Rookie.prefer_units());
        assert!(!AiLevel::Weak.prefer_units());
        assert!(AiLevel::Medium.prefer_units() && AiLevel::Master.prefer_units());
        assert_eq!(AiLevel::default(), AiLevel::Weak);
        assert_eq!(AiLevel::parse("rookie"), Some(AiLevel::Rookie));
        assert_eq!(AiLevel::parse("master"), Some(AiLevel::Master));
        assert_eq!(AiLevel::parse("bogus"), None);
    }

    #[test]
    fn rookie_level_identity_and_economy() {
        assert_eq!(AiLevel::Rookie.id(), "rookie");
        assert_eq!(AiLevel::Rookie.miner_target(), 2);
        assert_eq!(AiLevel::Rookie.push_min(), 2);
        assert!(!AiLevel::Rookie.prefer_units());
        assert!(!AiLevel::Rookie.initiates_attacks(), "新手档只守家");
        assert_eq!(AiLevel::Rookie.army_cap(), Some(3));
        assert!(AiLevel::Weak.initiates_attacks());
        assert_eq!(AiLevel::Weak.army_cap(), None);
        let cfg = AiLevelsConfig::default();
        assert_eq!(cfg.get(AiLevel::Rookie), 200);
        assert_eq!(cfg.get(AiLevel::Weak), 600);
        assert_eq!(cfg.get(AiLevel::Medium), 1000);
        assert_eq!(cfg.get(AiLevel::Master), 1000);
    }

    #[test]
    fn ai_levels_config_parses_and_default_matches_file() {
        let cfg = AiLevelsConfig::from_toml(include_str!("../../../data/ai/levels.toml"))
            .expect("levels.toml 应可解析");
        assert_eq!(cfg, AiLevelsConfig::default());
    }

    #[test]
    fn ai_levels_config_rejects_invalid() {
        assert!(AiLevelsConfig::from_toml("").is_err(), "缺档位应报错");
        let bad_unknown = include_str!("../../../data/ai/levels.toml")
            .replace("build_speed_permille = 200", "bogus = 200");
        assert!(AiLevelsConfig::from_toml(&bad_unknown).is_err(), "未知字段应报错");
        for bad in ["0", "1001", "200.5"] {
            let text = include_str!("../../../data/ai/levels.toml")
                .replace("build_speed_permille = 200", &format!("build_speed_permille = {bad}"));
            assert!(
                AiLevelsConfig::from_toml(&text).is_err(),
                "build_speed_permille={bad} 应报错"
            );
        }
        let missing = include_str!("../../../data/ai/levels.toml")
            .replace("build_speed_permille = 200\n", "");
        assert!(AiLevelsConfig::from_toml(&missing).is_err(), "缺字段应报错");
    }

    #[test]
    fn build_speed_interval_math() {
        let bot = OfficialBot::with_level(0, AiLevel::Weak).with_build_speed(500);
        assert_eq!(bot.item_production_ticks(INFANTRY), 50);
        assert_eq!(bot.item_production_ticks(VEHICLE), 175);
        assert_eq!(bot.item_production_ticks(POWER_PLANT), 150);
        assert_eq!(bot.order_interval_ticks(INFANTRY), 100);
        assert_eq!(bot.order_interval_ticks(VEHICLE), 350);
        assert_eq!(bot.order_interval_ticks(POWER_PLANT), 300);

        let r400 = OfficialBot::with_level(0, AiLevel::Rookie).with_build_speed(400);
        assert_eq!(r400.build_speed_permille, 400);
        assert_eq!(r400.order_interval_ticks(INFANTRY), 125);
        assert_eq!(r400.order_interval_ticks(VEHICLE), 438, "437.5 向上取整");

        let full = OfficialBot::with_level(0, AiLevel::Weak).with_build_speed(1000);
        assert_eq!(full.order_interval_ticks(INFANTRY), 0);
        assert!(full.order_ready(ProductionCategory::Building, 0));
    }

    #[test]
    fn build_speed_delays_next_order_per_category() {
        let mut bot = OfficialBot::with_level(0, AiLevel::Weak).with_build_speed(500);
        bot.note_order(ProductionCategory::Infantry, INFANTRY, 1000);
        assert!(!bot.order_ready(ProductionCategory::Infantry, 1099));
        assert!(bot.order_ready(ProductionCategory::Infantry, 1100));
        assert!(bot.order_ready(ProductionCategory::Vehicle, 1000), "不同队列独立");
        assert!(bot.order_ready(ProductionCategory::Building, 1000), "不同队列独立");
        bot.note_order(ProductionCategory::Building, POWER_PLANT, 1000);
        assert!(!bot.order_ready(ProductionCategory::Building, 1299));
        assert!(bot.order_ready(ProductionCategory::Building, 1300));
        assert!(bot.order_ready(ProductionCategory::Defense, 1000), "防御队列独立");
    }

    #[test]
    fn build_speed_delays_train_orders_without_blocking_others() {
        let entities = vec![
            ev(0, 0, CONYARD, 10, 10),
            ev(1, 0, BARRACKS, 12, 10),
            ev(2, 0, MINER, 10, 12),
            ev(3, 0, MINER, 10, 13),
        ];
        let mut bot = OfficialBot::with_level(0, AiLevel::Weak).with_build_speed(500);
        bot.stage = bot.level.build_order().len();

        let cmds = bot.on_observation(&obs_at(1000, entities.clone(), 5_000));
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == INFANTRY)),
            "首单应正常发 Train：{cmds:?}"
        );
        for t in [1020u64, 1099] {
            let cmds = bot.on_observation(&obs_at(t, entities.clone(), 5_000));
            assert!(
                !cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { .. })),
                "步兵间隔 100 tick，tick={t} 不应再下单：{cmds:?}"
            );
        }
        let cmds = bot.on_observation(&obs_at(1100, entities.clone(), 5_000));
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == INFANTRY)),
            "tick=1100 冷却结束应恢复下单：{cmds:?}"
        );

        // 冷却不冻结推进：新增陆军且出现敌方目标时 Attack 仍立刻发出。
        let mut with_enemy = entities;
        with_enemy.extend((0..4).map(|i| ev(10 + i, 0, INFANTRY, (11 + i) as i64, 11)));
        with_enemy.push(ev(99, 1, CONYARD, 30, 30));
        let cmds = bot.on_observation(&obs_at(1120, with_enemy, 5_000));
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Attack { .. })),
            "建造冷却期间 Attack 不应被冻结：{cmds:?}"
        );
    }

    #[test]
    fn build_speed_full_does_not_delay_orders() {
        let entities = vec![
            ev(0, 0, CONYARD, 10, 10),
            ev(1, 0, BARRACKS, 12, 10),
            ev(2, 0, MINER, 10, 12),
            ev(3, 0, MINER, 10, 13),
        ];
        let mut bot = OfficialBot::with_level(0, AiLevel::Weak).with_build_speed(1000);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs_at(1000, entities.clone(), 5_000));
        assert!(cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { .. })));
        let cmds = bot.on_observation(&obs_at(1020, entities, 5_000));
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { .. })),
            "满速不禁用 TRAIN_EVERY 节拍之后的下一单：{cmds:?}"
        );
    }

    #[test]
    fn rookie_build_order_has_two_power_plants() {
        let order = AiLevel::Rookie.build_order();
        assert_eq!(order.len(), 5, "新手不建第三座冗余电厂");
        assert_eq!(
            order.iter().filter(|(item, _)| *item == POWER_PLANT).count(),
            2,
            "两座电厂足够：150 需求 ≤ 200 供电"
        );
        assert!(
            order.iter().any(|(item, _)| *item == WAR_FACTORY),
            "保留车厂（矿车/步兵生产前置）"
        );
    }

    /// 新手也要正常发展：2 台矿车；之后步兵/载具交替（不会只出步兵、也不会没钱造矿车）。
    #[test]
    fn rookie_builds_miners_and_trains_both_infantry_and_vehicles() {
        // ① 有车厂、没有矿车 → 优先出矿车。
        let obs = obs_at(
            1000,
            vec![
                ev(0, 0, CONYARD, 10, 10),
                ev(1, 0, BARRACKS, 12, 10),
                ev(2, 0, WAR_FACTORY, 14, 10),
            ],
            5_000,
        );
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == MINER)),
            "新手应优先造矿车：{cmds:?}"
        );

        // ② 已有 2 台矿车、2 个步兵（步兵已达目标配比）→ 出载具（坦克），不能卡住。
        // R3：配比改按规则表性价比公式（1.7:1 → 每 3 单位 2 步兵 1 载具）。
        let obs = obs_at(
            1000,
            vec![
                ev(0, 0, CONYARD, 10, 10),
                ev(1, 0, BARRACKS, 12, 10),
                ev(2, 0, WAR_FACTORY, 14, 10),
                ev(3, 0, MINER, 10, 12),
                ev(4, 0, MINER, 10, 13),
                ev(5, 0, INFANTRY, 11, 12),
                ev(6, 0, INFANTRY, 11, 13),
            ],
            5_000,
        );
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == VEHICLE)),
            "步兵达配比时新手应训练载具（坦克）：{cmds:?}"
        );

        // ③ 已有 2 台矿车、2 个步兵（偶数队容）→ 出步兵。
        let obs = obs_at(
            1000,
            vec![
                ev(0, 0, CONYARD, 10, 10),
                ev(1, 0, BARRACKS, 12, 10),
                ev(2, 0, WAR_FACTORY, 14, 10),
                ev(3, 0, MINER, 10, 12),
                ev(4, 0, MINER, 10, 13),
                ev(5, 0, INFANTRY, 11, 12),
                // R3：出兵配比改按规则表性价比公式（1 步 + 1 车 → 下一单位应补步兵）。
                ev(7, 0, VEHICLE, 12, 12),
            ],
            5_000,
        );
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == INFANTRY)),
            "1 步 1 车时应按配比补步兵：{cmds:?}"
        );

        // ④ 还没造车厂、步兵已达配比（下一单位应为载具）：A4 后首选载具不可造时会
        // 回退步兵，因此这里把资金压到「步兵价 + 矿车 reserve」以下，验证 reserve 仍能
        // 挡住回退出兵（避免把矿车预算花光）。
        let obs = obs_at(
            1000,
            vec![
                ev(0, 0, CONYARD, 10, 10),
                ev(1, 0, BARRACKS, 12, 10),
                ev(5, 0, INFANTRY, 11, 12),
                ev(6, 0, INFANTRY, 11, 13),
            ],
            1_700,
        );
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            !cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == INFANTRY)),
            "无车厂/无矿车时不能继续造步兵把矿车钱花光：{cmds:?}"
        );
    }

    /// 新手档只守家：不主动 Attack/Move 远征；常备陆军封顶 3（含队列/未确认），
    /// 避免不进攻后在家无限囤兵；弱档仍会主动推进（对照）。
    #[test]
    fn rookie_holds_small_garrison_and_never_initiates_attacks() {
        let base = vec![
            ev(0, 0, CONYARD, 10, 10),
            ev(1, 0, BARRACKS, 12, 10),
            ev(2, 0, WAR_FACTORY, 14, 10),
            ev(3, 0, MINER, 10, 12),
            ev(4, 0, MINER, 10, 13),
        ];
        let with_army = |n: u64| {
            let mut v = base.clone();
            v.extend((0..n).map(|i| ev(10 + i, 0, INFANTRY, 11, (11 + i) as i64)));
            v.push(ev(99, 1, CONYARD, 30, 30));
            v
        };
        let has_attack = |cmds: &[PlayerCommand]| {
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Attack { .. }))
        };
        let has_move = |cmds: &[PlayerCommand]| {
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Move { .. }))
        };
        let has_army_train = |cmds: &[PlayerCommand]| {
            cmds.iter().any(|c| {
                matches!(
                    c.kind,
                    CommandKind::Train { item } if item == INFANTRY || item == VEHICLE
                )
            })
        };

        // ① 即使有 4 个陆军 + 敌方目标，新手也不发 Attack/Move，且超上限不再练兵。
        let obs_army = obs_at(1000, with_army(4), 5_000);
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie).with_build_speed(1000);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs_army);
        assert!(!has_attack(&cmds) && !has_move(&cmds), "新手不主动远征：{cmds:?}");
        assert!(!has_army_train(&cmds), "达上限 3 后不得继续囤兵：{cmds:?}");

        // ② 2 个陆军未达上限 → 仍正常练兵，但不主动远征。
        let obs_two = obs_at(1000, with_army(2), 5_000);
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie).with_build_speed(1000);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs_two);
        assert!(has_army_train(&cmds), "未达上限应继续练兵：{cmds:?}");
        assert!(!has_attack(&cmds) && !has_move(&cmds), "练兵不等于远征：{cmds:?}");

        // ③ 3 个陆军已达上限 → 不练兵。
        let obs_three = obs_at(1000, with_army(3), 5_000);
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie).with_build_speed(1000);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs_three);
        assert!(!has_army_train(&cmds), "3 个陆军已达新手上限：{cmds:?}");

        // ④ 队列里在造的陆军也计入上限：2 个存活 + 1 个在造 = 3 → 不再下单。
        let mut obs_queued = obs_two;
        obs_queued.production = vec![queue_item(INFANTRY, ProductionCategory::Infantry, 0, 200_000)];
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie).with_build_speed(1000);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs_queued);
        assert!(!has_army_train(&cmds), "在造单位应计入上限：{cmds:?}");

        // ⑤ 对照：弱档仍会主动 Attack。
        let mut weak = OfficialBot::with_level(0, AiLevel::Weak).with_build_speed(1000);
        weak.stage = weak.level.build_order().len();
        let cmds = weak.on_observation(&obs_army);
        assert!(has_attack(&cmds), "弱档仍应主动进攻：{cmds:?}");
    }

    /// 新手不扩建、低电不自动补电厂。
    #[test]
    fn rookie_does_not_expand_or_rebuild_power() {
        let mut entities = vec![
            ev(0, 0, CONYARD, 10, 10),
            ev(1, 0, BARRACKS, 12, 10),
            ev(2, 0, WAR_FACTORY, 14, 10),
        ];
        entities.extend((0..5).map(|i| ev(10 + i, 0, INFANTRY, (11 + i) as i64, 11)));
        let mut obs = obs_at(6000, entities, 5_000);
        obs.production = vec![QueueItemView {
            item: INFANTRY,
            category: ProductionCategory::Infantry,
            progress: 1,
            total: 200_000,
        }];
        let bot = OfficialBot::with_level(0, AiLevel::Rookie);
        let counts = own_counts(&obs, 0);
        assert_eq!(
            bot.next_expansion(&obs, &counts, false, false),
            None,
            "新手不扩建"
        );

        // 低电也不自动补电厂。
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie);
        bot.stage = bot.level.build_order().len();
        let mut obs = obs_at(1000, vec![ev(0, 0, CONYARD, 10, 10)], 10_000);
        obs.economy.power_supply = 100;
        obs.economy.power_demand = 150;
        let cmds = bot.on_observation(&obs);
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c.kind, CommandKind::Build { item } if item == POWER_PLANT)),
            "新手低电不补电厂：{cmds:?}"
        );
    }
    // ===================== P5 A1–A7 附录单测 =====================

    fn conyard_at(id: EntityId, owner: PlayerId, x: i64, y: i64) -> EntityView {
        ev(id, owner, CONYARD, x, y)
    }

    fn queue_item(item: ItemId, category: ProductionCategory, progress: u64, total: u64) -> QueueItemView {
        QueueItemView { item, category, progress, total }
    }

    #[test]
    fn free_funds_subtracts_unpaid_queue() {
        let rules = BotRules::first_faction_default();
        let mut obs = obs_at(0, vec![], 3000);
        obs.production = vec![queue_item(WAR_FACTORY, ProductionCategory::Building, 0, 2_000_000)];
        assert_eq!(free_funds(&obs, |id| rules.cost(id)), 1000);
    }

    #[test]
    fn free_funds_counts_partial_progress() {
        let rules = BotRules::first_faction_default();
        let mut obs = obs_at(0, vec![], 3000);
        obs.production = vec![queue_item(WAR_FACTORY, ProductionCategory::Building, 1_000_000, 2_000_000)];
        assert_eq!(free_funds(&obs, |id| rules.cost(id)), 2000);
    }

    #[test]
    fn free_funds_never_exceeds_funds() {
        let rules = BotRules::first_faction_default();
        let obs = obs_at(0, vec![], 3000);
        assert_eq!(free_funds(&obs, |id| rules.cost(id)), 3000);
    }

    #[test]
    fn does_not_train_with_money_committed_to_building() {
        let mut obs = obs_at(
            1000,
            vec![conyard_at(0, 0, 10, 10), ev(1, 0, BARRACKS, 12, 10)],
            2200,
        );
        obs.production = vec![queue_item(WAR_FACTORY, ProductionCategory::Building, 0, 2_000_000)];
        let mut bot = OfficialBot::with_level(0, AiLevel::Weak);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            !cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { .. })),
            "已承诺给车厂的资金不能再用来出兵：{cmds:?}"
        );
    }

    #[test]
    fn trains_when_free_funds_suffice() {
        let mut obs = obs_at(
            1000,
            vec![conyard_at(0, 0, 10, 10), ev(1, 0, BARRACKS, 12, 10)],
            5000,
        );
        obs.production = vec![queue_item(WAR_FACTORY, ProductionCategory::Building, 0, 2_000_000)];
        let mut bot = OfficialBot::with_level(0, AiLevel::Weak);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == INFANTRY)),
            "扣除承诺后仍可支配时应训练步兵：{cmds:?}"
        );
    }

    #[test]
    fn place_only_after_pending_placement() {
        let mut bot = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64);
        let base = || obs_at(0, vec![conyard_at(0, 0, 10, 10)], 5000);
        let mut obs = base();
        obs.tick = 0;
        let _ = bot.on_observation(&obs);
        let mut obs = base();
        obs.tick = 1;
        obs.production = vec![queue_item(POWER_PLANT, ProductionCategory::Building, 0, 600_000)];
        let _ = bot.on_observation(&obs);
        let mut places = 0;
        for t in 2..=201u64 {
            let mut o = base();
            o.tick = t;
            o.production = vec![queue_item(POWER_PLANT, ProductionCategory::Building, 1, 600_000)];
            let cmds = bot.on_observation(&o);
            places += cmds
                .iter()
                .filter(|c| matches!(c.kind, CommandKind::Place { .. }))
                .count();
        }
        assert_eq!(places, 0, "pending_placement 为空时不得发 Place");
    }

    #[test]
    fn place_immediately_when_pending_appears() {
        let mut bot = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64);
        let make = |tick: u64, pending: Vec<ItemId>, prod: bool| {
            let mut o = obs_at(tick, vec![conyard_at(0, 0, 10, 10)], 5000);
            if prod {
                o.production = vec![queue_item(POWER_PLANT, ProductionCategory::Building, 0, 600_000)];
            }
            o.pending_placement = pending;
            o
        };
        let _ = bot.on_observation(&make(0, vec![], false));
        let _ = bot.on_observation(&make(1, vec![], true));
        let cmds = bot.on_observation(&make(20, vec![POWER_PLANT], false));
        assert!(
            cmds.iter().any(|c| matches!(&c.kind, CommandKind::Place { item, .. } if *item == POWER_PLANT)),
            "pending 出现且到达允许帧时应发 Place：{cmds:?}"
        );
    }

    #[test]
    fn place_cursor_resets_per_stage() {
        let drive_stage1 = |mut bot: OfficialBot| -> GridPos {
            let make = |tick: u64, pending: Vec<ItemId>, prod: bool| {
                let mut o = obs_at(
                    tick,
                    vec![
                        conyard_at(0, 0, 10, 10),
                        ev(1, 0, POWER_PLANT, 14, 10),
                    ],
                    5000,
                );
                if prod {
                    o.production = vec![queue_item(REFINERY, ProductionCategory::Building, 0, 2_000_000)];
                }
                o.pending_placement = pending;
                o
            };
            let _ = bot.on_observation(&make(100, vec![], false));
            let _ = bot.on_observation(&make(101, vec![], true));
            let cmds = bot.on_observation(&make(120, vec![REFINERY], false));
            cmds.iter()
                .find_map(|c| match &c.kind {
                    CommandKind::Place { item: REFINERY, at } => Some(*at),
                    _ => None,
                })
                .expect("第二阶段应发出 Place")
        };
        let make = |tick: u64, pending: Vec<ItemId>, prod: bool| {
            let mut o = obs_at(tick, vec![conyard_at(0, 0, 10, 10)], 5000);
            if prod {
                o.production = vec![queue_item(POWER_PLANT, ProductionCategory::Building, 0, 600_000)];
            }
            o.pending_placement = pending;
            o
        };
        // 放置游标语义与建造节流无关：用满速隔离下单冷却。
        let mut a = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64)
            .with_build_speed(1000);
        let _ = a.on_observation(&make(0, vec![], false));
        let _ = a.on_observation(&make(1, vec![], true));
        for k in 0..5u64 {
            let _ = a.on_observation(&make(20 + k * 10, vec![POWER_PLANT], false));
        }
        a.stage = 1;
        a.st = BuildStage::fresh();
        let mut b = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64)
            .with_build_speed(1000);
        let _ = b.on_observation(&make(0, vec![], false));
        let _ = b.on_observation(&make(1, vec![], true));
        b.stage = 1;
        b.st = BuildStage::fresh();
        let ca = drive_stage1(a);
        let cb = drive_stage1(b);
        assert_eq!(ca, cb, "第二阶段首次 Place 不应受第一阶段失败次数影响");
    }

    #[test]
    fn candidate_cells_skip_occupied_and_out_of_radius() {
        let bot = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64);
        let obs = obs_at(0, vec![conyard_at(0, 0, 20, 20)], 0);
        let cells = bot.candidate_cells(&obs, (20, 20), BARRACKS);
        assert!(!cells.is_empty());
        let first = cells[0];
        let mut obs2 = obs.clone();
        obs2.entities.push(ev(99, 1, POWER_PLANT, first.x as i64, first.y as i64));
        let cells2 = bot.candidate_cells(&obs2, (20, 20), BARRACKS);
        let rules = BotRules::first_faction_default();
        let (fw, fh) = rules.footprint(BARRACKS);
        let (cw, ch) = rules.footprint(CONYARD);
        for c in &cells2 {
            assert!(c.x >= 0 && c.y >= 0 && c.x + fw <= 64 && c.y + fh <= 64, "越界: {c:?}");
            assert!(
                !rects_overlap(c.x, c.y, fw, fh, first.x, first.y, 2, 2),
                "候选与已有实体重叠: {c:?}"
            );
            assert!(
                rects_within_radius(c.x, c.y, fw, fh, 20, 20, cw, ch, i64::from(rules.build_radius)),
                "候选超出建造半径: {c:?}"
            );
        }
        // build 层不可建的格也必须跳过。
        let mut build = vec![1u8; 64 * 64];
        build[(first.y * 64 + first.x) as usize] = 0;
        let bot_layers = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64)
            .with_map_layers(vec![1u8; 64 * 64], build.clone());
        let cells3 = bot_layers.candidate_cells(&obs, (20, 20), BARRACKS);
        for c in &cells3 {
            for dy in 0..fh {
                for dx in 0..fw {
                    let idx = ((c.y + dy) * 64 + (c.x + dx)) as usize;
                    assert_ne!(build[idx], 0, "不得选到 build 层不可建格: {c:?}");
                }
            }
        }
    }

    #[test]
    fn candidate_cells_mirror_symmetric() {
        let bot0 = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64);
        let bot1 = OfficialBot::with_level_and_map(1, AiLevel::Weak, 64, 64);
        let obs0 = obs_at(0, vec![conyard_at(0, 0, 10, 10)], 0);
        let mut obs1 = obs_at(0, vec![conyard_at(1, 1, 51, 52)], 0);
        obs1.you = 1;
        let c0 = bot0.candidate_cells(&obs0, (10, 10), BARRACKS);
        let c1 = bot1.candidate_cells(&obs1, (51, 52), BARRACKS);
        assert_eq!(c0.len(), c1.len(), "镜像地图候选数量一致");
        let (fw, fh) = BotRules::first_faction_default().footprint(BARRACKS);
        for (i, a) in c0.iter().enumerate() {
            let b = &c1[i];
            assert_eq!(
                (b.x, b.y),
                (64 - a.x - fw, 64 - a.y - fh),
                "第 {i} 个候选应互为点对称镜像: {a:?} vs {b:?}"
            );
        }
    }

    fn pending_refinery_bot() -> (OfficialBot, Observation) {
        // 放置重试/扩圈语义与建造节流无关：夹具用满速，避免下单冷却影响循环计数。
        let mut bot = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64)
            .with_build_speed(1000);
        bot.stage = 1;
        bot.st = BuildStage {
            sent_at: Some(0),
            confirmed: true,
            cursor: 0,
            ring_extra: 0,
            place_attempts: 0,
            next_action: 0,
            failed: false,
        };
        let mut obs = obs_at(0, vec![conyard_at(0, 0, 10, 10)], 0);
        obs.pending_placement = vec![REFINERY];
        (bot, obs)
    }

    #[test]
    fn exhausted_placement_does_not_rebuild() {
        let (mut bot, mut obs) = pending_refinery_bot();
        let mut builds = 0;
        for t in 0..600u64 {
            obs.tick = t;
            let cmds = bot.on_observation(&obs);
            builds += cmds
                .iter()
                .filter(|c| matches!(c.kind, CommandKind::Build { item } if item == REFINERY))
                .count();
        }
        assert_eq!(builds, 0, "放置失败期间不得重复发 Build{{REFINERY}}");
    }

    #[test]
    fn exhausted_placement_expands_ring() {
        let (mut bot, mut obs) = pending_refinery_bot();
        let first_round = bot.candidate_cells(&obs, (10, 10), REFINERY);
        let mut places: Vec<GridPos> = Vec::new();
        for t in 0..=401u64 {
            obs.tick = t;
            let cmds = bot.on_observation(&obs);
            for c in cmds {
                if let CommandKind::Place { item: REFINERY, at } = c.kind {
                    places.push(at);
                }
            }
        }
        assert!(places.len() >= 41, "应至少发出 41 次 Place：{}", places.len());
        let p41 = &places[40];
        assert!(
            !first_round.iter().any(|c| c.x == p41.x && c.y == p41.y),
            "第 41 次 Place 应来自扩圈后的新候选: {p41:?} (first_round={})",
            first_round.len()
        );
    }

    #[test]
    fn exhausted_placement_eventually_cancels() {
        let (mut bot, mut obs) = pending_refinery_bot();
        let mut cancels = 0;
        for t in 0..2000u64 {
            obs.tick = t;
            let cmds = bot.on_observation(&obs);
            cancels += cmds
                .iter()
                .filter(|c| matches!(
                    c.kind,
                    CommandKind::CancelProduction { category: ProductionCategory::Building }
                ))
                .count();
        }
        assert_eq!(cancels, 1, "扩圈上限用尽后应恰发一次 CancelProduction{{Building}}");
    }

    #[test]
    fn rejected_build_still_retries() {
        let mut bot = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64)
            .with_build_speed(1000);
        let mut build_ticks = Vec::new();
        for t in 0..=40u64 {
            let obs = obs_at(t, vec![conyard_at(0, 0, 10, 10)], 5000);
            let cmds = bot.on_observation(&obs);
            for c in cmds {
                if matches!(c.kind, CommandKind::Build { item } if item == POWER_PLANT) {
                    build_ticks.push(t);
                }
            }
        }
        assert!(build_ticks.len() >= 2, "被拒的 Build 应在探测间隔后重试：{build_ticks:?}");
        assert_eq!(build_ticks[0], 0);
        assert_eq!(build_ticks[1], 40);
    }

    #[test]
    fn trains_infantry_when_factory_destroyed_and_army_odd() {
        let obs = obs_at(
            1000,
            vec![
                conyard_at(0, 0, 10, 10),
                ev(1, 0, BARRACKS, 12, 10),
                ev(10, 0, INFANTRY, 11, 11),
                ev(11, 0, INFANTRY, 11, 12),
                ev(12, 0, INFANTRY, 11, 13),
            ],
            5000,
        );
        // 新手档有常备陆军上限，这里用弱档隔离“首选不可造时回退另一种”语义。
        let mut bot = OfficialBot::with_level(0, AiLevel::Weak).with_build_speed(1000);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == INFANTRY)),
            "首选载具不可造时应改训步兵：{cmds:?}"
        );
    }

    #[test]
    fn trains_vehicle_when_barracks_busy() {
        let mut obs = obs_at(
            1000,
            vec![
                conyard_at(0, 0, 10, 10),
                ev(1, 0, BARRACKS, 12, 10),
                ev(2, 0, WAR_FACTORY, 14, 10),
                ev(3, 0, MINER, 10, 12),
                ev(4, 0, MINER, 10, 13),
                ev(5, 0, INFANTRY, 11, 12),
                ev(6, 0, VEHICLE, 12, 12),
            ],
            5000,
        );
        obs.production = vec![queue_item(INFANTRY, ProductionCategory::Infantry, 0, 200_000)];
        // 新手档有常备陆军上限（2 存活 + 1 在造 = 上限 3），用弱档隔离并行队列语义。
        let mut bot = OfficialBot::with_level(0, AiLevel::Weak).with_build_speed(1000);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == VEHICLE)),
            "步兵队列忙时应改训载具：{cmds:?}"
        );
    }

    #[test]
    fn no_train_when_both_impossible() {
        let obs = obs_at(1000, vec![conyard_at(0, 0, 10, 10)], 5000);
        let mut bot = OfficialBot::with_level(0, AiLevel::Weak);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            !cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { .. })),
            "两种生产建筑都没有时不得训练：{cmds:?}"
        );
    }

    #[test]
    fn push_threshold_keeps_level_gap_in_ffa() {
        let mut obs = obs_at(0, vec![], 0);
        obs.alive_players = vec![0, 1, 2, 3, 4];
        let t = |level| OfficialBot::with_level(0, level).push_threshold(&obs);
        assert_eq!(t(AiLevel::Rookie), 2);
        assert_eq!(t(AiLevel::Weak), 2);
        assert_eq!(t(AiLevel::Medium), 3);
        assert_eq!(t(AiLevel::Master), 3);
        assert!(t(AiLevel::Rookie) < t(AiLevel::Medium), "新手阈值仍应低于中档");
        assert!(t(AiLevel::Medium) <= t(AiLevel::Master));
    }

    #[test]
    fn push_threshold_1v1_unchanged() {
        let obs = obs_at(0, vec![], 0);
        for level in [AiLevel::Rookie, AiLevel::Weak, AiLevel::Medium, AiLevel::Master] {
            let bot = OfficialBot::with_level(0, level);
            assert_eq!(bot.push_threshold(&obs), level.push_min(), "{} 1v1 阈值不变", level.id());
        }
    }

    /// 经济断绝（无矿车/在造矿车、买不起矿车）时，残军低于常规攒兵阈值也必须
    /// 立即压上，避免双方零收入残军互望到软超时；有矿车时仍按原阈值攒兵。
    #[test]
    fn dead_economy_attacks_with_remaining_army_below_threshold() {
        let base_entities = |miner: bool| {
            let mut v = vec![
                conyard_at(0, 0, 10, 10),
                ev(3, 0, REFINERY, 12, 14),
                ev(1, 0, BARRACKS, 12, 10),
                ev(2, 0, WAR_FACTORY, 14, 10),
                ev(10, 0, INFANTRY, 11, 11),
                ev(11, 0, INFANTRY, 11, 12),
                ev(50, 1, CONYARD, 40, 40),
            ];
            if miner {
                v.push(ev(20, 0, MINER, 10, 12));
            }
            v
        };
        for level in [AiLevel::Weak, AiLevel::Medium, AiLevel::Master] {
            let mut bot = OfficialBot::with_level(0, level);
            bot.stage = bot.level.build_order().len();
            let obs = obs_at(1000, base_entities(false), 0);
            let cmds = bot.on_observation(&obs);
            let attack = cmds.iter().find_map(|c| match &c.kind {
                CommandKind::Attack { units, target } => Some((units.clone(), *target)),
                _ => None,
            });
            let (units, target) = attack.unwrap_or_else(|| {
                panic!("{} 档经济断绝时应带残军压上: {cmds:?}", level.id())
            });
            assert_eq!(units, vec![10, 11], "应带上全部残军: {units:?}");
            assert_eq!(target, 50, "目标应为最近敌方实体");

            // 有矿车（经济未断绝）时 2 个步兵低于弱/中/大师阈值，不应压上。
            let mut bot2 = OfficialBot::with_level(0, level);
            bot2.stage = bot2.level.build_order().len();
            let obs2 = obs_at(1000, base_entities(true), 0);
            let cmds2 = bot2.on_observation(&obs2);
            assert!(
                !cmds2
                    .iter()
                    .any(|c| matches!(c.kind, CommandKind::Attack { .. })),
                "{} 档有矿车时仍按阈值攒兵: {cmds2:?}",
                level.id()
            );
        }
        // 矿车已入队但无钱付清余款（无矿车=无收入，队列会永久卡住）也算经济断绝。
        let mut stalled = obs_at(1000, base_entities(false), 0);
        stalled.production = vec![queue_item(
            MINER,
            ProductionCategory::Vehicle,
            1_000,
            2_000,
        )];
        let mut bot3 = OfficialBot::with_level(0, AiLevel::Master);
        bot3.stage = bot3.level.build_order().len();
        let cmds3 = bot3.on_observation(&stalled);
        assert!(
            cmds3
                .iter()
                .any(|c| matches!(c.kind, CommandKind::Attack { .. })),
            "矿车队列付不起余款时应带残军压上: {cmds3:?}"
        );

        // 精炼厂被毁但矿车还活着：无法卸货 = 无收入，也应压上；
        // 精炼厂仍有/在造时不算断绝。
        let mut no_ref = obs_at(1000, base_entities(true), 0);
        no_ref.entities.retain(|e| e.kind != REFINERY);
        let mut bot4 = OfficialBot::with_level(0, AiLevel::Master);
        bot4.stage = bot4.level.build_order().len();
        let cmds4 = bot4.on_observation(&no_ref);
        assert!(
            cmds4
                .iter()
                .any(|c| matches!(c.kind, CommandKind::Attack { .. })),
            "精炼厂被毁、矿车闲置时经济已断绝: {cmds4:?}"
        );
    }

    /// 中/大师：核心经济建筑被毁后应重建精炼厂；弱版保持不重建。
    #[test]
    fn medium_master_rebuild_destroyed_refinery() {
        let make_obs = || {
            obs_at(
                2000,
                vec![
                    conyard_at(0, 0, 10, 10),
                    ev(1, 0, BARRACKS, 12, 10),
                    ev(2, 0, WAR_FACTORY, 14, 10),
                    ev(3, 0, MINER, 10, 12),
                ],
                5000,
            )
        };
        for level in [AiLevel::Medium, AiLevel::Master] {
            let mut bot = OfficialBot::with_level(0, level);
            bot.stage = bot.level.build_order().len();
            let cmds = bot.on_observation(&make_obs());
            assert!(
                cmds.iter()
                    .any(|c| matches!(c.kind, CommandKind::Build { item } if item == REFINERY)),
                "{} 档精炼厂被毁后应重建: {cmds:?}",
                level.id()
            );
        }
        let mut weak = OfficialBot::with_level(0, AiLevel::Weak);
        weak.stage = weak.level.build_order().len();
        let cmds = weak.on_observation(&make_obs());
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c.kind, CommandKind::Build { item } if item == REFINERY)),
            "弱版保持不重建设定: {cmds:?}"
        );
    }

    /// 线上 Bot 基于未反映上一帧指令的旧观察继续决策时，不得把同一笔钱
    /// 同时承诺给建筑与矿车（否则两个队列都卡在 0 资金，整局没有矿车）。
    #[test]
    fn pending_spend_guard_prevents_double_commit() {
        let make_obs = |tick: u64| {
            obs_at(
                tick,
                vec![
                    conyard_at(0, 0, 10, 10),
                    ev(1, 0, POWER_PLANT, 14, 10),
                    ev(2, 0, POWER_PLANT, 16, 10),
                    ev(3, 0, REFINERY, 12, 14),
                    ev(4, 0, BARRACKS, 16, 14),
                    ev(5, 0, WAR_FACTORY, 10, 18),
                ],
                1_700,
            )
        };
        let mut bot = OfficialBot::with_level(0, AiLevel::Master);
        bot.stage = 4; // 下一步：第三座电厂（600）
        let obs = make_obs(1500);
        let cmds = bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == MINER)),
            "钱只够矿车+少量余量时应先下矿车: {cmds:?}"
        );
        assert!(
            !cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { .. })),
            "会挤掉保底矿车的建筑应让路一帧: {cmds:?}"
        );
        // 下一帧观察尚未反映矿车已入队（仍是 1700 资金）：守卫预留 1400，
        // 不得再发 600 的 Build。
        let cmds2 = bot.on_observation(&make_obs(1501));
        assert!(
            !cmds2.iter().any(|c| matches!(c.kind, CommandKind::Build { .. })),
            "未确认扣款前不得重复承诺建筑: {cmds2:?}"
        );
        assert!(
            !cmds2
                .iter()
                .any(|c| matches!(c.kind, CommandKind::Train { .. })),
            "未确认扣款前不得重复下单: {cmds2:?}"
        );
    }

    #[test]
    fn push_threshold_ignores_allies() {
        let mut obs = obs_at(0, vec![], 0);
        obs.alive_players = vec![0, 1, 2];
        obs.allies = vec![1];
        for level in [AiLevel::Rookie, AiLevel::Weak, AiLevel::Medium, AiLevel::Master] {
            let bot = OfficialBot::with_level(0, level);
            assert_eq!(bot.push_threshold(&obs), level.push_min(), "盟友不计入敌人数");
        }
    }

    #[test]
    fn bot_uses_injected_costs() {
        let mut rules = BotRules::first_faction_default();
        rules.items.get_mut(&POWER_PLANT).expect("power plant").cost = 1200;
        let mut bot = OfficialBot::with_level_map_and_rules(0, AiLevel::Weak, 0, 0, rules);
        let obs = obs_at(0, vec![conyard_at(0, 0, 10, 10)], 900);
        let cmds = bot.on_observation(&obs);
        assert!(
            !cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == POWER_PLANT)),
            "注入 2 倍造价后 900 资金不得建电厂：{cmds:?}"
        );
        let mut default_bot = OfficialBot::with_level_and_map(0, AiLevel::Weak, 0, 0);
        let cmds = default_bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == POWER_PLANT)),
            "默认规则 900 资金可建电厂（对照）：{cmds:?}"
        );
    }



    // ===================== 防御建筑：威胁触发的守家建造 =====================

    const BUNKER: ItemId = 10;
    const ANTI_TANK: ItemId = 11;

    fn base_with_enemy(tick: u64, funds: i64, enemies: Vec<EntityView>) -> Observation {
        // 经济已建立（至少 1 台矿车）：守家防御只在核心建造序完成 + 有矿车后触发。
        let mut ents = vec![
            conyard_at(0, 0, 10, 10),
            ev(98, 0, BARRACKS, 10, 15),
            ev(99, 0, MINER, 13, 12),
        ];
        ents.extend(enemies);
        obs_at(tick, ents, funds)
    }

    fn finished_bot(level: AiLevel) -> OfficialBot {
        let mut bot = OfficialBot::with_level_and_map(0, level, 64, 64);
        bot.stage = bot.level.build_order().len();
        bot
    }

    #[test]
    fn bronze_guard_rules_have_defense_items() {
        let rules = BotRules::first_faction_default();
        assert_eq!(rules.cost(BUNKER), 500);
        assert_eq!(rules.item(BUNKER).unwrap().power, 0, "机枪碉堡不耗电");
        assert_eq!(rules.cost(ANTI_TANK), 900);
        assert_eq!(rules.item(ANTI_TANK).unwrap().power, -40, "反坦克炮塔耗电 40");
        assert_eq!((rules.footprint(BUNKER), rules.footprint(ANTI_TANK)), ((1, 1), (1, 1)));
    }

    #[test]
    fn defense_threat_counts_armed_enemies_in_radius_only() {
        let rules = BotRules::first_faction_default();
        // 建造厂占 (10..12, 10..11)。敌方在 (22,10)：边到边切比雪夫距离 10 → 恰在圈内。
        let east = base_with_enemy(
            100,
            5000,
            vec![ev(10, 1, INFANTRY, 22, 11), ev(11, 1, VEHICLE, 20, 11)],
        );
        let t = defense_threat(&east, &rules, 0).expect("圈内有武装敌人应判定威胁");
        assert_eq!((t.infantry, t.vehicles), (1, 1));
        assert_eq!(t.dir, (1, 0), "威胁在东侧（+x）");
        // 距离 11 → 圈外。
        let far = base_with_enemy(100, 5000, vec![ev(10, 1, INFANTRY, 23, 10)]);
        assert!(defense_threat(&far, &rules, 0).is_none());
        // 无武器单位（矿车）、同队、敌建筑都不计。
        let mut with_ally = base_with_enemy(
            100,
            5000,
            vec![ev(10, 1, MINER, 15, 10), ev(11, 1, BUNKER, 15, 11)],
        );
        with_ally.allies = vec![1];
        assert!(defense_threat(&with_ally, &rules, 0).is_none());
        // 敌方碉堡（建筑）也不是「来袭兵种」。
        let enemy_building = base_with_enemy(100, 5000, vec![ev(11, 1, BUNKER, 15, 11)]);
        assert!(defense_threat(&enemy_building, &rules, 0).is_none());
        // 西侧来袭方向 (-1,0)；迪卡尔距离在圈外但靠近另一座己方建筑也算。
    }

    #[test]
    fn normal_development_builds_no_defense() {
        let mut bot = OfficialBot::with_level_and_map(0, AiLevel::Medium, 64, 64);
        // 正常发育：没有敌人，资金充足，跑 300 tick 不应出现任何防御建筑 Build。
        for tick in 0..300u64 {
            let o = obs_at(tick, vec![conyard_at(0, 0, 10, 10)], 5000);
            let cmds = bot.on_observation(&o);
            assert!(
                !cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == BUNKER || item == ANTI_TANK)),
                "无威胁的正常发展不得造防御建筑（tick {tick}）：{cmds:?}"
            );
        }
    }

    #[test]
    fn infantry_raid_builds_bunker_and_vehicle_raid_builds_anti_tank() {
        for (enemy, expected) in [(INFANTRY, BUNKER), (VEHICLE, ANTI_TANK)] {
            let mut bot = finished_bot(AiLevel::Weak);
            let o = base_with_enemy(100, 3000, vec![ev(10, 1, enemy, 16, 10)]);
            let cmds = bot.on_observation(&o);
            assert!(
                cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == expected)),
                "来袭兵种 {enemy} 应造对应防御 {expected}：{cmds:?}"
            );
        }
    }

    #[test]
    fn threat_defense_respects_funds_and_keeps_core_build_order() {
        let mut bot = finished_bot(AiLevel::Weak);
        let poor = base_with_enemy(100, 300, vec![ev(10, 1, INFANTRY, 16, 10)]);
        let cmds = bot.on_observation(&poor);
        assert!(
            !cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == BUNKER)),
            "资金不足时不得下防御单（不靠欠款拖垮经济）：{cmds:?}"
        );
        // 资金到位后（CD 未到但上次未真正发起）可以造。
        let rich = base_with_enemy(120, 800, vec![ev(10, 1, INFANTRY, 16, 10)]);
        let cmds = bot.on_observation(&rich);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == BUNKER)),
            "资金够且仍受威胁应发起防御：{cmds:?}"
        );

        // 建筑槽忙（核心建筑在造）时来袭不抢占、不丢正常建造：防御让位于进行中的核心建筑。
        let mut developing = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64);
        let mut o = base_with_enemy(200, 3000, vec![ev(10, 1, INFANTRY, 16, 10)]);
        let first = developing.on_observation(&base_with_enemy(190, 3000, vec![]));
        assert!(
            first.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == POWER_PLANT)),
            "正常开局先造电厂：{first:?}"
        );
        o.production = vec![queue_item(POWER_PLANT, ProductionCategory::Building, 0, 600_000)];
        let cmds = developing.on_observation(&o);
        assert!(
            !cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == BUNKER)),
            "核心建筑在造时不抢占建筑槽：{cmds:?}"
        );
    }

    #[test]
    fn threat_defense_cap_and_cooldown_and_rebuild() {
        // 弱档上限 1：造完碉堡后即使威胁仍在，不再追加第二座。
        let make_obs = |tick: u64, mut entities: Vec<EntityView>, pending: Vec<ItemId>, prod: bool| {
            entities.push(ev(99, 0, MINER, 13, 12));
            entities.push(ev(98, 0, BARRACKS, 10, 15));
            let mut o = obs_at(tick, entities, 5000);
            o.pending_placement = pending;
            if prod {
                o.production = vec![queue_item(BUNKER, ProductionCategory::Defense, 0, 500_000)];
            }
            o
        };
        let cy = || conyard_at(0, 0, 10, 10);
        let enemy = || ev(10, 1, INFANTRY, 16, 10);
        let mut bot = finished_bot(AiLevel::Weak);
        // 发起 Build → 进入生产 → pending → 放置 → 落地。
        let c = bot.on_observation(&make_obs(100, vec![cy(), enemy()], vec![], false));
        assert!(c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER)));
        let _ = bot.on_observation(&make_obs(101, vec![cy(), enemy()], vec![], true));
        let c = bot.on_observation(&make_obs(120, vec![cy(), enemy()], vec![BUNKER], false));
        assert!(c.iter().any(|x| matches!(x.kind, CommandKind::Place { item, .. } if item == BUNKER)), "应放置碉堡：{c:?}");
        let bunker_ent = ev(20, 0, BUNKER, 14, 10);
        let c = bot.on_observation(&make_obs(130, vec![cy(), enemy(), bunker_ent.clone()], vec![], false));
        assert!(bot.defense_st.is_none(), "落地后防御阶段收敛");
        assert!(!c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER || item == ANTI_TANK)));
        // 冷却 300 tick 内不再发起；威胁仍在。
        let c = bot.on_observation(&make_obs(200, vec![cy(), enemy(), bunker_ent.clone()], vec![], false));
        assert!(!c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER || item == ANTI_TANK)), "冷却期内不重复防御");
        // 上限 1：即使过了冷却，有 1 座碉堡仍不出第二座（弱档）。
        let c = bot.on_observation(&make_obs(600, vec![cy(), ev(11, 1, VEHICLE, 16, 10), bunker_ent.clone()], vec![], false));
        assert!(!c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER || item == ANTI_TANK)), "弱档上限 1：{c:?}");
        // 碉堡被毁后（计数归零）可重建。
        let c = bot.on_observation(&make_obs(800, vec![cy(), ev(11, 1, VEHICLE, 16, 10)], vec![], false));
        assert!(c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == ANTI_TANK)), "被毁后按新威胁重建反坦克炮塔：{c:?}");
    }

    #[test]
    fn threat_defense_only_builds_matching_composition() {
        let bot = finished_bot(AiLevel::Master);
        let cy = conyard_at(0, 0, 10, 10);
        // 只有步兵威胁：已有碉堡 → 不浪费钱补反坦克炮塔。
        let counts = own_counts(
            &obs_at(0, vec![cy.clone(), ev(20, 0, BUNKER, 14, 10)], 5000),
            0,
        );
        let inf_only = DefenseThreat { infantry: 3, vehicles: 0, dir: (1, 0) };
        assert_eq!(bot.pick_defense_item(&counts, &inf_only), None, "纯步兵威胁不造反坦克炮塔");
        // 只有载具威胁且无对应防御 → 造反坦克炮塔。
        let counts = own_counts(&obs_at(0, vec![cy.clone()], 5000), 0);
        let veh_only = DefenseThreat { infantry: 0, vehicles: 2, dir: (1, 0) };
        assert_eq!(bot.pick_defense_item(&counts, &veh_only), Some(ANTI_TANK_TURRET));
        // 已有炮塔但步兵威胁出现 → 补碉堡；相应防御已建则 None。
        let counts = own_counts(
            &obs_at(0, vec![cy, ev(21, 0, ANTI_TANK_TURRET, 14, 10)], 5000),
            0,
        );
        let mixed = DefenseThreat { infantry: 2, vehicles: 2, dir: (1, 0) };
        assert_eq!(bot.pick_defense_item(&counts, &mixed), Some(BUNKER));
    }

    #[test]
    fn master_threat_defense_builds_two_types_up_to_cap() {
        let mut bot = finished_bot(AiLevel::Master);
        let cy = || conyard_at(0, 0, 10, 10);
        let mixed = || vec![cy(), ev(98, 0, BARRACKS, 10, 15), ev(99, 0, MINER, 13, 12), ev(10, 1, INFANTRY, 16, 10), ev(11, 1, VEHICLE, 15, 10)];
        let o = obs_at(100, mixed(), 5000);
        let c = bot.on_observation(&o);
        // 1 步：先造克制最多的一类（1 步 1 载具 → 平手时按规则先碉堡）。
        assert!(c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER)), "{c:?}");
        let mut ents = mixed();
        ents.push(ev(20, 0, BUNKER, 14, 10));
        let mut o = obs_at(200, ents.clone(), 5000);
        o.entities.push(ev(21, 1, VEHICLE, 17, 12));
        let c = bot.on_observation(&o);
        assert!(!c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER || item == ANTI_TANK)), "冷却中不立刻发第二座");
        // 冷却结束仍受威胁 → 造第二种（反坦克炮塔）；此时总数 1 < 上限 2。
        let o = obs_at(600, ents, 5000);
        let c = bot.on_observation(&o);
        assert!(c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == ANTI_TANK)), "大师档威胁持续时补第二种防御：{c:?}");
    }

    #[test]
    fn threat_defense_placement_bias_toward_attack_direction() {
        let place_x = |enemy_x: i64| -> i64 {
            let mut bot = finished_bot(AiLevel::Weak);
            let _cy = conyard_at(0, 0, 10, 10);
            // 先在 tick 100 发起 Build 建立威胁方向。
            let _ = bot.on_observation(&base_with_enemy(100, 3000, vec![ev(10, 1, INFANTRY, enemy_x, 11)]));
            let o = base_with_enemy(120, 3000, vec![ev(10, 1, INFANTRY, enemy_x, 11)]);
            let _ = bot.on_observation(&o);
            let o = base_with_enemy(140, 3000, vec![ev(10, 1, INFANTRY, enemy_x, 11)]);
            let at = bot
                .candidate_at(&o, (10, 10), BUNKER, 0, 0);
            // 也验证候选确实在建造半径内（与引擎同口径的边到边距离 ≤ 8）。
            assert!(rects_within_radius(at.x, at.y, 1, 1, 10, 10, 3, 2, 8), "放置点应在建造半径内");
            i64::from(at.x)
        };
        let east = place_x(16);
        let west = place_x(4);
        assert!(east > west, "威胁在东侧时防御放置应更偏东：east={east} west={west}");
    }

    #[test]
    fn threat_damage_extends_defense_window() {
        let mut bot = finished_bot(AiLevel::Weak);
        let cy = || conyard_at(0, 0, 10, 10);
        // tick 100 看到敌人 → 威胁保持到 300。
        let _ = bot.on_observation(&base_with_enemy(100, 3000, vec![ev(10, 1, INFANTRY, 16, 10)]));
        assert_eq!(bot.defense_until, 300);
        // tick 150 己方建筑掉血（敌人已离开视野；直接注入最近伤害记录）→ 威胁保持到 350。
        bot.damage_taken.insert(1, vec![(150, 50)]);
        let o = obs_at(150, vec![cy(), ev(20, 0, BUNKER, 14, 10)], 3000);
        let _ = bot.on_observation(&o);
        assert!(bot.defense_until >= 350, "掉血延长防御窗口：{}", bot.defense_until);
    }


    #[test]
    fn threat_damage_alone_triggers_defense() {
        let mut bot = finished_bot(AiLevel::Weak);
        let o = obs_at(250, vec![conyard_at(0, 0, 10, 10), ev(98, 0, BARRACKS, 10, 15), ev(99, 0, MINER, 13, 12)], 3000);
        // 没有可见敌人，但刚掉血：damage_taken 本身应拉起威胁窗口并造防御。
        bot.damage_taken.insert(1, vec![(250, 50)]);
        let cmds = bot.on_observation(&o);
        assert!(bot.defense_until >= 450, "掉血本身应开启/延长威胁窗口：{}", bot.defense_until);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Build { item } if item == BUNKER)),
            "仅掉血也应触发守家防御：{cmds:?}"
        );
    }

    #[test]
    fn threat_defense_aborts_on_expiry_and_resumes_normal_order() {
        let mut bot = finished_bot(AiLevel::Weak);
        let cy = conyard_at(0, 0, 10, 10);
        // tick 100 受威胁 → 防御插队（正常建造序第 0 项是电厂，被暂时让位）。
        let c = bot.on_observation(&base_with_enemy(100, 3000, vec![ev(10, 1, INFANTRY, 16, 10)]));
        assert!(c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER)), "{c:?}");
        assert!(bot.defense_st.is_some());
        // 威胁过期（之后一直无敌人/无伤害），且 bunker 卡在生产队列里：应取消并收敛，
        // 不能永久卡住正常建造序。
        let mut o = obs_at(400, vec![cy.clone()], 3000);
        o.production = vec![queue_item(BUNKER, ProductionCategory::Defense, 100, 500_000)];
        let c = bot.on_observation(&o);
        assert!(
            c.iter().any(|x| matches!(x.kind, CommandKind::CancelProduction { .. })),
            "威胁过期应取消未完成的防御生产：{c:?}"
        );
        assert!(bot.defense_st.is_none(), "过期后防御阶段必须收敛");
        assert!(bot.next_defense > 400, "收敛后进入冷却");
        // 冷却结束后新的威胁可再次发起防御（阶段已真正释放，不是卡在旧防御上）。
        let c = bot.on_observation(&base_with_enemy(800, 3000, vec![ev(10, 1, INFANTRY, 16, 10)]));
        assert!(
            c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER)),
            "冷却后新威胁应能再次发起防御：{c:?}"
        );
    }

    #[test]
    fn threat_defense_aborts_when_conyard_lost() {
        let mut bot = finished_bot(AiLevel::Weak);
        let c = bot.on_observation(&base_with_enemy(100, 3000, vec![ev(10, 1, INFANTRY, 16, 10)]));
        assert!(c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER)));
        assert!(bot.defense_st.is_some());
        // 建造厂被打掉/在建：无法继续防御建造 → 必须收敛，不得永久卡死。
        let o = obs_at(110, vec![ev(10, 1, INFANTRY, 16, 10)], 3000);
        let _ = bot.on_observation(&o);
        assert!(bot.defense_st.is_none(), "建造厂丢失后防御阶段必须收敛");
        // 建造厂恢复后正常建造序可继续（stage 已走完的夹具此处只验证不发防御）。
        let o = base_with_enemy(500, 3000, vec![conyard_at(0, 0, 10, 10)]);
        let c = bot.on_observation(&o);
        assert!(!c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER || item == ANTI_TANK)));
    }

    #[test]
    fn threat_defense_timeout_converges_instead_of_stalling() {
        let mut bot = finished_bot(AiLevel::Weak);
        let cy = conyard_at(0, 0, 10, 10);
        let enemy = ev(10, 1, INFANTRY, 16, 10);
        let c = bot.on_observation(&base_with_enemy(100, 3000, vec![enemy.clone()]));
        assert!(c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER)));
        // 之后资金一直不够 / 指令一直被拒：超过 DEFENSE_STAGE_TIMEOUT 后必须放弃防御阶段。
        let mut cleared_at = None;
        for tick in 101..=900u64 {
            let o = base_with_enemy(tick, 0, vec![enemy.clone()]);
            let _ = bot.on_observation(&o);
            if bot.defense_st.is_none() && cleared_at.is_none() {
                cleared_at = Some(tick);
            }
            let _ = cy;
        }
        let t = cleared_at.expect("无限重试必须超时收敛");
        assert!(t <= 100 + 600, "应在超时窗口内收敛：{t}");
        assert!(bot.next_defense > t, "收敛后进入冷却");
    }

    #[test]
    fn threat_defense_placement_exhaustion_converges() {
        let mut bot = finished_bot(AiLevel::Weak);
        let cy = conyard_at(0, 0, 10, 10);
        let enemy = ev(10, 1, INFANTRY, 16, 10);
        let c = bot.on_observation(&base_with_enemy(100, 5000, vec![enemy.clone()]));
        assert!(c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER)));
        let mut cancelled = false;
        let mut cleared = false;
        for tick in 101..=2500u64 {
            // pending 永远存在（模拟 Place 一直被引擎拒绝），威胁持续。
            let mut o = base_with_enemy(tick, 5000, vec![enemy.clone()]);
            o.pending_placement = vec![BUNKER];
            let cmds = bot.on_observation(&o);
            if cmds.iter().any(|x| matches!(x.kind, CommandKind::CancelProduction { .. })) {
                cancelled = true;
                assert!(bot.defense_st.is_none(), "Place 耗尽取消后防御阶段必须收敛");
                cleared = true;
                break;
            }
            let _ = cy;
        }
        assert!(cancelled && cleared, "放置耗尽应取消生产并收敛，不得无限重建：{cleared}");
    }


    #[test]
    fn threat_defense_waits_for_core_order_and_first_miner() {
        // 核心建造序没走完 + 受威胁：不得插队防御（前期花钱会卡死经济）。
        let mut developing = OfficialBot::with_level_and_map(0, AiLevel::Weak, 64, 64);
        let o = base_with_enemy(100, 3000, vec![ev(10, 1, INFANTRY, 16, 10)]);
        let c = developing.on_observation(&o);
        assert!(
            !c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER || item == ANTI_TANK)),
            "核心建造序未完成不得造防御：{c:?}"
        );
        assert!(developing.defense_st.is_none());
        assert!(
            c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == POWER_PLANT)),
            "应继续正常建造序：{c:?}"
        );
        // 核心完成但还没有矿车（经济未建立）：同样先让矿车/经济优先，不造防御。
        let mut no_miner = finished_bot(AiLevel::Weak);
        let o = obs_at(
            100,
            vec![
                conyard_at(0, 0, 10, 10),
                ev(20, 0, WAR_FACTORY, 14, 16),
                ev(10, 1, INFANTRY, 16, 10),
            ],
            3000,
        );
        let c = no_miner.on_observation(&o);
        assert!(
            !c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER)),
            "没有矿车时不得把矿车钱花在防御上：{c:?}"
        );
        assert!(
            c.iter().any(|x| matches!(x.kind, CommandKind::Train { item } if item == MINER)),
            "应先出矿车建立经济：{c:?}"
        );
        // 有矿车后同一威胁才发起防御。
        let o = base_with_enemy(120, 3000, vec![ev(10, 1, INFANTRY, 16, 10)]);
        let c = no_miner.on_observation(&o);
        assert!(
            c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER)),
            "核心完成 + 已有矿车后应造防御：{c:?}"
        );
    }


    #[test]
    fn threat_defense_requires_completed_barracks() {
        let make = |with_barracks: bool, constructing: bool| {
            let mut ents = vec![
                conyard_at(0, 0, 10, 10),
                ev(99, 0, MINER, 13, 12),
                ev(10, 1, INFANTRY, 16, 10),
            ];
            if with_barracks {
                let mut b = ev(98, 0, BARRACKS, 10, 15);
                if constructing {
                    b.constructing = Some(protocol::ConstructionView { progress: 1, total: 2 });
                }
                ents.push(b);
            }
            obs_at(100, ents, 3000)
        };
        // 没有兵营：不得造防御。
        let mut bot = finished_bot(AiLevel::Weak);
        let c = bot.on_observation(&make(false, false));
        assert!(!c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER || item == ANTI_TANK)), "无兵营不得造防御：{c:?}");
        // 兵营在建：同样不得造防御。
        let mut bot = finished_bot(AiLevel::Weak);
        let c = bot.on_observation(&make(true, true));
        assert!(!c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER || item == ANTI_TANK)), "兵营未完成不得造防御：{c:?}");
        // 兵营完成：可以造防御。
        let mut bot = finished_bot(AiLevel::Weak);
        let c = bot.on_observation(&make(true, false));
        assert!(c.iter().any(|x| matches!(x.kind, CommandKind::Build { item } if item == BUNKER)), "兵营完成后应可造防御：{c:?}");
    }
}
