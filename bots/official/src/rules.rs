//! 官方 AI 需要的规则子集（纯数据，不依赖 `engine`，便于测试构造）。
//!
//! 与 `data/factions/first.toml` 的一致性由 `main.rs` 的
//! `bot_rules_default_matches_first_toml` 测试锁住（P5 A7 / P6 R1）。

use std::collections::BTreeMap;

use protocol::{ItemId, ProductionCategory};

use crate::items::*;

/// 单个条目的 AI 消费字段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotItem {
    pub cost: i64,
    pub footprint: (i32, i32),
    pub power: i64,
    pub is_unit: bool,
    pub category: ProductionCategory,
    pub hp: i64,
    pub damage: i64,
    pub range: i64,
    pub cooldown_ticks: u64,
    /// 前置建筑条目 id（无则 None）；AI 检查该前置有已完成实体才下单。
    pub requires: Option<ItemId>,
}

/// 官方 AI 规则子集（数值全部来自规则表，避免与引擎漂移）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotRules {
    pub items: BTreeMap<ItemId, BotItem>,
    pub build_radius: i32,
    pub max_queue_per_category: usize,
    pub production_rate_permille: u64,
}

#[allow(clippy::too_many_arguments)]
fn item(
    id: ItemId,
    cost: i64,
    footprint: (i32, i32),
    power: i64,
    category: ProductionCategory,
    hp: i64,
    damage: i64,
    range: i64,
    cooldown_ticks: u64,
) -> (ItemId, BotItem) {
    (
        id,
        BotItem {
            cost,
            footprint,
            power,
            is_unit: !matches!(
                category,
                ProductionCategory::Building | ProductionCategory::Defense
            ),
            category,
            hp,
            damage,
            range,
            cooldown_ticks,
            requires: None,
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn item_req(
    id: ItemId,
    cost: i64,
    footprint: (i32, i32),
    power: i64,
    category: ProductionCategory,
    hp: i64,
    damage: i64,
    range: i64,
    cooldown_ticks: u64,
    requires: Option<ItemId>,
) -> (ItemId, BotItem) {
    let (i, mut it) = item(id, cost, footprint, power, category, hp, damage, range, cooldown_ticks);
    it.requires = requires;
    (i, it)
}

impl BotRules {
    /// 与 `data/factions/first.toml` 一致的默认值。
    pub fn first_faction_default() -> Self {
        let entries = [
            item(MCV, 2000, (2, 2), 0, ProductionCategory::Vehicle, 1000, 0, 0, 0),
            item(CONYARD, 2000, (3, 2), 0, ProductionCategory::Building, 1500, 0, 0, 0),
            item(POWER_PLANT, 600, (2, 2), 100, ProductionCategory::Building, 750, 0, 0, 0),
            item(REFINERY, 2000, (3, 2), -60, ProductionCategory::Building, 900, 0, 0, 0),
            item(MINER, 1400, (1, 1), 0, ProductionCategory::Vehicle, 600, 0, 0, 0),
            item(BARRACKS, 500, (2, 2), -30, ProductionCategory::Building, 800, 0, 0, 0),
            item(WAR_FACTORY, 2000, (3, 2), -60, ProductionCategory::Building, 1000, 0, 0, 0),
            // R3：载具 hp 300 → 550（first.toml 同步）。
            item(INFANTRY, 200, (1, 1), 0, ProductionCategory::Infantry, 125, 15, 4, 24),
            item(VEHICLE, 700, (1, 1), 0, ProductionCategory::Vehicle, 550, 30, 5, 30),
            // 防御建筑：机枪碉堡（不耗电）、反坦克炮塔（耗电 40）；都需兵营（6）完成后可造。
            item_req(10, 500, (1, 1), 0, ProductionCategory::Defense, 650, 14, 5, 10, Some(6)),
            item_req(11, 900, (1, 1), -40, ProductionCategory::Defense, 750, 60, 6, 40, Some(6)),
        ];
        BotRules {
            items: entries.into_iter().collect(),
            build_radius: 8,
            max_queue_per_category: 100,
            production_rate_permille: 4000,
        }
    }

    pub fn item(&self, id: ItemId) -> Option<&BotItem> {
        self.items.get(&id)
    }

    pub fn cost(&self, id: ItemId) -> i64 {
        self.items.get(&id).map(|i| i.cost).unwrap_or(0)
    }

    pub fn footprint(&self, id: ItemId) -> (i32, i32) {
        self.items.get(&id).map(|i| i.footprint).unwrap_or((1, 1))
    }

    /// 战斗力权重（整数化 `hp × damage / cooldown / cost²`，放大 1_000_000 保精度）。
    /// 无武器/造价非正 → 0。
    pub fn combat_weight(&self, id: ItemId) -> i128 {
        let Some(it) = self.items.get(&id) else { return 0 };
        if it.damage <= 0 || it.cost <= 0 || it.cooldown_ticks == 0 {
            return 0;
        }
        i128::from(it.hp) * i128::from(it.damage) * 1_000_000
            / i128::from(it.cooldown_ticks)
            / (i128::from(it.cost) * i128::from(it.cost))
    }

    /// 按规则表性价比权重决定下一个军备单位：返回 `true` = 步兵，`false` = 载具。
    /// 向上取整目标步兵数（略偏步兵以抵消载具更贵、更慢下线的 spend 偏差）。
    pub fn next_army_is_infantry(&self, infantry: u64, vehicle: u64) -> bool {
        let wi = self.combat_weight(INFANTRY).max(0);
        let wv = self.combat_weight(VEHICLE).max(0);
        if wi == 0 && wv == 0 {
            return (infantry + vehicle) % 2 == 0;
        }
        let total = u64::from(infantry) + u64::from(vehicle) + 1;
        let w_total = wi + wv;
        let want_inf = (i128::from(total) * wi + w_total - 1) / w_total;
        i128::from(infantry) < want_inf
    }
}
