//! 电力最小闭环（Task 11）：每 tick 步进前供需结算 + 低电生产惩罚（非零下限）。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **结算时点（设计写死）**：供需每 tick 在**模拟步进前**结算一次
//!   （`Engine::step` 阶段②），基于该 tick 开始时的实体集合。结算是**状态判定**
//!   （决议 2）：[`settle_power`] 纯读当前世界，施工完成发生在模拟步进阶段（③）
//!   ——当 tick 的结算已定格、**不追补**，建成自**下一 tick** 的结算起计入供给
//!   （「下 tick 生效」确定性口径，无需完成时间戳）。
//! - **建造中实体既不计需求也不计供给（第一版硬约束）**：「建造中」=
//!   `deploy == Some(`[`DeployState::BuildingUnderConstruction`]`)`——在建电厂
//!   不计供电、在建建筑不计耗电。自救链条两环之一：非零下限保证生产进度永不
//!   为 0，本谓词保证「造电厂自救」这个动作本身不被断电封路（普通建筑在建态
//!   的权威实体建模属 Task 12 生产队列，接入时复用本谓词）。
//! - **[`PowerState`] 按 tick 派生、不落 `WorldState`（决议 4）**：结算结果不是
//!   权威状态、不入状态哈希（哈希编码/扰动/解构三同步红线不触发）；`Engine`
//!   只持非权威观察缓存（[`crate::engine::Engine::power`]），**权威口径 = 每 tick
//!   步进前重算**。消费方（生产 Task 12 / 观察 Task 18）读该缓存取当 tick 结算值。
//! - **低电惩罚非零下限 [`PRODUCTION_SPEED_FLOOR_PERMILLE`] = 250（1/4）**：
//!   充足（`demand ≤ supply` 或无需求）[`POWER_SUFFICIENT_PERMILLE`] = 1000；
//!   不足按 `supply * 1000 / demand`（trunc，i128 中间值防溢出）降档并 clamp 到
//!   `[250, 1000]`——**含建筑生产**：建筑生产与单位生产消费**同一**
//!   [`production_speed_permille`]（同罚不同轨），电厂自身建造同样被调制、
//!   靠非零下限保证完成——断电方永远能慢慢造出电厂自救，无「断电即慢性死亡」
//!   软死局。
//! - 权威状态禁浮点：[`PowerState`] 全整数（‰ 千分比）；供需求和走 i128
//!   中间值 + 饱和收口 `i64`（溢出走协议纪律）。
//! - 惩罚档位/下限值影响胜负，设计要求其参与 `ruleset_hash`——本任务按 brief
//!   签名（`production_speed_permille(&PowerState)` 无 ruleset 入参）以代码常量
//!   钉死、由规约测试断言值；数据化入规则集哈希挂起待裁决（见 task-11 报告）。

use crate::ruleset::Ruleset;
use crate::state::{DeployState, WorldState};

/// 电力供需结算结果（每 tick 步进前派生；权威口径禁浮点 → 全 `i64`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PowerState {
    /// 总供给（已建实体正 `power` 条目之和，≥ 0；建造中实体不计）。
    pub supply: i64,
    /// 总需求（已建实体负 `power` 条目绝对值之和，≥ 0；建造中实体不计）。
    pub demand: i64,
}

/// 电力充足档（‰）：`demand ≤ supply` 或无需求时的生产速度。
pub const POWER_SUFFICIENT_PERMILLE: i64 = 1000;

/// 低电惩罚**非零下限**（‰）= 250（1/4，设计写死）：断电方生产速度地板，
/// **含建筑生产**（电厂自身建造同罚）——自救链条闭合，测试钉死该值。
pub const PRODUCTION_SPEED_FLOOR_PERMILLE: i64 = 250;

/// 每 tick **步进前**电力结算（`Engine::step` 阶段②唯一调用点；纯读不改世界）。
///
/// 口径：遍历实体（`BTreeMap` 自然键序，确定性），按条目 [`crate::ruleset::ItemDef::power`]
/// 符号分侧累计——正 = 供电、负 = 耗电；**建造中实体两侧都不计**（自救链条
/// 硬约束）。结算为**全局合计**（brief 钉死的单 [`PowerState`] 口径：单次结算、
/// 单值返回，无按席位拆分）。条目缺失属不变量违例（实体 `kind` 必在规则表），
/// 防御性跳过不 panic（确定性不破坏）。
///
/// 签名取 `&mut` 为 `step()` 阶段②调用口径（与 Task 4 空钩子一致）；本实现
/// **只读**，测试断言结算前后 `hash_state` 不变。
pub fn settle_power(world: &mut WorldState, rules: &Ruleset) -> PowerState {
    // i128 中间值：单条目 power 为 i64，条目数受内存约束，累计绝不溢出 i128。
    let mut supply: i128 = 0;
    let mut demand: i128 = 0;
    for e in world.entities.values() {
        // 建造中实体既不计需求也不计供给（谓词 = 在建态；见模块语义契约）。
        if matches!(e.deploy, Some(DeployState::BuildingUnderConstruction { .. })) {
            continue;
        }
        let Some(def) = rules.items.get(&e.kind) else {
            continue;
        };
        if def.power > 0 {
            supply += i128::from(def.power);
        } else if def.power < 0 {
            // 耗电取绝对值累计；i128 内取负对 i64 输入绝不溢出。
            demand += -i128::from(def.power);
        }
    }
    PowerState { supply: sat_i64(supply), demand: sat_i64(demand) }
}

/// 生产速度（‰，**含建筑生产**——单位与建筑消费同一函数，同罚）：
/// 充足（`demand ≤ supply` 或无需求）1000；不足按 `supply * 1000 / demand`
/// （trunc 向零取整；两非负即 floor）降档，**clamp 到 [250, 1000]**。
///
/// 溢出口径：`supply * 1000` 对 `i64` 可溢出 → i128 中间值计算，再饱和收口。
pub fn production_speed_permille(p: &PowerState) -> i64 {
    // 充足档：无需求（demand ≤ 0）或供给 ≥ 需求（覆盖 demand == 0 → 1000）。
    if p.demand <= 0 || p.demand <= p.supply {
        return POWER_SUFFICIENT_PERMILLE;
    }
    // 不足：i128 中间值防溢出；除数 demand > 0（上分支已排除 ≤ 0 与 ≤ supply）。
    let raw = i128::from(p.supply) * i128::from(POWER_SUFFICIENT_PERMILLE) / i128::from(p.demand);
    raw.clamp(
        i128::from(PRODUCTION_SPEED_FLOOR_PERMILLE),
        i128::from(POWER_SUFFICIENT_PERMILLE),
    ) as i64
}

/// `i128 → i64` 饱和收口（溢出走协议纪律：饱和，不 wrapping）。
fn sat_i64(v: i128) -> i64 {
    v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}
