# 类红警 2 · 单机 RTS（Rust 引擎 + 外挂 Bot + 等轴客户端）

一句话：**宿主进程里跑唯一一份确定性权威状态**（20 Hz tick，定点整数），人类客户端和 AI Bot
都只能「收观察帧、交指令」——客户端**零模拟逻辑**，Bot **不碰引擎内部**。玩法上尽量还原
《红色警戒 2》：先生产、后放置，渐进扣款、电力调制生产、采矿车自动采矿、
**建筑全部被摧毁才判负**（基地车仍可重展开复活）的击溃裁决。

- 设计真源：[`docs/superpowers/specs/2026-12-12-ra2-like-rts-design.md`](docs/superpowers/specs/2026-12-12-ra2-like-rts-design.md)
- 会话交接 / 现状：[`docs/AGENT_HANDOFF.md`](docs/AGENT_HANDOFF.md)
- 测试规约：[`docs/测试规约.md`](docs/测试规约.md)
- 客户端细节：[`crates/client/README.md`](crates/client/README.md)
- 像素美术规范：[`docs/art/style-bible.md`](docs/art/style-bible.md)

---

## 目录

1. [快速开始](#1-快速开始)
2. [总体架构](#2-总体架构)
3. [Tick 管线](#3-tick-管线)
4. [Mermaid 时序图](#4-mermaid-时序图)
5. [模块地图（谁负责什么）](#5-模块地图谁负责什么)
6. [目录结构](#6-目录结构)
7. [数据、规则与确定性契约](#7-数据规则与确定性契约)
8. [扩展指南](#8-扩展指南)
9. [v1 已知限制](#9-v1-已知限制)

---

## 1. 快速开始

前置：Rust stable（workspace，`resolver = "2"`）、macOS/Linux（窗口用 macroquad）。

```bash
cargo build --release --workspace
```

### 1.1 一条命令（推荐）

```bash
scripts/play.sh
```

打开**启动器菜单**：选地图 / 模式 / 对手（官方 AI 或 Python 第三方示例）/ 官方 AI 难度
（新手 / 弱 / 中 / 大师，默认新手）/ 初始速度 → 点「开始游戏」。启动器会用子进程拉起
`tcp_host` 与对手 Bot（端口自动挑选、日志落 `out/matches/`），自己作为席位 1 连入，
无需记参数。**种子不在菜单展示**：每次启动自动随机，实际种子仍保留在日志文件名
`out/matches/<时间>-seed<种子>.ndjson` 里（随机地图文件名也带 seed）。

```bash
scripts/play.sh --quick   # 跳过菜单：第一张地图 / 官方 AI / 随机种子 / 1×
```

> 首次运行（或改过代码后）`play.sh` 会自动做一次增量 `cargo build --release --workspace`。

### 1.2 手动分步（启动器做的事，等价命令）

```bash
# ① 宿主：权威引擎 + 20 Hz 实时节拍（--speed 2 = 2 倍速起步）
target/release/tcp_host --listen 127.0.0.1:9116 --seats 2 --seed 7 --ticks 24000 \
  --log out/m.ndjson --map data/maps/duel_64.toml --speed 1 &

# ② 官方 AI（席位 0；--level weak|medium|master，缺省 weak）
target/release/official --addr 127.0.0.1:9116 --slot 0 --map data/maps/duel_64.toml --level weak &

# ③ 人类客户端（席位 1）
target/release/client --connect 127.0.0.1:9116 --slot 1 --map data/maps/duel_64.toml
```

### 1.3 内嵌宿主 / 无头双 Bot（调试与回归）

```bash
# 内嵌宿主（自己试玩，对手是 echo 占位 Bot）
target/release/client --embedded --map data/maps/duel_64.toml

# 一键双 Bot 无头对局（host + 官方 AI + Python 示例），产物在 out/botmatch
scripts/run_bot_match.sh
AI_LEVEL=master scripts/run_bot_match.sh   # 官方 AI 难度：rookie / weak / medium / master

# 并发多局（host + 双官方 AI + 旁观摘要），产物在 out/analysis/
python3 scripts/run_multi_matches.py --seeds 1 2 3 4 --jobs 4 --level medium
python3 scripts/run_multi_matches.py --seeds 11 12 --level0 weak --level1 master
```

### 1.3b 本地 AI 代打（本地部署的 OpenAI 兼容模型全权指挥）

菜单里把「我的席位」切到 **本地 AI** → `配置…` 填地址/模型/密钥 → `检测` 通过 → `开始游戏`。
开局后客户端以**旁观**身份进局，所有建造/出兵/采矿/移动/攻击指令都由本地模型发出，
模型可以一次排好建造顺序（`plan_build`，最多 10 项、可插队），Bot 在上一栋造完后**自动接着造**，不用等模型下一轮；也能 `unplan_build` 撤项 / `cancel_build` 取消在造的那栋。左侧半透明侧栏固定显示它当前的生产状态（`生产/待放置/计划/部队/在建`）（`生产：精炼厂 62% ｜ 待放置：电厂 ｜ 部队：步兵4 载具1 矿车2 ｜ 在建：建造厂 84%`），下面是每轮决策历史（`16.1秒｜思考3.2秒｜造 power_plant…`，滚轮 / PgUp·PgDn 回看，滚到底跟随最新）。完整 prompt/响应落 `out/llm/<时间>-seed<种子>.log`。

```bash
# 1) 起本地模型（以 Ollama 为例；任意 OpenAI 兼容端点都行）
ollama serve
ollama pull qwen2.5:14b

# 2) 开游戏 → 我的席位「本地 AI」→ 地址 http://127.0.0.1:11434/v1 → 模型 qwen2.5:14b → 检测 → 开始
scripts/play.sh

# 无头冒烟（假端点，验证链路 / 不花钱）
python3 scripts/run_llm_match.py --mock --seeds 1

# 用真模型跑一局并打印「首个电厂/精炼/兵营/车厂/首次攻击」的 tick（判断它会不会玩）
python3 scripts/run_llm_match.py --report --model qwen2.5:14b
```

- **代打风格**（仅「我的席位 = 本地 AI」时可选，默认「全权」）：
  - **全权**：模型逐条出指令（建造/出兵/采矿/移动/攻击全由它决定），原行为不变
  - **指挥**：模型只出战略意图（`build_order` 建造顺序 / `miner_target` 矿车数 /
    `train` 配比 + `army_target` / `stance` 守家或进攻 / `attack_target`），
    Bot 内确定性执行器负责部署、放置、排队建造、采矿、出兵与部队调度；
    默认 5 秒一轮、模型超时不判负（继续执行上一份意图、退避重试）；
    执行器**只造 `build_order` 里的建筑**，不做任何保底补造
- **多份档案**：`配置…` 里点 `新建` → 填名字/地址/模型/密钥 → 勾「记住密钥」→ `保存`；
  `< >` 切换档案，`删除` 移除。最多 20 份，下次开游戏默认选中上次用的那份。
- 输入框支持**粘贴即替换整栏**：点一下输入框（出现光标）后 `⌘V`，或点模态右下角的 `粘贴` 按钮。
- 档案存在用户配置目录，勾「记住密钥」才落盘；文件权限 0600、密钥不进命令行参数。
  配置文件位置也直接印在配置模态底部，**可以直接编辑**：

  `~/Library/Application Support/show-me-your-ai/llm_profiles.json`（macOS；Linux 为
  `$XDG_CONFIG_HOME/show-me-your-ai/llm_profiles.json`）

  ```json
  {
    "version": 1,
    "selected": "strata-qwen4",
    "profiles": [
      {
        "name": "strata-qwen4",
        "base_url": "http://127.0.0.1:47831/v1",
        "model": "qwen4-35b-a3b-compact",
        "api_key": "sk-换成你的密钥",
        "remember_key": true,
        "cadence_secs": 3
      }
    ]
  }
  ```

  `name` 显示在列表里（1–24 字）、`selected` 是下次默认选哪份、`api_key` 可空、
  `cadence_secs` 是决策节奏（秒）。手改前先关游戏。
- 模型连续 3 轮调不通（≈45 秒）→ Bot 退出，按掉线判负；不会静默空转。
- **名字输入不支持输入法**：用英文名，或把中文粘贴进去。

### 1.4 键位

| 操作 | 作用 |
|---|---|
| 左键拖拽 | 框选（屏幕空间求交，等轴下所见即所选） |
| 左键单击 | 点己方 = 选中；点敌方 = Attack；点空地 = Move（多单位自动散开落点）；**选中矿车点矿格 = 派去该格采矿** |
| 右键（单击） | 取消选中（也退出放置模式 / 建造菜单） |
| 右键（拖动） | **拖动地图**（像抓住地面拖动，RA2 手感） |
| 鼠标贴边 | **边缘滚屏**：贴住上/下/左/右 8px 自动平移视角 |
| 右键侧栏图标 | 取消该类别最后一条生产（退**已付**金额） |
| `Ctrl`+`1..9` / `1..9` | 设编队 / 选编队 |
| `Ctrl`+`A` | 全选己方作战单位（带武器的单位，不含矿车/建筑） |
| **双击己方兵营 / 车厂** | 设为主生产建筑：后续该类别新单位从这栋旁边出兵（金色菱形标记） |
| **双击己方单位 / 非生产建筑** | 选中当前屏幕内全部同类 |
| 选中建筑 → 维修 / 出售 | 维修：每 tick 修 `max/200` HP 并按修复量扣款（断钱暂停、满血停止）；出售：立即拆除并退 `造价 × 血量比 × 50%` |
| `B` | 建造菜单 |
| `F2` | 设置面板：**游戏页**（速度 0.5×–3×、缩放四档、退出游戏）／**音频页**（总音效、建造音效、EVA 播报） |
| `D` | 部署选中的 MCV |
| `S` | 停止选中的单位（清移动与攻击目标） |
| `Esc` | 取消（放置 → 菜单 → 选中）；都没得取消时打开设置面板（含「退出游戏」）；放置时 = 取消摆放 |
| 右键（放置模式） | **取消摆放**（右键拖拽仍是平移地图） |
| `F10` | 投降 |
| 方向键 / 小地图 | 平移 / 跳转视角（滚轮缩放已关闭，改用 `F2` 面板） |

> ⚠️ **改协议/规则/日志格式后必须 `cargo build --release --workspace` 再开局**：
> 宿主与 Bot 握手会比对 `engine_version`、`ruleset_hash`、`map_hash`，不一致直接拒连。

---

## 2. 总体架构

```mermaid
flowchart LR
    subgraph HOST["宿主进程 — 唯一权威"]
        H["tcp_host<br/>席位路由 · 节拍 pacing · 倍速"]
        E["Engine::step<br/>⓪ 电力 → ① 指令 → ② 模拟 → ③ 裁决"]
        O["observe<br/>按席位裁剪的观察面"]
        L[("NDJSON 指令日志<br/>逐 tick 账本 + crc")]
        H -->|"submit 指令"| E
        E --> O
        E -->|"TickRecord"| L
    end

    A["官方 AI<br/>bots/official"]
    P["第三方 Bot<br/>bots/examples/python_miner"]
    C["人类客户端<br/>crates/client（macroquad）"]

    A -->|"PlayerCommand"| H
    P -->|"PlayerCommand"| H
    C -->|"PlayerCommand"| H
    O -->|"Observation"| A
    O -->|"Observation"| P
    O -->|"Observation"| C
```

### 三条铁律

1. **权威单点**：只有 `engine` 持有 `WorldState`。客户端渲染、Bot 决策都只能读
   `Observation`；任何「本地推演」不许写回（客户端预测只改渲染层）。
2. **确定性**：状态全是整数（定点缩放见 §7），容器一律 `BTreeMap`/`VecDeque`，
   逻辑时钟由宿主注入（引擎不读墙钟），每 tick 可算状态哈希 → 可逐 tick 对拍。
3. **公平观察面**：官方 AI 与第三方 Bot 走**同一条公开协议 + 同一过滤管线**；
   引擎没有任何「给自家 AI 开后门」的入口（有测试钉住 `tests/third_party_api.rs`）。

---

## 3. Tick 管线

`Engine::step()` 每 tick 固定四段（顺序写死，勿改）：

```mermaid
flowchart TB
    S(["Engine::step()（顺序写死）"]) --> P0
    P0["⓪ 电力结算<br/>按 tick 开始时的实体集合算 supply/demand<br/>决定本 tick 生产速度（断电 250‰ 地板）"]
    P0 --> P1["① 应用指令<br/>按 player_id → seq 升序生效<br/>上限 256 条/tick（默认），超出记空操作"]
    P1 --> P2["② 模拟步进<br/>战斗 → 移动 → 矿车采集 → 生产队列 → 建筑维修 → tick/RNG"]
    P2 --> P3["③ 终局裁决<br/>唯一评估点：tick 末稳定状态"]
    P3 --> R["归档 TickRecord + 状态哈希<br/>推观察帧（有界队列：慢消费者丢帧，绝不阻塞 tick）"]
```

几条容易踩的时序结论：

- **⓪ 先于 ①② 是结构性事实**：因此「放置完成的建筑」从**下一 tick** 起才计入电力供需；
- **战斗先于移动**：① 里下的 `Attack` 同 tick 就开始追击/开火；
- **欠款入队 + 渐进扣款**：`Build`/`Train` 入队**不验资金、不扣款**（同类别队列上限 100 条，建筑仍单槽）；
  ② 的生产队列按 `paid = cost × progress / total` 逐 tick 扣，**断钱即停滞、钱到继续**；
- **终局只在 ③ 评估**：投降/击溃/断线/超时在同一稳定点上**齐套裁决**，不抢跑。

---

## 4. Mermaid 时序图

### 4.1 启动与握手

```mermaid
sequenceDiagram
    autonumber
    participant B as Bot / 客户端
    participant H as 宿主 tcp_host
    Note over H: 监听端口，等待 seats 个参赛席位
    B->>H: TCP 连接
    B->>H: 握手（engine_version / ruleset_hash / map_hash / 刻度表 / slot / role）
    H->>H: verify_handshake 逐字段比对（不符 → 拒连）
    H->>H: 挂载 Session（席位 = 对端声明；撞号/越界拒连）
    H-->>B: 回握手（宿主权威口径）
    Note over H,B: 席位齐了 → 开局，推首帧观察（tick 0）
    loop 每 tick
        B->>H: 指令批次（seq 严格递增）
        H-->>B: Observation（按席位裁剪）
    end
```

### 4.2 一帧输入 → 指令 → tick → 观察

```mermaid
sequenceDiagram
    autonumber
    participant U as 玩家
    participant C as client · input/ui/render
    participant H as 宿主
    participant E as Engine
    participant B as 对手 Bot
    U->>C: 框选 / 点地 / 点图标
    C->>C: input::on_event → PlayerCommand（seq+1）
    C->>H: NDJSON 一行 {"player","seq","tick","kind"}
    H->>E: submit（会话校验：席位归属 / 角色 / 宽限）
    B->>H: 自己的一批指令
    H->>E: submit
    H->>E: step() ⓪①②③
    E-->>H: Observation（按席位裁剪）+ 状态哈希 + TickRecord
    H->>H: 追加 NDJSON 日志（逐行 crc）
    H-->>C: Observation
    H-->>B: Observation
    C->>C: render（等轴绘制；UI 只读观察）
```

### 4.3 建造流程（先生产 · 后放置 · 渐进扣款）

```mermaid
sequenceDiagram
    autonumber
    participant U as 玩家
    participant C as client
    participant E as Engine · 生产队列
    U->>C: 点击「电厂」图标
    C->>E: Build { item: power_plant }
    E->>E: 校验：建造厂已完成（在建不算）· 建筑单槽 / 同类别队列 < 100（不验资金）
    E-->>C: 入队（不扣款）；观察出现 production 条目
    loop 每 tick（② 生产队列）
        E->>E: progress += 本 tick 速度（电力调制）
        E->>E: paid = cost × progress / total（断钱即停滞）
        E-->>C: Observation.production → 进度条 + 资金同步下降
    end
    E->>E: progress == total → pending_placement
    E-->>C: Observation.pending_placement → 图标高亮「可放置」
    U->>C: 在地图上点一格
    C->>E: Place { item, at }
    E->>E: can_place（边界 / 地形 / 占地）
    E-->>C: 新实体出现（下一 tick ⓪ 起计入电力）
    Note over C,E: MCV 部署后的建造厂有 100 tick 施工期，期间不能当下单前置：客户端置灰并提示
```

### 4.4 战斗（围攻击杀 → 退款 → 引用清理）

```mermaid
sequenceDiagram
    autonumber
    participant U as 玩家
    participant E as Engine
    U->>E: Attack { units: [...], target }
    loop 每 tick（② 战斗先于移动）
        E->>E: 距离 > 射程 → 分配外围槽位（各占一格、不站进目标占地）
        E->>E: 移动积分推进（Q10 定点，余数逐 tick 结转）
        E->>E: 距离 ≤ 射程 → 站桩开火（冷却 + 护甲定点结算）
        E->>E: hp ≤ 0 → on_building_destroyed（退已付）→ 移除实体 → 清引用
    end
```

> 守备自动索敌只在**射程内**原地开火：目标走出射程即放弃（不追击、不位移）；
> 玩家显式 `Attack` 才追击。有序攻击途中若射程内出现敌人，会先站桩打眼前的
> （原目标保持），打完/走开再继续追——否则两支军队会互相穿过、只拆建筑。
>
> 同一 tick 的射击**先收集、再统一扣血**（同时结算）：先被击毁的单位本 tick 的
> 还击也生效，不产生「低 `EntityId` / 低席位先开火」的先手优势。

### 4.5 回放（日志 → 逐 tick 复现）

```mermaid
sequenceDiagram
    autonumber
    participant L as NDJSON 日志
    participant R as engine::replay
    participant E as Engine
    L->>R: 头部元数据（seed / ruleset_hash / map_hash / tick_hz / 换算表 / LOG_FORMAT）
    R->>R: 逐字段比对（不符 → VersionMismatch，绝不带病回放）
    loop 每 tick 行
        R->>R: crc 校验 + 行序连续性（缺行/截断 → Truncated）
        R->>E: 重放该 tick 账本 → step()
        R->>E: 逐 tick 状态哈希比对
    end
    R-->>L: 终局一致（含 disconnect 等败因）
```

**录制与回放（客户端）**

- 开局菜单「录制对局」默认**开**：宿主写 `out/matches/<时间>-seed<种子>.ndjson` 与旁车
  `*.replay.json`（地图 TOML 快照），正常结束时自动打包成单个 `*.match.json`
  （日志 + 旁车 + blake3）。关闭后不写日志/旁车/对局包，仅保留 Bot 握手元数据
  `*.handshake.json`（≤64 KiB，不放地图）。
- 退出/终局：人类点「退出游戏」先发 `Resign` 并等待宿主完成 flush/打包；多席位
  FFA/1v4 由宿主 `--stop-on-seat-leave <slot>` 在真人席位出局/离场后停止推进并打包；
  本地 AI 代打模式终止替身 Bot 触发收尾。
- 回放：`target/release/client --replay <文件.match.json|.ndjson>`，或菜单「回放对局」选择
  `out/matches/` 中的文件/粘贴任意路径导入。复用旁观渲染，支持暂停/倍速/单 tick 步进/
  进度条拖动；无终局录像显示「未终局 / 录制中断 / 席位已出局」。
- 兼容：`LOG_FORMAT` 仍为 3、engine 0.40.0 / protocol 0.14.0 不变；旧 `.ndjson` 无旁车时
  按 `map_hash` 扫描 `data/maps/*.toml` 兜底；引擎/规则/地图哈希不符按设计拒绝并提示。
  日志格式细节见 `crates/engine/src/replay.rs` 与设计文档
  `docs/superpowers/specs/2026-12-17-match-record-replay-design.md`。

---

## 5. 模块地图（谁负责什么）

```mermaid
graph TD
    protocol["crates/protocol<br/>线格式 · 定点 · 严格整数"]
    engine["crates/engine<br/>权威模拟 + 宿主"]
    bot_sdk["crates/bot_sdk<br/>连接层 + echo Bot"]
    client["crates/client<br/>等轴 UI 薄客户端"]
    official["bots/official<br/>官方 AI"]
    engine --> protocol
    bot_sdk --> engine
    bot_sdk --> protocol
    client --> engine
    client --> bot_sdk
    client --> protocol
    official --> bot_sdk
    official --> protocol
```

### 5.1 crate 一览

| 模块 | 地位 | 作用 |
|---|---|---|
| `crates/protocol` | 契约层（最底层） | NDJSON 线格式、`CommandKind`/`Observation`/`Handshake`、定点 `Fixed`、严格整数（禁浮点、`|v| ≤ 2^53`）、握手校验 |
| `crates/engine` | **权威核心** | 世界状态、tick 循环、经济/战斗/部署/裁决、状态哈希、指令日志与回放、会话边界、无头宿主与 TCP 宿主 |
| `crates/bot_sdk` | 接入层 | 真实 TCP 连接（NDJSON 成帧 + 握手）与内存直连（测试主路径）、最小 echo Bot |
| `crates/client` | 表现层 | macroquad 等轴渲染、输入映射、RA 风格 UI、中文 l10n、EVA 播报与音效（**零模拟逻辑**） |
| `bots/official` | 参考 AI | 四档难度（新手/弱/中/大师）+ 可配置工作/休息节奏：部署 → 电厂/精炼/兵营/车厂 → 矿车 → 攒兵推线；进程外、走公开协议 |
| `bots/examples/*` | 第三方样例 | `python_miner`（纯标准库跨语言）、`rust_echo`（最小 Rust Bot） |

### 5.2 engine 内部

| 文件 | 作用 |
|---|---|
| `engine.rs` | tick 循环 ⓪①②③、指令派发、`TickRecord`、`Engine::submit`、观察构造调用 |
| `state.rs` | `WorldState`/`Entity`（含 `repairing` 维修中、`auto_attack` 守备自动目标）/`PlayerState`/`QueueEntry`（`paid` 已付）/`DeployState`/`MinerState`/`MoveIntegrator`/`primary_producer`（主生产建筑） |
| `intake.rs` | 指令入队：软上限、硬护栏、`seq` 水位幂等、空操作有界记录、宽限判定 |
| `session.rs` | 会话身份与角色校验（防冒用/旁观发令）、观察背压队列（容量 4，丢新帧不阻塞） |
| `observe.rs` | 按席位裁剪观察：实体战况字段 + 己方经济/生产面 + `constructing` 在建进度 / `repairing` 维修中 / `primary` 主生产建筑；旁观上帝视角 |
| `hash.rs` | 规范编码 + blake3 状态哈希（域 `ra2-world-state-v14`）；改结构必须升域 |
| `log.rs` | NDJSON 指令日志（头元数据 8 字段 + 逐 tick 账本 + crc）、`replay` 回放与完整性拒绝 |
| `replay.rs` | 录制旁车 `.replay.json`、单文件对局包 `.match.json`、严格加载与 `ReplayPlayer` 播放器 |
| `map.rs` | 地图 TOML、`validate_map`、`can_place`（边界/地形/占地）、初始实体 |
| `ruleset.rs` | 规则表 TOML、类别/造价/电力/武器/采矿参数、`ruleset_hash` |
| `move_/` | 整数 A*（正交 1024 / 对角 1448，固定邻居序）+ Q10 移动积分（余数结转） |
| `combat.rs` | 射程/冷却/伤害定点结算、显式 `Attack` 追击（外围槽位分配）、守备自动索敌只原地还击、有序攻击先打射程内近敌、同 tick 射击收集后统一扣血（同时结算）、死亡处置（先退款再移除） |
| `deploy.rs` | MCV ↔ 建造厂状态机：部署 → 在建（施工进度）→ 完成 / 取消回退 / 被击毁 |
| `economy/` | `power`（供需与生产速度）、`production`（队列/渐进扣款/**多生产建筑加速**/主厂出兵/放置/退款）、`mining`（矿车自动采集）、`repair`（建筑维修 / 出售退款） |
| `verdict/` | **唯一权威裁决**：击溃谓词 `has_build_means`（无任何建筑且无可部署基地车；**已完成未放置的建筑不否决**）+ 决策表（resign/disconnect/rout/timeout、双败平局、超时计分） |
| `host.rs` | 无头宿主装配 `run_headless`、`load_data`、`game_meta`、`ENGINE_VERSION` |
| `tcp_host.rs` | TCP 宿主：握手/席位线程/事件通道/逐 tick 推帧/动态倍速（`SetSpeed`） |
| `rng.rs` | 确定性 RNG（seed 入状态） |
| `bin/headless.rs`、`bin/tcp_host.rs` | 只做参数解析的进程入口（装配逻辑在库内，测试测库不测进程） |

### 5.3 client 内部

| 文件 | 作用 |
|---|---|
| `main.rs` | 入口与帧循环：取观察 → 输入 → 指令 → 绘制；`--embedded` 内嵌宿主线程；`--demo` 冒烟自检 |
| `input.rs` | 输入映射（框选/点选/下令/放置/编队/相机/双击主厂/维修/出售）、`UiState`、等轴反投影、指令构造（`seq` 递增） |
| `render.rs` | 等轴地面/矿脉/实体绘制、深度排序、血条/选中框/放置预览、主厂标记、终局横幅 |
| `ui.rs` | RA 风格侧栏（雷达/页签/图标/电力/资金）、选中面板（维修/出售）、消息条、**自绘光标**、设置面板（游戏速度/缩放/音频开关） |
| `art.rs` | 程序化几何美术（单位/建筑 3D→等轴几何拼装、调色板、光照、描边），与 `tools/art/*.py` 同参数 |
| `sprites.rs` | 离线烘焙精灵（Blender 方案 B）：图集加载、按 `zoom/64` 贴图、脚底中心锚点；资产缺失自动退回 `art.rs` |
| `sprites_meta.rs` | 由 `tools/art/make_sprites.py` 生成的精灵规格表（单格尺寸/锚点/朝向数/帧数/炮塔层，勿手改） |
| `audio.rs` | EVA 中文播报（VoiceMagic TTS，编译期内嵌）+ 程序化音效；无设备时静音降级 |
| `l10n.rs` | 中英文文案与字体探测（`GAME_CJK_FONT` → 仓内字体 → 系统字体，缺字体回落英文） |

### 5.4 其它支撑

| 路径 | 作用 |
|---|---|
| `data/factions/first.toml` | 第一阵营条目表（MCV/建造厂/电厂/精炼/矿车/兵营/车厂/步兵/坦克） |
| `data/maps/field_96.toml` | **96×96 大图**（默认）：外圈水域 + 随机岩脊 + 多个矿田，点对称保证公平 |
| `data/maps/duel_64.toml` | 64×64 对称双人图（回归/测试用） |
| `assets/audio/eva/*.wav` | EVA 播报音频（TTS 生成，见 `assets/audio/eva/README.md`） |
| `assets/sprites/` | 离线烘焙精灵（全部 9 个条目 × 8 阵营）：建筑 `<item>/f*.png` 单张、单位 `8 向 × 4 帧` 图集（坦克另有炮塔行） |
| `tools/art/*.py` | 资产管线（软光栅 3D→2D、地形合成、UI 九宫格、音效合成），与 `art.rs` 参数镜像 |
| `tools/art/blender_models.py` | Blender 建模 + 批量渲染（4 建筑 + 3 单位，含相机/灯光/材质/8 阵营换色），产出 `out/blender_models/raw/` |
| `tools/art/make_sprites.py` | Blender 原始渲染 → 游戏精灵（量化 + 描边 + 水平镜像 + 生成 `sprites_meta.rs`） |
| `scripts/run_bot_match.sh` | 一键无头双 Bot 对局（host + 官方 AI + Python 示例），失败即非零退出（单局串行） |
| `scripts/run_multi_matches.py` | **并发多局**（host + 双官方 AI + 旁观摘要 + `results.tsv`），支持 AI 等级/跨档对比 |
| `scripts/spectate.py` | 旁观席位记录器（`summary.jsonl`，由并发脚本自动拉起） |
| `scripts/README.md` | 启动器 / 单局 / 并发批量对局 / 产物与确定性说明 |
| `docs/` | 设计真源、测试规约、交接、美术规范 |

---

## 6. 目录结构

```
.
├── crates/
│   ├── protocol/        # 线格式 / 定点 / 严格整数（契约层）
│   ├── engine/          # 权威模拟 + 宿主（含 bin/headless、bin/tcp_host）
│   ├── bot_sdk/         # 连接层（TCP + 内存）+ echo Bot（含 bin/echo_bot）
│   └── client/          # macroquad 等轴客户端（零模拟逻辑）
├── bots/
│   ├── official/        # 官方 AI（进程外，公开协议）
│   └── examples/        # python_miner / rust_echo（第三方接入样例）
├── data/
│   ├── factions/first.toml
│   └── maps/            # field_96.toml（默认大图）/ duel_64.toml（回归）
├── assets/audio/eva/    # EVA 播报音频
├── assets/sprites/      # Blender 离线烘焙精灵（9 个条目 × 8 阵营）
├── tools/art/           # 程序化资产管线（Python）
├── scripts/             # run_bot_match.sh 等
├── docs/                # 设计真源 / 规约 / 交接 / 美术
└── out/                 # 对局日志与截图产物（git 忽略）
```

---

## 7. 数据、规则与确定性契约

### 7.1 定点与刻度

| 量 | 刻度 | 说明 |
|---|---|---|
| 坐标 | `COORD_SCALE = 1024` | 1 格 = 1024 定点单位（1/1024 格精度） |
| 血量 | `HP_SCALE = 256` | 1 HP = 256 定点 |
| 资金 | `MONEY_SCALE = 1` | 直接整数 |
| 时间 | `tick_hz = 20` | 1 tick = 50ms（宿主实时节拍；`--speed` / `SetSpeed` 只改墙钟快慢） |

线格式**只允许整数**：浮点字面量（含 `1.0`）与 `|v| > 2^53` 在反序列化阶段直接拒绝，
Python/JS 对手不会因为双精度丢精度而悄悄失真。

### 7.2 电力（`data/factions/first.toml` 的 `power` 字段）

| 条目 | power | 说明 |
|---|---|---|
| 电厂 | **+100** | 唯一供电建筑 |
| 精炼厂 | **−60** | 卸矿点，耗电大户 |
| 兵营 | **−30** | 产步兵 |
| 战车工厂 | **−60** | 产载具/矿车（每多一栋同时加速、也多耗电） |
| 建造厂 / MCV / 矿车 / 兵种 | 0 | 不耗电 |

- 一座电厂（100）**不够**跑满「精炼 + 兵营 + 车厂」（150）——必须补第二座电厂，
  否则进入**低电档**；
- **低电惩罚有明确数值**：生产速度 = `supply × 1000 / demand`（trunc），
  下限 **250‰（1/4）**；建筑与单位**同罚**（断电方永远能慢慢造出电厂自救）；
- 侧栏电力条（RA2 三档）：**绿 = 电力充足**（供给 ≥ 125% 需求，条形满 + 需求刻度）、
  **黄 = 电力紧张**（够用但余量 < 25%）、**红 = 缺电**（条形按供需比缩短并闪框）；
  无负载时灰色「无负载」。数值行右侧直接写状态词。
- 低电倍率与多生产建筑倍率**相乘**（如 2 栋兵营 + 低电 = 1000×250‰/1000 × 1.5）；
- **全局生产速率 4×**（引擎常量 `PRODUCTION_RATE_PERMILLE = 4000`）：600 造价的电厂
  ≈ 150 tick（20 Hz 下 7.5 秒）、步兵 50 tick（2.5 秒）、载具 175 tick（8.75 秒）建好，
  再乘电力/多工厂倍率。

### 7.3 矿车矿区记忆与采集节奏

- 矿车 `mine_ore = { capacity = 300, amount_per_tick = 5 }`：**满载 60 tick（20 Hz 下 3 秒）**，
  到矿区不会“秒采”，会停留一段时间再返厂；载量越小、采集越慢，采矿车数量与路线更重要。
- **多矿车自动分工**：自动寻矿优先选没被同席位其他矿车认领的矿格（全被认领才回退），
  避免所有矿车挤在最近一格互相等；手动指定的矿区仍按记忆回同一格。
- `Mine { target: Some(cell) }`（客户端：选中矿车点矿格）指定的矿区会**记住**：
  满载回精炼卸货后，下一趟回**同一矿格**继续采（不是重新挑最近的矿）；
  只有该格采空或不可达时，才丢弃旧目标、改投最近的矿格。
- `Mine { target: None }`（恢复自动）或 `Move`/`Stop`（接管）会清掉这个记忆。

### 7.4 官方 AI 难度

- 启动器菜单「对手」右侧可切换 **新手 / 弱 / 中 / 大师**（默认**新手**）；等价命令行
  `official --level rookie|weak|medium|master`。
- **建造速度（文件可配，平滑节流）**：`data/ai/levels.toml` 为每档配置
  `build_speed_permille`（1..=1000，1000=满速，800=0.8×、耗时 ×1.25，400=0.4×、耗时 ×2.5）。
  官方 Bot 每次发 `Build`/`Train` 后，按该条目基准生产耗时
  `ceil(cost × 1000 / production_rate_permille)` 计算同类下一次下单的最早时刻：
  `间隔 = ceil(base_ticks × 1000 / build_speed_permille)`；四个生产队列
  （建筑 / 防御 / 步兵 / 载具）各自独立计时。只延迟下一单，**不冻结其它动作**：
  已完成的建筑/单位立刻放置、采矿/移动/攻击/防守全速，不再有工作/休息窗口。
  默认值（比旧版休息节奏更慢）：新手 **200**、弱 **600**、中/大师 **1000**。
  缺字段/未知字段/0/>1000/浮点会在 Bot 启动时报错退出；
  `official --ai-config <path>` 可指定其他配置文件。
- **新手**（教学档，给不懂规则的真人留出摸索生存空间）：只造两座电厂（不建第三座冗余）、
  2 台矿车，步兵/载具正常交替（会造坦克）；**不主动远征进攻**（不发 Attack/Move，
  靠引擎自动索敌与受击反击守家），**常备作战单位上限 3**（存活 + 队列中 + 已发未确认；
  避免不进攻后在家囤兵），更慢建造速度（默认 200‰）、不扩建、低电不自动补电厂、不重建。
- 弱/中/大师共用核心建造序：两座电厂（车厂耗电落地前补上）+ 精炼 + 兵营 + 车厂 +
  第三座冗余电厂——保证全程不因低电拖慢生产（电厂被打掉一座仍有余量）。
- 差异还在经济/军事参数：矿车目标 **2 / 2 / 3 / 4**、推线阈值 **2 / 3 / 4 / 4**、
  中/大师优先把敌方**作战单位**作为目标（新手/弱版只打最近实体）以及建造速度。
- 低电应急（弱/中/大师；新手不补）：若电厂被打掉导致供电不足、且建筑队列空闲，AI 会独立补建电厂；
  目标在触发时固定（不会陷入无限补电厂），补足后恢复原建造序。
- 中/大师的额外矿车按经济压力动态决定：资金低于“矿车价 + 缓冲”时优先补矿车，
  资金宽裕时优先作战单位；前 2 台矿车始终优先保底。
- 中/大师高资金动态扩建：核心建造序完成后，若资金 ≥2500、单位队列忙、陆军 ≥5，
  会补第二兵营/第二车厂（供电不足先补电厂）把闲钱转成产能；上限中 2 兵营/1 车厂，
  大师 2/2；大师第二车厂要等陆军 ≥6 再建，避免无脑基建。
- **同一 seed 交换座位**复测 40 局（每等级对 20 个 seed × 两个座位方向，
  当前经济/扩建逻辑）：弱 vs 大师大师 **38/40** 胜；中 vs 大师是中 **21/40**、
  大师 **19/40**。但中/大师这组里 **seat0 赢了 39/40**；同一 seed 交换座位后，
  19/20 对局胜者跟着 seat0 走。这说明当前样本被座位优势压过，不能据此判定
  中/大师谁更强。

### 7.5 建筑维修 / 出售 / 主生产建筑

- **维修**（选中己方已完成建筑 → 「维修」）：每 tick 修复 `max_hp / 200`（至少 1 HP），
  按修复量扣 `cost × heal / max_hp`；**资金不足暂停**（不修不扣），修满自动结束。
- **出售**：立即拆除并退 `cost × 当前血量 / max_hp / 2`（满血 = 半价）；
  出售生产建筑会像被摧毁一样取消该类队列并**退回已付**。
- **主生产建筑**：双击己方兵营 / 车厂设为主厂（金色菱形标记），后续该类别新单位
  从主厂旁出兵；主厂被卖 / 被拆后自动回退到同类最早一栋。
- **建造范围**：新建筑必须落在**己方任意已有建筑**足迹的 **8 格**（边到边
  Chebyshev）内；敌建筑不扩范围；新建建筑会继续向外扩展范围（可链式扩建）。
  MCV 部署不受限。超范围 `Place` 被引擎拒绝（`PlaceError::TooFarFromBase`），
  客户端放置预览显示红框。
- `Entity::repairing` 与 `WorldState::primary_producer` 都是**权威状态**、入状态哈希。

### 7.6 版本门禁（改了就升）

| 门禁 | 位置 | 什么时候必须动 |
|---|---|---|
| `protocol` crate 版本 | `crates/protocol/Cargo.toml` | 线格式/枚举字段变更 |
| `engine` crate 版本（= 握手 `engine_version`） | `crates/engine/Cargo.toml` | 规则语义变更 |
| 哈希域 `DOMAIN`（`ra2-world-state-v14`） | `crates/engine/src/hash.rs` | 权威状态编码结构变更 |
| `LOG_FORMAT`（= 2） | `crates/engine/src/log.rs` | 日志行格式变更 |
| `ruleset`/`map` 哈希 | 由数据表派生 | 改 TOML 数值即变（旧日志自动拒载） |

不匹配时的行为是**拒绝**而不是「尽力兼容」：握手拒连、日志拒载、回放拒跑。

---

## 8. 扩展指南

- **加一张地图**：写 `data/maps/<name>.toml`（`walk`/`build`/`ore` 三层 + `[[initial]]`），
  用 `--map` 指过去；`validate_map` 会检查初始实体合法性与「每席位 ≤ 1 建造手段」。
- **加条目**：在 `data/factions/first.toml` 追加 `[[items]]`（`category` 决定生产语义，
  `produces` 决定它是谁的生产前置，`is_conyard`/`can_deploy` 决定建造手段角色）。
  改完记得全量重建（`ruleset_hash` 变了）。
- **写第三方 Bot**：说 NDJSON（每行一个 JSON）、先握手再收观察，
  `seq` 严格递增；参考 `bots/examples/python_miner`（纯标准库）或 `bots/examples/rust_echo`。
- **加指令**：`protocol::CommandKind` 加变体 → `engine::hash::put_command` 补编码 →
  `Engine::step` ① 派发 → 升 protocol/engine 版本 → 补 serde/确定性测试。
- **改造型/数值**：只改数据表 + `Ruleset` 解析；不要把平衡数值写进代码。
- **改/加精灵资产**：改 `tools/art/blender_models.py` 里的模型函数 →
  `Blender -b --python tools/art/blender_models.py -- --item <key> --faction 0 --res 400 --out /tmp/试片`
  先出单阵营试片（别直接全量，8 阵营 × 100 张是分钟级）→ 满意后
  `--item all --faction all --out out/blender_models/raw` →
  `python3 -m tools.art.make_sprites`（重写 `assets/sprites/` 与 `sprites_meta.rs`）→
  `cargo run -p client -- --sprite-sheet out/shots` 出接触表目视核对。
  规格：建筑单朝向、单位 8 向 × 4 帧（坦克另有独立炮塔行）、8 套阵营离线烘焙。

---

## 9. v1 已知限制

- **建筑是静态障碍，单位仍可互相穿过**：寻路会绕开建筑占地（`find_path_blocked`，
  精炼厂除外——矿车要开进去卸货）；单位之间没有碰撞/推挤（后续机制）。
- **无雾战**：观察面全图可见（`VisionState` 已预留，第一版恒全图）。
- **无集结点**：`SetRally` 是协议预留、引擎无效果；新兵直接出现在生产建筑旁。
- **生产队列单条**：同类别始终只有一条 FIFO 队列；多建同类生产建筑只**提速**
  （每多一栋 +50%，封顶 **4×**：1/2/3/5/7 栋 = 1×/1.5×/2×/3×/4×），不是并行多条。
- **移动仍是格子寻路**：渲染层对实体位置做了指数平滑（消除 20Hz 采样跳动），
  但路径本身是 8 向格路径，没有转向插值/转向动画。
- **自动索敌不追击，移动中也能还击**：有武器且没有攻击目标的单位只打**射程内**最近的敌人
  （不移动、不追）；**移动中的单位只开火、不站桩、不打断移动指令**；目标走出射程就放弃，
  下一波进入射程再自动开火。显式 `Attack` 仍会追击。
- **放置无回执**：`Place` 被拒没有逐指令 ACK，客户端保留放置模式等待重试。
- **AI 仍不做微操/侦查**：四档都只求「能采能造能推」；新手是教学守家档（不主动远征、
  常备陆军上限 3、建造速度 200‰、不扩建/不补电、不重建；仍会正常造 2 台矿车和坦克），
  弱版会主动推线、建造速度 600‰、是最少农民，中/大师满速并增加矿车、优先攻击敌方作战单位。
- **镜像局仍有座位偏差**：AI 建筑放置与「2×2 MCV 部署成 3×2 建造厂」的地图点对称
  不完全一致，100 局压测中同档镜像仍会出现单边胜率偏高（弱版约 16:4）。做平衡基准时
  应交换座位、多 seed 采样；彻底修复需要地图按占地矩形设计或部署时中心对齐（待定）。
- **程序化几何（`art.rs`）仍在**：它是精灵加载失败时的兜底，也是地图/侧栏未覆盖处的画法；
  9 个条目全部有烘焙精灵，但两套美术要同时维护（改模型时不必改 `art.rs`）。
  纵轴预拉伸按类别固定：建筑 `1.5`、车辆 `1.3`（对齐游戏 `Z_SCALE`）。
- **炮塔只跟目标、不提前量**：车体朝向按位移推导，炮塔朝向按观察面
  `EntityView.turret`（有攻击目标时下发）渲染，所以「车体赶路、炮塔索敌」成立；
  但引擎没有炮塔角速度/转速限制，炮塔是瞬时转向、也不算提前量。
- **8 方向一致性**：`protocol::facing8` 是唯一口径（车体朝向 / 炮塔朝向 / 精灵图集列号），
  别再手写 `atan2` 映射——早先客户端手写过一版，实际是个镜像，车体会横着开。
- **音频降级**：无音频设备时静音，不影响模拟。
- `backend/`、`frontend/` 是空目录（历史残留），与本项目无关。

---

MIT/Apache 未定；这是个人练习项目，玩法致敬 Westwood《命令与征服：红色警戒 2》，
**不复刻其任何美术资源或名称**。

---

## 多席位（2–5）与 1v4（2026-12-14）

- **模式**：`1v1`（2 席，行为不变）/ `自由混战`（5 席各一队）/ `1v4`（真人席位 0 在中心，
  4 个结盟 AI 在环上）。
- **席位/队伍**：队伍是比赛配置（`--teams`、握手、日志头），不进世界哈希；
  队伍整局固定，1v4 的 4 个 AI 互不攻击。
- **淘汰**：以席位为单位；出局后（对局继续时）残军销毁、队列清空；最后一队获胜，
  最后一轮同 tick 全灭判平；真人失败即显示 DEFEAT/DRAW 并退出。
- **地图**：`data/maps/arena_128_5p.toml`（128×128，中心 + 四向中点；不做对称复制，
  靠 15×15 净区/等量矿/连通性做启发式公平）；随机图 `MAPGEN_VERSION=2`。
- **运行**：启动器菜单选模式；脚本 `run_multi_matches.py --players 5 --mode ffa|1v4`；
  手动 `tcp_host --seats 5 --teams 0,1,1,1,1 --map data/maps/arena_128_5p.toml ...`。
