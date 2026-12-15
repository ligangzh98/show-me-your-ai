//! 规约 M1-UNIT mine 1/3 + 附录用例 12：矿车 `MineOre` 自动行为与干预边界
//! （Task 10；终审第二波改为**真实行程**）。
//!
//! 用例（规约「mine_ore.rs 矿车自动行为」）：
//! 1. `test_miner_auto_mine_when_no_override`：自动寻矿、**沿路径真实移动**、
//!    采集、满载返精炼厂卸货、回矿（经济结果 + 位置推进钉死）。
//! 2. `test_miner_explicit_move_command_override_auto_mine`：显式移动指令 → 退出自动
//!    采矿（附录用例 12 前半：接管退出）；`Stop` 同规。
//! 3. `test_miner_resume_auto_mine_after_mine_command`：`Mine` 指令 → 恢复自动
//!    （附录用例 12 后半）。
//! 补（决议 5）：`test_ore_reserve_depletes_and_stops_when_empty`（储量递减/采空停采）、
//! 卸货 `funds +=` 断言（用例 1/3 钉死经济结果）、
//! `test_multi_miner_competition_entity_id_order`（多矿车 tie-break `EntityId` 升序）、
//! `test_unreachable_ore_skipped_and_all_unreachable_stops`（不可达语义：
//! 跳过不可达候选 / 全部不可达 = Idle 不采，绝不远程采集）、
//! `test_real_map_ore_can_be_mined_out`（成功标准 7 下半：矿量缩小的一次性验证——
//! 真实地图上确实能采到 0 并停采）。
//!
//! 测度断言**状态转移、真实位置推进与经济结果**（位置推进由 `step_movement`
//! 驱动；`tick_econ` 与 `Engine::step` 同序：先移动后矿车状态机）。
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTreeMap`，时间只用逻辑 tick。

use std::collections::BTreeMap;

use engine::{
    apply_miner_order, hash_state, initial_miner_state, step_movement, tick_miners, CmdError,
    CommandKind, Engine, EngineConfig, Entity, EntityId, Fixed, GridPos, ItemId, MapData, MapState,
    MineOreDef, MinerPhase, MinerState, MoveIntegrator, PlayerCommand, PlayerId, PlayerState,
    RngState, Ruleset, Session, WorldState, COORD_SCALE,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");
const DUEL_64_TOML: &str = include_str!("../../../../data/maps/duel_64.toml");

/// 条目 ID 口径（与 `data/factions/first.toml` 一致）。
const MINER: ItemId = 5;
const REFINERY: ItemId = 4;
const INFANTRY: ItemId = 8;

/// 数据表口径（钉死 first.toml 的矿车能力值；改动 = 规则破坏性变更）。
/// 载量 300 / 每 tick 采 5 → 满载 60 tick（3 秒），矿车会在矿区停一会再走。
const CAPACITY: u32 = 300;
const RATE: u32 = 5;
/// 矿车速度 128 Q10 = 0.125 格/tick → 正交 1 格 = 8 tick（真实行程断言口径）。
const TICKS_PER_GRID: usize = 8;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应可加载")
}

/// 实体构造（`pos` = 占地矩形左上角格；矿车态显式传入）。
fn ent(
    id: EntityId,
    owner: PlayerId,
    kind: ItemId,
    gx: i64,
    gy: i64,
    miner: Option<MinerState>,
) -> Entity {
    Entity {
        id,
        owner,
        kind,
        pos_x: Fixed(gx * COORD_SCALE),
        pos_y: Fixed(gy * COORD_SCALE),
        hp: 600,
        move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
        order: None,
        move_target: None,
        attack_target: None,
        attack_cooldown: 0,
        auto_attack: false,
        repairing: false,
        deploy: None,
        miner,
    }
}

/// 矿车（不变量建立点：`initial_miner_state` ⟺ `mine_ore` 能力）。
fn miner_ent(id: EntityId, owner: PlayerId, gx: i64, gy: i64) -> Entity {
    let r = rules();
    ent(id, owner, MINER, gx, gy, initial_miner_state(&r.items[&MINER]))
}

fn refinery_ent(id: EntityId, owner: PlayerId, gx: i64, gy: i64) -> Entity {
    ent(id, owner, REFINERY, gx, gy, None)
}

fn ore_of(cells: &[((i32, i32), u32)]) -> BTreeMap<(i32, i32), u32> {
    cells.iter().copied().collect()
}

/// 世界：单席位（资金显式）、实体表、稀疏矿脉储量（`w = h = 0` = 无界全可走，
/// 单位测试不需要地形墙）。
fn world(funds: i64, entities: Vec<Entity>, ore: BTreeMap<(i32, i32), u32>) -> WorldState {
    world_with_map(
        funds,
        entities,
        MapState::new(0, 0, Vec::new(), ore),
    )
}

/// 世界（显式地图：可走层 + 稀疏矿脉储量）。
fn world_with_map(funds: i64, entities: Vec<Entity>, map: MapState) -> WorldState {
    let mut ents = BTreeMap::new();
    for e in entities {
        ents.insert(e.id, e);
    }
    let mut players = BTreeMap::new();
    players.insert(0, PlayerState { funds });
    WorldState {
        tick: 0,
        rng: RngState(0),
        players,
        queues: BTreeMap::new(),
        entities: ents,
        map,
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 0,
    }
}

/// 引擎同序推进一 tick（② 先 `step_movement` 后 `tick_miners`——真实行程到达判定
/// 读到本 tick 推进后的位置）。
fn tick_econ(w: &mut WorldState, r: &Ruleset) {
    step_movement(w, r);
    tick_miners(w, r);
}

/// 跑至多 `budget` 个 tick 直到谓词成立（先查后跑）；返回谓词是否成立。
fn run_until(
    w: &mut WorldState,
    r: &Ruleset,
    budget: usize,
    pred: impl Fn(&WorldState) -> bool,
) -> bool {
    for _ in 0..budget {
        if pred(w) {
            return true;
        }
        tick_econ(w, r);
    }
    pred(w)
}

fn miner_state(w: &WorldState, id: EntityId) -> MinerState {
    w.entities[&id].miner.expect("矿车必有 MinerState")
}

/// 全可走层 + 指定不可走格（行主序索引 `y*w+x`）。
fn walk_map(w: u32, h: u32, blocked: &[(i32, i32)], ore: BTreeMap<(i32, i32), u32>) -> MapState {
    let mut cells = vec![1u8; (w * h) as usize];
    for &(x, y) in blocked {
        cells[(y as u32 * w + x as u32) as usize] = 0;
    }
    MapState::new(w, h, cells, ore)
}

// ===========================================================================
// 规约 M1-UNIT mine 1/3-①：自动寻矿 → 真实行程 → 采集满载 → 返精炼卸货 → 回矿
// ===========================================================================

/// 矿车开启 `MineOre` 自动（无 override）：就近寻矿、沿路径真实移动（位置推进）、
/// 逐 tick 采集（矿脉精确递减）、满载自动返精炼、卸货 `funds += 满载量`、
/// 卸完自动回矿——闭环跑到第二轮。
#[test]
fn test_miner_auto_mine_when_no_override() {
    let r = rules();
    // 矿车 (0,0)、自有精炼 (10,0)、单矿格 (2,0) 储量 10_000（足够两轮满载）。
    let mut w = world(
        1_000,
        vec![miner_ent(1, 0, 0, 0), refinery_ent(2, 0, 10, 0)],
        ore_of(&[((2, 0), 10_000)]),
    );

    // 初态：自动开启（无接管）、空载、Idle 待寻矿。
    let st = miner_state(&w, 1);
    assert!(!st.override_active, "默认自动采矿（无接管）");
    assert_eq!((st.load, st.phase, st.target_ore), (0, MinerPhase::Idle, None));

    // 自动就近寻矿：目标 = 唯一矿格 (2,0)，进入真实行程（设 move_target）。
    tick_miners(&mut w, &r);
    let st = miner_state(&w, 1);
    assert_eq!(st.target_ore, Some((2, 0)), "自动就近寻矿");
    assert_eq!(st.phase, MinerPhase::TravelingToOre, "按路径前往矿格");
    assert_eq!(
        w.entities[&1].move_target,
        Some(GridPos { x: 2, y: 0 }),
        "行程目标写进 move_target（由移动积分器推进）"
    );

    // 真实行程：8 tick = 1 格，位置随行程推进（观感与逻辑一致）。
    for _ in 0..TICKS_PER_GRID {
        tick_econ(&mut w, &r);
    }
    assert_eq!(
        (w.entities[&1].pos_x, w.entities[&1].pos_y),
        (Fixed(COORD_SCALE), Fixed(0)),
        "真实行程：8 tick 推进 1 格"
    );

    // 到达矿格（位置精确落在格锚点）→ 开采。
    assert!(
        run_until(&mut w, &r, 50, |w| miner_state(w, 1).phase == MinerPhase::Mining),
        "必须沿路径到达矿格开始采集"
    );
    assert_eq!(
        (w.entities[&1].pos_x, w.entities[&1].pos_y),
        (Fixed(2 * COORD_SCALE), Fixed(0)),
        "到达 = 位置落在目标矿格锚点"
    );

    // 采集：逐 tick 满 RATE 入载，矿脉储量同步精确递减（不再生）。
    let (load0, ore0) = (miner_state(&w, 1).load, w.map.ore_amounts[&(2, 0)]);
    tick_miners(&mut w, &r);
    assert_eq!(miner_state(&w, 1).load - load0, RATE, "每 tick 采集量 = amount_per_tick");
    assert_eq!(ore0 - w.map.ore_amounts[&(2, 0)], RATE, "矿脉储量逐 tick 递减");

    // 满载自动返精炼（真实行程：目标 = 精炼厂锚点，位置随行程推进）。
    assert!(
        run_until(&mut w, &r, 100, |w| {
            miner_state(w, 1).phase == MinerPhase::TravelingToRefinery
        }),
        "满载必须自动返精炼"
    );
    assert_eq!(miner_state(&w, 1).load, CAPACITY, "满载 = capacity");
    assert_eq!(miner_state(&w, 1).target_refinery, Some(2), "目标 = 精炼厂 EntityId");
    assert_eq!(
        w.entities[&1].move_target,
        Some(GridPos { x: 10, y: 0 }),
        "返程目标写进 move_target"
    );
    let px = w.entities[&1].pos_x;
    tick_econ(&mut w, &r);
    assert!(w.entities[&1].pos_x > px, "返程位置必须真实推进");

    // 卸货：funds += 满载量（1 矿量 = 1 资金）；载量清零；下一 tick 自动回矿。
    assert!(run_until(&mut w, &r, 200, |w| w.players[&0].funds > 1_000), "卸货必须入账");
    assert_eq!(w.players[&0].funds, 1_000 + i64::from(CAPACITY), "卸货 funds += 满载量");
    assert_eq!(miner_state(&w, 1).load, 0, "卸货后载量清零");
    assert_eq!(
        (w.entities[&1].pos_x, w.entities[&1].pos_y),
        (Fixed(10 * COORD_SCALE), Fixed(0)),
        "到达精炼厂 = 位置落在其锚点格"
    );
    tick_econ(&mut w, &r); // Idle 重评 → 选矿
    let st = miner_state(&w, 1);
    assert_eq!(st.target_ore, Some((2, 0)), "卸完自动回矿");
    assert_eq!(st.phase, MinerPhase::TravelingToOre);

    // 闭环第二轮：再采再卸，funds 累计 2 × capacity、矿脉精确扣减 2 × capacity。
    assert!(
        run_until(&mut w, &r, 400, |w| w.players[&0].funds >= 1_000 + 2 * i64::from(CAPACITY)),
        "自动循环必须闭合到第二轮卸货"
    );
    assert_eq!(w.players[&0].funds, 1_000 + 2 * i64::from(CAPACITY));
    assert_eq!(w.map.ore_amounts[&(2, 0)], 10_000 - 2 * CAPACITY, "矿脉扣减 = 总采集量");
}

// ===========================================================================
// 规约 M1-UNIT mine 2/3 + 附录用例 12 前半：显式指令接管退出（方案 A）
// ===========================================================================

/// Bot 下发移动指令 → 矿车退出自动采矿（`miner_override = true`、自动工作状态清除、
/// 载量保留）；接管 = 自动行为完全冻结。`Stop` 同 `Move`。**引擎不得拒绝合法移动指令**。
#[test]
fn test_miner_explicit_move_command_override_auto_mine() {
    let r = rules();
    let mut w = world(
        1_000,
        vec![
            miner_ent(1, 0, 0, 0),
            refinery_ent(2, 0, 10, 0),
            ent(9, 0, INFANTRY, 5, 5, None),
        ],
        ore_of(&[((2, 0), 10_000)]),
    );
    // 先跑进自动（已采到部分载量）。
    assert!(
        run_until(&mut w, &r, 80, |w| {
            let st = miner_state(w, 1);
            st.phase == MinerPhase::Mining && st.load >= RATE
        }),
        "起点 = 自动采矿中且已有载量"
    );

    // 显式移动指令必须被接受（合法指令不得拒绝），且接管退出自动。
    apply_miner_order(&mut w, &r, 1, &CommandKind::Move { units: vec![], to: GridPos { x: 9, y: 9 } })
        .expect("引擎不得拒绝合法移动指令");
    let st = miner_state(&w, 1);
    assert!(st.override_active, "Move → miner_override = true（方案 A 接管）");
    assert_eq!(
        (st.phase, st.target_ore, st.target_refinery),
        (MinerPhase::Idle, None, None),
        "自动工作状态清除"
    );
    assert!(st.load > 0, "载量保留（物理存在，不随接管清零）");

    // 接管 = 自动行为完全挂起：tick_miners 不得触碰其任何权威状态（哈希不动、不入账）。
    let h = hash_state(&w);
    for _ in 0..30 {
        tick_miners(&mut w, &r);
    }
    assert_eq!(hash_state(&w), h, "override 矿车必须被 tick_miners 冻结");
    assert_eq!(w.players[&0].funds, 1_000, "接管期间不得卸货入账");

    // `Stop` 同 `Move`（方案 A：同样接管退出）。
    apply_miner_order(&mut w, &r, 1, &CommandKind::Mine { units: vec![], target: None }).expect("Mine 应接受");
    for _ in 0..3 {
        tick_econ(&mut w, &r);
    }
    apply_miner_order(&mut w, &r, 1, &CommandKind::Stop { units: vec![] }).expect("Stop 应接受");
    assert!(miner_state(&w, 1).override_active, "Stop 同 Move：接管退出自动");
    let h = hash_state(&w);
    tick_miners(&mut w, &r);
    assert_eq!(hash_state(&w), h, "Stop 后同样冻结");

    // 边界：无 MineOre 能力实体对采矿层透明（Ok 无副作用）；未知实体报 NoSuchEntity。
    let h = hash_state(&w);
    apply_miner_order(&mut w, &r, 9, &CommandKind::Move { units: vec![], to: GridPos { x: 1, y: 1 } })
        .expect("非矿车对采矿层透明，不得报错");
    assert_eq!(hash_state(&w), h, "透明指令不得改状态");
    assert_eq!(
        apply_miner_order(&mut w, &r, 42, &CommandKind::Stop { units: vec![] }),
        Err(CmdError::NoSuchEntity { id: 42 }),
        "未知实体必须报错"
    );
}

// ===========================================================================
// 规约 M1-UNIT mine 3/3 + 附录用例 12 后半：Mine 指令恢复自动
// ===========================================================================

/// 下发 `Mine` 指令 → 恢复自动采矿（解除接管、重新就近寻矿），载量保留、
/// 自动闭环继续并完成卸货入账。
#[test]
fn test_miner_resume_auto_mine_after_mine_command() {
    let r = rules();
    let mut w = world(
        1_000,
        vec![miner_ent(1, 0, 0, 0), refinery_ent(2, 0, 10, 0)],
        ore_of(&[((2, 0), 10_000)]),
    );
    // 半途接管：采到部分载量后收移动指令。
    assert!(
        run_until(&mut w, &r, 80, |w| {
            let st = miner_state(w, 1);
            st.phase == MinerPhase::Mining && st.load >= RATE
        }),
        "起点 = 已采到部分矿"
    );
    apply_miner_order(&mut w, &r, 1, &CommandKind::Move { units: vec![], to: GridPos { x: 6, y: 6 } })
        .expect("移动应接受");
    let load = miner_state(&w, 1).load;

    // `Mine` 恢复自动：解除接管、自动循环重新运转（载量保留）。
    apply_miner_order(&mut w, &r, 1, &CommandKind::Mine { units: vec![], target: None }).expect("Mine 应接受");
    let st = miner_state(&w, 1);
    assert!(!st.override_active, "Mine → 解除接管（恢复自动）");
    assert_eq!(st.load, load, "载量跨接管保留");
    tick_econ(&mut w, &r);
    let st = miner_state(&w, 1);
    assert_ne!(st.phase, MinerPhase::Idle, "恢复后自动循环必须重新运转");
    assert_eq!(st.target_ore, Some((2, 0)), "恢复后重新就近寻矿");

    // 恢复后闭环继续：满载返精炼卸货入账（经济结果）。
    assert!(run_until(&mut w, &r, 500, |w| w.players[&0].funds > 1_000), "恢复后必须完成卸货");
    assert_eq!(w.players[&0].funds, 1_000 + i64::from(CAPACITY), "整轮卸货入账");
}

// ===========================================================================
// 决议 2：`Mine{target}` 语义定案（Task 13 协议变更）
// ===========================================================================

/// `Mine { target }` 语义定案：`target = Some(cell)` = **指定矿区**——即使已在
/// 自动也重设目标（解除接管、目标/阶段复位到指定矿格）；`target = None` =
/// 恢复/继续自动寻矿（已自动时**幂等不打断**）。穿 `apply_miner_order`
///（干预边界唯一入口），断言状态转移 + 幂等哈希。
#[test]
fn test_miner_mine_with_target_resets_target_cell() {
    let r = rules();
    // 两处矿：近格 (1,0) 与远格 (3,0)——自动就近必选 (1,0)，指定矿区指向 (3,0)。
    let mut w = world(
        1_000,
        vec![miner_ent(1, 0, 0, 0), refinery_ent(2, 0, 10, 0)],
        ore_of(&[((1, 0), 10_000), ((3, 0), 10_000)]),
    );
    assert!(
        run_until(&mut w, &r, 30, |w| miner_state(w, 1).phase == MinerPhase::Mining),
        "自动寻矿应进入开采"
    );
    assert_eq!(miner_state(&w, 1).target_ore, Some((1, 0)), "自动就近取 (1,0)");

    // 指定矿区：已在自动也**重设目标**到 (3,0)，按路径走往该格。
    apply_miner_order(
        &mut w,
        &r,
        1,
        &CommandKind::Mine { units: vec![1], target: Some(GridPos { x: 3, y: 0 }) },
    )
    .expect("Mine 应接受");
    let st = miner_state(&w, 1);
    assert!(!st.override_active, "指定矿区不留在接管态（自动继续）");
    assert_eq!(st.target_ore, Some((3, 0)), "target = Some(cell) 必须重设目标矿格");
    assert_eq!(st.phase, MinerPhase::TravelingToOre, "转真实行程阶段");
    assert_eq!(
        w.entities[&1].move_target,
        Some(GridPos { x: 3, y: 0 }),
        "指定矿区必须设移动目标（走路径前往）"
    );
    assert!(
        run_until(&mut w, &r, 100, |w| {
            let st = miner_state(w, 1);
            st.phase == MinerPhase::Mining && st.target_ore == Some((3, 0))
        }),
        "必须按指定矿格开采（不回就近格）"
    );

    // 已自动时 `Mine{target: None}` 幂等不打断（状态零触碰，哈希不动）。
    let h = hash_state(&w);
    apply_miner_order(&mut w, &r, 1, &CommandKind::Mine { units: vec![], target: None })
        .expect("Mine 应接受");
    assert_eq!(hash_state(&w), h, "已自动时 Mine{{None}} 幂等无操作");
}

// ===========================================================================
// 补：矿脉储量递减 / 采空停采（数据驱动、不再生）
// ===========================================================================

/// 矿脉储量逐 tick 精确递减；单格采空即移除（0 = 无矿）并重定向下一矿格；
/// 全部采空后**停采**（Idle 无目标、完全静止、不满载不入账）。
#[test]
fn test_ore_reserve_depletes_and_stops_when_empty() {
    let r = rules();
    // 矿格 (1,0)=RATE+5 与 (3,0)=RATE（均不足一车）；有精炼 (10,0) 但无满载 → 不应入账。
    let first_ore = RATE + 5;
    let second_ore = RATE;
    let mut w = world(
        1_000,
        vec![miner_ent(1, 0, 0, 0), refinery_ent(2, 0, 10, 0)],
        ore_of(&[((1, 0), first_ore), ((3, 0), second_ore)]),
    );
    // 就近先采 (1,0)：首采 RATE 后剩 5。
    assert!(
        run_until(&mut w, &r, 30, |w| miner_state(w, 1).phase == MinerPhase::Mining),
        "先到最近矿格"
    );
    assert_eq!(miner_state(&w, 1).target_ore, Some((1, 0)), "就近取 (1,0)");
    tick_miners(&mut w, &r);
    assert_eq!(w.map.ore_amounts[&(1, 0)], 5, "储量精确递减 {first_ore} → 5");
    assert_eq!(miner_state(&w, 1).load, RATE);
    // 采空：残余 5 全部入载后移除键（「0 = 无矿」语义）。
    tick_miners(&mut w, &r);
    assert!(!w.map.ore_amounts.contains_key(&(1, 0)), "采空即移除（储量归 0 = 无矿）");
    assert_eq!(miner_state(&w, 1).load, first_ore, "首格残余也入载（{RATE} + 5）");
    // 采空重定向下一矿格 (3,0)（真实行程走过去）。
    assert!(
        run_until(&mut w, &r, 100, |w| {
            let st = miner_state(w, 1);
            st.phase == MinerPhase::Mining && st.target_ore == Some((3, 0))
        }),
        "采空必须改投下一矿格"
    );
    tick_miners(&mut w, &r); // 采完第二格
    // 全空 → 停采（Idle、无目标）。
    assert!(
        run_until(&mut w, &r, 30, |w| {
            let st = miner_state(w, 1);
            st.phase == MinerPhase::Idle && st.target_ore == None
        }),
        "全空必须停采"
    );
    let st = miner_state(&w, 1);
    assert_eq!(st.load, first_ore + second_ore, "总入载 = 总采量");
    assert!(w.map.ore_amounts.is_empty(), "矿脉全部采空");
    // 停采 = 冻结：哈希不动、资金不动（总载量 < capacity 无卸货）。
    let h = hash_state(&w);
    for _ in 0..20 {
        tick_econ(&mut w, &r);
    }
    assert_eq!(hash_state(&w), h, "采空停采后必须完全静止");
    assert_eq!(w.players[&0].funds, 1_000, "不满载不得入账");
}

// ===========================================================================
// 补：多矿车竞争 tie-break（EntityId 升序，与寻路约束同源）
// ===========================================================================

/// 多矿车分工：两台同席位矿车在同一格、两个等距矿格时，第二台应选另一个
/// （不再两台都挤在最近的一格互相等）。
#[test]
fn test_two_miners_spread_to_different_ore_cells() {
    let r = rules();
    let mut w = world(
        1_000,
        vec![
            miner_ent(1, 0, 0, 0),
            miner_ent(2, 0, 0, 0),
            refinery_ent(3, 0, 10, 0),
        ],
        ore_of(&[((1, 0), 10_000), ((1, 1), 10_000)]),
    );
    tick_miners(&mut w, &r);
    let a = miner_state(&w, 1).target_ore.expect("矿车 1 应有目标");
    let b = miner_state(&w, 2).target_ore.expect("矿车 2 应有目标");
    assert_ne!(a, b, "两台矿车应分工到不同矿格（实际 {a:?} / {b:?}）");
}

/// 两矿车等距同目标、矿量恰一 tick：`EntityId` 小者先采到唯一矿量，大者采空停采
/// ——证明竞争序 = `EntityId` 升序（确定性 tie-break）。
#[test]
fn test_multi_miner_competition_entity_id_order() {
    let r = rules();
    let mut w = world(
        1_000,
        vec![miner_ent(7, 0, 1, 0), miner_ent(3, 0, 1, 0), refinery_ent(2, 0, 10, 0)],
        ore_of(&[((2, 0), RATE)]),
    );
    assert!(
        run_until(&mut w, &r, 40, |w| miner_state(w, 3).phase == MinerPhase::Mining
            && miner_state(w, 7).phase == MinerPhase::Mining),
        "两矿车同时到达矿格"
    );
    tick_miners(&mut w, &r); // 竞争 tick：id 3 先采
    let (m3, m7) = (miner_state(&w, 3), miner_state(&w, 7));
    assert_eq!(m3.load, RATE, "EntityId 小者先采到唯一矿量");
    assert_eq!(m7.load, 0, "大 id 本轮采空");
    assert_eq!(m7.phase, MinerPhase::Idle, "采空后停采（无矿可采）");
    assert!(w.map.ore_amounts.is_empty());
}

// ===========================================================================
// 补：不可达语义（终审第二波新增）
// ===========================================================================

/// 目标矿格不可达（`find_path` = `None`）→ 记为不可用并改投下一可达候选；
/// 全部不可达 → `Idle` 且本 tick 不采（**不得静默远程采集**）。
///
/// 地图 6×4 全可走，唯一不可达矿格 (2,1) 被**八邻域墙**围成孤岛；可达矿格
/// (0,3) 在左侧走廊。矿车 (5,0) 到孤岛格距 6 < 到 (0,3) 的 8——若不探测可达性
/// 会先选孤岛。
#[test]
fn test_unreachable_ore_skipped_and_all_unreachable_stops() {
    let r = rules();
    let ring = [
        (1, 0),
        (2, 0),
        (3, 0),
        (1, 1),
        (3, 1),
        (1, 2),
        (2, 2),
        (3, 2),
    ];

    // ① 最近候选不可达 → 跳过，改投可达格 (0,3)。
    let mut w = world_with_map(
        1_000,
        vec![miner_ent(1, 0, 5, 0), refinery_ent(2, 0, 5, 2)],
        walk_map(6, 4, &ring, ore_of(&[((2, 1), 1_000), ((0, 3), 1_000)])),
    );
    tick_econ(&mut w, &r);
    let st = miner_state(&w, 1);
    assert_eq!(
        st.target_ore,
        Some((0, 3)),
        "最近但不可达的 (2,1) 必须跳过，改投可达的 (0,3)"
    );
    assert_eq!(st.phase, MinerPhase::TravelingToOre, "改投后真实行程前往可达格");
    assert!(
        run_until(&mut w, &r, 200, |w| miner_state(w, 1).phase == MinerPhase::Mining),
        "必须到达可达矿格开采"
    );
    assert_eq!(miner_state(&w, 1).target_ore, Some((0, 3)));

    // ② 全部矿格不可达 → Idle、不采（矿量不减、载量 0、资金不动）。
    let mut w = world_with_map(
        1_000,
        vec![miner_ent(1, 0, 5, 0), refinery_ent(2, 0, 5, 2)],
        walk_map(6, 4, &ring, ore_of(&[((2, 1), 1_000)])),
    );
    let h = hash_state(&w);
    for _ in 0..40 {
        tick_econ(&mut w, &r);
    }
    let st = miner_state(&w, 1);
    assert_eq!(st.phase, MinerPhase::Idle, "全部不可达 → Idle");
    assert_eq!((st.target_ore, st.target_refinery), (None, None), "无目标");
    assert_eq!(st.load, 0, "本 tick 不采（绝不远程采集）");
    assert_eq!(w.map.ore_amounts[&(2, 1)], 1_000, "孤岛矿量不得被静默扣减");
    assert_eq!(w.players[&0].funds, 1_000, "不得入账");
    // 位置不动（没有被远程拉到矿格）。
    assert_eq!(
        (w.entities[&1].pos_x, w.entities[&1].pos_y),
        (Fixed(5 * COORD_SCALE), Fixed(0)),
        "不可达必须原地不动"
    );
    let _ = h; // 世界会因 RNG/tick 变化；本用例只钉矿车状态与矿量。
}

// ===========================================================================
// 补：真实地图「采空可达」（成功标准 7 下半，一次性缩小矿量验证）
// ===========================================================================

/// 成功标准 7 改写后的下半：**采空规则真实可达**。用真地图 `duel_64`（地形/寻路
/// 全真）做一次性验证——把矿脉缩小到每格 100（允许的「缩小矿量」验证口径），
/// 只保留玩家 0 精炼厂附近的矿格，真实引擎跑到 `ore_amounts` 全空：
/// 矿车必须停采（Idle）、不再扣矿、此前已卸货入账（funds > 起始）。
#[test]
fn test_real_map_ore_can_be_mined_out() {
    let r = rules();
    let mut md = MapData::from_toml(DUEL_64_TOML).expect("duel_64 应可加载");
    // 缩小矿量：仅保留 (6..=9, 26..=34) 一带（玩家 0 精炼厂附近），每格 100。
    for y in 0..md.h {
        for x in 0..md.w {
            let idx = (y * md.w + x) as usize;
            let keep = (6..=9).contains(&x) && (26..=34).contains(&y);
            md.ore[idx] = if keep { 100 } else { 0 };
        }
    }
    let total: u32 = md.ore.iter().sum();
    assert_eq!(total, 36 * 100, "缩小后矿量 = 36 格 × 100");

    let mut refinery = refinery_ent(1, 0, 18, 29);
    refinery.hp = 900;
    let mut world = world_with_map(
        0,
        vec![refinery, miner_ent(2, 0, 12, 29)],
        md.initial_state(),
    );
    world.next_entity_id = 3;

    let cfg = EngineConfig::default();
    let mut engine = Engine::new_with_world(cfg, world, md, r).expect("预置世界应可开局");

    // 观察面：矿脉储量（地形）必须下发——客户端据此把采空的矿擦掉。
    let ore_total = |e: &Engine| -> u64 {
        e.observation(0, engine::Role::Player).ore.iter().map(|c| c.amount).sum()
    };
    assert_eq!(ore_total(&engine), 3_600, "观察面矿脉总量 = 地图初始（36 格 × 100）");

    let mut ticks = 0u64;
    while !engine.world().map.ore_amounts.is_empty() {
        engine.step();
        ticks += 1;
        assert!(ticks < 20_000, "采空验证超时（真地图真实行程 + 缩小矿量应在 2 万 tick 内采空）");
    }
    // 采空后继续跑：矿车停采、矿量保持 0、已入账资金不再增长。
    assert!(ore_total(&engine) < 3_600, "采过矿后观察面储量必须减少");
    // 矿量归零的那一 tick 可能还有一车满载在返程/卸货路上；先让末车卸完再断言冻结。
    for _ in 0..400 {
        engine.step();
    }
    let funds_after_depletion = engine.world().players[&0].funds;
    for _ in 0..200 {
        engine.step();
    }
    assert!(engine.world().map.ore_amounts.is_empty(), "采空后不得再生（默认不再生）");
    assert_eq!(ore_total(&engine), 0, "采空后观察面矿列表为空（客户端此时全图无矿）");
    assert_eq!(engine.world().players[&0].funds, funds_after_depletion, "末车卸完后不得再入账");
    assert!(funds_after_depletion > 0, "采空前必须已真实卸货入账（实际 {funds_after_depletion}）");
    let total_ore = 3_600u32;
    let full_loads = i64::from(total_ore / CAPACITY);
    let leftover = total_ore % CAPACITY;
    assert_eq!(
        funds_after_depletion,
        full_loads * i64::from(CAPACITY),
        "缩小矿量 {total_ore} = {full_loads} 车满载 + 余 {leftover}"
    );
    let miner = engine.world().entities[&2].miner.expect("矿车态存在");
    assert_eq!(miner.phase, MinerPhase::Idle, "采空后停采 Idle");
    assert_eq!((miner.target_ore, miner.target_refinery), (None, None), "采空后无目标");
    assert_eq!(miner.load, leftover, "末车不满载（未达 capacity 不返厂，载量保留）");
    // 真实行程：矿车位置已离开出生点（确实走过路，而非原地远程采集）。
    assert_ne!(
        (engine.world().entities[&2].pos_x, engine.world().entities[&2].pos_y),
        (Fixed(12 * COORD_SCALE), Fixed(29 * COORD_SCALE)),
        "真实行程：矿车位置应已随行程变化"
    );
}

// ===========================================================================
// 矿区持久化（玩家指定矿区 / 同一矿脉）：卸货后回到**同一矿格**，不是重新挑最近的
// ===========================================================================

/// `Mine{target:Some(cell)}` 指定矿区后，卸完货回**同一矿格**继续采；
/// 只有该格采空/不可达才改投别的矿格。
#[test]
fn test_miner_keeps_assigned_ore_across_unload() {
    let r = rules();
    // 矿：A=(3,3)（离矿车近）、B=(10,10)（远）。精炼在 (1,1)。
    let ore = BTreeMap::from([((3, 3), 10_000), ((10, 10), 10_000)]);
    let mut world = world(0, vec![refinery_ent(1, 0, 1, 1), miner_ent(2, 0, 2, 2)], ore);

    // 模拟「玩家指定 B 后已经在回程/卸货」的状态：target_ore 保留 B、空载、Idle。
    {
        let e = world.entities.get_mut(&2).expect("矿车存在");
        let st = e.miner.as_mut().expect("矿车态");
        st.target_ore = Some((10, 10));
        st.target_refinery = None;
        st.phase = MinerPhase::Idle;
        st.load = 0;
    }
    tick_miners(&mut world, &r);
    let st = world.entities[&2].miner.expect("矿车态");
    assert_eq!(st.target_ore, Some((10, 10)), "回到**指定**矿格（不是最近的 A）");
    assert_eq!(st.phase, MinerPhase::TravelingToOre, "重新前往该矿格");
    assert_eq!(
        world.entities[&2].move_target,
        Some(GridPos { x: 10, y: 10 }),
        "移动目标 = 指定矿格"
    );

    // 指定矿格被采空（移出储量表）→ 丢弃旧目标，改选最近的 A。
    world.map.ore_amounts.remove(&(10, 10));
    world.entities.get_mut(&2).unwrap().move_target = None;
    {
        let st = world.entities.get_mut(&2).unwrap().miner.as_mut().unwrap();
        st.phase = MinerPhase::Idle;
        st.target_ore = Some((10, 10));
    }
    tick_miners(&mut world, &r);
    let st = world.entities[&2].miner.expect("矿车态");
    assert_eq!(st.target_ore, Some((3, 3)), "旧矿区采空 → 改投最近的矿格");
}

// ===========================================================================
// 数据表能力字段（mine_ore / is_refinery）与 ruleset_hash
// ===========================================================================

/// 真数据钉死（first.toml 矿车/精炼能力值）+ 能力字段逐项计入 `ruleset_hash` +
/// 能力值非法拒载 + `initial_miner_state` 不变量建立点。
#[test]
fn test_ruleset_hash_includes_mine_ore_fields() {
    let r = rules();
    // 真数据钉死。
    assert_eq!(
        r.items[&MINER].mine_ore,
        Some(MineOreDef { capacity: CAPACITY, amount_per_tick: RATE })
    );
    assert!(!r.items[&MINER].is_refinery);
    assert!(r.items[&REFINERY].is_refinery);
    assert_eq!(r.items[&REFINERY].mine_ore, None);
    // 不变量建立点：MinerState 初值 ⟺ mine_ore 能力（与 initial_deploy_state 同构）。
    // E3：MinerState 新增 stuck_ticks 初值 0。
    assert_eq!(
        initial_miner_state(&r.items[&MINER]),
        Some(MinerState {
            override_active: false,
            load: 0,
            target_ore: None,
            target_refinery: None,
            phase: MinerPhase::Idle,
            stuck_ticks: 0,
        })
    );
    assert_eq!(initial_miner_state(&r.items[&REFINERY]), None);

    // 逐字段扰动 ruleset_hash 必变（规则破坏性变更防静默漂移）。
    let h0 = r.hash();
    let mut r2 = rules();
    r2.items.get_mut(&MINER).unwrap().mine_ore.as_mut().unwrap().capacity += 1;
    assert_ne!(r2.hash(), h0, "mine_ore.capacity 必须计入 ruleset_hash");
    let mut r3 = rules();
    r3.items.get_mut(&MINER).unwrap().mine_ore.as_mut().unwrap().amount_per_tick += 1;
    assert_ne!(r3.hash(), h0, "mine_ore.amount_per_tick 必须计入 ruleset_hash");
    let mut r4 = rules();
    r4.items.get_mut(&MINER).unwrap().mine_ore = None;
    assert_ne!(r4.hash(), h0, "mine_ore 有无必须计入 ruleset_hash");
    let mut r5 = rules();
    r5.items.get_mut(&REFINERY).unwrap().is_refinery = false;
    assert_ne!(r5.hash(), h0, "is_refinery 必须计入 ruleset_hash");

    // 能力值非法拒载（capacity / amount_per_tick 必须 > 0）。
    const BAD: &str = "build_radius = 8\nmax_queue_per_category = 100\nproduction_rate_permille = 4000\n[[items]]\nid = 1\nname = \"x\"\nfootprint = [1, 1]\nhp = 1\ncost = 0\npower = 0\ncategory = \"vehicle\"\nbuild_time = 1\nspeed = 1\nmine_ore = { capacity = 0, amount_per_tick = 1 }\n";
    assert!(Ruleset::from_toml(BAD).is_err(), "mine_ore.capacity = 0 必须拒载");
    const BAD2: &str = "build_radius = 8\nmax_queue_per_category = 100\nproduction_rate_permille = 4000\n[[items]]\nid = 1\nname = \"x\"\nfootprint = [1, 1]\nhp = 1\ncost = 0\npower = 0\ncategory = \"vehicle\"\nbuild_time = 1\nspeed = 1\nmine_ore = { capacity = 1, amount_per_tick = 0 }\n";
    assert!(Ruleset::from_toml(BAD2).is_err(), "mine_ore.amount_per_tick = 0 必须拒载");
}

// ===========================================================================
// E3（审查 B3）：矿车自愈 + 无武器单位忽略 Attack
// ===========================================================================

/// 24×8 全空地地图定义（Engine::new_with_world 校验用）。
fn open_map_data_24x8() -> MapData {
    MapData {
        w: 24,
        h: 8,
        walk: vec![1; 24 * 8],
        build: vec![1; 24 * 8],
        ore: vec![0; 24 * 8],
        ore_regen_per_tick: 0,
        initial: Vec::new(),
    }
}

/// 两席位预置世界（席位 0 资金显式，席位 1 资金 1000）。
fn world_two_seats(funds0: i64, entities: Vec<Entity>, ore: BTreeMap<(i32, i32), u32>) -> WorldState {
    let mut w = world_with_map(funds0, entities, MapState::new(0, 0, Vec::new(), ore));
    w.players.insert(1, PlayerState { funds: 1_000 });
    w
}

/// 行程中 move_target 被外因清掉：3 tick 内恢复行程，最终开采。
#[test]
fn test_miner_recovers_when_move_target_cleared_midway() {
    let r = rules();
    let mut w = world(0, vec![refinery_ent(1, 0, 0, 0), miner_ent(2, 0, 4, 0)], ore_of(&[((20, 0), 1000)]));
    assert!(run_until(&mut w, &r, 50, |w| miner_state(w, 2).phase == MinerPhase::TravelingToOre));
    tick_econ(&mut w, &r); // 走出起点
    w.entities.get_mut(&2).unwrap().move_target = None; // 模拟 Attack 清目标
    assert!(run_until(&mut w, &r, 3, |w| w.entities[&2].move_target.is_some()), "3 tick 内重写行程");
    assert!(run_until(&mut w, &r, 400, |w| miner_state(w, 2).phase == MinerPhase::Mining), "最终开采");
}

/// 半路通道被封死：回 Idle 并改投另一块可达矿。
#[test]
fn test_miner_abandons_unreachable_target_midway() {
    let r = rules();
    // 16×5 图：矿 A 在 (14,2)，被 x=12 一整列墙隔开（先留缺口 (12,2)），矿 B 在 (2,4)。
    let ore = ore_of(&[((14, 2), 1000), ((2, 4), 1000)]);
    let wall: Vec<(i32, i32)> = (0..5).filter(|y| *y != 2).map(|y| (12, y)).collect();
    let mut w = world_with_map(0, vec![refinery_ent(1, 0, 0, 0), miner_ent(2, 0, 8, 2)], walk_map(16, 5, &wall, ore));
    // 让矿车先锁定 A（离得更近），跑到 TravelingToOre。
    assert!(run_until(&mut w, &r, 30, |w| miner_state(w, 2).target_ore == Some((14, 2))));
    // 封死缺口。
    let idx = (2 * 16 + 12) as usize;
    w.map.cells[idx] = 0;
    w.map.recompute_cells_digest();
    assert!(run_until(&mut w, &r, 10, |w| miner_state(w, 2).target_ore != Some((14, 2))), "放弃不可达目标");
    assert!(miner_state(&w, 2).stuck_ticks <= 3);
    assert!(run_until(&mut w, &r, 400, |w| {
        miner_state(w, 2).phase == MinerPhase::Mining && miner_state(w, 2).target_ore == Some((2, 4))
    }), "改投矿 B 并开采");
}

/// 审查 B3：框选含矿车的部队下 Attack，矿车不受影响，继续采矿。
#[test]
fn test_attack_order_ignored_by_unarmed_miner() {
    let r = rules();
    let w = world_two_seats(
        1_000,
        vec![
            refinery_ent(1, 0, 0, 0),
            miner_ent(2, 0, 4, 0),
            ent(3, 1, INFANTRY, 20, 6, None),
        ],
        ore_of(&[((12, 0), 1_000)]),
    );
    let mut e = Engine::new_with_world(EngineConfig::default(), w, open_map_data_24x8(), r)
        .expect("预置世界应可开局");
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    // 把矿车推进到 TravelingToOre（首个 step 内 tick_miners 进入行程）。
    e.step();
    let before_target = e.world().entities[&2].move_target;
    assert!(before_target.is_some(), "矿车应已进入行程");
    e.submit(
        &seat,
        PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::Attack { units: vec![2], target: 3 },
        },
    )
    .expect("指令应入队");
    e.step();
    let miner = &e.world().entities[&2];
    assert_eq!(miner.attack_target, None, "无武器单位忽略 Attack");
    assert_eq!(miner.order, None, "order 不被 Attack 改写");
    assert_eq!(miner.move_target, before_target, "move_target 不被 Attack 清掉");
    for _ in 0..300 {
        e.step();
        if e.world().players[&0].funds > 1_000 {
            break;
        }
    }
    assert!(e.world().players[&0].funds > 1_000, "矿车继续采矿并卸货入账");
}

/// 混合选择集：步兵（有武器）接战，矿车不受影响。
#[test]
fn test_attack_mixed_selection_only_armed_units_engage() {
    let r = rules();
    let w = world_two_seats(
        1_000,
        vec![
            refinery_ent(1, 0, 0, 0),
            miner_ent(2, 0, 4, 0),
            ent(4, 0, INFANTRY, 18, 0, None),
            ent(3, 1, INFANTRY, 20, 6, None),
        ],
        ore_of(&[((12, 0), 1_000)]),
    );
    let mut e = Engine::new_with_world(EngineConfig::default(), w, open_map_data_24x8(), r)
        .expect("预置世界应可开局");
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    e.step();
    let miner_target_before = e.world().entities[&2].move_target;
    e.submit(
        &seat,
        PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::Attack { units: vec![2, 4], target: 3 },
        },
    )
    .expect("指令应入队");
    e.step();
    assert_eq!(e.world().entities[&4].attack_target, Some(3), "有武器步兵接战");
    assert_eq!(e.world().entities[&2].attack_target, None, "矿车不接战");
    assert_eq!(e.world().entities[&2].order, None, "矿车 order 不变");
    assert_eq!(e.world().entities[&2].move_target, miner_target_before, "矿车行程不被打断");
}

// ===========================================================================
// E2（审查 B2）：Mine 指令应用期不寻路，可达性移到 tick_miners
// ===========================================================================

/// 指定不可达矿格：应用期只写意图（不 A*），tick 期放弃。
#[test]
fn test_mine_command_does_not_pathfind_per_unit() {
    let r = rules();
    let ring = [
        (1, 0), (2, 0), (3, 0), (1, 1), (3, 1), (1, 2), (2, 2), (3, 2),
    ];
    let mut w = world_with_map(
        1_000,
        vec![miner_ent(1, 0, 5, 0), refinery_ent(2, 0, 5, 2)],
        walk_map(6, 4, &ring, ore_of(&[((2, 1), 1_000)])),
    );
    let cmd = CommandKind::Mine {
        units: vec![1; 5000],
        target: Some(GridPos { x: 2, y: 1 }),
    };
    for _ in 0..5000 {
        apply_miner_order(&mut w, &r, 1, &cmd).expect("Mine 应接受");
    }
    let st = miner_state(&w, 1);
    assert_eq!(st.phase, MinerPhase::TravelingToOre, "应用期只写意图");
    assert_eq!(st.target_ore, Some((2, 1)), "应用期不判可达性");
    for _ in 0..2 {
        tick_econ(&mut w, &r);
    }
    assert_ne!(
        miner_state(&w, 1).target_ore,
        Some((2, 1)),
        "tick 期识别不可达并放弃（≤2 tick）"
    );
}

/// 指定可达矿格：与应用期寻路时同样到达并开采。
#[test]
fn test_mine_explicit_target_reachable_still_mines() {
    let r = rules();
    let mut w = world(
        1_000,
        vec![refinery_ent(1, 0, 10, 0), miner_ent(2, 0, 0, 0)],
        ore_of(&[((4, 0), 10_000)]),
    );
    apply_miner_order(
        &mut w,
        &r,
        2,
        &CommandKind::Mine { units: vec![2], target: Some(GridPos { x: 4, y: 0 }) },
    )
    .expect("Mine 应接受");
    let st = miner_state(&w, 2);
    assert_eq!(st.phase, MinerPhase::TravelingToOre);
    assert_eq!(st.target_ore, Some((4, 0)));
    assert!(run_until(&mut w, &r, 400, |w| miner_state(w, 2).phase == MinerPhase::Mining));
    assert!(run_until(&mut w, &r, 400, |w| w.players[&0].funds > 1_000));
    assert_eq!(w.players[&0].funds, 1_000 + i64::from(CAPACITY));
}

/// 自愈计数进入 Mining 后清零。
#[test]
fn test_miner_stuck_ticks_reset_on_mining() {
    let r = rules();
    let mut w = world(0, vec![refinery_ent(1, 0, 0, 0), miner_ent(2, 0, 4, 0)], ore_of(&[((20, 0), 1000)]));
    assert!(run_until(&mut w, &r, 50, |w| miner_state(w, 2).phase == MinerPhase::TravelingToOre));
    tick_econ(&mut w, &r);
    w.entities.get_mut(&2).unwrap().move_target = None;
    assert!(run_until(&mut w, &r, 3, |w| w.entities[&2].move_target.is_some()));
    assert!(miner_state(&w, 2).stuck_ticks > 0, "自愈一次计数 +1");
    assert!(run_until(&mut w, &r, 400, |w| miner_state(w, 2).phase == MinerPhase::Mining));
    assert_eq!(miner_state(&w, 2).stuck_ticks, 0, "进入 Mining 清零");
}


// ===========================================================================
// P6 R2b：精炼厂除卸货入口格外阻挡通行
// ===========================================================================

#[test]
fn test_refinery_blocks_except_entry() {
    use engine::move_::{building_cells, find_path_blocked};
    let r = rules();
    let w = world(0, vec![refinery_ent(2, 0, 10, 0)], BTreeMap::new());
    let entry = (10, 0);
    let blocked = building_cells(&w, &r);
    for dy in 0..2 {
        for dx in 0..3 {
            let c = (10 + dx, dy);
            if c == entry {
                assert!(!blocked.contains(&c), "入口格应开放");
            } else {
                assert!(blocked.contains(&c), "足迹格 {c:?} 应阻挡");
            }
        }
    }
    let map = MapState::new(0, 0, Vec::new(), BTreeMap::new());
    let path = find_path_blocked(
        &map,
        GridPos { x: 8, y: 0 },
        GridPos { x: 14, y: 0 },
        &blocked,
    )
    .expect("精炼厂两侧应绕行可达");
    for p in &path {
        let in_fp = (10..=12).contains(&p.x) && (0..=1).contains(&p.y);
        if in_fp {
            assert_eq!((p.x, p.y), entry, "路径只能经过入口格，不得穿其它足迹格");
        }
    }
}

#[test]
fn test_miner_unloads_at_entry_cell() {
    let r = rules();
    let mut w = world(
        1_000,
        vec![miner_ent(1, 0, 0, 0), refinery_ent(2, 0, 10, 0)],
        ore_of(&[((2, 0), 10_000)]),
    );
    let ok = run_until(&mut w, &r, 600, |w| w.players[&0].funds > 1_000);
    assert!(ok, "矿车应能到达入口格卸货");
    assert_eq!(w.players[&0].funds, 1_300, "卸货资金 = 初始 1000 + 满载 300");
}

#[test]
fn test_two_miners_share_entry_without_deadlock() {
    let r = rules();
    let mut w = world(
        1_000,
        vec![
            miner_ent(1, 0, 0, 0),
            miner_ent(2, 0, 0, 1),
            refinery_ent(3, 0, 10, 0),
        ],
        ore_of(&[((2, 0), 20_000), ((2, 1), 20_000)]),
    );
    let mut prev = [miner_state(&w, 1).load, miner_state(&w, 2).load];
    let mut unloads = [0usize; 2];
    for _ in 0..600 {
        tick_econ(&mut w, &r);
        let cur = [miner_state(&w, 1).load, miner_state(&w, 2).load];
        for i in 0..2 {
            if prev[i] > 0 && cur[i] == 0 {
                unloads[i] += 1;
            }
        }
        prev = cur;
    }
    assert!(
        unloads[0] >= 2 && unloads[1] >= 2,
        "两台矿车 600 tick 内应各完成至少 2 次卸货：{unloads:?}"
    );
}
