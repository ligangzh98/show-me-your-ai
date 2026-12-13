# client —— 等轴薄客户端（第一版人机界面）

macroquad **等轴 2:1** 程序化渲染 + 输入映射 + RA 风格 UI chrome。**零模拟逻辑**：权威状态全部来自引擎观察回包
（`protocol::Observation`），预测只改渲染层；放置红/绿框是渲染层提示，权威判定在
引擎 `Place` 应用阶段；雷达由观察实体**本地绘制**（协议无聚合数据）。

## 观战加速

宿主支持 `--speed <倍率>`（实时节拍放大，例如 `--speed 6` = 120 tick/s）——
人工观战比 `--fast` 更可控；`--fast` 是不限速，适合回归。

## 画面与 UI（当前）

- **等轴投影**：1 格 = 64×32 菱形，深度按 `gx + gy + 占地` 排序（近压远）；
- **程序化美术**：`src/art.rs` 用几何拼建筑/单位（无二进制贴图），阵营色运行时换；
  与 `tools/art/*.py` 同参数（同一套调色板/光照/描边）；
- **单位 8 方向**：朝向由相邻帧位移推导（渲染用，不进权威状态）；
- **RA 风格侧栏**：雷达（地形 + 实体点 + 视口框）／三页签（BUILD·DEF·UNIT）／
  图标网格（**图标 = 同一份几何缩略渲染**，带造价与进度）／电力条／资金；
- **选中面板**：头像 + 血条 + 数量；**消息条**：EVA 文本；
- **音频**：`src/audio.rs` —— EVA 中文播报（VoiceMagic TTS，编译期内嵌）+
  程序化音效；无音频设备时静音降级。

## 运行

```bash
# 内嵌宿主（默认；无 TCP 宿主调试用——本进程跑 engine 权威模拟 + 20 Hz 节拍线程，
# 对手为 echo Bot 占位；人类席位走 bot_sdk::connect_memory）
cargo run -p client -- --embedded --map data/maps/duel_64.toml

# TCP 连宿主（与 echo_bot 同握手，逐字段校验 ruleset_hash/map_hash 等）
cargo run -p client -- --connect <host:port> --map data/maps/duel_64.toml

# 上帝视角旁观（只读；客户端隐藏/禁用指令输入，永不发指令）
cargo run -p client -- --embedded --spectate --echo-bots 2

# TCP 连宿主旁观（--connect --spectate 已支持：宿主接受旁观席位）
cargo run -p client -- --connect 127.0.0.1:9000 --spectate --map data/maps/duel_64.toml
```

| 旗标 | 说明 |
|------|------|
| `--connect <host:port>` | TCP 连宿主（缺省 = `--embedded` 内嵌宿主） |
| `--embedded` | 内嵌宿主（显式写法，同缺省） |
| `--map <map.toml>` | 地图 TOML（缺省 `data/maps/duel_64.toml`；同数据根 `factions/first.toml` 装规则表） |
| `--slot <u8>` | 席位（缺省 0；`--spectate` 缺省 8，避免与参赛席位撞号） |
| `--spectate` | 旁观（只读）；TCP `--connect --spectate` 可用——宿主接受旁观席位，**席位号须 ≥ 参赛席位数**（独立编号，缺省 8） |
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
- 生产队列（**服务端权威**：`Observation::production` 己方队列进度 +
  `pending_placement` 完成未放置；Task 22 协议补全）；
- 小地图（右下）：实体点 + 当前视口框，本地由观察实体绘制；
- 资金 / 电力读数（己方经济摘要；旁观 = 每席位 `spectator_economy`）；
- 终局横幅（终局帧 `Observation::end_state`：胜负/平 + 每席位 result/reason；
  TCP 与内嵌模式同口径）。

## 已知协议限制（by design，非 bug）

- **小地图/空间聚合**：协议不下发 occupancy/minimap/grid 数据（明文禁止聚合面），
  小地图由客户端按观察实体本地绘制。
- **建筑放置被静默拒**：`Place` 失败无回执（协议无逐指令 ACK）；客户端保留
  放置模式等待重试（Esc 取消）。完成未放置状态已由 `pending_placement` 权威
  下发，不再依赖本地账推断。
- 窗内文字一律 ASCII（macroquad 内置字体无 CJK 字形）。
