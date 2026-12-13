//! 击溃判定（rout）：`has_build_means` —— 终局裁决（Task 17）的**判定原语**。
//!
//! # 语义契约（设计写死的操作性定义）
//!
//! `has_build_means(world, rules, player) == false`（该席位被击溃）当且仅当
//! **同时**满足：
//!
//! 1. 场上没有**建造厂**（**含在建**）；
//! 2. 没有**可机动基地车**；
//! 3. 所有生产队列（席位 × 类别全查）中没有产出「建造手段类」的条目；
//! 4. 按数据表 + 能力集合不存在其它重建路径（v1 数据禁产第二基地车
//!    （[`crate::economy::production::apply_enqueue`] 拒绝、地图校验限初始 ≤ 1），
//!    队列检查即覆盖）。
//!
//! **不否决**：[`WorldState::pending_placement`]（已完成但未放置的普通建筑——
//! **非建造手段**，与「建造厂（在建）」互斥不重叠）、残兵/矿车/资金/电力
//! （存活单位与维持能力绝不阻止击溃——设计「残存兵营/车厂/矿车/部队可仍在
//! 场上，但对局结束」）。
//!
//! # 判定与数据校验同源
//!
//! 分类只经 [`crate::ruleset::ItemDef::build_method`]（[`crate::ruleset::BuildMethod`]，
//! 设计明文「供击溃与校验共用」）：与 [`crate::map::validate_map`]（初始实体校验）、
//! [`crate::deploy`]（部署资格）同锚，**禁止另写分类逻辑**——第二阵营换实例
//! （如直接空降建造厂而非 MCV 部署）时只换数据、不改本判定。
//!
//! # 本函数不做终局决策
//!
//! **纯谓词**：只回答「该席位是否仍拥有建造手段」。何时评估（每 tick 模拟
//! 步进结束后的稳定评估点）、败因齐套/双败平局/reason 细分、与 `timeout` 的
//! 交互——全部属 Task 17「终局裁决（唯一权威）」，本函数一概不管。
//! 否决口径三条（设计「rout 否决项收敛为三条」）：
//!
//! ① 建造厂（[`BuildMethod::Conyard`] 且 deploy 为
//!    [`DeployState::BuildingUnderConstruction`] / [`DeployState::BuildingComplete`]）；
//! ② 可机动基地车（[`BuildMethod::DeployableFactory`] 且 deploy 为
//!    [`DeployState::McvMobile`]）；
//! ③ 队列中条目的 `build_method().is_some()`（席位 × 类别队列全查）。
//!
//! 「反复部署/取消不产生免死」：取消回 [`DeployState::McvMobile`] 走 ② 照样
//! 否决——实体还在即否决，与 deploy 抖动无关。
//!
//! 权威判定禁浮点（本函数只读整数/定点状态）。

use protocol::PlayerId;

use crate::ruleset::{BuildMethod, Ruleset};
use crate::state::{DeployState, WorldState};

/// 该席位是否仍拥有「建造手段」（否决 rout 的唯一口径；`false` = 击溃条件成立）。
///
/// 纯谓词、不做终局决策（见[模块契约](self)）；与数据校验共用
/// [`crate::ruleset::ItemDef::build_method`] 枚举，不另写分类逻辑。
pub fn has_build_means(world: &WorldState, rules: &Ruleset, player: PlayerId) -> bool {
    // 否决 ①②：场上建造手段类实体（实体按 `EntityId` 升序遍历 = `BTreeMap`
    // 自然序，判定确定性；条目缺失属不变量违例，防御性跳过不 panic）。
    for e in world.entities.values() {
        if e.owner != player {
            continue;
        }
        let Some(def) = rules.items.get(&e.kind) else { continue };
        match (def.build_method(), e.deploy) {
            // ① 建造厂（在建/完成）都是建造手段（含在建）。
            (Some(BuildMethod::Conyard), Some(DeployState::BuildingUnderConstruction { .. }))
            | (Some(BuildMethod::Conyard), Some(DeployState::BuildingComplete { .. }))
            // ② 可机动基地车。
            | (Some(BuildMethod::DeployableFactory), Some(DeployState::McvMobile)) => return true,
            // 防御（部署不变量 `Some(_)` ⟺ 建造手段类违例的组合）：
            // 建造手段类实体**在场即否决**——取消/抖动无免死增量，与状态无关。
            (Some(_), _) => return true,
            (None, _) => {}
        }
    }
    // 否决 ③：生产队列（**席位 × 类别队列全查**）中产出「建造手段类」的条目。
    //
    // v1 数据禁产第二基地车（[`crate::economy::production::apply_enqueue`] 拒绝
    // 建造手段类入队），但本判定必须**独立正确**——队列检查就是「按数据表 + 能力
    // 集合仍存在重建路径」的操作性口径，不得依赖入队侧拦截；若未来数据表放开
    // 重建路径，本检查随「条目是否建造手段类」自动成立。
    for ((pid, _category), queue) in &world.queues {
        if *pid != player {
            continue;
        }
        for entry in queue {
            if let Some(def) = rules.items.get(&entry.item) {
                if def.build_method().is_some() {
                    return true;
                }
            }
        }
    }
    // 不否决：`pending_placement`（已完成未放置普通建筑——非建造手段、无
    // [`DeployState`] 语义、不入实体表，终局时一并作废）；残兵/矿车/资金/电力
    // （存活单位与维持能力，与重建能力无关）。以上一律不看 → 击溃条件成立。
    false
}
