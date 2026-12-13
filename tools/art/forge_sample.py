"""程序化美术样张：不出模型也能看出风格。

跑法：
    python3 -m tools.art.forge_sample
产出：
    docs/art/concepts/procedural-sample.png

内容：草地（抖动变体）+ 矿脉 + 建造厂（3×3，带旗杆）+ 电厂（2×2，双烟囱）
     + 精炼厂（3×2，双罐）+ 一辆坦克（朝右）+ 一辆矿车（朝左下）。
目的：验证「等轴几何 + 32 色量化 + 三阶明暗 + 1px 描边」在真实排版下的可读性。
"""

from __future__ import annotations

import random

from PIL import Image

from . import palette as P
from .iso import HW, HH, Colors, antenna, box, ground_tile, iso, new_canvas, roof_patch, wall_windows

W, H = 720, 460
ORIGIN = (360, 90)  # 世界原点在画布上的位置


def grass_shades() -> list[tuple[int, int, int]]:
    return P.GRASS


def draw_field(img: Image.Image, d) -> None:
    """草地 + 矿脉：用有序抖动在两阶绿之间过渡（风格圣经 §3）。"""
    rnd = random.Random(7)  # 固定 seed = 可复现
    ore_cells = {(gx, gy) for gx in (9, 10, 11) for gy in (5, 6, 7)}
    for gy in range(-2, 14):
        for gx in range(-2, 16):
            base = grass_shades()
            # 2×2 有序抖动：让大片草地不死板
            jitter = base[2 + ((gx + gy) % 2 + 2 * (gx % 2)) % 3]
            if (gx, gy) in ore_cells:
                jitter = P.ORE[1 + rnd.randrange(0, 2)] if (gx * 7 + gy * 3) % 5 else P.ORE[2]
            elif (gx * 13 + gy * 29) % 37 == 0:
                jitter = base[4]  # 稀疏亮点
            ground_tile(d, ORIGIN, gx, gy, jitter)

    # 矿脉上的颗粒（小方点，避免整片金色像建筑）
    for (gx, gy) in ore_cells:
        cx, cy = iso(gx + 0.5, gy + 0.5, ORIGIN)
        for dx, dy in ((-10, 0), (2, -6), (8, 4), (-4, 7)):
            d.rectangle([cx + dx, cy + dy, cx + dx + 2, cy + dy + 2], fill=P.ORE[0])


def conyard(seat: int) -> None:
    """3×3 建造厂：主体 + 屋顶平台 + 旗杆 + 窗。"""
    img, d = new_canvas(W, H)
    body = Colors(
        top=P.quantize(P.shade(P.CONCRETE[2], 1.12)),
        left=P.quantize(P.CONCRETE[1]),
        right=P.quantize(P.CONCRETE[0]),
    )
    return body  # 仅为类型提示占位


def build_scene() -> Image.Image:
    img, d = new_canvas(W, H)
    draw_field(img, d)

    # --- 建造厂（seat 0，蓝）3×3，2 层高 ---
    cy_body = Colors(top=P.CONCRETE[2], left=P.CONCRETE[1], right=P.CONCRETE[0])
    box(d, ORIGIN, 2, 3, 3, 3, 34, cy_body)
    # 阵营色屋顶平台
    roof_patch(d, ORIGIN, 2.4, 3.4, 1.6, 1.4, 34, P.FACTION_RAMPS[0][1], (20, 23, 26))
    roof_patch(d, ORIGIN, 4.1, 3.9, 0.6, 0.5, 34, P.METAL[2], (20, 23, 26))
    antenna(d, ORIGIN, 2.5, 3.5, 34, P.METAL[2], flag=True)
    wall_windows(d, ORIGIN, 2, 3, 3, 3, 34, P.quantize(P.shade(P.UI["accent"], 0.55)), 4)

    # --- 电厂（seat 0）2×2，双烟囱 ---
    pp_body = Colors(top=P.METAL[2], left=P.METAL[1], right=P.METAL[0])
    box(d, ORIGIN, 6, 2, 2, 2, 22, pp_body)
    for gy in (2.3, 3.2):
        box(d, ORIGIN, 6.4, gy, 0.5, 0.5, 30, Colors(P.METAL[3], P.METAL[1], P.METAL[0]))
    roof_patch(d, ORIGIN, 6.2, 2.2, 1.6, 0.4, 22, P.FACTION_RAMPS[0][2], (20, 23, 26))

    # --- 精炼厂（seat 1，红）3×2，双罐 ---
    rf_body = Colors(top=P.METAL[2], left=P.METAL[1], right=P.METAL[0])
    box(d, ORIGIN, 2, 7, 3, 2, 26, rf_body)
    for gx in (2.5, 3.9):
        box(d, ORIGIN, gx, 7.3, 0.7, 0.7, 34, Colors(P.METAL[3], P.METAL[1], P.METAL[0]))
    roof_patch(d, ORIGIN, 2.3, 7.6, 2.4, 0.5, 26, P.FACTION_RAMPS[1][1], (20, 23, 26))

    # --- 坦克（seat 0，朝右）：底盘 + 炮塔 + 炮管 ---
    hull = Colors(top=P.FACTION_RAMPS[0][1], left=P.FACTION_RAMPS[0][0], right=P.FACTION_RAMPS[0][0])
    box(d, ORIGIN, 8.0, 8.0, 1, 1, 8, hull)
    turret = Colors(top=P.FACTION_RAMPS[0][2], left=P.FACTION_RAMPS[0][1], right=P.FACTION_RAMPS[0][1])
    box(d, ORIGIN, 8.25, 8.25, 0.5, 0.5, 12, turret)
    bx, by = iso(8.5, 8.5, ORIGIN, 12)
    d.line([(bx, by), (bx + 12, by - 6)], fill=P.METAL[3], width=2)

    # --- 矿车（seat 1，朝左下）：车体 + 货斗 ---
    mh = Colors(top=P.FACTION_RAMPS[1][2], left=P.FACTION_RAMPS[1][1], right=P.FACTION_RAMPS[1][0])
    box(d, ORIGIN, 9, 4, 1, 1, 9, mh)
    box(d, ORIGIN, 9.1, 4.1, 0.6, 0.6, 14, Colors(P.ORE[2], P.ORE[1], P.ORE[0]))

    return img


def main() -> None:
    img = build_scene()
    out = "docs/art/concepts/procedural-sample.png"
    img.save(out)
    print(f"wrote {out}  {img.size[0]}x{img.size[1]}")


if __name__ == "__main__":
    main()
