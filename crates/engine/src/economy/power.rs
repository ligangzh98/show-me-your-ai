//! 电力最小闭环（Task 11）：每 tick 步进前**按席位**供需结算 + 低电生产惩罚（非零下限）。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **结算时点（设计写死）**：供需每 tick 在**模拟步进前**结算一次
//!   （`Engine::step` ⓪ 相位，先于指令应用 ① 与模拟步进 ②），基于该 tick
//!   开始时的实体集合（⓪ 先于 ①② = 结构性事实）。结算是**状态判定**
//!   （决议 2）：[`settle_power`] 纯读当前世界，放置（①）/施工完成（②）都发生在
//!   结算之后——当 tick 的结算已定格、**不追补**，建成自**下一 tick** 的结算起计入供给
//!   （「下 tick 生效」确定性口径，无需完成时间戳）。
//! - **按席位结算（每方独立，正确性口径）**：[`settle_power`] 按 `entity.owner`
//!   归集供需为 `BTreeMap<PlayerId, PowerState>`——供电只归建方，**A 的电厂不给 B
//!   供电**（设计「己方资金/电力」经济摘要、「断电方自救」均以席位为单位）；资金本
//!   就是每席位 `PlayerState::funds`，电力同口径。[`production_speed_permille`] 保持
//!   **单席位**入参粒度：调用方传对应席位的结算值（缺席位 = 无实体 = 无需求 =
//!   充足档）。
//! - **建造中实体既不计需求也不计供给（第一版硬约束）**：「建造中」=
//!   `deploy == Some(`[`DeployState::BuildingUnderConstruction`]`)`——在建电厂
//!   不计供电、在建建筑不计耗电。自救链条两环之一：非零下限保证生产进度永不
//!   为 0，本谓词保证「造电厂自救」这个动作本身不被断电封路。
//!   **模型定案（在建表示）**：世界内该态**只存在于 MCV 部署链**
//!   （`Some(在建)` ⟺ 建造手段类在建，`kind` = 建造厂条目）；普通建筑走
//!   「队列产出 → 完成未放置 → 放置即完成」（Task 12），实体恒 `None`、放置
//!   生效的建筑**下一 tick 结算**计入供需。本谓词保持**泛化口径**（凡在建态
//!   一律两侧不计），语义自动正确。**若 Task 12 改引入普通建筑在建表示，
//!   同步扩展 `state.rs` 不变量与本口径**。
//! - **[`PowerState`] 按 tick 派生、不落 `WorldState`（决议 4）**：结算结果不是
//!   权威状态、不入状态哈希（哈希编码/扰动/解构三同步红线不触发）；`Engine`
//!   只持非权威观察缓存（[`crate::engine::Engine::power`]），**权威口径 = 每 tick
//!   步进前重算**。消费方（生产 Task 12）读该缓存取当 tick 结算值；观察
//!   （Task 18）经 [`power_by_player`] 按当前世界派生**同口径**经济摘要快照
//!   （观察是非权威信息快照，确定性不受影响）。
//! - **低电惩罚非零下限读规则表 [`Ruleset::low_power_floor_permille`]（默认
//!   [`PRODUCTION_SPEED_FLOOR_PERMILLE`] = 250 = 1/4，设计写死）**：充足
//!   （`demand ≤ supply` 或无需求）[`POWER_SUFFICIENT_PERMILLE`] = 1000；
//!   不足按 `supply * 1000 / demand`（trunc，i128 中间值防溢出）降档并 clamp 到
//!   `[下限, 1000]`——**含建筑生产**：建筑生产与单位生产消费**同一**
//!   [`production_speed_permille`]（同罚不同轨），电厂自身建造同样被调制、
//!   靠非零下限保证完成——断电方永远能慢慢造出电厂自救，无「断电即慢性死亡」
//!   软死局。下限是**影响胜负的数值**，按设计参与 `ruleset_hash`（数据字段，
//!   扰动必变，测试钉死）。
//! - 权威状态禁浮点：[`PowerState`] 全整数（‰ 千分比）；供需求和走 i128
//!   中间值 + 饱和收口 `i64`（溢出走协议纪律）。

use std::collections::BTreeMap;

use protocol::PlayerId;

use crate::ruleset::Ruleset;
use crate::state::{DeployState, WorldState};

/// 单席位电力供需结算结果（每 tick 步进前派生；权威口径禁浮点 → 全 `i64`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PowerState {
    /// 该席位总供给（已建实体正 `power` 条目之和，≥ 0；建造中实体不计）。
    pub supply: i64,
    /// 该席位总需求（已建实体负 `power` 条目绝对值之和，≥ 0；建造中实体不计）。
    pub demand: i64,
}

/// 电力充足档（‰）：`demand ≤ supply` 或无需求时的生产速度。
pub const POWER_SUFFICIENT_PERMILLE: i64 = 1000;

/// 低电惩罚**非零下限**默认值（‰）= 250（1/4，设计写死）：断电方生产速度地板，
/// **含建筑生产**（电厂自身建造同罚）。实际下限以规则表数据
/// [`Ruleset::low_power_floor_permille`]（默认取本常量、入 `ruleset_hash`）为准。
pub const PRODUCTION_SPEED_FLOOR_PERMILLE: i64 = 250;

/// 每 tick **步进前**电力结算（`Engine::step` ⓪ 相位唯一调用点；纯读不改世界）。
///
/// **按席位结算**：遍历实体（`BTreeMap` 自然键序，确定性），按 `entity.owner`
/// 归集到该席位条目，按条目 [`crate::ruleset::ItemDef::power`] 符号分侧累计
/// ——正 = 供电、负 = 耗电；**建造中实体两侧都不计**（自救链条硬约束）。返回
/// `BTreeMap<PlayerId, PowerState>`（`PlayerId` 升序，确定性）；**只含拥有实体的
/// 席位**（无实体 = 无需求 = 充足档，缺席位由调用方按 `PowerState::default` 兜底）。
/// 条目缺失属不变量违例（实体 `kind` 必在规则表），防御性跳过不 panic
/// （确定性不破坏）。
///
/// 签名取 `&mut` 为 `step()` ⓪ 相位调用口径（与 Task 4 空钩子一致）；本实现
/// **只读**，测试断言结算前后 `hash_state` 不变。
pub fn settle_power(world: &mut WorldState, rules: &Ruleset) -> BTreeMap<PlayerId, PowerState> {
    power_by_player(world, rules)
}

/// 只读电力结算（[`settle_power`] 的纯读核心；观察管线（Task 18 经济摘要）
/// 复用**同一口径**——建造中实体两侧不计、按席位归集、正供电/负耗电分侧累计）。
/// 返回口径与 [`settle_power`] 完全一致（只含拥有实体的席位，键序 `PlayerId` 升序）。
pub fn power_by_player(world: &WorldState, rules: &Ruleset) -> BTreeMap<PlayerId, PowerState> {
    // 每席位 (供给, 需求) 累计：i128 中间值——单条目 power 为 i64，条目数受内存
    // 约束，累计绝不溢出 i128。
    let mut acc: BTreeMap<PlayerId, (i128, i128)> = BTreeMap::new();
    for e in world.entities.values() {
        // 有实体即建席位条目（含仅在建实体的席位 → (0, 0)），键序 = PlayerId 升序。
        let slot = acc.entry(e.owner).or_insert((0, 0));
        // 建造中实体既不计需求也不计供给（谓词 = 在建态；见模块语义契约）。
        if matches!(e.deploy, Some(DeployState::BuildingUnderConstruction { .. })) {
            continue;
        }
        let Some(def) = rules.items.get(&e.kind) else {
            continue;
        };
        if def.power > 0 {
            slot.0 += i128::from(def.power);
        } else if def.power < 0 {
            // 耗电取绝对值累计；i128 内取负对 i64 输入绝不溢出。
            slot.1 += -i128::from(def.power);
        }
    }
    acc.into_iter()
        .map(|(owner, (supply, demand))| {
            (owner, PowerState { supply: sat_i64(supply), demand: sat_i64(demand) })
        })
        .collect()
}

/// 单席位生产速度（‰，**含建筑生产**——单位与建筑消费同一函数，同罚）：
/// 充足（`demand ≤ supply` 或无需求）1000；不足按 `supply * 1000 / demand`
/// （trunc 向零取整；两非负即 floor）降档，**clamp 到 [`Ruleset::low_power_floor_permille` 下限, 1000]**。
///
/// 入参粒度 = **单席位** [`PowerState`]（调用方传对应席位的结算值；席位间互不影响）。
/// 下限**读规则表数据**（默认 [`PRODUCTION_SPEED_FLOOR_PERMILLE`] = 250，入
/// `ruleset_hash`）——不是代码常量，扰动数据必改行为。
///
/// 溢出口径：`supply * 1000` 对 `i64` 可溢出 → i128 中间值计算，再饱和收口。
pub fn production_speed_permille(p: &PowerState, rules: &Ruleset) -> i64 {
    // 充足档：无需求（demand ≤ 0）或供给 ≥ 需求（覆盖 demand == 0 → 1000）。
    if p.demand <= 0 || p.demand <= p.supply {
        return POWER_SUFFICIENT_PERMILLE;
    }
    // 不足：i128 中间值防溢出；除数 demand > 0（上分支已排除 ≤ 0 与 ≤ supply）。
    let raw = i128::from(p.supply) * i128::from(POWER_SUFFICIENT_PERMILLE) / i128::from(p.demand);
    // 下限读规则表（数据驱动）；防御收口到上界——下限 > 1000 时 clamp 下界不得
    // 超上界（非法数据不 panic，行为 = 无惩罚，仍由 ruleset_hash 暴露该数据）。
    let floor =
        i128::from(rules.low_power_floor_permille).min(i128::from(POWER_SUFFICIENT_PERMILLE));
    raw.clamp(floor, i128::from(POWER_SUFFICIENT_PERMILLE)) as i64
}

/// `i128 → i64` 饱和收口（溢出走协议纪律：饱和，不 wrapping）。
fn sat_i64(v: i128) -> i64 {
    v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}
