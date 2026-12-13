"""程序化「游戏画面」样张：地形过渡 + 有细节的建筑 + 单位，同一套等轴投影。

跑法：
    python3 -m tools.art.scene
产出：
    docs/art/concepts/scene.png

目的：在**一个画面**里验证整套视觉是否成立（而不是孤立看单个资产）：
- 地形：草地抖动 / 土路过渡 / 矿脉颗粒 / 岩石 / 水面（各带边缘过渡）
- 建筑：建造厂（3×3，吊车+旗杆）、电厂（2×2，双烟囱）、精炼厂（3×2，双罐+管道）、
        兵营（2×2，卷帘门+旗）、战车工厂（3×3，大门+通风口）
- 单位：坦克 ×3、矿车 ×1（复用 render_units 的几何）
- 深度：所有可绘制物按 `x+y` 排序（建筑占多格时用前沿），近压远
"""

from __future__ import annotations

import random

from PIL import Image, ImageDraw

from . import palette as P
from .iso import HH, HW
from .render_units import LIGHT, Z_SCALE, Mesh, _faces, _level, harvester_mesh, tank_mesh

W, H = 900, 620
OX, OY = 470, 150  # 世界原点在画布上的像素位置
Outline = (20, 23, 26)


def proj(x: float, y: float, z: float) -> tuple[float, float]:
    return (OX + (x - y) * HW, OY + (x + y) * HH - z * Z_SCALE)


def _colors(mat: str, seat: int):
    return None  # 占位，实际用 render_units._colors


def draw_mesh(d: ImageDraw.ImageDraw, mesh: Mesh, deg: float, seat: int, at: tuple[float, float]) -> None:
    from .render_units import _colors

    ax, ay = at
    faces = _faces(mesh, deg)
    faces.sort(key=lambda f: sum(v[0] + v[1] for v in f[0]) / len(f[0]))
    for verts, n, mat in faces:
        col = _colors(mat, seat)[_level(n)]
        d.polygon([proj(ax + v[0], ay + v[1], v[2]) for v in verts], fill=col, outline=Outline)


# --- 地形 -------------------------------------------------------------------

GRASS = P.GRASS
DIRT = P.DIRT
ORE = P.ORE
ROCK = P.ROCK
WATER = P.WATER


def _tile(d: ImageDraw.ImageDraw, gx: int, gy: int, color) -> None:
    pts = [proj(gx, gy, 0), proj(gx + 1, gy, 0), proj(gx + 1, gy + 1, 0), proj(gx, gy + 1, 0)]
    d.polygon(pts, fill=color)


def draw_ground(d: ImageDraw.ImageDraw, rnd: random.Random) -> None:
    # 土路：一条从左上到右下的折线（cell 集合）
    road = {(x, y) for x in range(0, 22) for y in range(0, 22) if y == x - 2 or y == x - 3}
    ore = {(x, y) for x in range(14, 19) for y in range(4, 8)}
    rock = {(x, y) for x in range(5, 8) for y in range(14, 17)}
    water = {(x, y) for x in range(16, 20) for y in range(15, 19)}

    for gy in range(-3, 22):
        for gx in range(-3, 24):
            c = GRASS[2 + ((gx + gy) % 2 + 2 * (gx % 2)) % 3]
            if (gx * 13 + gy * 29) % 41 == 0:
                c = GRASS[4]
            if (gx, gy) in road:
                c = DIRT[1 + ((gx * 3 + gy) % 3)]
            if (gx, gy) in ore:
                c = ORE[1] if (gx * 7 + gy * 3) % 5 else ORE[2]
            if (gx, gy) in rock:
                c = ROCK[(gx + gy) % 2]
            if (gx, gy) in water:
                c = WATER[(gx + gy) % 3]
            _tile(d, gx, gy, c)

    # 过渡：在土路/矿脉/水/岩石的内边缘撒抖动点（避免硬边）
    def edge(points: set[tuple[int, int]], near: int, far) -> None:
        for (gx, gy) in points:
            for dx, dy in ((-1, 0), (1, 0), (0, -1), (0, 1)):
                if (gx + dx, gy + dy) not in points:
                    cx, cy = proj(gx + 0.5 + dx * 0.4, gy + 0.5 + dy * 0.4, 0)
                    d.rectangle([cx - 3, cy - 2, cx + 3, cy + 2], fill=far)

    edge(road, 0, DIRT[2])
    edge(ore, 0, ORE[0])
    edge(water, 0, WATER[0])
    edge(rock, 0, ROCK[0])

    # 岩石：在岩石格上放几块巨石（六边形棱柱），避免"黑洞"观感
    import math
    for (gx, gy) in sorted(rock):
        if (gx * 5 + gy * 11) % 3:
            continue
        cxg, cyg = gx + 0.5, gy + 0.5
        r = 0.30
        poly = [
            (cxg + r * math.cos(math.tau * i / 6), cyg + r * math.sin(math.tau * i / 6))
            for i in range(6)
        ]
        for (verts_z, shade) in ((0.0, ROCK[0]), (0.16, ROCK[1])):
            pass
        # 直接画一个矮棱柱：底面深、顶面中
        top = [proj(x, y, 0.18) for (x, y) in poly]
        d.polygon(top, fill=ROCK[1], outline=Outline)
        for i in range(6):
            x0, y0 = poly[i]
            x1, y1 = poly[(i + 1) % 6]
            d.polygon(
                [proj(x0, y0, 0.0), proj(x1, y1, 0.0), proj(x1, y1, 0.18), proj(x0, y0, 0.18)],
                fill=ROCK[0],
                outline=Outline,
            )

    # 矿脉颗粒
    for (gx, gy) in ore:
        cx, cy = proj(gx + 0.5, gy + 0.5, 0)
        for dx, dy in ((-9, 0), (3, -5), (8, 4), (-3, 6)):
            d.rectangle([cx + dx, cy + dy, cx + dx + 2, cy + dy + 2], fill=ORE[0])


# --- 建筑（局部格坐标 → 世界偏移）--------------------------------------------


def conyard() -> Mesh:
    m = Mesh()
    m.add_prism([(0.2, 0.2), (2.9, 0.2), (2.9, 2.8), (0.2, 2.8)], 0.0, 0.58, "concrete")
    # 二层（略小，形成体块层次）
    m.add_prism([(0.55, 0.6), (2.5, 0.6), (2.5, 2.3), (0.55, 2.3)], 0.58, 0.86, "concrete")
    # 阵营色屋顶平台
    m.add_prism([(1.0, 1.0), (2.1, 1.0), (2.1, 1.9), (1.0, 1.9)], 0.86, 0.92, "faction")
    # 吊车臂
    m.add_box((0.6, 1.2, 0.86), (0.8, 1.4, 1.35), "metal")
    m.add_box((0.6, 1.25, 1.3), (2.2, 1.35, 1.38), "metal")
    # 天线 + 旗
    m.add_box((2.45, 2.35, 0.86), (2.53, 2.43, 1.45), "dark")
    m.add_box((2.45, 2.35, 1.30), (2.95, 2.43, 1.45), "faction")
    # 大门（前墙深色）
    m.add_box((0.9, 2.79, 0.02), (1.6, 2.86, 0.32), "dark")
    return m


def power_plant() -> Mesh:
    m = Mesh()
    m.add_prism([(0.15, 0.2), (1.85, 0.2), (1.85, 1.8), (0.15, 1.8)], 0.0, 0.42, "metal")
    # 屋顶阵营色条
    m.add_prism([(0.35, 0.45), (1.6, 0.45), (1.6, 0.85), (0.35, 0.85)], 0.42, 0.46, "faction")
    # 双烟囱（八边形柱）
    for cy in (0.6, 1.35):
        chim: list[tuple[float, float]] = []
        for i in range(8):
            import math
            a = math.tau * i / 8
            chim.append((0.62 + 0.17 * math.cos(a), cy + 0.17 * math.sin(a)))
        m.add_prism(chim, 0.42, 1.05, "metal")
        m.add_prism([(x, y) for (x, y) in chim], 1.05, 1.09, "dark")
    # 变压器箱
    m.add_box((1.35, 1.25, 0.42), (1.7, 1.6, 0.62), "dark")
    return m


def refinery() -> Mesh:
    m = Mesh()
    m.add_prism([(0.2, 0.2), (2.85, 0.2), (2.85, 1.8), (0.2, 1.8)], 0.0, 0.5, "concrete")
    # 双罐
    import math
    for cx in (0.75, 1.55):
        tank = [
            (cx + 0.28 * math.cos(math.tau * i / 8), 1.0 + 0.28 * math.sin(math.tau * i / 8))
            for i in range(8)
        ]
        m.add_prism(tank, 0.5, 1.22, "metal")
        m.add_prism(tank, 1.22, 1.26, "faction")
    # 连接管道
    m.add_box((1.0, 0.95, 0.72), (1.36, 1.05, 0.8), "bright")
    # 装卸口
    m.add_box((2.1, 1.35, 0.02), (2.7, 1.75, 0.34), "dark")
    return m


def barracks() -> Mesh:
    m = Mesh()
    m.add_prism([(0.2, 0.2), (1.8, 0.2), (1.8, 1.75), (0.2, 1.75)], 0.0, 0.5, "concrete")
    m.add_prism([(0.35, 0.35), (1.65, 0.35), (1.65, 0.9), (0.35, 0.9)], 0.5, 0.62, "dark")
    # 卷帘门
    m.add_box((0.65, 1.74, 0.02), (1.35, 1.80, 0.36), "metal")
    m.add_box((0.65, 1.80, 0.36), (1.35, 1.84, 0.40), "faction")
    # 旗杆
    m.add_box((1.62, 0.42, 0.62), (1.68, 0.48, 1.12), "dark")
    m.add_box((1.66, 0.44, 1.0), (2.0, 0.48, 1.12), "faction")
    return m


def war_factory() -> Mesh:
    m = Mesh()
    m.add_prism([(0.25, 0.25), (2.8, 0.25), (2.8, 2.75), (0.25, 2.75)], 0.0, 0.72, "concrete")
    # 屋顶阵营色带
    m.add_prism([(0.5, 0.5), (2.55, 0.5), (2.55, 1.1), (0.5, 1.1)], 0.72, 0.78, "faction")
    # 大卷帘门（前墙）
    m.add_box((0.7, 2.74, 0.02), (2.3, 2.82, 0.5), "dark")
    for i in range(5):
        m.add_box((0.75, 2.82, 0.06 + i * 0.09), (2.25, 2.86, 0.10 + i * 0.09), "metal")
    # 通风口
    for i, cx in enumerate((0.9, 1.35, 1.8)):
        m.add_box((cx, 0.9, 0.72), (cx + 0.3, 1.25, 0.86), "dark")
    return m


BUILDINGS = [
    (conyard, 2, 2, 0, 3, 3),      # (mesh, 格x, 格y, seat, fw, fh)
    (power_plant, 6, 2, 0, 2, 2),
    (refinery, 5, 6, 1, 3, 2),
    (barracks, 9, 3, 1, 2, 2),
    (war_factory, 2, 8, 0, 3, 3),
]


def main() -> None:
    rnd = random.Random(11)
    img = Image.new("RGBA", (W, H), (16, 18, 20, 255))
    d = ImageDraw.Draw(img)
    draw_ground(d, rnd)

    # 深度排序：建筑按前沿（x+y+占地），单位按中心
    items: list[tuple[float, str, tuple]] = []
    for i, (fn, bx, by, seat, fw, fh) in enumerate(BUILDINGS):
        items.append((bx + by + fw + fh, "b", (fn, bx, by, seat, fw, fh)))
    units = [
        (tank_mesh(), 8.5, 9.5, 0, 10.0),
        (tank_mesh(), 10.2, 8.6, 0, 0.0),
        (tank_mesh(), 11.0, 10.4, 1, 45.0),
        (harvester_mesh(), 7.4, 10.4, 1, 0.0),
    ]
    for (mesh, ux, uy, seat, deg) in units:
        items.append((ux + uy + 1.0, "u", (mesh, ux, uy, seat, deg)))

    for _, kind, payload in sorted(items, key=lambda t: t[0]):
        if kind == "b":
            fn, bx, by, seat, fw, fh = payload
            mesh = fn()
            # 落影：按占地缩放（菱形投影 → 扁椭圆）
            cx, cy = proj(bx + fw / 2, by + fh / 2, 0)
            rx = (fw + fh) * 0.5 * HW * 0.70
            ry = (fw + fh) * 0.5 * HH * 0.70
            d.ellipse([cx - rx, cy - ry, cx + rx, cy + ry], fill=(8, 10, 12, 42))
            draw_mesh(d, mesh, 0.0, seat, (bx, by))
        else:
            mesh, ux, uy, seat, deg = payload
            cx, cy = proj(ux + 0.5, uy + 0.5, 0)
            d.ellipse([cx - 24, cy - 7, cx + 24, cy + 7], fill=(8, 10, 12, 90))
            draw_mesh(d, mesh, deg, seat, (ux, uy))

    out = "docs/art/concepts/scene.png"
    img.save(out)
    print(f"wrote {out}  {W}x{H}")


if __name__ == "__main__":
    main()
