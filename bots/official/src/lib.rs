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
}

use items::*;

/// 官方 AI 难度。默认 [`AiLevel::Weak`]；菜单 / `official --level` 可选。
///
/// 四档共享同一套「观察 → 指令」公开协议，只改**建造序 / 经济目标 / 推线阈值 /
/// 目标选择 / 出兵节奏**，不碰引擎、不额外读状态——公平性红线不破。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiLevel {
    /// 新手：更晚出兵、添油进攻（仍正常造 2 台矿车与步兵/坦克交替）——给真人留出学习空间。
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
    /// 以及新手的 4 分钟首波延迟 + 每波最多 2 个添油。
    fn build_order(self) -> &'static [(ItemId, i64, u64)] {
        // 新手：两座电厂就够（精炼 60 + 兵营 30 + 车厂 60 = 150 ≤ 200），
        // 不建第三座冗余电厂。
        const ROOKIE: &[(ItemId, i64, u64)] = &[
            (POWER_PLANT, 600, 1),
            (REFINERY, 2000, 1),
            (BARRACKS, 500, 1),
            (POWER_PLANT, 600, 2),
            (WAR_FACTORY, 2000, 1),
        ];
        const STANDARD: &[(ItemId, i64, u64)] = &[
            (POWER_PLANT, 600, 1),
            (REFINERY, 2000, 1),
            (BARRACKS, 500, 1),
            (POWER_PLANT, 600, 2),
            (WAR_FACTORY, 2000, 1),
            // 冗余一座：被对手打掉一座电厂后仍不至于低电拖慢生产。
            (POWER_PLANT, 600, 3),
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

    /// 新手：首波延迟 tick（4 分钟），之前只在家防守。
    fn first_push_tick(self) -> u64 {
        match self {
            AiLevel::Rookie => 4_800,
            _ => 0,
        }
    }

    /// 新手：每波最多派几个单位（添油）；其它档不限。
    fn wave_size(self) -> usize {
        match self {
            AiLevel::Rookie => 2,
            _ => usize::MAX,
        }
    }

    /// 新手：两波之间的间隔 tick（45 秒）；其它档 0。
    fn wave_interval(self) -> u64 {
        match self {
            AiLevel::Rookie => 900,
            _ => 0,
        }
    }
}

/// 条目占地（与 `data/factions/first.toml` 对应；放置候选排序/居中用）。
fn footprint_of(item: ItemId) -> (i32, i32) {
    match item {
        CONYARD | REFINERY | WAR_FACTORY => (3, 2),
        MCV | POWER_PLANT | BARRACKS => (2, 2),
        _ => (1, 1),
    }
}

/// 矿车造价（`first.toml`）。
const MINER_COST: i64 = 1400;
/// 步兵 / 载具造价（`first.toml`）。
const INFANTRY_COST: i64 = 200;
const VEHICLE_COST: i64 = 700;

/// `Build` 探测间隔（tick）：发令后资金未按价扣除（前置未就绪/资金不足被拒）
/// 就按此间隔重试。
const PROBE_EVERY: u64 = 20;
/// 放置试投间隔（tick）与次数上限（超限回到探测态兜底重来——弱 AI 接受
/// 极小概率重复入队）。
const PLACE_EVERY: u64 = 10;
const PLACE_MAX: u32 = 40;
/// 生产完成估算余量（tick）。
const EST_MARGIN: u64 = 5;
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

/// 单阶段建造状态（官方 AI 的局部生产模型——观察面已含己方生产队列/完成未放置，
/// 但状态机仍按「确认入队 → pending 出现即放置 → 实体出现收敛」推进）。
#[derive(Debug)]
struct BuildStage {
    /// 已发 `Build` 的 tick（`None` = 未发/被拒已清零）。
    sent_at: Option<u64>,
    /// 扣款已被观察到 = 生产中。
    confirmed: bool,
    /// 生产完成估算 tick（满速 = 造价 tick；低电 ×4 = 生产地板 250‰ 口径）。
    ready_est: u64,
    /// 放置试投计数与下次试投 tick。
    place_attempts: u32,
    next_action: u64,
}

impl BuildStage {
    fn fresh() -> Self {
        BuildStage {
            sent_at: None,
            confirmed: false,
            ready_est: 0,
            place_attempts: 0,
            next_action: 0,
        }
    }
}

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
    /// 放置候选格游标（环绕基地的确定性格点序列）。
    cell_cursor: usize,
    /// Train / 部署 / 推进节流。
    next_train: u64,
    next_deploy: u64,
    next_push: u64,
    /// 上次推进的目标与队容（变化才重发 `Attack`，日志不刷屏）。
    push_target: Option<EntityId>,
    push_army_len: usize,
    /// 新手添油：已经派出去过的陆军单位 id（同一单位不重复派）。
    sent_wave: std::collections::BTreeSet<EntityId>,
    /// 最后一次见到的敌方格位（无敌可见时的推进退路；第一版全图可见少走）。
    last_enemy: Option<(i32, i32)>,
    /// 主对手顺序（按 slot 轮转的确定性排列；开局构建一次）。
    primary_order: Vec<PlayerId>,
    /// 当前主对手；出局后切下一个。
    primary: Option<PlayerId>,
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
        OfficialBot {
            player,
            level,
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
            cell_cursor: 0,
            next_train: 0,
            next_deploy: 0,
            next_push: 0,
            push_target: None,
            push_army_len: 0,
            sent_wave: std::collections::BTreeSet::new(),
            last_enemy: None,
            primary_order: Vec::new(),
            primary: None,
        }
    }

    /// 收一帧观察，产出本 tick 要发的指令（可多条；`seq` 严格递增）。
    pub fn on_observation(&mut self, obs: &Observation) -> Vec<PlayerCommand> {
        // 已出局（多席位模式）：不再发指令（引擎也会忽略，双保险）。
        if !obs.alive_players.is_empty() && !obs.alive_players.contains(&self.player) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let counts = own_counts(obs, self.player);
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

    /// 建造链：探测 `Build`（资金按价扣除确认）→ 到点环绕基地试 `Place`
    /// （实体出现收敛进下一阶段）；另含**低电应急补电厂**分支。
    fn tick_build(&mut self, obs: &Observation, counts: &Counts, out: &mut Vec<PlayerCommand>) {
        let order = self.level.build_order();
        let low_power = obs.economy.power_supply < obs.economy.power_demand;
        let building_busy = obs.production.iter().any(|q| {
            q.category == ProductionCategory::Building
        }) || !obs.pending_placement.is_empty();
        let in_power_stage = order
            .get(self.stage)
            .map(|(item, _, _)| *item == POWER_PLANT)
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
            let done = self.advance_stage(
                &mut st, POWER_PLANT, 600, need, obs, counts, out,
            );
            if done {
                self.power_st = None;
                self.power_need = 0;
            } else {
                self.power_st = Some(st);
                return; // 应急期间暂停正常建造序（建筑队列单槽）
            }
        }

        if self.stage < order.len() {
            let (item, cost, need) = order[self.stage];
            let mut st = std::mem::replace(&mut self.st, BuildStage::fresh());
            let done = self.advance_stage(&mut st, item, cost, need, obs, counts, out);
            if done {
                self.stage += 1;
                self.st = BuildStage::fresh();
            } else {
                self.st = st;
            }
            return;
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
            let cost = match item {
                BARRACKS => 500,
                WAR_FACTORY => 2_000,
                POWER_PLANT => 600,
                _ => 0,
            };
            let done = self.advance_stage(&mut st, item, cost, self.expand_need, obs, counts, out);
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
            || obs.economy.funds < EXPAND_FUNDS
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
        let (candidate, demand) = if counts.get(BARRACKS) < cap_b {
            (BARRACKS, 30)
        } else if counts.get(WAR_FACTORY) < cap_f {
            // 大师第二车厂至少等陆军 6 个；中档没有第二车厂。
            if self.level == AiLevel::Master
                && counts.get(WAR_FACTORY) >= 1
                && army < EXPAND_FACTORY2_ARMY
            {
                return None;
            }
            (WAR_FACTORY, 60)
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
        let funds = obs.economy.funds;
        match (st.sent_at, st.confirmed) {
            (None, _) => {
                if obs.tick >= st.next_action && has_conyard && funds >= cost {
                    out.push(self.cmd(obs.tick, CommandKind::Build { item }));
                    st.sent_at = Some(obs.tick);
                    st.next_action = obs.tick + PROBE_EVERY;
                }
            }
            (Some(sent), false) => {
                // 确认口径（渐进扣款后）：**看自己的生产队列/待放置**，而不是看扣款。
                // 观察面的 `production` / `pending_placement` 是服务端权威字段。
                let pending_now = obs.pending_placement.iter().any(|i| *i == item);
                let seen = obs.production.iter().any(|q| q.item == item)
                    || pending_now
                    || counts.get(item) >= need;
                if seen {
                    st.confirmed = true;
                    if pending_now {
                        // 已完成待放置：下一 tick 就能放，不再等生产完成估算。
                        st.ready_est = obs.tick;
                    } else {
                        // 估算与当前全局速率一致：充足档 4× → cost/4 tick；
                        // 低电地板（250‰×4 = 1000‰）→ cost tick。
                        let powered = obs.economy.power_supply >= obs.economy.power_demand;
                        let speed_ticks = (if powered { (cost + 3) / 4 } else { cost }) as u64;
                        st.ready_est = sent + speed_ticks + EST_MARGIN;
                    }
                } else if obs.tick >= st.next_action {
                    // 视为被拒（建造厂在建/资金不足）→ 重新探测。
                    st.sent_at = None;
                    st.next_action = obs.tick + PROBE_EVERY;
                }
            }
            (Some(_), true) => {
                if st.place_attempts >= PLACE_MAX {
                    // 兜底重来（弱 AI：可能重复入队，可接受）。
                    *st = BuildStage::fresh();
                    st.next_action = obs.tick + PROBE_EVERY;
                } else if (obs.pending_placement.iter().any(|i| *i == item)
                    || obs.tick >= st.ready_est)
                    && obs.tick >= st.next_action
                {
                    let at = self.next_cell(self.base_anchor(obs), item);
                    out.push(self.cmd(obs.tick, CommandKind::Place { item, at }));
                    st.place_attempts += 1;
                    st.next_action = obs.tick + PLACE_EVERY;
                }
            }
        }
        false
    }

    /// 训练：前 2 台矿车优先保经济；之后按“当前是否卡钱”决定：
    /// - 卡钱（资金低于 MINER_COST + 缓冲）→ 优先补矿车；
    /// - 不卡钱 → 优先作战单位；额外矿车等经济压力出现再补。
    ///
    /// 这样中/大师不会因为盲目补第 3/4 台矿车而把早期部队拖空，也不会在
    /// 资金紧绷时只出兵、经济永远起不来。
    fn tick_train(&mut self, obs: &Observation, counts: &Counts, out: &mut Vec<PlayerCommand>) {
        if obs.tick < self.next_train {
            return;
        }
        let funds = obs.economy.funds;
        // 队列非空时不再下单：渐进扣款下排队条目会持续扣钱，弱 AI 若狂点会把资金
        // 排空（队列停滞），连「先出矿车」都做不到——一次只造一个最稳。
        let infantry_busy =
            obs.production.iter().any(|q| q.category == ProductionCategory::Infantry);
        let vehicle_busy =
            obs.production.iter().any(|q| q.category == ProductionCategory::Vehicle);
        let miner_target = self.level.miner_target() as u64;
        let army = counts.get(INFANTRY) + counts.get(VEHICLE);
        // 经济压力阈值：低于“一台矿车 + 一点训练余量”就视为卡钱。
        // 与等级无关——弱版目标本身就是 2 台，不会触发额外矿车。
        let cash_tight = funds < MINER_COST + 400;
        let early_miner_goal = miner_target.min(2);
        let want_miner = counts.get(MINER) < early_miner_goal
            || (counts.get(MINER) < miner_target && cash_tight);

        // ① 矿车（Train Vehicle：战车工厂产载具类）。
        if counts.get(WAR_FACTORY) > 0
            && want_miner
            && !vehicle_busy
            && funds >= MINER_COST + 200
        {
            out.push(self.cmd(obs.tick, CommandKind::Train { item: MINER }));
            self.next_train = obs.tick + TRAIN_EVERY;
            return;
        }
        // ② 军备：正在等矿车钱时留出预算，避免把最后一点钱拿去出兵；
        //    不卡钱时正常攒兵（额外矿车让位给作战单位）。
        let reserve = if want_miner { MINER_COST + 200 } else { 800 };
        let (item, cost, ok) = if army % 2 == 0 {
            (INFANTRY, INFANTRY_COST, counts.get(BARRACKS) > 0 && !infantry_busy)
        } else {
            (VEHICLE, VEHICLE_COST, counts.get(WAR_FACTORY) > 0 && !vehicle_busy)
        };
        if ok && funds >= cost + reserve {
            out.push(self.cmd(obs.tick, CommandKind::Train { item }));
            self.next_train = obs.tick + TRAIN_EVERY;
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

    /// 推进：攒队后向**观察到的**最近敌方实体 `Attack`（交战系统自行追击开火）；
    /// 目标死亡/队容变化才重发（刷新间隔兜底）。
    fn tick_push(&mut self, obs: &Observation, counts: &Counts, out: &mut Vec<PlayerCommand>) {
        if self.level == AiLevel::Rookie {
            self.tick_push_rookie(obs, out);
            return;
        }
        let army: Vec<EntityId> = obs
            .entities
            .iter()
            .filter(|e| e.owner == self.player && (e.kind == INFANTRY || e.kind == VEHICLE))
            .map(|e| e.id)
            .collect();
        // 5 席（多席位）早一点推线：基地到对手更远，等 3 个单位时对手已经成型。
        let push_min = if obs.alive_players.len() > 2 {
            2
        } else {
            self.level.push_min() as u64
        };
        if counts.get(INFANTRY) + counts.get(VEHICLE) < push_min {
            self.push_target = None;
            return;
        }
        // 主对手：开局按 slot 轮转排序（FFA 不再全员挤同一家）；出局即切下一个。
        if self.primary_order.is_empty() {
            self.primary_order = enemy_primary_order(obs, self.player);
        }
        self.refresh_primary(obs);
        let Some(primary) = self.primary else {
            self.push_target = None;
            return;
        };
        let anchor = self.last_enemy.unwrap_or_else(|| self.base_anchor(obs));
        // 中/大师：优先锁定**主对手**的作战单位（步兵/载具），没有单位才打建筑/矿车；
        // 弱版维持「主对手最近的实体」。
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
                // 目标还活着且队容没变 → 不重发（保留原目标，避免每 tick 换最近目标
                // 的抖动；射程内路过的敌人由引擎「顺手还击」处理）。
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
                // 无敌可见：向最后敌位 `Move`（真雾战后生效；第一版全图可见少走）。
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

    /// 新手添油：首波延迟 4 分钟；之后每 45 秒派最多 2 个**尚未派出过**的陆军，
    /// 不再全体压上。目标选择沿用弱版（主对手最近的实体）。
    fn tick_push_rookie(&mut self, obs: &Observation, out: &mut Vec<PlayerCommand>) {
        if obs.tick < self.level.first_push_tick() {
            return;
        }
        if obs.tick < self.next_push {
            return;
        }
        // 先推进波次计时：即使本波没兵/没目标，也要等下一个间隔再试。
        self.next_push = obs.tick + self.level.wave_interval();
        let mut army: Vec<EntityId> = obs
            .entities
            .iter()
            .filter(|e| e.owner == self.player && (e.kind == INFANTRY || e.kind == VEHICLE))
            .map(|e| e.id)
            .collect();
        army.sort_unstable();
        if army.len() < self.level.push_min() {
            return;
        }
        let wave: Vec<EntityId> = army
            .into_iter()
            .filter(|id| !self.sent_wave.contains(id))
            .take(self.level.wave_size())
            .collect();
        if wave.is_empty() {
            return;
        }
        if self.primary_order.is_empty() {
            self.primary_order = enemy_primary_order(obs, self.player);
        }
        self.refresh_primary(obs);
        let Some(primary) = self.primary else {
            return;
        };
        let anchor = self.last_enemy.unwrap_or_else(|| self.base_anchor(obs));
        let target = obs
            .entities
            .iter()
            .filter(|e| e.owner == primary && is_enemy(obs, self.player, e.owner))
            .min_by_key(|e| {
                (e.pos_x - i64::from(anchor.0) * COORD_SCALE).abs()
                    + (e.pos_y - i64::from(anchor.1) * COORD_SCALE).abs()
            })
            .map(|e| (e.id, grid_of(e)));
        let Some((target_id, cell)) = target else {
            return;
        };
        self.last_enemy = Some(cell);
        for id in &wave {
            self.sent_wave.insert(*id);
        }
        out.push(self.cmd(
            obs.tick,
            CommandKind::Attack { units: wave, target: target_id },
        ));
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

    /// 放置候选格：以建造厂**中心**为原点、按建筑占地中心偏移生成对称候选
    /// 网格（不同 footprint 宽度导致锚点偏移不齐，不能直接对锚点套同一偏移），
    /// 按「建筑中心到地图中心距离」排序；平局用朝向地图中心的归一化偏移
    /// `(oy, ox)` 决胜——点对称/左右镜像地图上两侧会选出互为镜像的候选。
    /// 地形/占地非法的格由引擎拒绝（保留待放条目），换格重试即收敛。
    fn next_cell(&mut self, (ax, ay): (i32, i32), item: ItemId) -> GridPos {
        let (fw, fh) = footprint_of(item);
        let (cw, ch) = footprint_of(CONYARD);
        if self.map_w == 0 || self.map_h == 0 {
            // 地图尺寸未知的夹具退化：锚点周围 ±6 步长 2 的候选。
            let mut cells: Vec<(i32, i32)> = Vec::new();
            for dy in -3i32..=3 {
                for dx in -3i32..=3 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    cells.push((ax + dx * 2, ay + dy * 2));
                }
            }
            cells.sort_by_key(|&(x, y)| ((x - ax).abs() + (y - ay).abs(), y, x));
            let (x, y) = cells[self.cell_cursor % cells.len()];
            self.cell_cursor += 1;
            return GridPos { x, y };
        }
        let bcx2 = 2 * i64::from(ax) + i64::from(cw);
        let bcy2 = 2 * i64::from(ay) + i64::from(ch);
        let w = i64::from(self.map_w);
        let h = i64::from(self.map_h);
        // 候选中心相对建造厂中心的偏移（×2 坐标）：奇偶性与 footprint 宽度差一致，
        // 范围对称（±16 / ±15），保证镜像格总是成对出现。
        let offs = |diff: i64| -> Vec<i64> {
            let p = diff.rem_euclid(2);
            let hi = if p == 0 { 16 } else { 15 };
            let mut v = Vec::new();
            let mut d = -hi;
            while d <= hi {
                v.push(d);
                d += 2;
            }
            v
        };
        let x_offs = offs(i64::from(fw - cw));
        let y_offs = offs(i64::from(fh - ch));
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
                // 排除与己方建造厂重叠的格。
                let overlap = nx < i64::from(ax) + i64::from(cw)
                    && nx + i64::from(fw) > i64::from(ax)
                    && ny < i64::from(ay) + i64::from(ch)
                    && ny + i64::from(fh) > i64::from(ay);
                if overlap {
                    continue;
                }
                cells.push((nx as i32, ny as i32, ox, oy));
            }
        }
        if cells.is_empty() {
            return GridPos { x: ax, y: ay };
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
        let (x, y, _, _) = cells[self.cell_cursor % cells.len()];
        self.cell_cursor += 1;
        GridPos { x, y }
    }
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

/// 敌方主对手顺序：所有可见/存活的非己方、非盟友席位，按 `player` 轮转。
/// 确定性（同 slot 同顺序），不是每 tick 随机。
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
    let mut out: Vec<PlayerId> = seats.into_iter().collect();
    if !out.is_empty() {
        let k = player as usize % out.len();
        out.rotate_left(k);
    }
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
        }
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
        for level in [AiLevel::Rookie, AiLevel::Weak, AiLevel::Medium, AiLevel::Master] {
            let mut supply = 0i64;
            let mut demand = 0i64;
            for (item, _, _) in level.build_order() {
                match *item {
                    POWER_PLANT => supply += 100,
                    REFINERY => demand += 60,
                    BARRACKS => demand += 30,
                    WAR_FACTORY => demand += 60,
                    _ => {}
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
    fn test_primary_order_rotates_by_slot() {
        let obs = Observation {
            tick: 0,
            you: 0,
            entities: vec![],
            economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
            production: vec![],
            pending_placement: vec![],
            ore: vec![],
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![],
            alive_players: vec![0, 1, 2, 3, 4],
            eliminated: vec![],
        };
        assert_eq!(enemy_primary_order(&obs, 0), vec![1, 2, 3, 4]);
        assert_eq!(enemy_primary_order(&obs, 1), vec![2, 3, 4, 0]);
        assert_eq!(enemy_primary_order(&obs, 4), vec![0, 1, 2, 3]);

        let mut one_v_four = obs.clone();
        one_v_four.allies = vec![2, 3, 4];
        assert_eq!(enemy_primary_order(&one_v_four, 1), vec![0]);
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
        };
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
        };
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
        };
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
        };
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
        };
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
        assert_eq!(AiLevel::Rookie.first_push_tick(), 4_800);
        assert_eq!(AiLevel::Rookie.wave_size(), 2);
        assert_eq!(AiLevel::Rookie.wave_interval(), 900);
    }

    #[test]
    fn rookie_build_order_has_two_power_plants() {
        let order = AiLevel::Rookie.build_order();
        assert_eq!(order.len(), 5, "新手不建第三座冗余电厂");
        assert_eq!(
            order.iter().filter(|(item, _, _)| *item == POWER_PLANT).count(),
            2,
            "两座电厂足够：150 需求 ≤ 200 供电"
        );
        assert!(
            order.iter().any(|(item, _, _)| *item == WAR_FACTORY),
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

        // ② 已有 2 台矿车、1 个步兵（奇数队容）→ 出载具（坦克），不能卡住。
        let obs = obs_at(
            1000,
            vec![
                ev(0, 0, CONYARD, 10, 10),
                ev(1, 0, BARRACKS, 12, 10),
                ev(2, 0, WAR_FACTORY, 14, 10),
                ev(3, 0, MINER, 10, 12),
                ev(4, 0, MINER, 10, 13),
                ev(5, 0, INFANTRY, 11, 12),
            ],
            5_000,
        );
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == VEHICLE)),
            "奇数队容时新手应训练载具（坦克）：{cmds:?}"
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
                ev(6, 0, INFANTRY, 11, 13),
            ],
            5_000,
        );
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == INFANTRY)),
            "偶数队容时新手应训练步兵：{cmds:?}"
        );

        // ④ 还没造车厂、只有 1 个步兵（奇数队容）：不能继续把矿车预算花在步兵上。
        let obs = obs_at(
            1000,
            vec![
                ev(0, 0, CONYARD, 10, 10),
                ev(1, 0, BARRACKS, 12, 10),
                ev(5, 0, INFANTRY, 11, 12),
            ],
            5_000,
        );
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie);
        bot.stage = bot.level.build_order().len();
        let cmds = bot.on_observation(&obs);
        assert!(
            !cmds.iter().any(|c| matches!(c.kind, CommandKind::Train { item } if item == INFANTRY)),
            "无车厂/无矿车时不能继续造步兵把矿车钱花光：{cmds:?}"
        );
    }

    /// 新手添油：4 分钟前不主动进攻；之后每 45 秒派最多 2 个**未派出过**的单位。
    #[test]
    fn rookie_waits_then_trickles_two_units_per_wave() {
        let entities = vec![
            ev(0, 0, CONYARD, 10, 10),
            ev(1, 0, BARRACKS, 12, 10),
            ev(2, 0, WAR_FACTORY, 14, 10),
            ev(10, 0, INFANTRY, 11, 11),
            ev(11, 0, INFANTRY, 11, 12),
            ev(12, 0, INFANTRY, 11, 13),
            ev(13, 0, INFANTRY, 11, 14),
            ev(99, 1, CONYARD, 30, 30),
        ];
        let attacks = |cmds: &[PlayerCommand]| -> Vec<(Vec<EntityId>, EntityId)> {
            cmds.iter()
                .filter_map(|c| match &c.kind {
                    CommandKind::Attack { units, target } => Some((units.clone(), *target)),
                    _ => None,
                })
                .collect()
        };
        let mut bot = OfficialBot::with_level(0, AiLevel::Rookie);
        bot.stage = bot.level.build_order().len();

        let cmds = bot.on_observation(&obs_at(1000, entities.clone(), 5_000));
        assert!(attacks(&cmds).is_empty(), "4 分钟前不主动进攻：{cmds:?}");

        let cmds = bot.on_observation(&obs_at(4_800, entities.clone(), 5_000));
        let a = attacks(&cmds);
        assert_eq!(a.len(), 1, "首波一条 Attack：{cmds:?}");
        assert_eq!(a[0], (vec![10, 11], 99), "首波派最低 id 的 2 个");

        let cmds = bot.on_observation(&obs_at(4_890, entities.clone(), 5_000));
        assert!(attacks(&cmds).is_empty(), "波间隔内不重复派：{cmds:?}");

        let cmds = bot.on_observation(&obs_at(5_700, entities.clone(), 5_000));
        let a = attacks(&cmds);
        assert_eq!(a.len(), 1, "第二波一条 Attack：{cmds:?}");
        assert_eq!(a[0], (vec![12, 13], 99), "第二波派下一批 2 个，不重复 10/11");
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
}
