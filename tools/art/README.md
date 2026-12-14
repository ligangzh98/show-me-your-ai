# 资产管线（tools/art）

> 目标：**可复跑的资产生成**，不是手工 PSD。改一个参数重跑，整套一致。
> 规格见 [`docs/art/style-bible.md`](../../docs/art/style-bible.md)。

## 两条线路（现在的真实分工）

| 线路 | 入口 | 用途 |
|---|---|---|
| **① Blender 烘焙精灵**（主线路） | `blender_models.py` → `make_sprites.py` → `assets/sprites/` | 游戏里看到的全部 9 个条目 |
| ② 纯 Python 软光栅 | `render_units.py` / `scene.py` / `states.py` | 概念图、状态图、方案比对（不进游戏） |

① 的完整流程：

```bash
# 单阵营试片（改模型参数时先跑这个，别直接全量）
Blender -b --python tools/art/blender_models.py -- --item barracks --faction 0 --res 400 --out /tmp/p
# 全量：8 阵营 × (4 建筑 + 3 单位 × 8 向 × 4 帧)，约 3 分钟
Blender -b --python tools/art/blender_models.py -- --item all --faction all --out out/blender_models/raw
# 烘焙 + 生成客户端常量
python3 -m tools.art.make_sprites
# 目视核对（脚本在同一张图上画 8 阵营 / 8 方向 / 等轴地面）
cargo run -p client -- --sprite-sheet out/shots
```

`blender_models.py` 的坐标约定与 `crates/client/src/art.rs` 完全一致（1 单位 = 1 格）：
建筑占 `[0, fw] × [0, fh]`，单位占 `[0, 1]` 且 y 关于 0 对称、**+x = 车头**；
发射时整体平移到「锚点 = 占地中心」。纵轴预拉伸：建筑 `1.5`、车辆 `1.3`。
相机与灯光参数抄自 `out/blender_sample_v2/sample_v2.blend`（方位 45°、仰角 20.7°、Track To 锁原点）。

## 为什么不用「模型一张张画」

8 方向 × 5 帧 × 9 单位 = 360 张，图像模型无法保持「同一台车」。所以：

| 资产 | 生成方式 | 一致性来源 |
|---|---|---|
| 单位 / 建筑 | **Blender 离线渲染**（`blender_models.py`） | 同一 `.py` 建模 + 同一相机/灯光 + 8 阵营换材质 |
| 地形 / 过渡 | **程序化合成**（`compose_terrain.py`） | 同一噪声种子 + mask 选边 |
| UI | PIL 九宫格（`build_ui.py`） | 像素对齐手算 |
| 音效占位 | Python 合成 WAV（`sfx.py`） | 参数化 |

## 目录

```
assets/
  terrain/{grass,dirt,ore,water,rock}_*.png
  buildings/<item>/<state>.png        # idle / build / damaged / destroyed
  units/<item>/<dir>_<frame>.png      # dir = n,ne,e,se,s,sw,w,nw
  ui/{panel,icons,cursor}/*.png
  audio/*.wav
  atlas.png / atlas.json              # 打包产物（运行期加载）
tools/art/*.py
```

## 约定

- **锚点**：所有精灵 = 占地矩形**底部中心**（见风格圣经 §1）。
- **调色板**：只允许风格圣经 §2 的色值；越界色在量化阶段被吸附。
- **硬边**：缩小一律最近邻；禁止双线性（会产生灰边）。
- **确定性**：脚本给定 seed 即完全可复现；不依赖系统字体/网络。
- **体积**：图集 8-bit 调色板 PNG；单文件超 200KB 视为超标（回看是否该拆/降色）。

## 待办（阶段 1）

- [ ] `palette.py`：调色板常量 + 量化 + 阵营 ramp 重映射
- [ ] `iso.py`：世界↔屏幕换算、菱形 mask、锚点/占地计算
- [ ] `render_units.py`：低模定义 + 正交等轴相机 + 8 方向 + 帧
- [ ] `compose_terrain.py`：无缝噪声纹理 + 边角选型合成
- [ ] `postprocess_buildings.py`：去背 → 降采样 → 量化 → 描边 → 阴影
- [ ] `pack_atlas.py`：散图 → atlas.png/json
- [ ] `build_ui.py`：九宫格面板 + 图标
- [ ] `sfx.py`：程序化音效占位
