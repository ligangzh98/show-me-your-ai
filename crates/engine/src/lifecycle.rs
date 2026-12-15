//! 实体移除的唯一入口（E9 / 审查 D5）：生产钩子 → 移除 → 清理全表引用。
//!
//! 调用方负责「为什么移除」（击毁/出售/席位淘汰），本函数只负责「移除后世界一致」。
//! 权威状态无浮点/无哈希表；按实体表升序清理，确定性。

use protocol::EntityId;

use crate::ruleset::Ruleset;
use crate::state::{MinerPhase, WorldState};

/// 移除实体的唯一入口：生产钩子 → 移除 → 清理所有指向它的引用。
/// 调用方负责"为什么移除"（击毁/出售/席位淘汰），本函数只负责"移除后世界一致"。
pub fn remove_entity(world: &mut WorldState, rules: &Ruleset, id: EntityId) {
    // 生产建筑被毁/出售/淘汰：取消其类别队列并退已付（必须在移除实体之前读取）。
    crate::economy::production::on_building_destroyed(world, id, rules);
    if world.entities.remove(&id).is_none() {
        return;
    }
    for e in world.entities.values_mut() {
        // 攻击引用清理（口径 = 原 apply_damage / apply_sell 并集，两处逐字一致）：
        // 显式追击清 move_target/path_param；移动中的自动目标保留独立移动。
        if e.attack_target == Some(id) {
            e.attack_target = None;
            if !e.auto_attack {
                e.move_target = None;
                e.move_int.path_param = 0;
            }
            e.auto_attack = false;
        }
        // 矿车引用精炼厂清理（原在 tick_miners 中延迟处理，统一收到移除入口）。
        let mut clear_move = false;
        if let Some(st) = e.miner.as_mut() {
            if st.target_refinery == Some(id) {
                st.target_refinery = None;
                if st.phase == MinerPhase::TravelingToRefinery {
                    st.phase = MinerPhase::Idle;
                    clear_move = true;
                }
            }
        }
        if clear_move {
            e.move_target = None;
            e.move_int.path_param = 0;
        }
    }
}
