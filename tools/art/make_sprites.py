"""Blender 原始渲染 → 游戏用精灵图集。

把 `out/blender_sample_v2/raw_game/` 的 768² 透明渲染，按游戏投影换算成
zoom=64 下 1 格 = 32px 的像素精灵，输出到 `assets/sprites/`。

换算依据（与 crates/client/src/art.rs 的 IsoCam 一致）：
    screen_x = HW * (x - y)              HW = 32
    screen_y = HH * (x + y) - Z_SCALE*z  HH = 16, Z_SCALE = 64

Blender 正交相机（方位 45°、仰角 27.3°）的投影：
    screen_x = 0.7071 * P * (x - y)
    screen_y = 0.3243 * P * (x + y) - 0.8890 * P * (z * zstretch)
    其中 P = 分辨率 / ortho_scale

于是 render→game 的比例 s = 32 / (0.7071 * P)，坦克在 Blender 里已按
zstretch=1.6 预拉伸，使纵向也落到 64px/单位。

渲染相机对准世界原点，所以屏幕中心 (res/2, res/2) 就是模型原点（脚底中心）；
裁切后记下原点在精灵里的位置，运行时用它做锚点。

另外**水平镜像**：Blender 相机在 (+X,+Y) 象限时 +X 落在屏幕左侧，而游戏
`IsoCam` 的 +x 落在屏幕右侧 —— 两者互为镜像。镜像后方向序号 d 与游戏
facing 一一对应，光照亮面也回到游戏约定的一侧。
"""

from __future__ import annotations

import os
import sys

from PIL import Image, ImageDraw

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
RAW = os.path.join(ROOT, "out", "blender_sample_v2", "raw_game")
OUT = os.path.join(ROOT, "assets", "sprites")

sys.path.insert(0, ROOT)
from tools.art import palette as P  # noqa: E402

FACTIONS = ["blue", "red", "green", "yellow", "cyan", "purple", "orange", "white"]
FCOL = [
    (0x3D82C4, 0x7DB9EC, 0x1F4D7A),
    (0xC14B3C, 0xEF8E78, 0x7A2620),
    (0x4EA463, 0x94D09A, 0x25603A),
    (0xC0A63E, 0xECD679, 0x77621F),
    (0x3FA9B0, 0x84D6DB, 0x1F5A60),
    (0x8A5BB5, 0xC49AE0, 0x4A2A66),
    (0xC07A34, 0xE8A863, 0x6E3F14),
    (0xB9C0C6, 0xE2E8EC, 0x767E86),
]
RES = 768
ORTHO_BUILDING = 7.0
ORTHO_TANK = 4.4
HW, HH = 32.0, 16.0
COS45 = 0.70710678


def rgb(h: int) -> tuple[int, int, int]:
    return ((h >> 16) & 255, (h >> 8) & 255, h & 255)


def build_palette() -> list[tuple[int, int, int]]:
    pal = [tuple(c) for c in P.master_palette()] + [(20, 23, 26)]
    for trio in FCOL:
        pal += [rgb(c) for c in trio]
    seen: set[tuple[int, int, int]] = set()
    out: list[tuple[int, int, int]] = []
    for c in pal:
        if c not in seen:
            seen.add(c)
            out.append(c)
    return out


PAL = build_palette()


def nearest(c: tuple[int, int, int]) -> tuple[int, int, int]:
    return min(PAL, key=lambda p: (c[0] - p[0]) ** 2 + (c[1] - p[1]) ** 2 + (c[2] - p[2]) ** 2)


def scale_for(ortho: float) -> float:
    """render 像素 → 游戏像素（zoom=64）比例。"""
    return HW / (COS45 * (RES / ortho))


def quantize(img: Image.Image) -> Image.Image:
    """吸附到主盘 + 1px 深色描边。"""
    px = img.load()
    w, h = img.size
    for y in range(h):
        for x in range(w):
            r, g, b, a = px[x, y]
            if a < 120:
                px[x, y] = (0, 0, 0, 0)
            else:
                pr, pg, pb = nearest((r, g, b))
                px[x, y] = (pr, pg, pb, 255)
    alpha = [[px[x, y][3] > 0 for x in range(w)] for y in range(h)]
    out = img.copy()
    op = out.load()
    for y in range(h):
        for x in range(w):
            if alpha[y][x]:
                continue
            for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1)):
                xx, yy = x + dx, y + dy
                if 0 <= xx < w and 0 <= yy < h and alpha[yy][xx]:
                    op[x, y] = (20, 23, 26, 255)
                    break
    return out


def union_bbox(paths: list[str]) -> tuple[int, int, int, int]:
    boxes = []
    for p in paths:
        b = Image.open(p).convert("RGBA").getbbox()
        if b:
            boxes.append(b)
    return (
        min(b[0] for b in boxes),
        min(b[1] for b in boxes),
        max(b[2] for b in boxes),
        max(b[3] for b in boxes),
    )


def render_cell(path: str, box: tuple[int, int, int, int], scale: float, mirror: bool) -> Image.Image:
    im = Image.open(path).convert("RGBA").crop(box)
    w = max(1, int(round(im.width * scale)))
    h = max(1, int(round(im.height * scale)))
    im = im.resize((w, h), Image.Resampling.LANCZOS)
    if mirror:
        im = im.transpose(Image.Transpose.FLIP_LEFT_RIGHT)
    return quantize(im)


def origin_in_cell(box: tuple[int, int, int, int], scale: float, cell: tuple[int, int], mirror: bool) -> tuple[int, int]:
    ox = (RES / 2.0 - box[0]) * scale
    oy = (RES / 2.0 - box[1]) * scale
    if mirror:
        ox = cell[0] - ox
    return (int(round(ox)), int(round(oy)))


def main() -> None:
    os.makedirs(OUT, exist_ok=True)

    # ---- 电厂：单朝向，8 阵营 ----
    bpaths = [os.path.join(RAW, f"f{i}", "building.png") for i in range(8)]
    bbox = union_bbox(bpaths)
    bs = scale_for(ORTHO_BUILDING)
    cell = (int(round((bbox[2] - bbox[0]) * bs)), int(round((bbox[3] - bbox[1]) * bs)))
    bo = origin_in_cell(bbox, bs, cell, True)
    bp_dir = os.path.join(OUT, "power_plant")
    os.makedirs(bp_dir, exist_ok=True)
    for i in range(8):
        render_cell(bpaths[i], bbox, bs, True).save(os.path.join(bp_dir, f"f{i}.png"))
    print(f"power_plant cell={cell} origin={bo}")

    # ---- 坦克：8 阵营 × 8 向 × (4 车体帧 + 1 炮塔)，打成一图集 ----
    tpaths = []
    for i in range(8):
        for d in range(8):
            for f in range(4):
                tpaths.append(os.path.join(RAW, f"f{i}", f"hull_d{d}_f{f}.png"))
            tpaths.append(os.path.join(RAW, f"f{i}", f"turret_d{d}.png"))
    tbox = union_bbox(tpaths)
    ts = scale_for(ORTHO_TANK)
    tcell = (int(round((tbox[2] - tbox[0]) * ts)), int(round((tbox[3] - tbox[1]) * ts)))
    to = origin_in_cell(tbox, ts, tcell, True)
    cols, rows = 8, 5  # 行 0..3 = 车体帧，行 4 = 炮塔
    tk_dir = os.path.join(OUT, "tank")
    os.makedirs(tk_dir, exist_ok=True)
    for i in range(8):
        atlas = Image.new("RGBA", (cols * tcell[0], rows * tcell[1]), (0, 0, 0, 0))
        for d in range(8):
            for f in range(4):
                c = render_cell(os.path.join(RAW, f"f{i}", f"hull_d{d}_f{f}.png"), tbox, ts, True)
                atlas.alpha_composite(c, (d * tcell[0], f * tcell[1]))
            c = render_cell(os.path.join(RAW, f"f{i}", f"turret_d{d}.png"), tbox, ts, True)
            atlas.alpha_composite(c, (d * tcell[0], 4 * tcell[1]))
        atlas.save(os.path.join(tk_dir, f"f{i}.png"))
    print(f"tank cell={tcell} origin={to} atlas={cols}x{rows}")

    # ---- 预览接触表 ----
    sheet = Image.new("RGBA", (8 * tcell[0], 5 * tcell[1] + 20), (16, 18, 20, 255))
    sheet.alpha_composite(Image.open(os.path.join(tk_dir, "f0.png")).convert("RGBA"), (0, 20))
    ImageDraw.Draw(sheet).text((6, 4), "tank atlas f0 (rows: frame 0-3, turret)", fill=(210, 215, 220, 255))
    sheet.resize((sheet.width * 2, sheet.height * 2), Image.Resampling.NEAREST).save(
        os.path.join(ROOT, "out", "blender_sample_v2", "atlas_tank_f0.png")
    )
    sheet2 = Image.new("RGBA", (8 * cell[0], cell[1] + 20), (16, 18, 20, 255))
    for i in range(8):
        sheet2.alpha_composite(Image.open(os.path.join(bp_dir, f"f{i}.png")).convert("RGBA"), (i * cell[0], 20))
    ImageDraw.Draw(sheet2).text((6, 4), "power plant 8 factions", fill=(210, 215, 220, 255))
    sheet2.resize((sheet2.width * 2, sheet2.height * 2), Image.Resampling.NEAREST).save(
        os.path.join(ROOT, "out", "blender_sample_v2", "atlas_building.png")
    )
    # ---- 生成客户端常量（尺寸/锚点与资产同步）----
    meta = os.path.join(ROOT, "crates", "client", "src", "sprites_meta.rs")
    with open(meta, "w", encoding="utf-8") as f:
        f.write("// 由 tools/art/make_sprites.py 生成，请勿手改。\n")
        f.write("// 单位：zoom=64 下的像素（游戏 1 格 = 64x32）。\n\n")
        f.write(f"pub const PLANT_SIZE: (f32, f32) = ({cell[0]}.0, {cell[1]}.0);\n")
        f.write(f"pub const PLANT_ORIGIN: (f32, f32) = ({bo[0]}.0, {bo[1]}.0);\n")
        f.write(f"pub const TANK_CELL: (f32, f32) = ({tcell[0]}.0, {tcell[1]}.0);\n")
        f.write(f"pub const TANK_ORIGIN: (f32, f32) = ({to[0]}.0, {to[1]}.0);\n")
    print("meta", meta)
    print("written", OUT)


if __name__ == "__main__":
    main()
