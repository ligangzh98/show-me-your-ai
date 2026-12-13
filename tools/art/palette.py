"""调色板与量化（90 年代像素风，规格见 docs/art/style-bible.md §2）。

设计要点：
- **有限色**：所有资产量化到主盘，越界色吸附最近邻 —— 这是"同一套游戏"观感的来源。
- **阵营换色**：资产以中性灰涂装，运行时按阵营 ramp 做亮度→色相替换（等价 RA2 house color）。
- 不引第三方依赖，只用标准库（脚本可在任何环境复跑）。

用法：
    python3 -m tools.art.palette            # 打印主盘与阵营 ramp
"""

from __future__ import annotations

from dataclasses import dataclass

RGB = tuple[int, int, int]


def hexc(s: str) -> RGB:
    s = s.lstrip("#")
    return (int(s[0:2], 16), int(s[2:4], 16), int(s[4:6], 16))


# --- 地形 / 中性 ---------------------------------------------------------------
GRASS: list[RGB] = [hexc(c) for c in (
    "#1a1c1a", "#23271f", "#2f3527", "#3d4530", "#4c5637", "#5c6840",
)]
DIRT: list[RGB] = [hexc(c) for c in ("#4a3b2a", "#5c4a33", "#6f5a3e", "#836c4a")]
ROCK: list[RGB] = [hexc(c) for c in ("#2b2f33", "#3a4046")]
ORE: list[RGB] = [hexc(c) for c in ("#8a6a1e", "#b08a25", "#d4ae3a")]
WATER: list[RGB] = [hexc(c) for c in ("#1d3a4a", "#2a5a70", "#3d7d96")]

# --- 建筑/单位中性涂装（运行时被阵营 ramp 替换）---------------------------------
METAL: list[RGB] = [hexc(c) for c in ("#2a2e33", "#414751", "#5b6470", "#78838f")]
CONCRETE: list[RGB] = [hexc(c) for c in ("#3a3a36", "#52524c", "#6b6b63", "#87877d")]

# --- 建筑墙体 / 屋顶（橄榄暖色；RA1 的建筑偏土黄，不是冷灰）----------------------
WALL: list[RGB] = [hexc(c) for c in ("#3b3a2e", "#51503f", "#686752", "#82816a")]
ROOF: list[RGB] = [hexc(c) for c in ("#2c2d26", "#40412f", "#565742", "#6d6e56")]
RUST: list[RGB] = [hexc(c) for c in ("#5a3f2a", "#7a5636", "#9a6d42")]

# --- UI ------------------------------------------------------------------------
UI: dict[str, RGB] = {
    "panel_bg": hexc("#0d0f12"),
    "panel": hexc("#1b2026"),
    "edge_dark": hexc("#2a323c"),
    "edge_light": hexc("#3d4a58"),
    "text": hexc("#c8d2dc"),
    "text_dim": hexc("#8a97a6"),
    "accent": hexc("#d8b23a"),
    "ok": hexc("#7ad07a"),
    "bad": hexc("#d86a6a"),
}

# --- 阵营 ramp（暗/中/亮）------------------------------------------------------
FACTION_RAMPS: dict[int, list[RGB]] = {
    0: [hexc(c) for c in ("#1b3f6b", "#2f6fae", "#5aa0d8")],  # 蓝
    1: [hexc(c) for c in ("#6b1b1b", "#ae2f2f", "#d85a5a")],  # 红
    2: [hexc(c) for c in ("#1b5a2a", "#2f9a45", "#5ad86a")],  # 绿
    3: [hexc(c) for c in ("#6b5a1b", "#ae9a2f", "#d8c85a")],  # 黄
}


def master_palette() -> list[RGB]:
    """主盘（量化目标）。顺序稳定 = 量化结果可复现。"""
    out: list[RGB] = []
    for group in (GRASS, DIRT, ROCK, ORE, WATER, METAL, CONCRETE, WALL, ROOF, RUST):
        out.extend(group)
    out.extend(UI.values())
    for ramp in FACTION_RAMPS.values():
        out.extend(ramp)
    # 去重且保序
    seen: set[RGB] = set()
    uniq: list[RGB] = []
    for c in out:
        if c not in seen:
            seen.add(c)
            uniq.append(c)
    return uniq


def _dist2(a: RGB, b: RGB) -> int:
    return sum((x - y) ** 2 for x, y in zip(a, b))


def quantize(rgb: RGB, palette: list[RGB] | None = None) -> RGB:
    """吸附到主盘最近色（欧氏距离；色数少，线性扫足够快）。"""
    pal = palette or master_palette()
    return min(pal, key=lambda c: _dist2(rgb, c))


def shade(base: RGB, factor: float) -> RGB:
    """按系数提亮/压暗（用于三阶明暗推导；结果仍应量化）。"""
    return tuple(max(0, min(255, int(v * factor))) for v in base)  # type: ignore[return-value]


def faction_color(neutral: RGB, seat: int, palette: list[RGB] | None = None) -> RGB:
    """把中性涂装的**亮度**映射到阵营 ramp 的对应阶（house color 重映射）。

    思路：取中性色的相对亮度 → 选 ramp 的暗/中/亮三阶之一；
    这样同一张精灵换阵营只需重映射，不必重画。
    """
    ramp = FACTION_RAMPS.get(seat % 4, FACTION_RAMPS[0])
    lum = (0.299 * neutral[0] + 0.587 * neutral[1] + 0.114 * neutral[2]) / 255.0
    idx = 0 if lum < 0.28 else (1 if lum < 0.62 else 2)
    return quantize(ramp[idx], palette)


@dataclass
class PaletteInfo:
    total: int
    groups: dict[str, int]


def info() -> PaletteInfo:
    pal = master_palette()
    return PaletteInfo(
        total=len(pal),
        groups={
            "grass": len(GRASS), "dirt": len(DIRT), "rock": len(ROCK),
            "ore": len(ORE), "water": len(WATER), "metal": len(METAL),
            "concrete": len(CONCRETE), "wall": len(WALL), "roof": len(ROOF),
            "rust": len(RUST), "ui": len(UI),
            "factions": sum(len(r) for r in FACTION_RAMPS.values()),
        },
    )


if __name__ == "__main__":
    i = info()
    print(f"主盘去重后共 {i.total} 色")
    for k, v in i.groups.items():
        print(f"  {k:9s} {v}")
