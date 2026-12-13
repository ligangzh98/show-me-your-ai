# python_miner —— 第三方跨语言示例 Bot（Python 标准库）

**不依赖任何本仓 Rust 代码**的独立进程 Bot：验证「数值语义契约」对第三方
可用——NDJSON 线格式、严格整数（禁浮点、`|v| ≤ 2^53`）、坐标/血量/资金的
scale 换算**全部取自握手字段**（[`main.py`](main.py) 手写编解码，`json` 只借
语法）。它与官方 Bot（`bots/official`）**走同一条公开协议、同一过滤观察**，
占一侧对战官方 Bot（设计成功标准 3）。

## 线格式速查（与 `crates/protocol` 逐一对表）

- **NDJSON**：每行一个 JSON 对象（UTF-8），单条消息不换行。
- **严格整数**：世界量一律 JSON 整数，浮点（含 `1.0`）与 `|v| > 2^53` 拒收；
  发出面同样校验（Bot 侧允许浮点**计算**，发数必须整数）。
- **握手九字段**：`engine_version` / `ruleset_hash` / `map_hash` /
  `coord_scale` / `hp_scale` / `money_scale` / `tick_hz` / `slot` / `role`——
  任一不符即拒连。坐标 = 1/`coord_scale` 格定点、血量 = 1/`hp_scale`、
  资金 = 1/`money_scale`（换算见 `main.py` 的 `to_grid`/`to_hp`/`to_money`）。
- **指令**（`{"player","seq","tick","kind"}`，`seq` 严格递增）：
  `kind` 为 serde 外部标签枚举，如
  `{"Mine":{"units":[5],"target":null}}`（`target` 缺键/null = 自动寻矿，
  `{"x":..,"y":..}` = 指定矿区）、`{"Train":{"item":5}}`、
  `{"Move":{"units":[..],"to":{"x":..,"y":..}}}`、`{"Attack":{"units":[..],"target":9}}`。
- **观察**（宿主每 tick 一行）：`{tick, you, entities[{id,owner,kind,pos_x,pos_y,hp}],
  economy{funds,power_supply,power_demand}, production[{item,category,progress,total}],
  pending_placement[item]}`——参赛席位只有己方经济与己方生产面，无小地图/空间
  聚合字段（想要聚合只能自己算）；终局最后一行另带 `end_state`（胜负/平 +
  每席位 reason）。

## 连接步骤（起宿主 → 跑官方 → 跑 python，对战一局）

> **一键无头对局**：`scripts/run_bot_match.sh` 自动完成下面三步（构建 → 起
> 宿主 → 起官方/Python → 等终局），日志落 `task-22-evidence/e2e/`，退出码
> 非零即验收失败（`end_state: none` = ticks 用尽未终局，退出 2）。

在仓库根目录（先 `cargo build --release` 一次亦可，下面用 `cargo run` 现场编译）：

```sh
# ① 起宿主（等待 2 个 Bot 连接；--map 用真地图，--fast 快跑不限速。
#    启动即打印握手元数据落盘路径 + 两条可直接复制的连接命令）
cargo run --release -p engine --bin tcp_host -- \
    --listen 127.0.0.1:9000 --seats 2 --seed 7 --ticks 24000 \
    --log /tmp/botmatch.ndjson --map data/maps/duel_64.toml --fast

# ② 另开终端：官方 Bot 占席位 0（真实 TCP，与第三方同协议）
cargo run --release -p official -- \
    --addr 127.0.0.1:9000 --slot 0 --map data/maps/duel_64.toml

# ③ 另开终端：本 Python 示例占席位 1。--meta = 宿主落盘的握手元数据真源
#    （缺省会直接报错退出；路径以宿主启动打印为准，这里对应 --log 同名 .json）
python3 bots/examples/python_miner/main.py --addr 127.0.0.1:9000 --slot 1 \
    --meta /tmp/botmatch.handshake.json
```

宿主启动时会打印握手元数据路径与这两条连接命令，直接复制即可。对局结束宿主
打印 `end_state`（胜/负/平 + `reason`），指令日志落 `--log`（可回放）。
`--ticks` 只是**上限**：用尽仍未分胜负时宿主打印 `end_state: none`（合法收束，
不是崩溃；提高 `--ticks` 或等软超时计分即可出现终局）。
真人观战/客户端接入等更多玩法见 `crates/client/README.md`。

> 握手口径：**对端先发一行，宿主回一行**——本示例先发握手（`slot` = `--slot`
> 声明、`role` 恒为 `Player`），宿主逐字段校验元数据九字段（`engine_version` /
> `ruleset_hash` / `map_hash` / `coord_scale` / `hp_scale` / `money_scale` /
> `tick_hz` / `slot` / `role`）与席位区间，任一不符即拒连；通过后宿主回一行
> 己方握手，本示例再逐字段核对（`verify_handshake`）。`--meta` 是**强制**的
> 本地元数据真源（宿主启动时落盘的 `*.handshake.json`，含真哈希与换算表）：
> 示例不自行装载数据表；真实第三方也可自行装载同一份数据表算出同口径哈希后
> 逐字段核对，`bot_sdk::connect`（Rust）即此口径。

## 自检（不连网）

```sh
python3 -m py_compile bots/examples/python_miner/main.py   # 语法
python3 bots/examples/python_miner/main.py --selftest      # 编解码/握手/scale 解码
```

`--selftest` 用断言钉住：指令线格式逐字节 = serde 外部标签枚举、严格整数
双向拒绝浮点/超界、scale 解码取自握手字段（故意用 `coord_scale=512` 反硬编码）、
`Mine{target}` 两种语义、弱 AI 只带己方单位。

## 弱 AI 做什么（决议 2）

部署基地车 → 电厂 → 精炼厂（`Build`）→ 战车工厂 → 2 矿车（`Train`）→
`Mine{units, target: None}`（恢复/继续自动寻矿）→ 载具攒队后
`Move`/`Attack` 推向敌方（敌方坐标来自观察）。无寻路脑、无微操，弱但完整；
「Build（精炼）」是链条核心，电厂/车厂是让它真能采到矿的最小前置。
