//! 击溃判定（rout）：[`has_build_means`] —— 终局裁决（Task 17）的**判定原语**。
//!
//! # 语义契约（产品口径，2026-12 修订）
//!
//! `has_build_means(world, rules, player) == false`（该席位被击溃）当且仅当该席位
//! **既没有任何建筑、也没有可重新展开的基地车**：
//!
//! 1. 场上没有**任何建筑**（`category == Building`，**含在建**的建造厂）——
//!    只要还剩一栋兵营/电厂/精炼/车厂，就不算输；
//! 2. 没有**可机动基地车**（`DeployableFactory` + [`DeployState::McvMobile`]，
//!    可以重新展开重建）；
//! 3. 生产队列里没有仍在推进的**建筑**或**可部署基地车**条目（完成即成建筑/基地车）。
//!
//! **不否决**：`pending_placement`（已完成但未放置的建筑）**不**否决 rout——
//! 它没有落到地图上、不可被摧毁，若算「还活着」就能故意不放置拖到超时判分
//! （已确认的漏洞）；放下去之后才重新拥有建筑。残兵、矿车、资金、电力同样不否决。
//!
//! **与旧口径的差异**：旧口径是「无建造厂且无基地车即输」，导致打掉建造厂立刻判负；
//! 现按产品要求改为「所有建筑被清空」才判负（RA2 的全面摧毁手感），基地车仍是复活点。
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
    // ① 场上任何建筑（含在建建造厂）都算「建筑还在」。
    for e in world.entities.values() {
        if e.owner != player {
            continue;
        }
        let Some(def) = rules.items.get(&e.kind) else { continue };
        if def.category == crate::ruleset::ItemCategory::Building {
            return true;
        }
        // ② 可机动基地车（可以重新展开重建）。
        if matches!(
            (def.build_method(), e.deploy),
            (Some(BuildMethod::DeployableFactory), Some(DeployState::McvMobile))
        ) {
            return true;
        }
    }
    // ③ 队列中仍在生产的建筑 / 可部署基地车。
    //    注意：`pending_placement`（已完成未放置）**不算**——不可摧毁的条目
    //    不能当免死金牌（否则故意不放置即可拖 timeout）。
    for ((pid, _category), queue) in &world.queues {
        if *pid != player {
            continue;
        }
        for entry in queue {
            let Some(def) = rules.items.get(&entry.item) else { continue };
            if def.category == crate::ruleset::ItemCategory::Building
                || def.build_method().is_some()
            {
                return true;
            }
        }
    }
    false
}
