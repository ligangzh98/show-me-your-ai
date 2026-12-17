# scripts/ — 启动器与批量对局工具

| 脚本 | 用途 | 串行/并行 |
|---|---|---|
| `play.sh` | 一条命令构建并打开启动器菜单（选地图/对手/AI 等级/种子/速度） | 单局 |
| `run_bot_match.sh` | 无头双 Bot 对局（宿主 + 官方 AI + Python 示例），失败非零退出 | **单局串行** |
| `run_multi_matches.py` | 并发跑多局「宿主 + 双官方 AI + 旁观记录器」，输出汇总表 | **多局并行** |
| `spectate.py` | 以旁观席位连入一局，按间隔采样全场摘要（由 `run_multi_matches.py` 自动拉起） | — |
| `run_llm_match.py` | 本地 AI 代打：`--mock` 假端点冒烟 / `--report` 真模型里程碑报告 | 多 seed 串行 |

> 本目录的 Python 脚本只依赖标准库；对局本身仍走 `tcp_host` + 公开 NDJSON 协议。

---

## 1. 单局

```bash
scripts/play.sh            # 启动器菜单
scripts/play.sh --quick    # 跳过菜单：field_96 / 官方 AI 弱版 / 1×

scripts/run_bot_match.sh   # 无头单局（host + 官方 AI + Python 示例）
AI_LEVEL=master scripts/run_bot_match.sh
```

`run_bot_match.sh` 默认串行跑完一局。若要并行起多个实例，必须给每局不同输出目录
（端口默认自动挑空闲）：

```bash
for s in 1 2 3 4; do
  OUT_DIR=out/botmatch_$s SEED=$s scripts/run_bot_match.sh &
done
wait
```

> 并发前先手动 `cargo build --release --workspace` 一次，避免多个脚本争 Cargo 锁。

---

## 1b. 本地 AI 代打（LLM）冒烟

```bash
# 假 OpenAI 端点 + host + official + llm_commander：验证协议/线程/拆链，不花钱
python3 scripts/run_llm_match.py --mock --seeds 1 2

# 真模型：跑一局并打印里程碑（首个电厂/精炼/兵营/车厂/首次攻击的 tick）
python3 scripts/run_llm_match.py --report --seeds 7 --model qwen2.5:14b
```

产物：`out/llm_smoke/<tag>-seed<N>.ndjson`（对局日志）、`out/llm/<tag>-seed<N>.log`（Bot 全量日志）。

## 2. 并发多局（推荐）

```bash
# 4 局同档（弱），默认 jobs=4 / 20× 实时节拍
python3 scripts/run_multi_matches.py --seeds 101 102 103 104

# 中档 2 局
python3 scripts/run_multi_matches.py --seeds 111 112 --level medium

# 跨档对比：席位 0 弱 vs 席位 1 大师
python3 scripts/run_multi_matches.py --seeds 121 122 --level0 weak --level1 master

# 新手 vs 弱（新手档 2026-12-14 新增）
python3 scripts/run_multi_matches.py --seeds 131 132 --level0 rookie --level1 weak

# 官方 AI vs Python 示例（只测连通性/跨语言路径）
python3 scripts/run_multi_matches.py --seeds 131 --opponent python

# 让机器跑满（不限速），适合快速冒烟；结果仍落盘
python3 scripts/run_multi_matches.py --seeds 141 142 --speed 0 --jobs 2
```

### 常用参数

| 参数 | 默认 | 说明 |
|---|---|---|
| `--seeds` | 必填 | 每局一个 seed |
| `--jobs` | `4` | 同时跑几局 |
| `--ticks` | `24000` | 宿主 tick 上限（引擎软超时也是 24000） |
| `--map` | `field_96` | `data/maps/<name>.toml` 的 name |
| `--speed` | `20` | 实时倍速；`0` = `--fast` 不限速 |
| `--level` | `weak` | 两边官方 AI 等级：`rookie/weak/medium/master` |
| `--level0` / `--level1` | — | 分别覆盖两席等级（跨档对比） |
| `--levels` | — | 逐席位等级 CSV（如 `rookie,weak,medium,master,weak`） |
| `--players` | 2 | 席位数 2–5（缺省由 `--mode` 推断） |
| `--mode` | 按席位数 | `ffa` / `1v1` / `1v2` / `1v3` / `1v4` |
| `--teams` | — | 自定义队伍 CSV（覆盖 `--mode` 推导） |
| `--opponent` | `official` | 席位 1 用 `official` 或 `python` |
| `--tag` | `batch` | 输出目录前缀 |
| `--out-dir` | `out/analysis` | 输出根目录 |
| `--timeout` | `240` | 单局宿主超时秒数 |
| `--spectator-every` | `50` | 旁观采样间隔 tick |
| `--record-every` | `1` | 每 N 局开启录制（`seed % N == 0`；`0` = 不录制） |
| `--bundle-every` | `0` | 已录制局中每 N 局额外生成 `*.match.json`（`seed % N == 0`；`0` = 不打包） |
| `--no-build` | 关 | 跳过开头的 `cargo build --release --workspace` |

### 产物

```
out/analysis/<tag>_<seed>/
├── host.log                 # 宿主：tick 进度、矿量、终局 end_state
├── official0.log            # 席位 0 官方 AI（含「难度 X」）
├── official1.log            # 席位 1（装 Python 时为 python1.log）
├── spectate.log             # 旁观握手/收帧
├── match.ndjson             # 权威指令日志（可逐 tick 回放；录制开启时）
├── match.replay.json        # 录制旁车（地图 TOML 快照；录制开启时）
├── match.match.json         # 单文件对局包（--bundle-every 选中时）
├── match.handshake.json     # 宿主握手元数据（≤64KiB，不含地图）
└── summary.jsonl            # 旁观采样（资金/电力/建筑/单位/矿量）
out/analysis/<tag>_results.tsv  # 全部对局汇总（seed/ticks/end_state/final_hash/...）
```

`summary.jsonl` 每行字段：

```text
tick, funds{seat:金额}, power{seat:[供给,需求]},
counts{seat:{kind:数量}},
buildings[[owner,kind,id,gx,gy,hp,constructing]],
units[[owner,kind,id,gx,gy,hp]],
ore_total, out_of_bounds[], end_state(仅终局行)
```

条目 id：1=MCV、2=建造厂、3=电厂、4=精炼厂、5=矿车、6=兵营、7=车厂、8=步兵、9=坦克。

快速看一局的关键点：

```bash
jq -r '[.tick, .funds["0"], .funds["1"], .power["0"][0], .power["0"][1], .ore_total]
       | @tsv' out/analysis/batch_101/summary.jsonl | head
```

或者用 Python：

```python
import json
for line in open("out/analysis/batch_101/summary.jsonl"):
    r = json.loads(line)
    print(r["tick"], r["funds"], r["power"], r["counts"])
```

---

## 3. 并发 / 确定性注意

- 每局 = `tcp_host` + 2 Bot + 1 旁观 = 约 4 个进程。`--jobs 4` ≈ 16 个进程；
  并发数不要明显超过 CPU 核心数。
- `--speed 20` 是限速节拍，比较稳；`--speed 0`（`--fast`）会尽量吃满 CPU，
  局数多时互相拖慢。
- **每局日志可逐 tick 回放**；但“在线跑”时 Bot 指令到达宿主的 tick 受进程调度影响，
  同一 seed 的两次并行运行不保证 `final_hash` 相同。若要严格确定性对拍，
  请回放同一份 `match.ndjson`，而不是重跑在线 Bot。
- 宿主日志里偶尔出现「拒绝连接 … 未发握手」是端口就绪探测，不是错误。

---

## 4. 单独使用旁观记录器

```bash
python3 scripts/spectate.py \
  --addr 127.0.0.1:9000 \
  --meta out/analysis/batch_101/match.handshake.json \
  --out  out/analysis/batch_101/summary.jsonl \
  --stride 50 --map-size 96
```

> 旁观席位号必须 >= 对局席位数（默认 `--slot 99`）；只读，不能发指令。

## 多席位（2–5）/ 1v1–1v4 / FFA

```bash
# 1v1 / 1v2 / 1v3 / 1v4（席位 0 对 N 个结盟 AI）
python3 scripts/run_multi_matches.py --mode 1v1 --seeds 1 --jobs 1 --speed 20
python3 scripts/run_multi_matches.py --mode 1v2 --seeds 1 --jobs 1 --speed 20
python3 scripts/run_multi_matches.py --mode 1v3 --seeds 1 --jobs 1 --speed 20
python3 scripts/run_multi_matches.py --mode 1v4 --seeds 1 --jobs 1 --speed 20
# 5 席自由混战（默认 arena_128_5p；3/4 席地图为 arena_128_3p/4p）
python3 scripts/run_multi_matches.py --players 5 --mode ffa --seeds 1 2 3 --jobs 3 --speed 20
# 逐席位难度（所有机器人 NPC 混战）
python3 scripts/run_multi_matches.py --players 5 --mode ffa --levels rookie,weak,medium,master,weak --seeds 1 --jobs 1 --speed 20
# 旧 1v1 写法不变
python3 scripts/run_multi_matches.py --players 2 --seeds 1 --jobs 1 --speed 20
```

宿主/客户端/Bot 都接受 `--teams "0,1,1,1,1"`（席位→队伍；缺省按地图席位数 FFA）。
