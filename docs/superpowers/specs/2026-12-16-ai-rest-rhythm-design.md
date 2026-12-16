# 官方 AI 休息节奏 + 新手档改全军出击（设计）

- **日期**：2026-12-16
- **状态**：已批准（用户「可以按照你推荐的来改吧 做好测试」）
- **范围**：仅 `bots/official`（含新配置文件）与文档/测试；不动引擎、协议、世界哈希。

## 背景

用户对局（`out/matches/1797412106-seed102242.ndjson`）发现默认「新手」NPC 在家囤兵不出击：
它到 tick 4800（4 分钟）才第一次 `Attack`，且只派 2 个单位；此时已训练 51 步兵 + 9 坦克。
根因是 `AiLevel::Rookie` 的「首波 4800 tick 延迟 + 每 900 tick 最多派 2 个未派出过的单位」；
在 4× 生产速度下生产远快于添油，其余部队永久留在家里。弱/中/大师档攒够阈值即全军
`Attack`，不存在此现象。AI 各档参数目前写死在 `AiLevel` 方法中，无文件可配置。

## 目标

1. 新手档撤销「4 分钟首波 + 每 45 秒 2 个添油」，改为与其他档一致的「攒够阈值全军出击」，
   消除囤兵观感。
2. 四档官方 AI 增加可配置文件化的「工作/休息」周期：
   - 独立配置文件 `data/ai/levels.toml`，每档 `work_ticks` + `rest_ticks`。
   - Bot 连续工作 `work_ticks` 后进入 `rest_ticks` 休息；**休息期间不发送任何指令**
     （`on_observation` 返回空），休息结束后恢复。已发出的指令/引擎内生产、采矿、战斗照常推进。
   - 用休息节奏降低新手/弱档难度；中/大师默认不休息。
3. `official` 入口默认读取 `data/ai/levels.toml`，支持 `--ai-config <path>` 覆盖；
   文件缺失、解析失败或参数非法时启动报错退出，不静默吞掉。

## 非目标

- 不改引擎/协议/哈希/规则表，不暂停整个模拟世界。
- 不把 `AiLevel` 其他参数（建造序、推线阈值、矿车目标等）迁入配置。
- 不改客户端菜单与难度名称。

## 配置与语义

`data/ai/levels.toml`：

```toml
[rookie]
work_ticks = 100
rest_ticks = 150

[weak]
work_ticks = 150
rest_ticks = 50

[medium]
work_ticks = 0
rest_ticks = 0

[master]
work_ticks = 0
rest_ticks = 0
```

- 四档字段必填；未知字段/缺字段报错。`work_ticks` 与 `rest_ticks` 必须同时为 0（禁用休息）
  或同时 > 0（启用周期），`work + rest` 不得溢出 `u64`。
- 周期从 Bot **首次收到观察的 tick**（`cycle_start`）起算：
  `pos = (tick - cycle_start) % (work + rest)`；`pos >= work` 为休息。
  因此开局第一时间正常部署/建造，不会一上来就睡。
- 休息期间跳过全部指令生成（部署/建造/训练/推进）；不推进 `seq`，不发空批次。
- 默认构造器（测试/引擎内驱动）使用与 `data/ai/levels.toml` 一致的内置默认值；
  `main.rs` 用 `--ai-config` 或默认路径读取文件后 `.with_rhythm(cfg.get(level))` 注入。
- 默认值意图：新手工作 5s / 休息 7.5s（约 40% 活跃）；弱 7.5s / 2.5s（75% 活跃）；
  中/大师全速。数值可后续只改文件调平衡。
- **观感修订（同日）**：初版用长周期（新手 600/900 = 30s/45s、弱 900/300），
  实战出现「前期冻住 45 秒、醒来一次性搬建筑/出兵」的突兀脉冲。改为同活跃占比的
  短周期（100/150、150/50），保留难度减速但把单次停顿压到 2.5–7.5 秒，观感平滑。

## 方案取舍

- **全局工作/休息窗口（选用）**：最贴合「休息时间内不做任何动作，相当于停滞慢半拍」，
  一个配置字段即可按档调节奏；代价是休息中刚完成的生产条目要等醒来后才放置/继续下单。
- 每条指令后加固定冷却（未选）：只是把现有节流间隔放大，观感像卡顿而非阶段性停滞，
  且要改很多发令点。
- 引擎级暂停（未选）：需改模拟规则/哈希/协议，超出降 AI 难度范围且破坏回放确定性。

## 约束与测试

- `bots/official` 新增 `serde`（derive）+ `toml` 依赖（workspace 已有）。
- 单测：配置解析/默认值与文件一致/非法配置报错；休息期间无指令、休息后恢复、
  禁用配置永不休息；新手达标即全军攻击且新兵加入后补发 Attack（不再囤兵）。
- 金标准：弱档默认开始休息会使 `golden_hash` 中两个 weak 场景世界演进改变，
  属预期行为变更，重录并记录原因；`synthetic` 场景不变。
- 验证：`cargo test --workspace` 全绿；`cargo build --release --workspace`；
  `run_multi_matches.py` 新手 vs 弱、弱 vs 弱小样本无超时/异常终局，日志确认
  新手 Attack 覆盖全军、不再长期留家。
- README §7.4 与 `docs/AGENT_HANDOFF.md` 同步更新。

## 落地验证（2026-12-16）

- `cargo test --workspace` 全绿；`cargo build --release --workspace` 成功。
- `out/analysis/rest_smoke/`：rookie vs weak 双向各 2 seed 均弱档胜（无超时）；
  weak 镜像 2 seed 正常终局；`rw_1/match.ndjson` 新手 12 次 Attack 均带全部当时陆军。
- `golden_hash` 仅含 weak 的两个场景摘要按预期重录（medium/ffa/synthetic 不变）；
  缺失 `--ai-config` 路径退出码 1 并打印错误。
