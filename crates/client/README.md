# client —— 顶视薄客户端（第一版人机界面）

macroquad 顶视素颜渲染 + 输入映射。**零模拟逻辑**：权威状态全部来自引擎观察回包
（`protocol::Observation`），预测只改渲染层；放置红/绿框是渲染层提示，权威判定在
引擎 `Place` 应用阶段；小地图由观察实体**本地绘制**（协议无聚合数据）。

## 运行

```bash
# 内嵌宿主（默认；无 TCP 宿主调试用——本进程跑 engine 权威模拟 + 20 Hz 节拍线程，
# 对手为 echo Bot 占位；人类席位走 bot_sdk::connect_memory）
cargo run -p client -- --embedded --map data/maps/duel_64.toml

# TCP 连宿主（与 echo_bot 同握手，逐字段校验 ruleset_hash/map_hash 等）
cargo run -p client -- --connect <host:port> --map data/maps/duel_64.toml

# 上帝视角旁观（只读；客户端隐藏/禁用指令输入，永不发指令）
cargo run -p client -- --embedded --spectate --echo-bots 2
```

| 旗标 | 说明 |
|------|------|
| `--connect <host:port>` | TCP 连宿主（缺省 = `--embedded` 内嵌宿主） |
| `--embedded` | 内嵌宿主（显式写法，同缺省） |
| `--map <map.toml>` | 地图 TOML（缺省 `data/maps/duel_64.toml`；同数据根 `factions/first.toml` 装规则表） |
| `--slot <u8>` | 席位（缺省 0；`--spectate` 缺省 8，避免与参赛席位撞号） |
| `--spectate` | 旁观（只读） |
| `--seed <u64>` | 内嵌宿主种子（缺省 1） |
| `--echo-bots <n>` | 内嵌宿主 echo 对手席位数（缺省 1） |
| `--demo` | 冒烟自检脚本（合成输入走同一条输入路径，逐步打印 trace 后自动退出） |
| `--shot-dir <dir>` | 冒烟截图（关键画面渲染到 RT 存 BMP） |

## 键位表

| 键 / 操作 | 作用 |
|-----------|------|
| 左键拖拽 | 框选己方单位（小拖 = 点选单个） |
| 右键 | 点敌方单位 = **Attack**；点空地/其它 = **Move**（选择集随指令发出） |
| `B` | 建造菜单（第一版直接弹条目列表；点条目 = Build/Train，建筑条目随即进放置模式） |
| 左键（放置模式） | 放置建筑（**非法格红框**且不发指令；绿框 = 合法） |
| `D` | 部署选中的可部署单位（MCV；单实体 `Deploy` 指令） |
| `Esc` | 取消：放置模式 → 建造菜单 → 清空选择 |
| `F10` | 投降（`Resign` 指令；同按钮语义） |
| `Ctrl` + `1`..`9` | 设编队 |
| `1`..`9` | 选编队 |
| 方向键 | 平移视角 |
| 滚轮 | 缩放 |
| 小地图点击 | 视角跳转 |

## 显示元素

- 实体色块（己方蓝 / 敌方红 / 中立灰；旁观按席位分色）、血条、选中框；
- 放置预览（合法绿框 / 非法格红框）——渲染层提示，引擎 `Place` 权威；
- 生产队列条目（**本地命令侧账**：线上观察不含引擎队列字段，面板显示本客户端
  已提交的 Build/Train 单，按**实体出现**收敛——见下方已知协议限制）；
- 小地图（右下）：实体点 + 当前视口框，本地由观察实体绘制；
- 资金 / 电力读数（己方经济摘要；旁观 = 每席位 `spectator_economy`）；
- 终局横幅（`EndState`：胜负/平 + 每席位 result/reason）。

## 已知协议限制（by design，非 bug）

- **生产队列**：`Observation` 无引擎队列字段（协议明文禁聚合面），面板是本地账，
  进度显示 `t+N`（提交后 tick 数），不代表引擎真实进度（低电会拖慢）。
- **建筑就绪信号**：协议无「完成未放置」字段；放置过早会被引擎静默拒（无回执）。
  **被静默拒的 `Place` 会保留放置模式等待重试**（Esc 取消），面板条目不销账；
  待放置/完成收敛依赖观察中该条目己方实体出现（kind 计数增量）——Task 22 协议
  补全后改读权威队列/待放置字段。
- **TCP 终局帧**：协议无 `EndState` 线消息；`--connect` 模式对端收尾只显示
  "CONNECTION CLOSED"。终局横幅在 `--embedded`（宿主直接回传 `EndState`）可用。
- 窗内文字一律 ASCII（macroquad 内置字体无 CJK 字形）。
