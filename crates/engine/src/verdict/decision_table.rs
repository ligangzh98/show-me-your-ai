//! 决策表**单点**：[`evaluate`] —— 设计「### 终局裁决（唯一权威）」裁决顺序的
//! 唯一实现。**裁决逻辑禁止散布到本文件之外**（[`crate::verdict`] 模块契约）。
//!
//! # 决策表（`(a_fail, b_fail)` 二维穷举）
//!
//! | A 败因 | B 败因 | 裁决 |
//! |---|---|---|
//! | 有 | 有 | **平局**（不论类别；跨类不适用任何优先级） |
//! | 有 | 无 | A 负、B 胜 |
//! | 无 | 有 | A 胜、B 负 |
//! | 无 | 无 | 未到软超时上限 → 对局继续（`None`）；到上限 → [`timeout_score`] 计分 |
//!
//! - **timeout 不在表内**：不是席位败因、不进败因集合、不参与双败平局凑数
//!   （「A rout + B timeout → 平局」路径不存在——有败因的评估点根本不进
//!   timeout 臂）；「rout 优先于 timeout」由 timeout 臂的前置条件天然保证，
//!   无任何抢跑规则。
//! - **reason 优先级**（[`reason_priority`]：`resign > disconnect > rout > timeout`）
//!   **只做 reason 细分与败因标注**（同方多败因取首项），**不产生跨类胜负裁决**。
//! - **防刷底线（自动成立）**：单方败因臂即「有败因方负」——崩溃/投降永远不能赢，
//!   最多在对方同 tick 恰有败因时（双败臂）捞到平局。
//!
//! [`evaluate`] 是**纯函数**（席位语义）：引擎全局故障没有输入通道、不生成席位
//! result（设计「引擎自身崩溃不属于任何席位败因，是全局故障」）；唯一评估点
//! （每 tick 模拟步进结束后的稳定状态）由 [`crate::engine::Engine::step`] ③ 相位
//! 保证，本函数不关心调用时机。

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use protocol::PlayerId;

use crate::ruleset::{BuildMethod, ItemCategory, Ruleset};
use crate::state::WorldState;
use crate::verdict::rout::has_build_means;
use crate::verdict::{EndState, Outcome, PlayerResult, Reason, Verdict};

/// reason 优先级 `resign > disconnect > rout > timeout`（数值越小越优先）。
///
/// **只做 reason 细分与败因标注**（同方多败因取首项），不产生跨类胜负裁决
/// （裁决顺序见 [`evaluate`]）。新增 [`Reason`] 变体时本 `match` 编译期报错
/// （非穷尽）——提醒同步决策表语义与测试。
fn reason_priority(r: Reason) -> u8 {
    match r {
        Reason::Resign => 0,
        Reason::Disconnect => 1,
        Reason::Rout => 2,
        Reason::Timeout => 3,
    }
}

/// 软超时计分（默认权重：**存活建造厂数 > 陆军总价值 > 剩余资金**，字典序，
/// 数值大者优）。返回 `(存活建造厂数, 陆军总价值, 剩余资金)`。
///
/// - **存活建造厂**：`build_method() == Some(Conyard)` 的在场实体——**含在建**
///   （「建造厂（在建）」恒为建造厂）；可机动基地车是「基地车」不是「建造厂」，
///   不计入本档（它在下档计陆军价值）。
/// - **陆军总价值**：席位**非建筑**实体（`category != Building`，含基地车/矿车
///   ——都是陆军资产）的 [`crate::ruleset::ItemDef::cost`] 之和；Σ 走 `i128`
///   中间、饱和到 `i64`（溢出纪律：**饱和不回绕**，与全局定点口径一致）。
/// - **剩余资金**：[`crate::state::PlayerState::funds`]。
///
/// 只读整数状态、`BTreeMap` 稳定序遍历（确定性卫生）。
pub fn timeout_score(world: &WorldState, rules: &Ruleset, p: PlayerId) -> (u32, i64, i64) {
    let mut conyards: u32 = 0;
    let mut army: i128 = 0;
    // 实体按 `EntityId` 升序遍历（`BTreeMap` 自然序，判定确定性）；
    // 条目缺失属不变量违例，防御性跳过不 panic（与 rout 判定同口径）。
    for e in world.entities.values() {
        if e.owner != p {
            continue;
        }
        let Some(def) = rules.items.get(&e.kind) else { continue };
        if def.build_method() == Some(BuildMethod::Conyard) {
            conyards = conyards.saturating_add(1);
        }
        if def.category != ItemCategory::Building {
            army += i128::from(def.cost);
        }
    }
    let funds = world.players.get(&p).map_or(0, |ps| ps.funds);
    (conyards, army.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64, funds)
}

/// 该席位在本评估点的**席位败因**（齐套收集后按 [`reason_priority`] 取首项）。
///
/// 败因三类：[`Reason::Rout`]（[`has_build_means`] == false）/ [`Reason::Resign`] /
/// [`Reason::Disconnect`]。**[`Reason::Timeout`] 永不入败因集合**（全局终局原因、
/// 不归属席位、不参与双败平局）。
fn seat_defeat(
    world: &WorldState,
    rules: &Ruleset,
    player: PlayerId,
    resigned: &BTreeSet<PlayerId>,
    disconnected: &BTreeSet<PlayerId>,
) -> Option<Reason> {
    let candidates = [
        (resigned.contains(&player), Reason::Resign),
        (disconnected.contains(&player), Reason::Disconnect),
        (!has_build_means(world, rules, player), Reason::Rout),
    ];
    candidates
        .into_iter()
        .filter(|(present, _)| *present)
        .map(|(_, r)| r)
        .min_by_key(|r| reason_priority(*r))
}

/// 唯一权威终局裁决（决策表单点；语义契约见 [`crate::verdict`] 与本文件顶部）。
///
/// `None` = 对局未终（无席位败因且未到 `soft_timeout_ticks`）；`Some` = 终局
/// （调用方（[`crate::engine::Engine`] ③ 相位）缓存冻结、不重裁）。tick 上限
/// 从 `world.tick` 比较（`world.tick >= soft_timeout_ticks` = 到达上限）。
///
/// **席位 = 1v1 两席**（`world.players` 键序）。席位数 ≠ 2 属不变量违例：
/// 防御性不裁决、**不 panic**（M0/测试夹具的非 1v1 世界照常步进、永不终局）
/// ——畸形世界/引擎故障都不生成席位 result（见模块契约）。
pub fn evaluate(
    world: &WorldState,
    rules: &Ruleset,
    resigned: &BTreeSet<PlayerId>,
    disconnected: &BTreeSet<PlayerId>,
    soft_timeout_ticks: u64,
) -> Option<EndState> {
    let mut seats = world.players.keys().copied();
    let (Some(a), Some(b), None) = (seats.next(), seats.next(), seats.next()) else {
        return None;
    };
    // 败因齐套：两席在本评估点的败因一次性收齐（唯一评估点，无抢跑）。
    let a_fail = seat_defeat(world, rules, a, resigned, disconnected);
    let b_fail = seat_defeat(world, rules, b, resigned, disconnected);

    // 决策表（`(a_fail, b_fail)` 二维穷举；新增裁决分支只允许出现在这里）。
    match (a_fail, b_fail) {
        // ① 双方各有席位败因（不论类别）→ 一律平局：跨类比较**不适用**任何
        //    优先级（「A rout + B 同 tick 投降 → A 独胜」的旧口径废止）。
        //    平局双方各记自己的败因首项（不许单 reason 标量了事）。
        (Some(a_reason), Some(b_reason)) => Some(EndState {
            outcome: Outcome::Draw,
            detail: BTreeMap::from([
                (a, PlayerResult { verdict: Verdict::Draw, reason: a_reason }),
                (b, PlayerResult { verdict: Verdict::Draw, reason: b_reason }),
            ]),
        }),
        // ② 只有一方有席位败因 → 该方负。胜方**不可能另有败因**（防刷底线：
        //    崩溃/投降永远不能赢，最多在对手同 tick 恰有败因时捞到平局——上臂）。
        //    胜方无自身败因，reason 记**终局缘由**（对手败因首项）——不丢对手败因。
        (Some(a_reason), None) => Some(EndState {
            outcome: Outcome::Winner(b),
            detail: BTreeMap::from([
                (a, PlayerResult { verdict: Verdict::Lose, reason: a_reason }),
                (b, PlayerResult { verdict: Verdict::Win, reason: a_reason }),
            ]),
        }),
        (None, Some(b_reason)) => Some(EndState {
            outcome: Outcome::Winner(a),
            detail: BTreeMap::from([
                (a, PlayerResult { verdict: Verdict::Win, reason: b_reason }),
                (b, PlayerResult { verdict: Verdict::Lose, reason: b_reason }),
            ]),
        }),
        // ③ 无任何席位败因 → timeout 才在此评估（**唯一入口**）：到达上限走
        //    计分（[`timeout_score`] 字典序），未到上限对局继续。timeout 不进
        //    败因集合、不参与双败平局——有败因的评估点根本走不到本臂。
        (None, None) => {
            if world.tick < soft_timeout_ticks {
                return None;
            }
            let (score_a, score_b) = (timeout_score(world, rules, a), timeout_score(world, rules, b));
            match score_a.cmp(&score_b) {
                Ordering::Equal => Some(EndState {
                    outcome: Outcome::Draw,
                    detail: BTreeMap::from([
                        (a, PlayerResult { verdict: Verdict::Draw, reason: Reason::Timeout }),
                        (b, PlayerResult { verdict: Verdict::Draw, reason: Reason::Timeout }),
                    ]),
                }),
                Ordering::Greater => Some(EndState {
                    outcome: Outcome::Winner(a),
                    detail: BTreeMap::from([
                        (a, PlayerResult { verdict: Verdict::Win, reason: Reason::Timeout }),
                        (b, PlayerResult { verdict: Verdict::Lose, reason: Reason::Timeout }),
                    ]),
                }),
                Ordering::Less => Some(EndState {
                    outcome: Outcome::Winner(b),
                    detail: BTreeMap::from([
                        (a, PlayerResult { verdict: Verdict::Lose, reason: Reason::Timeout }),
                        (b, PlayerResult { verdict: Verdict::Win, reason: Reason::Timeout }),
                    ]),
                }),
            }
        }
    }
}
