"""UI chrome 样张：把游戏画面与 RA 风格侧栏/雷达/选中面板/消息条合成一张图。

跑法：
    python3 -m tools.art.ui
产出：
    docs/art/concepts/ui-mockup.png   （1280×720）

设计要点（RA1/RA2 的结构，自研像素风格）：
- **右侧竖栏**：雷达 → 三个类别页签（建筑 / 防御·步兵 / 载具）→ 图标网格（造价 + 进度）→ 电力条 + 资金
- **图标 = 资产缩略渲染**（同一份几何缩到 48px，不是另画一套），保证"图标和场上建筑长得一样"
- **左下选中面板**：头像 + 名称 + 血条 + 编队号
- **底部消息条**：EVA 文本（这里用 ASCII 示意；实际走 VoiceMagic TTS + 中文字体）
- **光标**：上下文光标（移动/攻击/不可放置）三态对照，画在右下角说明框里
- 面板一律 1px 外描边 + 1px 内高光（RA 的面板是"凹陷/凸起"的金属感）
"""

from __future__ import annotations

import math

from PIL import Image, ImageDraw, ImageFont

from . import palette as P
from .iso import HH, HW
from .render_units import Z_SCALE, Mesh, _level, harvester_mesh, tank_mesh
from .scene import (
    _colors,
    barracks,
    conyard,
    power_plant,
    refinery,
    war_factory,
    draw_ground,
)

W, H = 1280, 720
SIDEBAR_W = 236
Outline = (14, 16, 18)

# --- 字体 -------------------------------------------------------------------

def _font(size: int, bold: bool = False):
    paths = [
        "/System/Library/Fonts/Supplemental/Andale Mono.ttf",
        "/System/Library/Fonts/Supplemental/Courier New.ttf",
        "/System/Library/Fonts/Menlo.ttc",
    ]
    for p in paths:
        try:
            return ImageFont.truetype(p, size)
        except Exception:
            continue
    return ImageFont.load_default()


F_SM = _font(11)
F_MD = _font(13)
F_LG = _font(18)
F_XL = _font(24)


# --- 几何：可变缩放的等轴投影（图标用）--------------------------------------

def make_proj(ox: float, oy: float, scale: float = 1.0):
    def proj(x: float, y: float, z: float) -> tuple[float, float]:
        return (ox + (x - y) * HW * scale, oy + (x + y) * HH * scale - z * Z_SCALE * scale)

    return proj


def draw_mesh(d, proj, mesh: Mesh, seat: int, at: tuple[float, float], tint: float = 1.0) -> None:
    from .render_units import _faces

    ax, ay = at
    faces = _faces(mesh, 0.0)
    faces.sort(key=lambda f: sum(v[0] + v[1] for v in f[0]) / len(f[0]))
    for verts, n, mat in faces:
        base = _colors(mat, seat)[_level(n)]
        col = tuple(max(0, min(255, int(c * tint))) for c in base)
        d.polygon([proj(ax + v[0], ay + v[1], v[2]) for v in verts], fill=col, outline=Outline)


def icon(mesh: Mesh, seat: int, size: int = 48, zoom: float = 1.0, dy: float = 0.0) -> Image.Image:
    """把一份几何缩成图标（与场上建筑同源）。"""
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    s = zoom * size / 190.0
    proj = make_proj(size / 2, size * 0.60 + dy, s)
    draw_mesh(d, proj, mesh, seat, (-1.0, -0.6))
    return img


# --- 面板绘制 ---------------------------------------------------------------

def panel(d, x, y, w, h, *, fill=None, edge_dark=None, edge_light=None, inset: bool = False) -> None:
    fill = fill or P.UI["panel"]
    d.rectangle([x, y, x + w, y + h], fill=fill)
    if inset:
        d.rectangle([x, y, x + w, y + h], outline=(10, 12, 14))
        d.line([(x + 1, y + 1), (x + w - 1, y + 1)], fill=(58, 66, 76))
        d.line([(x + 1, y + 1), (x + 1, y + h - 1)], fill=(58, 66, 76))
        d.line([(x + 1, y + h - 1), (x + w - 1, y + h - 1)], fill=(14, 16, 18))
        d.line([(x + w - 1, y + 1), (x + w - 1, y + h - 1)], fill=(14, 16, 18))
    else:
        d.rectangle([x, y, x + w, y + h], outline=(8, 10, 12))
        d.line([(x + 1, y + 1), (x + w - 1, y + 1)], fill=(70, 80, 92))
        d.line([(x + 1, y + 1), (x + 1, y + h - 1)], fill=(70, 80, 92))
        d.line([(x + 1, y + h - 1), (x + w - 1, y + h - 1)], fill=(16, 18, 22))
        d.line([(x + w - 1, y + 1), (x + w - 1, y + h - 1)], fill=(16, 18, 22))


def bar(d, x, y, w, h, frac: float, color, back=(22, 26, 30)) -> None:
    d.rectangle([x, y, x + w, y + h], fill=back, outline=(10, 12, 14))
    fw = max(0, min(w - 2, int((w - 2) * frac)))
    if fw:
        d.rectangle([x + 1, y + 1, x + 1 + fw, y + h - 1], fill=color)
        d.line([(x + 1, y + 1), (x + 1 + fw, y + 1)], fill=tuple(min(255, c + 40) for c in color))


def tab(d, x, y, w, h, label: str, active: bool) -> None:
    panel(d, x, y, w, h, fill=P.UI["edge_dark"] if active else P.UI["panel"], inset=not active)
    col = P.UI["text"] if active else P.UI["text_dim"]
    d.text((x + 8, y + 5), label, font=F_SM, fill=col)
    if active:
        d.line([(x + 2, y + h - 2), (x + w - 2, y + h - 2)], fill=P.UI["accent"])


def icon_cell(base, d, x, y, size, ic, cost: str, hotkey: str, prog: float | None, hover: bool) -> None:
    panel(d, x, y, size, size, fill=(30, 36, 42) if hover else (24, 29, 34), inset=True)
    if hover:
        d.rectangle([x, y, x + size, y + size], outline=P.UI["accent"])
    base.alpha_composite(ic, (x + (size - ic.width) // 2, y + 3))
    d.text((x + 3, y + size - 13), cost, font=F_SM, fill=P.UI["accent"])
    d.text((x + size - 11, y + 2), hotkey, font=F_SM, fill=P.UI["text_dim"])
    if prog is not None:
        bar(d, x + 3, y + size - 6, size - 6, 4, prog, (90, 200, 110))


# --- 主画面 -----------------------------------------------------------------


def main() -> None:
    img = Image.new("RGBA", (W, H), (16, 18, 20, 255))
    d = ImageDraw.Draw(img)

    # 背景：等轴战场（复用 scene 的地形/建筑/单位绘制）
    import random

    from . import scene as S

    S.OX, S.OY, S.W, S.H = 450, 120, W, H
    S.draw_ground(d, random.Random(11))

    items = []
    for (fn, bx, by, seat, fw, fh) in S.BUILDINGS:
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
            cx, cy = S.proj(bx + fw / 2, by + fh / 2, 0)
            rx = (fw + fh) * 0.5 * HW * 0.70
            ry = (fw + fh) * 0.5 * HH * 0.70
            d.ellipse([cx - rx, cy - ry, cx + rx, cy + ry], fill=(8, 10, 12, 42))
            S.draw_mesh(d, fn(), seat, (bx, by))
        else:
            mesh, ux, uy, seat, deg = payload
            cx, cy = S.proj(ux + 0.5, uy + 0.5, 0)
            d.ellipse([cx - 24, cy - 7, cx + 24, cy + 7], fill=(8, 10, 12, 90))
            S.draw_mesh(d, mesh, seat, (ux, uy))

    # --- 右侧竖栏 ---
    sx = W - SIDEBAR_W
    panel(d, sx, 0, SIDEBAR_W, H, fill=(20, 24, 28), inset=False)

    # 雷达
    radar = 176
    rx0, ry0 = sx + (SIDEBAR_W - radar) // 2, 12
    panel(d, rx0 - 4, ry0 - 4, radar + 8, radar + 8, fill=(12, 14, 16), inset=True)
    d.rectangle([rx0, ry0, rx0 + radar, ry0 + radar], fill=(18, 26, 20))
    # 雷达内容：地形底 + 实体点 + 视口框
    mm = radar / 24.0
    for (gx, gy) in [(x, y) for x in range(0, 20) for y in range(0, 20) if (x * 7 + y * 3) % 11 == 0]:
        d.rectangle([rx0 + gx * mm, ry0 + gy * mm, rx0 + gx * mm + mm, ry0 + gy * mm + mm], fill=(70, 60, 24))
    for (px, py, col) in [
        (8, 8, P.FACTION_RAMPS[0][2]),
        (7, 7, P.FACTION_RAMPS[0][2]),
        (10, 9, P.FACTION_RAMPS[1][2]),
        (6, 10, P.FACTION_RAMPS[1][2]),
    ]:
        d.rectangle([rx0 + px * mm - 2, ry0 + py * mm - 2, rx0 + px * mm + 2, ry0 + py * mm + 2], fill=col)
    d.rectangle([rx0 + 4 * mm, ry0 + 4 * mm, rx0 + 13 * mm, ry0 + 12 * mm], outline=(230, 235, 240))

    # 页签
    ty = ry0 + radar + 14
    tw = (SIDEBAR_W - 16) // 3
    for i, label in enumerate(("BUILD", "DEF", "UNIT")):
        tab(d, sx + 8 + i * tw, ty, tw - 2, 26, label, active=(i == 0))

    # 图标网格（3 列 × 4 行）
    gx0, gy0 = sx + 10, ty + 36
    cell, gap = 68, 4
    icons = [
        (conyard(), 0, "5000", "Q", None),
        (power_plant(), 0, "800", "W", None),
        (refinery(), 0, "2000", "E", 0.62),
        (barracks(), 0, "500", "R", None),
        (war_factory(), 0, "2000", "T", None),
        (conyard(), 0, "5000", "A", None),
        (power_plant(), 0, "800", "S", None),
        (refinery(), 0, "2000", "D", None),
        (barracks(), 0, "500", "F", None),
        (war_factory(), 0, "2000", "G", None),
        (tank_mesh(), 0, "700", "Z", 0.35),
        (harvester_mesh(), 0, "1400", "X", None),
    ]
    for i, (mesh, seat, cost, key, prog) in enumerate(icons):
        col, row = i % 3, i // 3
        x = gx0 + col * (cell + gap)
        y = gy0 + row * (cell + gap)
        icon_cell(img, d, x, y, cell, icon(mesh, seat, cell - 6), cost, key, prog, hover=(i == 2))

    # 电力 + 资金
    py = gy0 + 4 * (cell + gap) + 6
    d.text((sx + 12, py), "POWER", font=F_SM, fill=P.UI["text_dim"])
    bar(d, sx + 12, py + 16, SIDEBAR_W - 24, 12, 0.58, (120, 200, 120))
    d.text((sx + 12, py + 34), "58 / 100", font=F_SM, fill=P.UI["text_dim"])
    d.text((sx + 12, py + 58), "CREDITS", font=F_SM, fill=P.UI["text_dim"])
    d.text((sx + 12, py + 74), "12,450", font=F_XL, fill=P.UI["accent"])

    # --- 左下选中面板 ---
    px, py2 = 12, H - 150
    panel(d, px, py2, 300, 92, fill=(20, 24, 28))
    portrait = icon(tank_mesh(), 0, 64, zoom=1.15, dy=6)
    panel(d, px + 8, py2 + 8, 72, 72, fill=(12, 14, 16), inset=True)
    img.alpha_composite(portrait, (px + 12, py2 + 12))
    d.text((px + 90, py2 + 10), "VEHICLE  -  TANK", font=F_MD, fill=P.UI["text"])
    bar(d, px + 90, py2 + 32, 196, 10, 0.82, (90, 200, 110))
    d.text((px + 90, py2 + 46), "HP 820 / 1000", font=F_SM, fill=P.UI["text_dim"])
    d.text((px + 90, py2 + 62), "GROUP 1   ATK 30   RNG 4", font=F_SM, fill=P.UI["text_dim"])
    d.text((px + 90, py2 + 76), "READY", font=F_SM, fill=P.UI["ok"])

    # --- 底部消息条 ---
    my = H - 46
    panel(d, 12, my, W - SIDEBAR_W - 24, 34, fill=(14, 17, 20), inset=True)
    d.text((22, my + 9), "EVA:  BUILDING COMPLETE  -  WAR FACTORY READY", font=F_MD, fill=(160, 210, 170))
    d.text((W - SIDEBAR_W - 180, my + 9), "H  HELP", font=F_SM, fill=P.UI["text_dim"])

    # --- 光标三态说明 ---
    cx0, cy0 = 330, H - 150
    panel(d, cx0, cy0, 300, 92, fill=(20, 24, 28))
    d.text((cx0 + 10, cy0 + 8), "CURSORS", font=F_SM, fill=P.UI["text_dim"])
    for i, (label, col) in enumerate(
        (("MOVE", (230, 235, 240)), ("ATTACK", (230, 90, 90)), ("NO-DEPLOY", (160, 160, 160)))
    ):
        x = cx0 + 14 + i * 96
        y = cy0 + 40
        d.polygon([(x, y), (x, y + 26), (x + 7, y + 19), (x + 16, y + 30), (x + 20, y + 26), (x + 11, y + 16), (x + 18, y + 13)],
                  fill=col, outline=(10, 12, 14))
        d.text((x + 24, y + 6), label, font=F_SM, fill=P.UI["text"])

    out = "docs/art/concepts/ui-mockup.png"
    img.convert("RGB").save(out)
    print(f"wrote {out}  {W}x{H}")


if __name__ == "__main__":
    main()
