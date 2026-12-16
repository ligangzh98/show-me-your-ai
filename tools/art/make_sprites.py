"""Blender 原始渲染 → 游戏用精灵图集（全部 9 个条目的统一烘焙管线）。

上游：
    tools/art/blender_models.py   →  `out/blender_models/raw/<item>/f<seat>/*.png`
    out/blender_sample_v2/raw_game（电厂 / 坦克的既有烘焙，沿用不重渲）

换算依据（与 crates/client/src/art.rs 的 IsoCam 一致）：
    screen_x = HW * (x - y)              HW = 32
    screen_y = HH * (x + y) - Z_SCALE*z  HH = 16, Z_SCALE = 64

Blender 正交相机（方位 45°、仰角 20.7°）的投影在 render 像素上是
`0.7071 * P * (y - x)`（P = 分辨率 / ortho_scale），所以
    render→game 比例 s = 32 / (0.7071 * P)
即 **游戏 1 格 = 32px 水平**；纵轴由建模时的 zstretch 预拉伸对齐 Z_SCALE
（建筑 1.5、车辆 1.3）。

相机对准世界原点，所以屏幕中心 (res/2, res/2) 就是模型原点（脚底中心）；
裁切后记下原点在精灵里的位置，运行时用它做锚点。

**水平镜像**：Blender 相机在 (+X,+Y) 象限时 +X 落在屏幕左侧，而游戏
`IsoCam` 的 +x 落在屏幕右侧 —— 两者互为镜像。镜像后方向序号 d 与游戏
facing 一一对应（0=e, 1=se, … 与 `input::Facings` 同序）。

跑法：
    python3 -m tools.art.make_sprites            # 全量烘焙 + 生成 sprites_meta.rs
    python3 -m tools.art.make_sprites --preview  # 只出接触表，不写资产
"""

from __future__ import annotations

import json
import os
import sys

from PIL import Image, ImageDraw

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DEFAULT_RAW = os.path.join(ROOT, "out", "blender_models", "raw")
LEGACY_RAW = os.path.join(ROOT, "out", "blender_sample_v2", "raw_game")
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
HW = 32.0
COS45 = 0.70710678

# 既有烘焙（不在 blender_models.py 里重建）：资产与规格**锁死**，本脚本不再重烤，
# 只把它们并进 sprites_meta.rs 的规格表里（改动它们要单独走一次重渲 + 目视核对）。
LEGACY = {
    "tank": {"kind": "unit", "cell": (102.0, 61.0), "origin": (51.0, 50.0),
             "dirs": 8, "frames": 4, "turret": True},
    "power_plant": {"kind": "building", "cell": (126.0, 158.0), "origin": (63.0, 135.0),
                    "dirs": 1, "frames": 1, "turret": False},
}

# 烘焙顺序 = 客户端 key 顺序（与 render.rs 的 sprite_key 一致）
ORDER = [
    "conyard",
    "power_plant",
    "refinery",
    "barracks",
    "war_factory",
    "miner",
    "mcv",
    "infantry",
    "tank",
    "bunker",
    "anti_tank_turret",
]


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
    if not boxes:
        raise SystemExit(f"空渲染（全透明）：{paths[0]}")
    return (
        min(b[0] for b in boxes),
        min(b[1] for b in boxes),
        max(b[2] for b in boxes),
        max(b[3] for b in boxes),
    )


def render_cell(path: str, box, scale: float, mirror: bool) -> Image.Image:
    im = Image.open(path).convert("RGBA").crop(box)
    w = max(1, int(round(im.width * scale)))
    h = max(1, int(round(im.height * scale)))
    im = im.resize((w, h), Image.Resampling.LANCZOS)
    if mirror:
        im = im.transpose(Image.Transpose.FLIP_LEFT_RIGHT)
    return quantize(im)


def origin_in_cell(box, scale: float, cell: tuple[int, int], mirror: bool) -> tuple[int, int]:
    ox = (RES / 2.0 - box[0]) * scale
    oy = (RES / 2.0 - box[1]) * scale
    if mirror:
        ox = cell[0] - ox
    return (int(round(ox)), int(round(oy)))


def load_item(key: str, raw_root: str) -> dict:
    """把「条目 → 原始渲染路径 / 换算参数」整理成统一描述。"""
    if key in LEGACY:
        spec = dict(LEGACY[key])
        spec["key"] = key
        spec["dirs"] = 8 if spec["kind"] == "unit" else 1
        spec["res"] = RES
        return spec
    meta_path = os.path.join(raw_root, key, "render.json")
    with open(meta_path, encoding="utf-8") as f:
        meta = json.load(f)
    return {
        "key": key,
        "kind": meta["kind"],
        "raw": raw_root,
        "ortho": meta["ortho"],
        "res": meta["res"],
        "dirs": meta["dirs"],
        "frames": meta["frames"],
        "turret": False,
    }


def bake_legacy(key: str) -> dict:
    """既有资产原样并入规格表（不重烤、不改文件）。"""
    spec = LEGACY[key]
    atlas = Image.open(os.path.join(OUT, key, "f0.png")).convert("RGBA")
    return {
        "key": key,
        "cell": spec["cell"],
        "origin": spec["origin"],
        "dirs": spec["dirs"],
        "frames": spec["frames"],
        "turret": spec["turret"],
        "atlases": [atlas],
        "box": atlas.size,
    }


def bake(spec: dict, preview: bool = False) -> dict:
    key = spec["key"]
    seats = range(8)
    # 逐阵营收集路径：图集要按阵营拼
    per_seat: list[list[list[str]]] = []
    for seat in seats:
        rows = []
        for d in range(spec["dirs"]):
            row = []
            for f in range(spec["frames"]):
                if key == "tank":
                    name = f"hull_d{d}_f{f}.png"
                elif spec["kind"] == "building":
                    name = "building.png"
                else:
                    name = f"body_d{d}_f{f}.png"
                if key in LEGACY:
                    # 既有烘焙：raw_game/f<seat>/<file>（没有条目子目录）
                    path = os.path.join(spec["raw"], f"f{seat}", name)
                else:
                    path = os.path.join(spec["raw"], key, f"f{seat}", name)
                row.append(path)
            rows.append(row)
        per_seat.append(rows)
    turret_paths = []
    if spec["turret"]:
        for seat in seats:
            if key in LEGACY:
                turret_paths.append(
                    [os.path.join(spec["raw"], f"f{seat}", f"turret_d{d}.png") for d in range(spec["dirs"])]
                )
            else:
                turret_paths.append(
                    [os.path.join(spec["raw"], key, f"f{seat}", f"turret_d{d}.png") for d in range(spec["dirs"])]
                )

    all_paths = [p for seat in per_seat for row in seat for p in row]
    if turret_paths:
        all_paths += [p for seat in turret_paths for p in seat]
    box = union_bbox(all_paths)
    scale = HW / (COS45 * (spec["res"] / spec["ortho"]))
    # 留 1px 余量：1px 深色描边画在轮廓外，紧贴边会被切掉
    pad = int(round(1.0 / scale))
    box = (box[0] - pad, box[1] - pad, box[2] + pad, box[3] + pad)
    cw = int(round((box[2] - box[0]) * scale))
    ch = int(round((box[3] - box[1]) * scale))
    ox, oy = origin_in_cell(box, scale, (cw, ch), True)

    rows_n = spec["frames"] + (1 if spec["turret"] else 0)
    atlases = []
    for seat in seats:
        atlas = Image.new("RGBA", (spec["dirs"] * cw, rows_n * ch), (0, 0, 0, 0))
        for d in range(spec["dirs"]):
            for f in range(spec["frames"]):
                cell = render_cell(per_seat[seat][d][f], box, scale, True)
                atlas.alpha_composite(cell, (d * cw, f * ch))
            if spec["turret"]:
                cell = render_cell(turret_paths[seat][d], box, scale, True)
                atlas.alpha_composite(cell, (d * cw, spec["frames"] * ch))
        atlases.append(atlas)

    if not preview:
        d = os.path.join(OUT, key)
        os.makedirs(d, exist_ok=True)
        for seat, atlas in enumerate(atlases):
            atlas.save(os.path.join(d, f"f{seat}.png"))

    return {
        "key": key,
        "cell": (cw, ch),
        "origin": (ox, oy),
        "dirs": spec["dirs"],
        "frames": spec["frames"],
        "turret": bool(spec["turret"]),
        "atlases": atlases,
        "box": box,
    }


def write_meta(results: list[dict]) -> None:
    path = os.path.join(ROOT, "crates", "client", "src", "sprites_meta.rs")
    with open(path, "w", encoding="utf-8") as f:
        f.write("// 由 tools/art/make_sprites.py 生成，请勿手改。\n")
        f.write("// 尺寸 / 锚点单位：zoom=64 下的像素（游戏 1 格 = 64x32）。\n")
        f.write("// `dirs` = 图集列数（建筑 1、单位 8）；`frames` = 行数（不含炮塔行）。\n\n")
        f.write("/// 单个条目的精灵规格（每阵营一张图集）。\n")
        f.write("pub struct Meta {\n")
        f.write("    /// 条目 key（与 `render::sprite_key` 一致）。\n")
        f.write("    pub key: &'static str,\n")
        f.write("    /// 单格尺寸。\n")
        f.write("    pub cell: (f32, f32),\n")
        f.write("    /// 锚点（脚底中心）在格内的位置。\n")
        f.write("    pub origin: (f32, f32),\n")
        f.write("    /// 图集列数（朝向数）。\n")
        f.write("    pub dirs: u8,\n")
        f.write("    /// 图集行数（动画帧数，不含炮塔层）。\n")
        f.write("    pub frames: u8,\n")
        f.write("    /// 是否多一行炮塔层（坦克）。\n")
        f.write("    pub turret: bool,\n")
        f.write("}\n\n")
        f.write("/// 全部烘培精灵（顺序即加载顺序）。\n")
        f.write("pub const SPRITES: &[Meta] = &[\n")
        for r in results:
            f.write(
                '    Meta { key: "%s", cell: (%.1f, %.1f), origin: (%.1f, %.1f), dirs: %d, frames: %d, turret: %s },\n'
                % (
                    r["key"],
                    r["cell"][0],
                    r["cell"][1],
                    r["origin"][0],
                    r["origin"][1],
                    r["dirs"],
                    r["frames"],
                    "true" if r["turret"] else "false",
                )
            )
        f.write("];\n\n")
        f.write("/// 按 key 查规格（找不到 = 未烘焙）。\n")
        f.write("pub fn meta(key: &str) -> Option<&'static Meta> {\n")
        f.write("    SPRITES.iter().find(|m| m.key == key)\n")
        f.write("}\n")
    print("meta", path)


def contact_sheet(results: list[dict], out_path: str) -> None:
    """一张对照表：每个条目取 f0 的 8 朝向（建筑单列），2× 放大。"""
    cell_h = 96
    cols = []
    for r in results:
        atlas = r["atlases"][0]
        cw, ch = int(r["cell"][0]), int(r["cell"][1])
        strip = Image.new("RGBA", (cw * min(8, r["dirs"]), ch * r["frames"]), (0, 0, 0, 0))
        strip.alpha_composite(atlas.crop((0, 0, cw * min(8, r["dirs"]), ch * r["frames"])))
        sc = cell_h / ch
        strip = strip.resize((int(strip.width * sc), cell_h), Image.Resampling.NEAREST)
        cols.append((r["key"], strip))
    W = sum(s.width + 12 for _, s in cols) + 12
    sheet = Image.new("RGB", (W, cell_h + 28), (26, 30, 34))
    d = ImageDraw.Draw(sheet)
    x = 12
    for key, s in cols:
        sheet.paste(s, (x, 22), s)
        d.text((x, 6), key, fill=(210, 215, 220))
        x += s.width + 12
    os.makedirs(os.path.dirname(out_path), exist_ok=True)
    sheet.save(out_path)
    print("sheet", out_path, sheet.size)


def main() -> None:
    raw_root = DEFAULT_RAW
    preview = "--preview" in sys.argv
    only = None
    if "--only" in sys.argv:
        only = sys.argv[sys.argv.index("--only") + 1]
    keys = [only] if only else ORDER
    results = []
    for key in keys:
        if key in LEGACY:
            r = bake_legacy(key)
            print(f"{key:12s} legacy cell={r['cell']} origin={r['origin']}（不重烤）")
            results.append(r)
            continue
        spec = load_item(key, raw_root)
        r = bake(spec, preview=preview)
        print(
            f"{key:12s} cell={r['cell']} origin={r['origin']} dirs={r['dirs']} "
            f"frames={r['frames']} turret={r['turret']} bbox={r['box']}"
        )
        results.append(r)
    if only:
        preview = True
    if not preview:
        write_meta(results)
    contact_sheet(results, os.path.join(ROOT, "out", "blender_models", "sprites_sheet.png"))


if __name__ == "__main__":
    main()
