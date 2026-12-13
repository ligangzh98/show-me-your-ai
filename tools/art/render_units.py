"""单位软光栅：凸多边形棱柱 → 等轴正交相机 → 8 方向像素精灵。

跑法：
    python3 -m tools.art.render_units
产出：
    docs/art/concepts/units-tank.png   （坦克 8 方向 / 4 行进帧 / 矿车 8 方向）

为什么不用图像模型：8 方向 × 帧 × 多单位需要「同一台车」。软光栅用同一份几何
+ 同一相机 + 同一调色板，天然一致；换炮塔/配色只需改参数重跑。

几何：`Mesh` 存**凸多边形棱柱**（平面轮廓 + z0..z1），比纯盒体多出倒角/斜面，
      轮廓更像车而不是箱子。
投影：与地图同一套 2:1 等轴（`iso()`），单位与建筑天然对齐。
着色：每面法线点乘固定光向（左上），取三阶色；每面 1px 描边（90 年代勾线）。
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field

from PIL import Image, ImageDraw

from . import palette as P
from .iso import HH, HW

Outline = (20, 23, 26)
Z_SCALE = 64.0  # 1 格高度 → 像素（单位略夸张，便于辨识）
LIGHT: tuple[float, float, float] = (0.52, 0.30, 0.80)

Poly2 = list[tuple[float, float]]


@dataclass
class Mesh:
    prims: list[tuple[Poly2, float, float, str]] = field(default_factory=list)
    # 任意面（倒角/斜顶等不规则几何）：(顶点3D, 法线, 材质)
    raw: list[tuple[list[tuple[float, float, float]], tuple[float, float, float], str]] = field(
        default_factory=list
    )

    def add_face(self, verts, normal, mat: str) -> None:
        self.raw.append((verts, normal, mat))

    def add_box(self, mn, mx, mat: str) -> None:
        (x0, y0, z0), (x1, y1, z1) = mn, mx
        self.add_prism([(x0, y0), (x1, y0), (x1, y1), (x0, y1)], z0, z1, mat)

    def add_prism(self, poly: Poly2, z0: float, z1: float, mat: str) -> None:
        self.prims.append((poly, z0, z1, mat))


def _rot(x: float, y: float, deg: float) -> tuple[float, float]:
    r = math.radians(deg)
    c, s = math.cos(r), math.sin(r)
    return (x * c - y * s, x * s + y * c)


def _centroid(poly: Poly2) -> tuple[float, float]:
    n = len(poly)
    return (sum(p[0] for p in poly) / n, sum(p[1] for p in poly) / n)


def _faces(mesh: Mesh, deg: float):
    """把每个棱柱展开成面：(顶点3D列表, 法线, 材质)。已绕质心旋转 deg。"""
    out = []
    # 任意面（仅建筑用；deg=0 时不旋转）
    for verts, n, mat in mesh.raw:
        out.append((list(verts), n, mat))
    for poly, z0, z1, mat in mesh.prims:
        cx, cy = _centroid(poly)
        rp = []
        for (x, y) in poly:
            rx, ry = _rot(x - cx, y - cy, deg)
            rp.append((rx + cx, ry + cy))

        # 顶/底盖
        out.append(([(x, y, z1) for (x, y) in rp], (0.0, 0.0, 1.0), mat))
        out.append(([(x, y, z0) for (x, y) in rp], (0.0, 0.0, -1.0), mat))

        # 侧面（假定 rp 为 CCW：外法线 = (dy, -dx)）
        n = len(rp)
        for i in range(n):
            x0, y0 = rp[i]
            x1, y1 = rp[(i + 1) % n]
            dx, dy = x1 - x0, y1 - y0
            ln = math.hypot(dx, dy)
            if ln < 1e-6:
                continue
            nx, ny = dy / ln, -dx / ln
            # 法线随物体一起转
            rnx, rny = _rot(nx, ny, deg)
            out.append(
                (
                    [(x0, y0, z0), (x1, y1, z0), (x1, y1, z1), (x0, y0, z1)],
                    (rnx, rny, 0.0),
                    mat,
                )
            )
    return out


def _level(normal) -> int:
    lam = normal[0] * LIGHT[0] + normal[1] * LIGHT[1] + normal[2] * LIGHT[2]
    return 2 if lam > 0.62 else (1 if lam > 0.34 else 0)


def _colors(mat: str, seat: int):
    if mat == "faction":
        r = P.FACTION_RAMPS.get(seat % 4, P.FACTION_RAMPS[0])
        return [r[0], r[1], r[2]]
    if mat == "metal":
        return [P.METAL[0], P.METAL[1], P.METAL[3]]
    if mat == "bright":
        return list(P.BRIGHT)
    if mat == "dark":
        return [P.DARK[0], P.DARK[0], P.DARK[1]]
    if mat == "black":
        return [P.BLACK[0], P.BLACK[0], P.BLACK[1]]
    if mat == "glass":
        return list(P.GLASS)
    if mat == "ore":
        return [P.ORE[0], P.ORE[1], P.ORE[2]]
    return [P.CONCRETE[0], P.CONCRETE[2], P.CONCRETE[3]]


def render(
    mesh: Mesh,
    deg: float,
    seat: int,
    size: int = 80,
    zoom: float = 1.0,
    bob: int = 0,
) -> Image.Image:
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    ox, oy = size / 2, size * 0.66 + bob

    def proj(x: float, y: float, z: float) -> tuple[float, float]:
        return (
            ox + (x - y) * HW * zoom,
            oy + (x + y) * HH * zoom - z * Z_SCALE * zoom,
        )

    # 落影：脚下压扁椭圆（先画）
    cx, cy = proj(0.5, 0.5, 0.0)
    d.ellipse(
        [cx - 26 * zoom, cy - 7 * zoom, cx + 26 * zoom, cy + 7 * zoom],
        fill=(8, 10, 12, 90),
    )

    faces = _faces(mesh, deg)
    faces.sort(key=lambda f: sum(v[0] + v[1] for v in f[0]) / len(f[0]))

    for verts, n, mat in faces:
        col = _colors(mat, seat)[_level(n)]
        pts = [proj(*v) for v in verts]
        d.polygon(pts, fill=col, outline=Outline)
    return img


# --- 模型 -------------------------------------------------------------------

TANK_HULL: Poly2 = [
    (0.05, -0.26), (0.76, -0.26), (0.93, -0.15),
    (0.93, 0.15), (0.76, 0.26), (0.05, 0.26),
    (0.02, 0.15), (0.02, -0.15),
]
TURRET: Poly2 = [
    (0.31, -0.15), (0.56, -0.17), (0.63, -0.08),
    (0.63, 0.08), (0.56, 0.17), (0.31, 0.15),
]


def tank_mesh(frame: int = 0) -> Mesh:
    m = Mesh()
    # 履带（左右），带亮条与错位履刺
    for sy in (-0.32, 0.20):
        m.add_box((0.02, sy, 0.0), (0.95, sy + 0.12, 0.15), "dark")
        m.add_box((0.03, sy, 0.13), (0.94, sy + 0.12, 0.17), "bright")
        for i in range(6):
            bx = 0.05 + i * 0.15 + 0.02 * (frame % 4)
            if (i + frame) % 2 == 0:
                m.add_box((bx, sy - 0.005, 0.02), (bx + 0.07, sy + 0.125, 0.14), "metal")
    # 车体（倒角八边形 = 车头有斜面）
    m.add_prism(TANK_HULL, 0.14, 0.30, "faction")
    m.add_prism([(0.78, -0.10), (0.92, 0.0), (0.78, 0.10)], 0.14, 0.26, "faction")  # 车头楔形
    # 炮塔（六边形，前窄后宽）
    m.add_prism(TURRET, 0.30, 0.47, "faction")
    m.add_box((0.40, -0.06, 0.47), (0.50, 0.06, 0.52), "dark")           # 舱盖
    m.add_box((0.60, -0.04, 0.35), (0.72, 0.04, 0.42), "metal")          # 防盾
    m.add_box((0.70, -0.028, 0.37), (1.32, 0.028, 0.41), "bright")       # 炮管
    m.add_box((1.26, -0.05, 0.355), (1.34, 0.05, 0.425), "metal")        # 炮口制退器
    m.add_box((0.33, 0.11, 0.47), (0.36, 0.14, 0.86), "dark")            # 天线
    m.add_box((0.865, -0.17, 0.17), (0.925, -0.07, 0.23), "bright")       # 左车灯
    m.add_box((0.865, 0.07, 0.17), (0.925, 0.17, 0.23), "bright")         # 右车灯
    m.add_box((0.04, -0.12, 0.30), (0.16, 0.12, 0.37), "metal")           # 尾舱杂物箱
    m.add_box((0.37, -0.05, 0.47), (0.45, 0.05, 0.50), "metal")           # 炮塔顶舱盖
    return m


def harvester_mesh(frame: int = 0) -> Mesh:
    m = Mesh()
    for sy in (-0.32, 0.20):
        m.add_box((0.02, sy, 0.0), (0.95, sy + 0.12, 0.15), "dark")
        m.add_box((0.03, sy, 0.13), (0.94, sy + 0.12, 0.17), "bright")
        for i in range(6):
            bx = 0.05 + i * 0.15 + 0.02 * (frame % 4)
            if (i + frame) % 2 == 0:
                m.add_box((bx, sy - 0.005, 0.02), (bx + 0.07, sy + 0.125, 0.14), "metal")
    m.add_prism([(0.05, -0.25), (0.34, -0.25), (0.34, 0.25), (0.05, 0.25)], 0.14, 0.44, "faction")
    m.add_box((0.10, -0.16, 0.44), (0.28, 0.02, 0.50), "dark")  # 驾驶室顶窗
    m.add_prism([(0.34, -0.26), (0.95, -0.26), (0.95, 0.26), (0.34, 0.26)], 0.14, 0.46, "metal")
    m.add_prism([(0.38, -0.22), (0.92, -0.22), (0.92, 0.22), (0.38, 0.22)], 0.46, 0.64, "ore")
    return m


DIRS = ["e", "se", "s", "sw", "w", "nw", "n", "ne"]


def contact_sheet() -> Image.Image:
    cell = 92
    sheet = Image.new("RGBA", (cell * 8, cell * 3), (24, 28, 26, 255))
    d = ImageDraw.Draw(sheet)

    for i, name in enumerate(DIRS):
        spr = render(tank_mesh(), i * 45.0, seat=0, size=80)
        sheet.alpha_composite(spr, (i * cell + 6, 0))
        d.text((i * cell + 38, cell - 14), name, fill=(200, 210, 220, 255))

    for i in range(4):
        spr = render(tank_mesh(i), 0.0, seat=0, size=80, bob=i % 2)
        sheet.alpha_composite(spr, (i * cell + 6, cell))
        d.text((i * cell + 38, cell * 2 - 14), f"f{i}", fill=(200, 210, 220, 255))

    for i, name in enumerate(DIRS):
        spr = render(harvester_mesh(), i * 45.0, seat=1, size=80)
        sheet.alpha_composite(spr, (i * cell + 6, cell * 2))
        d.text((i * cell + 38, cell * 3 - 14), name, fill=(220, 200, 200, 255))

    return sheet


def main() -> None:
    sheet = contact_sheet()
    out = "docs/art/concepts/units-tank.png"
    sheet.save(out)
    print(f"wrote {out}  {sheet.size[0]}x{sheet.size[1]}")


if __name__ == "__main__":
    main()
