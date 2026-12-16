# 官方 AI 建造速度配置（替代工作/休息窗口）

- **日期**：2026-12-16
- **状态**：已批准（用户「选用第二种方案吧」）
- **范围**：仅 `bots/official`（含 `data/ai/levels.toml`）与文档/测试；不动引擎、协议、哈希。

## 背景与用户诉求

1. 新手档改为全军出击后不再囤兵，但用户仍觉得当前 NPC 强度偏高，想继续弱化。
2. 现有 `work_ticks / rest_ticks` 是全局开关：工作窗口内发全部指令、休息窗口内完全不发指令，
   会同时延迟建造、出兵、放置、进攻、移动、防守，且与“建造速度”概念耦合。
3. 用户选择彻底方案：每档只配一个 `build_speed_permille`，平滑控制建造/出兵速度，
   不影响其它行为；不再使用工作/休息窗口。

## 设计

`data/ai/levels.toml`（四档必填、`deny_unknown_fields`）：

```toml
[rookie]
build_speed_permille = 300

[weak]
build_speed_permille = 600

[medium]
build_speed_permille = 1000

[master]
build_speed_permille = 1000
```

- 语义：`1000` = 满速（不节流）；`800` = 0.8×（下一条同类别订单间隔 ×1.25）。
- Bot 侧实现：每次发出 `Build`（核心建筑/低电/扩建/重建/防御）或 `Train`（步兵/载具/矿车）
  后记录该序列 `ProductionCategory` 的 `next_order = tick + ceil(base_ticks × 1000 / permille)`；
  `base_ticks = ceil(cost × 1000 / production_rate_permille)`（与引擎造价耗时同公式）。
  四队列（Building/Defense/Infantry/Vehicle）分别计时、互不阻塞。
- 未发令时仍允许同一 tick 内的其它动作：`Place` 立即执行，进攻/移动/防守/采矿全速。
- `permille >= 1000` 时完全跳过计时（保证 medium/master 行为与旧版无休息时逐 tick 等价）。
- 配置校验：`1..=1000` 整数；缺字段/未知字段/0/>1000 解析失败，`official` 启动报错退出。
- 默认值校准理由：旧版新手 `100/150` 休息窗口已把步兵压到约 0.4×、载具约 0.7×；
  若新字段直接设 800（相对满速 0.8×）会比旧版更强。实测 400/700 的新手对弱档生存时间
  与原版接近甚至略长，故默认校准为 **菜鸟 300、弱 600、中/大师 1000**，保证比旧版全面
  更慢/更弱且平滑无爆发；用户可只改文件继续微调。

## 测试

- 配置解析/默认值与 `data/ai/levels.toml` 一致/非法输入拒绝。
- 单测：不同类别独立冷却；冷却只延迟下一单不冻结 Attack/Place；`permille=1000` 无延迟；
  `interval = ceil(base×1000/permille)` 数值断言（步兵 50→100@500、坦克 175→350@500 等）。
- 删除 `AiRhythm` 相关单测；原放置扩圈/重试测试使用满速配置隔离节奏。
- 金标准：medium/ffa 恢复旧版无休息摘要；弱/混合 weak 场景按新行为重录；synthetic 不变。
- 冒烟：`run_multi_matches.py` 新手 vs 弱、弱镜像；日志确认不再有停发窗口，
  新手/弱生产间隔与配置一致，且强度不高于旧版。

## 同日追加：新手档再降难度（教学守家档）

用户反馈“最简单的新手档难度再降低一些，让新手玩家不懂规则也能在摸索中生存下来”。
在已有 `build_speed_permille` 基础上追加新手档行为（其它档不变）：

- `build_speed_permille` 新手默认 300 → **200**（Data/`levels.toml` 与内置默认同步）。
- **不主动远征**：`AiLevel::Rookie.initiates_attacks() == false`，`tick_push` 直接返回；
  Bot 不发 Attack/Move，靠引擎自动索敌（射程内）与受击反击守家。玩家不主动打 AI，AI 不会跨图推平玩家。
- **常备陆军上限 3**：`AiLevel::Rookie.army_cap() == Some(3)`；`tick_train` 在矿车分支之后、
  军备训练前统计「存活作战单位 + 生产队列中作战单位 + `pending_spend` 未确认作战单位」，
  达到 3 就停止训练陆军（矿车照常），避免不主动进攻后在家无限囤兵。
- 其余新手弱化保留：两座电厂、2 台矿车、步兵/载具交替、不扩建、不重建、低电不补电厂、
  防御上限 1（威胁触发）。弱/中/大师行为与配置值不变。
- 测试：`rookie_holds_small_garrison_and_never_initiates_attacks` 覆盖不主动 Attack/Move、
  未达上限仍练兵、达上限(存活/在造)停练、弱档仍主动进攻对照；
  `trains_infantry_when_factory_destroyed_and_army_odd` / `trains_vehicle_when_barracks_busy`
  改用弱档隔离 A4 回退语义。黄金哈希不变（场景不含 Rookie）。
- 验证：`cargo test --workspace` 全绿、`cargo build --release --workspace`；
  冒烟日志确认新手 0 次 Attack/Move、常备单位峰值 ≤3、弱档可正常击溃它。
