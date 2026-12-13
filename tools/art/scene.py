"""程序化「游戏画面」样张 v2：RA 味细节（倒角 / 底座 / 管道 / 铆钉 / 危险条纹）。

跑法：
    python3 -m tools.art.scene
产出：
    docs/art/concepts/scene.png

细节手法（全部是几何，不是贴图 —— 与单位同一套着色/描边）：
- **底座 plinth**：建筑落在略大一圈的混凝土台上（RA 建筑的标志性观感）。
- **倒角 bevel**：屋顶四周切 45° 斜边 → 顶面与墙面之间多出一圈中间调，体块立刻"厚"起来。
- **危险条纹 hazard**：黄/黑斜纹块，用交替小方块拼，出现在门口/装卸口。
- **管道 pipe**：沿墙走 2~3 段 + 弯头，亮色金属。
- **通风口 vent**：屋顶小方盒 + 深色格栅。
- **爬梯 ladder**：外墙竖梯（横档）。
- **铆钉 rivets**：顶边沿线 1~2px 小点，近看是铆钉，远看是描边里的节奏。
"""

from __future__ import annotations

import math
import random

from PIL import Image, ImageDraw

from . import palette as P
from .iso import HH, HW
from .render_units import Z_SCALE, Mesh, _level, harvester_mesh, tank_mesh

W, H = 980, 660
OX, OY = 500, 160
Outline = (20, 23, 26)


def proj(x: float, y: float, z: float) -> tuple[float, float]:
    return (OX + (x - y) * HW, OY + (x + y) * HH - z * Z_SCALE)


def _colors(mat: str, seat: int):
    from .render_units import _colors as base

    if mat == "hazard":
        return [P.UI["accent"], P.UI["accent"], P.UI["accent"]]
    if mat == "black":
        return [P.METAL[0], P.METAL[0], P.METAL[1]]
    return base(mat, seat)


def draw_mesh(d: ImageDraw.ImageDraw, mesh: Mesh, seat: int, at: tuple[float, float]) -> None:
    from .render_units import _faces

    ax, ay = at
    faces = _faces(mesh, 0.0)
    faces.sort(key=lambda f: sum(v[0] + v[1] for v in f[0]) / len(f[0]))
    for verts, n, mat in faces:
        col = _colors(mat, seat)[_level(n)]
        d.polygon([proj(ax + v[0], ay + v[1], v[2]) for v in verts], fill=col, outline=Outline)


# --- 几何助手 ---------------------------------------------------------------


def _centroid(poly):
    return (sum(p[0] for p in poly) / len(poly), sum(p[1] for p in poly) / len(poly))


def _shrink(poly, inset: float):
    cx, cy = _centroid(poly)
    out = []
    for (x, y) in poly:
        dx, dy = cx - x, cy - y
        ln = math.hypot(dx, dy) or 1.0
        out.append((x + dx / ln * inset, y + dy / ln * inset))
    return out


def rect(x0: float, y0: float, x1: float, y1: float):
    return [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]


def ngon(cx: float, cy: float, r: float, n: int = 8):
    return [(cx + r * math.cos(math.tau * i / n), cy + r * math.sin(math.tau * i / n)) for i in range(n)]


def beveled(m: Mesh, poly, z0: float, z1: float, mat: str, inset: float = 0.07) -> None:
    """底座 + 墙 + 45° 倒角 + 顶面（4 段几何 = 体块感）。"""
    inner = _shrink(poly, inset)
    zb = z1 - inset  # 倒角起点
    # 墙（用底面多边形到倒角高度）
    m.prims.append((list(poly), z0, zb, mat))
    # 倒角：外圈(zb) → 内圈(z1)，法线朝外上方
    n = len(poly)
    for i in range(n):
        x0, y0 = poly[i]
        x1, y1 = poly[(i + 1) % n]
        ix0, iy0 = inner[i]
        ix1, iy1 = inner[(i + 1) % n]
        dx, dy = x1 - x0, y1 - y0
        ln = math.hypot(dx, dy) or 1.0
        nx, ny = dy / ln, -dx / ln
        norm = (nx * 0.72, ny * 0.72, 0.70)
        m.add_face([(x0, y0, zb), (x1, y1, zb), (ix1, iy1, z1), (ix0, iy0, z1)], norm, mat)
    # 顶面
    m.add_face([(x, y, z1) for (x, y) in inner], (0.0, 0.0, 1.0), mat)


def plinth(m: Mesh, poly, mat: str = "concrete", h: float = 0.055, margin: float = 0.08) -> None:
    """底座：略大一圈的矮台。"""
    cx, cy = _centroid(poly)
    big = []
    for (x, y) in poly:
        dx, dy = x - cx, y - cy
        ln = math.hypot(dx, dy) or 1.0
        big.append((x + dx / ln * margin, y + dy / ln * margin))
    m.add_prism(big, 0.0, h, mat)


def pipe(m: Mesh, pts: list[tuple[float, float]], z: float, r: float = 0.035, mat: str = "bright") -> None:
    """沿折线走管道（每段一个方管 + 拐点小方块）。"""
    for (x0, y0), (x1, y1) in zip(pts, pts[1:]):
        m.add_box(
            (min(x0, x1) - r, min(y0, y1) - r, z - r),
            (max(x0, x1) + r, max(y0, y1) + r, z + r),
            mat,
        )
    for (x, y) in pts:
        m.add_box((x - r * 1.4, y - r * 1.4, z - r * 1.4), (x + r * 1.4, y + r * 1.4, z + r * 1.4), mat)


def vent(m: Mesh, x: float, y: float, z: float, w: float = 0.26, d: float = 0.26) -> None:
    m.add_box((x, y, z), (x + w, y + d, z + 0.07), "metal")
    m.add_box((x + 0.03, y + 0.03, z + 0.07), (x + w - 0.03, y + d - 0.03, z + 0.10), "dark")


def ladder(m: Mesh, x: float, y: float, z0: float, z1: float) -> None:
    m.add_box((x, y, z0), (x + 0.03, y + 0.12, z1), "metal")   # 侧轨
    m.add_box((x + 0.09, y, z0), (x + 0.12, y + 0.12, z1), "metal")
    rungs = int((z1 - z0) / 0.07)
    for i in range(rungs):
        z = z0 + 0.04 + i * 0.07
        m.add_box((x, y + 0.02, z), (x + 0.12, y + 0.10, z + 0.015), "bright")


def hazard(m: Mesh, x0: float, y0: float, x1: float, y1: float, z0: float, z1: float, steps: int = 6) -> None:
    """黄黑斜纹带（用交替小方块拼；RA 建筑的标志）。"""
    dx = (x1 - x0) / steps
    for i in range(steps):
        mat = "hazard" if i % 2 == 0 else "black"
        m.add_box((x0 + i * dx, y0, z0), (x0 + (i + 1) * dx, y1, z1), mat)


def rivets(m: Mesh, poly, z: float, step: float = 0.3, r: float = 0.018) -> None:
    """顶边铆钉（小方块；近看是铆钉，远看是描边节奏）。"""
    n = len(poly)
    for i in range(n):
        x0, y0 = poly[i]
        x1, y1 = poly[(i + 1) % n]
        seg = math.hypot(x1 - x0, y1 - y0)
        k = max(2, int(seg / step))
        for j in range(k):
            t = (j + 0.5) / k
            x = x0 + (x1 - x0) * t
            y = y0 + (y1 - y0) * t
            m.add_box((x - r, y - r, z), (x + r, y + r, z + 0.02), "bright")


# --- 建筑（v2：更多细节）------------------------------------------------------


def conyard() -> Mesh:
    m = Mesh()
    base = rect(0.25, 0.25, 2.75, 2.75)
    plinth(m, base)
    beveled(m, base, 0.055, 0.62, "concrete")
    # 二层
    l2 = rect(0.7, 0.7, 2.3, 2.3)
    beveled(m, l2, 0.62, 0.95, "concrete", 0.05)
    # 阵营色屋顶平台 + 起降标记
    m.add_prism(rect(1.05, 1.05, 1.95, 1.75), 0.95, 1.0, "faction")
    m.add_box((1.2, 1.2, 1.0), (1.8, 1.6, 1.01), "black")
    # 吊车：立柱 + 横臂 + 小车 + 吊钩
    m.add_box((0.55, 1.15, 0.95), (0.72, 1.32, 1.55), "metal")
    m.add_box((0.55, 1.18, 1.5), (2.35, 1.3, 1.58), "metal")
    m.add_box((1.9, 1.15, 1.36), (2.1, 1.33, 1.5), "dark")
    m.add_box((1.98, 1.22, 1.2), (2.02, 1.26, 1.36), "dark")
    # 天线 + 旗
    m.add_box((2.45, 2.45, 0.95), (2.52, 2.52, 1.6), "dark")
    m.add_box((2.45, 2.45, 1.42), (2.95, 2.52, 1.58), "faction")
    # 门 + 危险条纹 + 窗
    m.add_box((0.95, 2.74, 0.055), (1.75, 2.80, 0.42), "dark")
    hazard(m, 0.95, 2.74, 1.75, 2.80, 0.40, 0.47, 8)
    for i in range(3):
        x = 0.75 + i * 0.6
        m.add_box((x, 2.74, 0.20), (x + 0.34, 2.80, 0.30), "bright")
    # 侧墙管道 + 爬梯
    pipe(m, [(2.79, 0.6), (2.79, 1.4), (2.4, 1.8)], 0.5)
    ladder(m, 0.32, 1.9, 0.055, 0.62)
    rivets(m, base, 0.6)
    return m


def power_plant() -> Mesh:
    m = Mesh()
    base = rect(0.2, 0.2, 1.8, 1.8)
    plinth(m, base)
    beveled(m, base, 0.055, 0.44, "metal")
    # 屋顶阵营色带 + 通风
    m.add_prism(rect(0.35, 0.35, 1.65, 0.8), 0.44, 0.47, "faction")
    vent(m, 0.5, 1.15, 0.44)
    vent(m, 1.15, 1.15, 0.44)
    # 双烟囱：底座环 + 管身 + 顶环（红白）
    for cy in (0.62, 1.3):
        m.add_prism(ngon(0.65, cy, 0.20, 8), 0.44, 0.5, "dark")
        m.add_prism(ngon(0.65, cy, 0.145, 8), 0.5, 1.12, "metal")
        m.add_prism(ngon(0.65, cy, 0.155, 8), 1.10, 1.16, "hazard")
    # 变压器：箱体 + 散热片 + 绝缘子
    m.add_box((1.25, 1.2, 0.44), (1.72, 1.7, 0.66), "dark")
    for i in range(4):
        m.add_box((1.28 + i * 0.11, 1.2, 0.66), (1.34 + i * 0.11, 1.7, 0.72), "metal")
    for i in range(3):
        m.add_box((1.3 + i * 0.14, 1.24, 0.72), (1.34 + i * 0.14, 1.28, 0.86), "bright")
    # 墙管 + 危险条纹
    pipe(m, [(0.2, 1.7), (1.2, 1.7)], 0.3)
    hazard(m, 1.35, 1.78, 1.75, 1.84, 0.10, 0.18, 4)
    rivets(m, base, 0.42)
    return m


def refinery() -> Mesh:
    m = Mesh()
    base = rect(0.2, 0.2, 2.8, 1.8)
    plinth(m, base)
    beveled(m, base, 0.055, 0.5, "concrete")
    # 双罐：底座 + 罐身 + 三道箍 + 顶盖
    for cx in (0.85, 1.75):
        m.add_prism(ngon(cx, 1.0, 0.32, 10), 0.5, 0.56, "dark")
        m.add_prism(ngon(cx, 1.0, 0.27, 10), 0.56, 1.15, "metal")
        for z in (0.72, 0.9, 1.08):
            m.add_prism(ngon(cx, 1.0, 0.285, 10), z, z + 0.03, "bright")
        m.add_prism(ngon(cx, 1.0, 0.24, 10), 1.15, 1.20, "faction")
    # 管道网：罐间 + 到装卸口
    pipe(m, [(1.15, 1.0), (1.45, 1.0)], 0.95)
    pipe(m, [(1.75, 1.28), (1.75, 1.62), (2.2, 1.62)], 0.85)
    # 泵房小盒 + 通风
    m.add_box((2.15, 0.35, 0.5), (2.68, 0.85, 0.78), "metal")
    vent(m, 2.25, 0.45, 0.78, 0.2, 0.2)
    # 装卸口 + 雨棚 + 危险条纹
    m.add_box((2.05, 1.35, 0.055), (2.65, 1.72, 0.34), "dark")
    m.add_box((2.02, 1.3, 0.34), (2.68, 1.76, 0.40), "metal")
    hazard(m, 2.05, 1.35, 2.65, 1.41, 0.32, 0.39, 6)
    ladder(m, 0.28, 0.55, 0.055, 0.5)
    rivets(m, base, 0.48)
    return m


def barracks() -> Mesh:
    m = Mesh()
    base = rect(0.2, 0.2, 1.8, 1.75)
    plinth(m, base)
    beveled(m, base, 0.055, 0.52, "concrete")
    # 屋顶设备与色带
    m.add_prism(rect(0.3, 0.3, 1.7, 0.62), 0.52, 0.55, "faction")
    vent(m, 0.45, 0.9, 0.52, 0.22, 0.22)
    vent(m, 1.05, 0.9, 0.52, 0.22, 0.22)
    # 侧窗排
    for i in range(3):
        x = 0.45 + i * 0.42
        m.add_box((x, 1.74, 0.26), (x + 0.26, 1.79, 0.36), "bright")
    # 卷帘门（横档）+ 门框 + 危险条纹
    m.add_box((0.7, 1.71, 0.055), (1.35, 1.76, 0.40), "metal")
    for i in range(5):
        m.add_box((0.72, 1.76, 0.07 + i * 0.06), (1.33, 1.79, 0.10 + i * 0.06), "dark")
    hazard(m, 0.66, 1.76, 1.39, 1.81, 0.44, 0.50, 6)
    # 旗杆 + 沙袋堆（RA 味）
    m.add_box((1.6, 0.35, 0.55), (1.66, 0.41, 1.1), "dark")
    m.add_box((1.65, 0.36, 1.0), (2.0, 0.41, 1.12), "faction")
    for i in range(3):
        m.add_box((0.3 + i * 0.26, 1.55, 0.055), (0.5 + i * 0.26, 1.72, 0.16), "concrete")
    return m


def war_factory() -> Mesh:
    m = Mesh()
    base = rect(0.25, 0.25, 2.75, 2.75)
    plinth(m, base)
    beveled(m, base, 0.055, 0.78, "concrete", 0.08)
    # 屋顶：阵营色带 + 天窗 + 通风 + 吊车轨
    m.add_prism(rect(0.5, 0.5, 2.5, 1.05), 0.78, 0.82, "faction")
    for i in range(3):
        m.add_box((0.65 + i * 0.62, 1.2, 0.78), (1.1 + i * 0.62, 1.55, 0.86), "dark")
    vent(m, 1.9, 0.6, 0.78, 0.3, 0.3)
    vent(m, 2.25, 0.6, 0.78, 0.3, 0.3)
    m.add_box((0.45, 2.1, 0.78), (2.55, 2.18, 0.84), "metal")  # 吊车轨
    # 大门：门框 + 8 道横档 + 危险条纹 + 门楣灯
    m.add_box((0.62, 2.70, 0.055), (2.38, 2.78, 0.56), "metal")
    for i in range(8):
        z = 0.07 + i * 0.062
        m.add_box((0.66, 2.78, z), (2.34, 2.82, z + 0.038), "dark" if i % 2 else "metal")
    hazard(m, 0.62, 2.82, 2.38, 2.87, 0.60, 0.68, 10)
    m.add_box((1.35, 2.80, 0.70), (1.65, 2.84, 0.76), "hazard")
    # 侧门 + 侧墙管道 + 爬梯
    m.add_box((2.70, 1.2, 0.055), (2.78, 1.62, 0.36), "dark")
    pipe(m, [(2.7, 0.55), (2.7, 1.05), (2.3, 1.05)], 0.5)
    ladder(m, 0.3, 1.65, 0.055, 0.78)
    # 排气管
    m.add_prism(ngon(2.45, 2.45, 0.10, 8), 0.78, 1.05, "metal")
    rivets(m, base, 0.76)
    return m


BUILDINGS = [
    (conyard, 2.0, 2.0, 0, 3, 3),
    (power_plant, 6.2, 2.0, 0, 2, 2),
    (refinery, 5.0, 6.2, 1, 3, 2),
    (barracks, 9.2, 3.0, 1, 2, 2),
    (war_factory, 2.0, 8.0, 0, 3, 3),
]


# --- 地形 -------------------------------------------------------------------


def _tile(d, gx, gy, color) -> None:
    d.polygon(
        [proj(gx, gy, 0), proj(gx + 1, gy, 0), proj(gx + 1, gy + 1, 0), proj(gx, gy + 1, 0)],
        fill=color,
    )


def draw_ground(d, rnd: random.Random) -> None:
    road = {(x, y) for x in range(0, 24) for y in range(0, 24) if y in (x - 2, x - 3)}
    ore = {(x, y) for x in range(14, 19) for y in range(4, 8)}
    rock = {(x, y) for x in range(4, 8) for y in range(14, 18)}
    water = {(x, y) for x in range(16, 20) for y in range(14, 18)}

    for gy in range(-3, 24):
        for gx in range(-3, 26):
            c = P.GRASS[2 + ((gx + gy) % 2 + 2 * (gx % 2)) % 3]
            if (gx * 13 + gy * 29) % 41 == 0:
                c = P.GRASS[4]
            if (gx, gy) in road:
                c = P.DIRT[1 + ((gx * 3 + gy) % 3)]
            if (gx, gy) in ore:
                c = P.ORE[1] if (gx * 7 + gy * 3) % 5 else P.ORE[2]
            if (gx, gy) in rock:
                c = P.ROCK[(gx + gy) % 2]
            if (gx, gy) in water:
                c = P.WATER[(gx + gy) % 3]
            _tile(d, gx, gy, c)

    def edge(cells, color) -> None:
        for (gx, gy) in cells:
            for dx, dy in ((-1, 0), (1, 0), (0, -1), (0, 1)):
                if (gx + dx, gy + dy) not in cells:
                    cx, cy = proj(gx + 0.5 + dx * 0.4, gy + 0.5 + dy * 0.4, 0)
                    d.rectangle([cx - 3, cy - 2, cx + 3, cy + 2], fill=color)

    edge(road, P.DIRT[2])
    edge(ore, P.ORE[0])
    edge(water, P.WATER[0])
    edge(rock, P.ROCK[0])

    for (gx, gy) in ore:
        cx, cy = proj(gx + 0.5, gy + 0.5, 0)
        for dx, dy in ((-9, 0), (3, -5), (8, 4), (-3, 6)):
            d.rectangle([cx + dx, cy + dy, cx + dx + 2, cy + dy + 2], fill=P.ORE[0])

    # 水面波纹
    for (gx, gy) in water:
        if (gx * 3 + gy * 5) % 4:
            continue
        x0, y0 = proj(gx + 0.15, gy + 0.3, 0)
        d.line([(x0, y0), (x0 + 18, y0 + 9)], fill=P.WATER[2], width=1)

    # 岩石：巨石
    for (gx, gy) in sorted(rock):
        if (gx * 5 + gy * 11) % 3:
            continue
        cxg, cyg = gx + 0.5, gy + 0.5
        poly = ngon(cxg, cyg, 0.30, 6)
        top = [proj(x, y, 0.20) for (x, y) in poly]
        d.polygon(top, fill=P.ROCK[1], outline=Outline)
        for i in range(6):
            x0, y0 = poly[i]
            x1, y1 = poly[(i + 1) % 6]
            d.polygon(
                [proj(x0, y0, 0.0), proj(x1, y1, 0.0), proj(x1, y1, 0.20), proj(x0, y0, 0.20)],
                fill=P.ROCK[0],
                outline=Outline,
            )


def main() -> None:
    rnd = random.Random(11)
    img = Image.new("RGBA", (W, H), (16, 18, 20, 255))
    d = ImageDraw.Draw(img)
    draw_ground(d, rnd)

    items = []
    for (fn, bx, by, seat, fw, fh) in BUILDINGS:
        items.append((bx + by + fw + fh, "b", (fn, bx, by, seat, fw, fh)))
    for (mesh, ux, uy, seat, deg) in [
        (tank_mesh(), 8.6, 9.6, 0, 10.0),
        (tank_mesh(), 10.4, 8.8, 0, 0.0),
        (tank_mesh(), 11.2, 10.6, 1, 45.0),
        (harvester_mesh(), 7.6, 10.6, 1, 0.0),
    ]:
        items.append((ux + uy + 1.0, "u", (mesh, ux, uy, seat, deg)))

    for _, kind, payload in sorted(items, key=lambda t: t[0]):
        if kind == "b":
            fn, bx, by, seat, fw, fh = payload
            cx, cy = proj(bx + fw / 2, by + fh / 2, 0)
            rx = (fw + fh) * 0.5 * HW * 0.70
            ry = (fw + fh) * 0.5 * HH * 0.70
            d.ellipse([cx - rx, cy - ry, cx + rx, cy + ry], fill=(8, 10, 12, 42))
            draw_mesh(d, fn(), seat, (bx, by))
        else:
            mesh, ux, uy, seat, deg = payload
            cx, cy = proj(ux + 0.5, uy + 0.5, 0)
            d.ellipse([cx - 24, cy - 7, cx + 24, cy + 7], fill=(8, 10, 12, 90))
            draw_mesh(d, mesh, seat, (ux, uy))

    out = "docs/art/concepts/scene.png"
    img.save(out)
    print(f"wrote {out}  {W}x{H}")


if __name__ == "__main__":
    main()
