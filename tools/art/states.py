"""建筑三态样张：idle / 在建 / 受损 / 摧毁（以战车工厂为例）。

跑法：
    python3 -m tools.art.states
产出：
    docs/art/concepts/building-states.png

手法（仍全几何 + 同套光照/描边）：
- **在建**：只画 `z <= clip` 的面（高度遮罩）+ 脚手架（立柱/横杆/斜撑）+ 顶部未封口的暗边。
- **受损**：整体压暗一档 + 墙面破口（深色缺口）+ 三道烟（半透明灰团）。
- **摧毁**：残骸（低矮碎块 + 焦黑梁）+ 地面焦痕 + 稀疏余烬点。
"""

from __future__ import annotations

import math

from PIL import Image, ImageDraw

from . import palette as P
from .iso import HH, HW
from .render_units import Z_SCALE, Mesh, _level
from .scene import _colors, ngon, rect, war_factory

CELL_W, CELL_H = 340, 320
Outline = (20, 23, 26)


def make_proj(ox: float, oy: float):
    def proj(x: float, y: float, z: float) -> tuple[float, float]:
        return (ox + (x - y) * HW, oy + (x + y) * HH - z * Z_SCALE)

    return proj


def _faces_of(mesh: Mesh):
    from .render_units import _faces

    return _faces(mesh, 0.0)


def draw_mesh(
    d: ImageDraw.ImageDraw,
    proj,
    mesh: Mesh,
    seat: int,
    at: tuple[float, float],
    *,
    z_max: float | None = None,
    tint: float = 1.0,
) -> None:
    ax, ay = at
    faces = _faces_of(mesh)
    faces.sort(key=lambda f: sum(v[0] + v[1] for v in f[0]) / len(f[0]))
    for verts, n, mat in faces:
        if z_max is not None and any(v[2] > z_max + 1e-6 for v in verts):
            continue
        base = _colors(mat, seat)[_level(n)]
        col = tuple(max(0, min(255, int(c * tint))) for c in base)
        d.polygon([proj(ax + v[0], ay + v[1], v[2]) for v in verts], fill=col, outline=Outline)


def ground(d: ImageDraw.ImageDraw, proj) -> None:
    """脚下草地 + 落影（每格 1×1 菱形）。"""
    for gy in range(-2, 5):
        for gx in range(-2, 5):
            c = P.GRASS[2 + ((gx + gy) % 2 + 2 * (gx % 2)) % 3]
            d.polygon(
                [proj(gx, gy, 0), proj(gx + 1, gy, 0), proj(gx + 1, gy + 1, 0), proj(gx, gy + 1, 0)],
                fill=c,
            )
    cx, cy = proj(1.5, 1.5, 0)
    d.ellipse([cx - 88, cy - 24, cx + 88, cy + 24], fill=(8, 10, 12, 42))


def scaffold(d: ImageDraw.ImageDraw, proj, at: tuple[float, float], clip: float) -> None:
    """脚手架：四角立柱 + 两层横杆 + 斜撑（贴在建体块外侧）。"""
    ax, ay = at

    def line3(p0, p1, color, w=2):
        d.line(
            [proj(ax + p0[0], ay + p0[1], p0[2]), proj(ax + p1[0], ay + p1[1], p1[2])],
            fill=color,
            width=w,
        )

    rail = P.UI["accent"]
    posts = [(0.2, 2.8), (2.8, 0.2), (2.8, 2.8), (0.2, 0.2)]
    for (x, y) in posts:
        line3((x, y, 0.02), (x, y, clip + 0.12), rail)
    levels = [0.18, clip * 0.62] if clip > 0.3 else [0.18]
    for z in levels:
        for (x0, y0), (x1, y1) in ((( 0.2, 2.8), (2.8, 2.8)), ((2.8, 0.2), (2.8, 2.8))):
            line3((x0, y0, z), (x1, y1, z), rail)
    # 斜撑
    line3((2.8, 2.8, 0.02), (2.8, 2.8, clip), P.METAL[3], 1)
    line3((0.2, 2.8, 0.02), (0.2, 2.8, clip), P.METAL[3], 1)


def smoke(d: ImageDraw.ImageDraw, proj, at: tuple[float, float], z: float) -> None:
    ax, ay = at
    cx, cy = proj(ax + 1.5, ay + 1.5, z)
    for i, (dx, dy, r, a) in enumerate(
        ((-4, -12, 16, 95), (7, -30, 21, 72), (-8, -50, 25, 52), (10, -70, 28, 34))
    ):
        d.ellipse([cx + dx - r, cy + dy - r, cx + dx + r, cy + dy + r], fill=(70, 70, 70, a))


def breach(d: ImageDraw.ImageDraw, proj, at: tuple[float, float]) -> None:
    """墙面破口：暗洞 + 周边焦黑。"""
    ax, ay = at
    pts = [
        proj(ax + 1.5, ay + 2.81, 0.1),
        proj(ax + 2.3, ay + 2.81, 0.1),
        proj(ax + 2.3, ay + 2.81, 0.44),
        proj(ax + 1.5, ay + 2.81, 0.44),
    ]
    d.polygon(pts, fill=(14, 14, 16))
    d.line([pts[0], pts[1]], fill=P.RUST[0], width=2)
    d.line([pts[3], pts[2]], fill=P.RUST[0], width=2)


def rubble(d: ImageDraw.ImageDraw, proj, at: tuple[float, float]) -> None:
    """残骸：地面焦痕 + 低矮碎块 + 焦黑梁 + 余烬。"""
    ax, ay = at
    # 焦痕
    cx, cy = proj(ax + 1.5, ay + 1.5, 0)
    d.ellipse([cx - 78, cy - 22, cx + 78, cy + 22], fill=(16, 15, 13, 130))
    # 残墙（两段，仍立着 → 一眼看出"这里原本有建筑"）
    for (x0, y0, x1, y1, z) in ((0.45, 1.4, 1.25, 1.6, 0.42), (2.0, 1.25, 2.55, 1.5, 0.30)):
        d.polygon(
            [proj(ax + x0, ay + y0, 0), proj(ax + x1, ay + y1, 0),
             proj(ax + x1, ay + y1, z), proj(ax + x0, ay + y0, z)],
            fill=P.WALL[1], outline=Outline,
        )
        d.polygon(
            [proj(ax + x0, ay + y0, z), proj(ax + x1, ay + y1, z),
             proj(ax + x1, ay + y1, z + 0.06), proj(ax + x0, ay + y0, z + 0.06)],
            fill=P.ROOF[2], outline=Outline,
        )
    # 碎块（固定 seed 的确定性摆放）
    blocks = [
        (0.7, 1.1, 0.34, 0.30, 0.18),
        (1.5, 0.9, 0.42, 0.26, 0.14),
        (2.0, 1.5, 0.30, 0.34, 0.20),
        (1.1, 1.9, 0.26, 0.22, 0.12),
        (2.2, 1.0, 0.22, 0.20, 0.10),
    ]
    for (x, y, w, h, z) in blocks:
        d.polygon(
            [
                proj(ax + x, ay + y, z),
                proj(ax + x + w, ay + y, z),
                proj(ax + x + w, ay + y + h, z),
                proj(ax + x, ay + y + h, z),
            ],
            fill=P.ROOF[0],
            outline=Outline,
        )
        for (p0, p1) in (
            ((x, y), (x + w, y)),
            ((x + w, y), (x + w, y + h)),
        ):
            d.polygon(
                [
                    proj(ax + p0[0], ay + p0[1], 0),
                    proj(ax + p1[0], ay + p1[1], 0),
                    proj(ax + p1[0], ay + p1[1], z),
                    proj(ax + p0[0], ay + p0[1], z),
                ],
                fill=P.ROOF[1],
                outline=Outline,
            )
    # 焦黑梁（斜插）
    for (x0, y0, x1, y1) in ((0.8, 0.9, 2.3, 1.4), (2.3, 1.9, 1.0, 2.2)):
        d.line(
            [proj(ax + x0, ay + y0, 0.04), proj(ax + x1, ay + y1, 0.30)],
            fill=(26, 24, 20),
            width=4,
        )
    # 余烬
    for (x, y) in ((1.2, 1.4), (1.9, 1.2), (1.6, 1.8), (2.4, 1.6)):
        px, py = proj(ax + x, ay + y, 0.04)
        d.rectangle([px - 1, py - 1, px + 1, py + 1], fill=(230, 140, 40))


PANELS = ["idle", "under construction", "damaged", "destroyed"]


def main() -> None:
    img = Image.new("RGBA", (CELL_W * 4, CELL_H + 30), (24, 28, 26, 255))
    d = ImageDraw.Draw(img)

    for i, label in enumerate(PANELS):
        ox = i * CELL_W + CELL_W / 2
        oy = 150
        proj = make_proj(ox, oy)
        ground(d, proj)
        at = (-1.5, -0.6)

        if label == "idle":
            draw_mesh(d, proj, war_factory(), 0, at)
        elif label == "under construction":
            clip = 0.44
            draw_mesh(d, proj, war_factory(), 0, at, z_max=clip)
            # 空壳：内缩一圈的深色（读作"里面是空的"，而不是盖了顶）
            inner = [
                proj(at[0] + 0.34, at[1] + 0.34, clip),
                proj(at[0] + 2.66, at[1] + 0.34, clip),
                proj(at[0] + 2.66, at[1] + 2.66, clip),
                proj(at[0] + 0.34, at[1] + 2.66, clip),
            ]
            d.polygon(inner, fill=(16, 16, 18), outline=Outline)
            # 内壁亮边（让"空壳"有厚度）
            d.line([inner[0], inner[1]], fill=P.WALL[2], width=1)
            d.line([inner[1], inner[2]], fill=P.WALL[1], width=1)
            # 小吊臂（在建标志）
            px0, py0 = proj(at[0] + 0.5, at[1] + 0.5, clip)
            px1, py1 = proj(at[0] + 1.7, at[1] + 0.5, clip + 0.5)
            d.line([(px0, py0), (px0, py0 - 44)], fill=P.UI["accent"], width=2)
            d.line([(px0, py0 - 44), (px0 + 52, py0 - 30)], fill=P.UI["accent"], width=2)
            d.line([(px0 + 52, py0 - 30), (px0 + 52, py0 - 14)], fill=P.METAL[3], width=1)
            scaffold(d, proj, at, clip)
        elif label == "damaged":
            draw_mesh(d, proj, war_factory(), 0, at, tint=0.74)
            breach(d, proj, at)
            smoke(d, proj, at, 0.9)
        else:
            rubble(d, proj, at)

        d.text((i * CELL_W + 14, CELL_H - 6), label, fill=(200, 210, 220, 255))

    out = "docs/art/concepts/building-states.png"
    img.save(out)
    print(f"wrote {out}  {img.size[0]}x{img.size[1]}")


if __name__ == "__main__":
    main()
