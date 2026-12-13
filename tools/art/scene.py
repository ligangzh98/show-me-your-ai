"""程序化「游戏画面」样张 v3：RA 味细节 + 暖色墙体 + 屋顶设施 + 窗排/门框/编号牌/檐口色带。

跑法：
    python3 -m tools.art.scene     → docs/art/concepts/scene.png
    python3 -m tools.art.states    → docs/art/concepts/building-states.png

细节手法（全部几何，与单位同一套光照/描边）：
- 底座 plinth / 45° 倒角 bevel / 檐口阵营色带 trim_band
- 屋顶围栏 railing / 卫星锅 dish / 通风口 vent / 天窗
- 窗排 window_row（窗框+玻璃）/ 门框 door_frame / 编号牌 id_plate
- 管道 pipe / 爬梯 ladder / 危险条纹 hazard / 铆钉 rivets
"""

from __future__ import annotations

import math
import random

from PIL import Image, ImageDraw

from . import palette as P
from .iso import HH, HW
from .render_units import Z_SCALE, Mesh, _level, harvester_mesh, tank_mesh

W, H = 1000, 680
OX, OY = 510, 168
Outline = (20, 23, 26)


def proj(x: float, y: float, z: float) -> tuple[float, float]:
    return (OX + (x - y) * HW, OY + (x + y) * HH - z * Z_SCALE)


def _colors(mat: str, seat: int):
    from .render_units import _colors as base

    if mat == "wall":
        return [P.WALL[0], P.WALL[2], P.WALL[3]]
    if mat == "roof":
        return [P.ROOF[0], P.ROOF[2], P.ROOF[3]]
    if mat == "rust":
        return [P.RUST[0], P.RUST[1], P.RUST[2]]
    if mat == "hazard":
        return [P.UI["accent"]] * 3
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
    inner = _shrink(poly, inset)
    zb = z1 - inset
    m.prims.append((list(poly), z0, zb, mat))
    n = len(poly)
    for i in range(n):
        x0, y0 = poly[i]
        x1, y1 = poly[(i + 1) % n]
        ix0, iy0 = inner[i]
        ix1, iy1 = inner[(i + 1) % n]
        dx, dy = x1 - x0, y1 - y0
        ln = math.hypot(dx, dy) or 1.0
        nx, ny = dy / ln, -dx / ln
        m.add_face([(x0, y0, zb), (x1, y1, zb), (ix1, iy1, z1), (ix0, iy0, z1)], (nx * 0.72, ny * 0.72, 0.70), mat)
    m.add_face([(x, y, z1) for (x, y) in inner], (0.0, 0.0, 1.0), mat)


def plinth(m: Mesh, poly, mat: str = "concrete", h: float = 0.055, margin: float = 0.08) -> None:
    cx, cy = _centroid(poly)
    big = []
    for (x, y) in poly:
        dx, dy = x - cx, y - cy
        ln = math.hypot(dx, dy) or 1.0
        big.append((x + dx / ln * margin, y + dy / ln * margin))
    m.add_prism(big, 0.0, h, mat)


def roof_slab(m: Mesh, poly, z: float, mat: str = "roof", h: float = 0.04, inset: float = 0.06) -> list:
    """屋顶板（比墙体略小一圈）→ 形成女儿墙观感，并返回轮廓供围栏使用。"""
    inner = _shrink(poly, inset)
    m.add_prism(inner, z, z + h, mat)
    return inner


def railing(m: Mesh, x0: float, y0: float, x1: float, y1: float, z: float, mat: str = "metal") -> None:
    for (ax, ay, bx, by) in ((x0, y1, x1, y1), (x1, y0, x1, y1)):
        seg = math.hypot(bx - ax, by - ay)
        n = max(2, int(seg / 0.22))
        for i in range(n + 1):
            t = i / n
            x = ax + (bx - ax) * t
            y = ay + (by - ay) * t
            m.add_box((x - 0.012, y - 0.012, z), (x + 0.012, y + 0.012, z + 0.10), mat)
        m.add_box((min(ax, bx), min(ay, by) - 0.014, z + 0.09),
                  (max(ax, bx) + 0.014, max(ay, by) + 0.014, z + 0.115), mat)


def dish(m: Mesh, x: float, y: float, z: float) -> None:
    m.add_box((x - 0.02, y - 0.02, z), (x + 0.02, y + 0.02, z + 0.20), "dark")
    m.add_prism(ngon(x, y, 0.11, 8), z + 0.20, z + 0.24, "metal")
    m.add_prism(ngon(x, y, 0.075, 8), z + 0.24, z + 0.28, "bright")
    m.add_box((x - 0.012, y - 0.012, z + 0.28), (x + 0.012, y + 0.012, z + 0.33), "dark")


def window_row(m: Mesh, x0: float, x1: float, y: float, z: float, n: int = 4, w: float = 0.14) -> None:
    gap = (x1 - x0) / n
    for i in range(n):
        wx = x0 + i * gap + gap * 0.20
        m.add_box((wx, y, z - 0.075), (wx + w + 0.035, y + 0.02, z + 0.075), "dark")
        m.add_box((wx + 0.018, y + 0.02, z - 0.055), (wx + w + 0.017, y + 0.035, z + 0.055), "bright")


def window_row_x(m: Mesh, x: float, y0: float, y1: float, z: float, n: int = 3, w: float = 0.16) -> None:
    gap = (y1 - y0) / n
    for i in range(n):
        wy = y0 + i * gap + gap * 0.20
        m.add_box((x, wy, z - 0.075), (x + 0.02, wy + w + 0.035, z + 0.075), "dark")
        m.add_box((x + 0.02, wy + 0.018, z - 0.055), (x + 0.035, wy + w + 0.017, z + 0.055), "glass")
        m.add_box((x + 0.02, wy + 0.018, z + 0.030), (x + 0.035, wy + w + 0.017, z + 0.055), "bright")


def corner_columns(m: Mesh, base, z0: float, z1: float) -> None:
    cx = sum(x for x, _ in base) / len(base)
    cy = sum(y for _, y in base) / len(base)
    for x, y in base:
        dx = 1 if x > cx else -1
        dy = 1 if y > cy else -1
        px, py = x + dx * 0.02, y + dy * 0.02
        m.add_box((px - 0.055, py - 0.055, z0), (px + 0.055, py + 0.055, z1), "metal")


def door_frame(m: Mesh, x0: float, x1: float, y: float, z0: float, z1: float) -> None:
    m.add_box((x0 - 0.04, y, z0), (x0, y + 0.04, z1 + 0.05), "metal")
    m.add_box((x1, y, z0), (x1 + 0.04, y + 0.04, z1 + 0.05), "metal")
    m.add_box((x0 - 0.04, y, z1), (x1 + 0.04, y + 0.04, z1 + 0.05), "metal")


def id_plate(m: Mesh, x: float, y: float, z: float) -> None:
    m.add_box((x, y, z), (x + 0.26, y + 0.02, z + 0.10), "bright")
    for i in range(3):
        m.add_box((x + 0.04 + i * 0.07, y + 0.02, z + 0.035), (x + 0.072 + i * 0.07, y + 0.03, z + 0.075), "black")


def trim_band(m: Mesh, poly, z: float, h: float = 0.045, inset: float = 0.015) -> None:
    m.add_prism(_shrink(poly, inset), z, z + h, "faction")


def pipe(m: Mesh, pts, z: float, r: float = 0.032, mat: str = "bright") -> None:
    for (x0, y0), (x1, y1) in zip(pts, pts[1:]):
        m.add_box((min(x0, x1) - r, min(y0, y1) - r, z - r), (max(x0, x1) + r, max(y0, y1) + r, z + r), mat)
    for (x, y) in pts:
        m.add_box((x - r * 1.3, y - r * 1.3, z - r * 1.3), (x + r * 1.3, y + r * 1.3, z + r * 1.3), mat)


def vent(m: Mesh, x: float, y: float, z: float, w: float = 0.24, d: float = 0.24) -> None:
    m.add_box((x, y, z), (x + w, y + d, z + 0.06), "metal")
    m.add_box((x + 0.03, y + 0.03, z + 0.06), (x + w - 0.03, y + d - 0.03, z + 0.09), "black")


def ladder(m: Mesh, x: float, y: float, z0: float, z1: float) -> None:
    m.add_box((x, y, z0), (x + 0.028, y + 0.11, z1), "metal")
    m.add_box((x + 0.085, y, z0), (x + 0.113, y + 0.11, z1), "metal")
    for i in range(int((z1 - z0) / 0.07)):
        z = z0 + 0.04 + i * 0.07
        m.add_box((x, y + 0.02, z), (x + 0.113, y + 0.09, z + 0.014), "bright")


def hazard(m: Mesh, x0: float, y0: float, x1: float, y1: float, z0: float, z1: float, steps: int = 6) -> None:
    dx = (x1 - x0) / steps
    for i in range(steps):
        m.add_box((x0 + i * dx, y0, z0), (x0 + (i + 1) * dx, y1, z1), "hazard" if i % 2 == 0 else "black")


def rivets(m: Mesh, poly, z: float, step: float = 0.3, r: float = 0.016) -> None:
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
            m.add_box((x - r, y - r, z), (x + r, y + r, z + 0.018), "bright")


# --- 建筑 -------------------------------------------------------------------


def conyard() -> Mesh:
    m = Mesh()
    base = rect(0.25, 0.25, 2.75, 2.75)
    plinth(m, base)
    beveled(m, base, 0.055, 0.60, "wall")
    trim_band(m, base, 0.555)
    corner_columns(m, base, 0.06, 0.55)
    slab = roof_slab(m, base, 0.60, "roof", 0.05)
    railing(m, slab[3][0], slab[3][1], slab[2][0], slab[2][1], 0.65)
    # 二层
    l2 = rect(0.75, 0.75, 2.25, 2.25)
    beveled(m, l2, 0.65, 0.95, "wall", 0.045)
    trim_band(m, l2, 0.905, 0.035)
    m.add_prism(rect(1.05, 1.05, 1.95, 1.70), 0.95, 0.99, "roof")
    m.add_box((1.2, 1.2, 0.99), (1.8, 1.6, 1.0), "black")
    # 吊车
    m.add_box((0.55, 1.15, 0.95), (0.70, 1.30, 1.58), "metal")
    m.add_box((0.55, 1.18, 1.52), (2.35, 1.28, 1.60), "metal")
    m.add_box((1.88, 1.16, 1.40), (2.08, 1.30, 1.52), "dark")
    m.add_box((1.96, 1.21, 1.22), (2.00, 1.25, 1.40), "dark")
    # 天线 / 卫星锅 / 旗
    m.add_box((2.45, 2.45, 0.65), (2.52, 2.52, 1.55), "dark")
    m.add_box((2.45, 2.45, 1.40), (2.95, 2.52, 1.55), "faction")
    dish(m, 1.35, 1.55, 0.99)
    # 门 + 门框 + 危险条纹 + 窗排 + 编号牌 + 管道 + 爬梯
    m.add_box((0.95, 2.74, 0.055), (1.75, 2.79, 0.40), "dark")
    door_frame(m, 0.95, 1.75, 2.74, 0.055, 0.42)
    hazard(m, 0.95, 2.79, 1.75, 2.84, 0.42, 0.50, 8)
    window_row(m, 0.4, 0.9, 2.79, 0.34, 2, 0.14)
    window_row(m, 1.85, 2.5, 2.79, 0.34, 2, 0.16)
    window_row_x(m, 2.79, 0.42, 2.28, 0.34, 3, 0.18)
    id_plate(m, 0.35, 2.79, 0.20)
    pipe(m, [(2.79, 0.55), (2.79, 1.35), (2.4, 1.75)], 0.5)
    ladder(m, 0.30, 1.85, 0.055, 0.60)
    rivets(m, base, 0.585)
    return m


def power_plant() -> Mesh:
    m = Mesh()
    base = rect(0.2, 0.2, 1.8, 1.8)
    plinth(m, base)
    beveled(m, base, 0.055, 0.42, "wall")
    trim_band(m, base, 0.375)
    slab = roof_slab(m, base, 0.42, "roof", 0.045)
    railing(m, slab[3][0], slab[3][1], slab[2][0], slab[2][1], 0.465)
    vent(m, 0.45, 1.15, 0.465)
    vent(m, 1.05, 1.15, 0.465)
    # 双烟囱
    for cy in (0.60, 1.28):
        m.add_prism(ngon(0.62, cy, 0.20, 8), 0.42, 0.50, "dark")
        m.add_prism(ngon(0.62, cy, 0.145, 8), 0.50, 1.12, "metal")
        m.add_prism(ngon(0.62, cy, 0.155, 8), 1.09, 1.16, "hazard")
        m.add_prism(ngon(0.62, cy, 0.10, 8), 1.16, 1.19, "black")
    # 变压器
    m.add_box((1.22, 1.18, 0.42), (1.70, 1.68, 0.64), "dark")
    for i in range(4):
        m.add_box((1.25 + i * 0.11, 1.18, 0.64), (1.31 + i * 0.11, 1.68, 0.70), "metal")
    for i in range(3):
        m.add_box((1.27 + i * 0.14, 1.22, 0.70), (1.31 + i * 0.14, 1.26, 0.85), "bright")
    window_row(m, 0.3, 1.0, 1.79, 0.28, 2, 0.20)
    window_row_x(m, 1.84, 0.30, 0.95, 0.28, 2, 0.20)
    pipe(m, [(0.2, 1.72), (1.15, 1.72)], 0.30)
    hazard(m, 1.30, 1.79, 1.74, 1.84, 0.10, 0.18, 4)
    id_plate(m, 0.28, 1.79, 0.14)
    rivets(m, base, 0.405)
    return m


def refinery() -> Mesh:
    m = Mesh()
    base = rect(0.2, 0.2, 2.8, 1.8)
    plinth(m, base)
    beveled(m, base, 0.055, 0.48, "wall")
    trim_band(m, base, 0.435)
    corner_columns(m, base, 0.06, 0.44)
    slab = roof_slab(m, base, 0.48, "roof", 0.05)
    railing(m, slab[3][0], slab[3][1], slab[2][0], slab[2][1], 0.525)
    for cx in (0.85, 1.72):
        m.add_prism(ngon(cx, 1.0, 0.32, 10), 0.48, 0.54, "dark")
        m.add_prism(ngon(cx, 1.0, 0.27, 10), 0.54, 1.12, "metal")
        for z in (0.70, 0.88, 1.06):
            m.add_prism(ngon(cx, 1.0, 0.285, 10), z, z + 0.03, "bright")
        m.add_prism(ngon(cx, 1.0, 0.24, 10), 1.12, 1.17, "faction")
        m.add_box((cx - 0.02, 0.99, 1.17), (cx + 0.02, 1.01, 1.24), "dark")
    pipe(m, [(1.12, 1.0), (1.45, 1.0)], 0.94)
    pipe(m, [(1.72, 1.27), (1.72, 1.60), (2.15, 1.60)], 0.84)
    m.add_box((2.10, 0.32, 0.48), (2.62, 0.82, 0.76), "metal")
    vent(m, 2.20, 0.42, 0.76, 0.18, 0.18)
    m.add_box((2.02, 1.32, 0.055), (2.62, 1.70, 0.32), "dark")
    m.add_box((1.98, 1.28, 0.32), (2.66, 1.74, 0.38), "metal")
    door_frame(m, 2.02, 2.62, 1.70, 0.055, 0.32)
    hazard(m, 2.02, 1.70, 2.62, 1.76, 0.32, 0.40, 6)
    window_row(m, 0.35, 1.5, 1.79, 0.26, 3, 0.20)
    window_row_x(m, 2.84, 0.30, 1.22, 0.26, 2, 0.22)
    id_plate(m, 0.26, 1.79, 0.12)
    ladder(m, 0.26, 0.5, 0.055, 0.48)
    rivets(m, base, 0.465)
    return m


def barracks() -> Mesh:
    m = Mesh()
    base = rect(0.2, 0.2, 1.8, 1.75)
    plinth(m, base)
    beveled(m, base, 0.055, 0.50, "wall")
    trim_band(m, base, 0.455)
    corner_columns(m, base, 0.06, 0.46)
    slab = roof_slab(m, base, 0.50, "roof", 0.045)
    vent(m, 0.42, 0.85, 0.54, 0.20, 0.20)
    vent(m, 0.95, 0.85, 0.54, 0.20, 0.20)
    dish(m, 1.45, 0.75, 0.54)
    window_row(m, 0.42, 1.30, 1.74, 0.28, 3, 0.16)
    window_row_x(m, 1.84, 0.35, 1.15, 0.28, 2, 0.18)
    m.add_box((0.70, 1.70, 0.055), (1.32, 1.75, 0.38), "metal")
    for i in range(5):
        m.add_box((0.72, 1.75, 0.07 + i * 0.058), (1.30, 1.78, 0.10 + i * 0.058), "dark")
    door_frame(m, 0.70, 1.32, 1.70, 0.055, 0.38)
    hazard(m, 0.66, 1.78, 1.36, 1.83, 0.42, 0.48, 6)
    id_plate(m, 0.26, 1.74, 0.30)
    m.add_box((1.58, 0.32, 0.50), (1.64, 0.38, 1.05), "dark")
    m.add_box((1.63, 0.33, 0.95), (1.98, 0.38, 1.07), "faction")
    for i in range(3):
        m.add_box((0.28 + i * 0.24, 1.50, 0.055), (0.46 + i * 0.24, 1.66, 0.15), "concrete")
    rivets(m, base, 0.485)
    return m


def war_factory() -> Mesh:
    m = Mesh()
    base = rect(0.25, 0.25, 2.75, 2.75)
    plinth(m, base)
    beveled(m, base, 0.055, 0.76, "wall", 0.08)
    trim_band(m, base, 0.715)
    corner_columns(m, base, 0.06, 0.72)
    slab = roof_slab(m, base, 0.76, "roof", 0.09)
    # 屋顶：天窗 + 通风 + 吊车轨 + 围栏
    for i in range(3):
        m.add_box((0.6 + i * 0.62, 1.15, 0.80), (1.05 + i * 0.62, 1.5, 0.87), "black")
        m.add_box((0.62 + i * 0.62, 1.17, 0.87), (1.03 + i * 0.62, 1.48, 0.885), "bright")
    vent(m, 1.85, 0.55, 0.80, 0.28, 0.28)
    vent(m, 2.2, 0.55, 0.80, 0.28, 0.28)
    m.add_box((0.45, 1.95, 0.80), (2.55, 2.03, 0.86), "metal")
    railing(m, 0.4, 2.45, 2.6, 2.45, 0.80)
    dish(m, 0.65, 0.55, 0.80)
    # 大门：门框 + 8 道横档 + 危险条纹 + 门楣灯
    m.add_box((0.62, 2.70, 0.055), (2.38, 2.77, 0.54), "metal")
    for i in range(8):
        z = 0.07 + i * 0.058
        m.add_box((0.66, 2.77, z), (2.34, 2.81, z + 0.036), "dark" if i % 2 else "metal")
    door_frame(m, 0.62, 2.38, 2.70, 0.055, 0.54)
    hazard(m, 0.62, 2.81, 2.38, 2.86, 0.58, 0.66, 10)
    m.add_box((1.35, 2.79, 0.68), (1.65, 2.83, 0.74), "hazard")
    # 侧门 / 管道 / 爬梯 / 排气管 / 窗
    m.add_box((2.70, 1.15, 0.055), (2.76, 1.55, 0.34), "dark")
    door_frame(m, 2.70, 2.76, 1.15, 0.055, 0.34)
    pipe(m, [(2.7, 0.5), (2.7, 1.0), (2.35, 1.0)], 0.48)
    ladder(m, 0.30, 1.55, 0.055, 0.76)
    m.add_prism(ngon(2.45, 2.45, 0.10, 8), 0.76, 1.02, "metal")
    m.add_prism(ngon(2.45, 2.45, 0.11, 8), 1.00, 1.04, "hazard")
    window_row(m, 0.45, 2.55, 2.71, 0.30, 5, 0.18)
    window_row_x(m, 2.79, 0.40, 1.02, 0.30, 2, 0.20)
    window_row_x(m, 2.79, 1.72, 2.48, 0.30, 2, 0.20)
    id_plate(m, 0.32, 2.71, 0.62)
    rivets(m, base, 0.74)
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

    for (gx, gy) in water:
        if (gx * 3 + gy * 5) % 4:
            continue
        x0, y0 = proj(gx + 0.15, gy + 0.3, 0)
        d.line([(x0, y0), (x0 + 18, y0 + 9)], fill=P.WATER[2], width=1)

    for (gx, gy) in sorted(rock):
        if (gx * 5 + gy * 11) % 3:
            continue
        poly = ngon(gx + 0.5, gy + 0.5, 0.30, 6)
        d.polygon([proj(x, y, 0.20) for (x, y) in poly], fill=P.ROCK[1], outline=Outline)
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
