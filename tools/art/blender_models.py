"""Blender 离线建模 → 原始渲染（精灵烘焙的上游）。

一套代码产出全部 9 个条目的 3D 渲染：建筑单朝向、单位 8 方向 × N 帧。
坐标约定与 `crates/client/src/art.rs` 完全一致（1 单位 = 1 格）：

    建筑：占地 [0, fw] × [0, fh]，发射时整体平移 (-fw/2, -fh/2) → 锚点 = 占地中心
    单位：车体占 x ∈ [0, 1]、y 关于 0 对称（+x = 车头），平移 (-0.5, 0)

纵轴预拉伸（对应游戏 `Z_SCALE`，见 `docs/AGENT_HANDOFF.md` §0.5.1）：
    建筑 1.5、车辆 1.3、步兵 1.3 —— 与既有电厂/坦克精灵同一标定。

跑法（仓库根目录）：

    # 列出条目
    Blender -b --python tools/art/blender_models.py -- --list
    # 单条目单阵营试片（改参数时先跑这个）
    Blender -b --python tools/art/blender_models.py -- --item barracks --faction 0 --res 400 \
        --out /tmp/blender_preview
    # 全量（8 阵营）
    Blender -b --python tools/art/blender_models.py -- --item all --faction all \
        --out out/blender_models/raw

产出结构与 `out/blender_sample_v2/raw_game/` 一致：

    建筑  <out>/<item>/f<seat>/building.png
    单位  <out>/<item>/f<seat>/body_d<dir>_f<frame>.png
"""

from __future__ import annotations

import argparse
import math
import os
import sys
from collections import OrderedDict

import bmesh
import bpy

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

FACTIONS = ["blue", "red", "green", "yellow", "cyan", "purple", "orange", "white"]
# 与 tools/art/make_sprites.py 的 FCOL 一致：(base, light, dark)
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


# ---------------------------------------------------------------- 材质

def srgb_to_linear(c: float) -> float:
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def hex_lin(h: int) -> tuple[float, float, float]:
    return tuple(srgb_to_linear(((h >> s) & 255) / 255.0) for s in (16, 8, 0))


# (低色, 高色, 金属度, 粗糙度, 噪波缩放, 凹凸强度, Z 渐变压暗 or None)
# 全部取自 `out/blender_sample_v2/sample_v2.blend`（v2 厚重版的实测参数）。
ZGRAD = (0.02, 0.45, 0.52, 1.0)
MATS = OrderedDict([
    ("conc",       ((0.1095, 0.1070, 0.0865), (0.1878, 0.1845, 0.1500), 0.00, 0.98, 5.0, 0.40, ZGRAD)),
    ("conc_d",     ((0.0612, 0.0595, 0.0482), (0.1095, 0.1070, 0.0865), 0.00, 1.00, 6.0, 0.35, ZGRAD)),
    ("conc_l",     ((0.1878, 0.1845, 0.1500), (0.2874, 0.2831, 0.2270), 0.00, 0.96, 7.0, 0.30, ZGRAD)),
    ("conc_stain", ((0.0382, 0.0369, 0.0284), (0.0685, 0.0666, 0.0561), 0.00, 0.98, 3.0, 0.40, (0.00, 0.30, 0.80, 1.0))),
    ("steel",      ((0.0704, 0.0908, 0.1195), (0.1329, 0.1683, 0.2122), 0.12, 0.74, 5.0, 0.25, ZGRAD)),
    ("steel_d",    ((0.0331, 0.0423, 0.0545), (0.0704, 0.0908, 0.1195), 0.10, 0.80, 5.0, 0.22, ZGRAD)),
    ("steel_l",    ((0.1329, 0.1683, 0.2122), (0.2307, 0.2918, 0.3613), 0.16, 0.66, 6.0, 0.20, ZGRAD)),
    ("steel_b",    ((0.2307, 0.2918, 0.3613), (0.3813, 0.4564, 0.5395), 0.20, 0.58, 7.0, 0.12, ZGRAD)),
    ("roof",       ((0.0630, 0.0685, 0.0482), (0.1144, 0.1248, 0.0865), 0.08, 0.82, 9.0, 0.20, ZGRAD)),
    ("roof_d",     ((0.0331, 0.0423, 0.0296), (0.0630, 0.0685, 0.0482), 0.06, 0.86, 7.0, 0.18, ZGRAD)),
    ("roof_l",     ((0.1144, 0.1248, 0.0865), (0.1878, 0.2051, 0.1384), 0.08, 0.78, 9.0, 0.16, ZGRAD)),
    ("hazard",     ((0.1845, 0.1221, 0.0137), (0.5271, 0.3813, 0.0482), 0.05, 0.76, 5.0, 0.12, ZGRAD)),
    ("rust",       ((0.1022, 0.0497, 0.0232), (0.1946, 0.0931, 0.0369), 0.05, 0.94, 4.0, 0.28, ZGRAD)),
    ("pad",        ((0.0550, 0.0520, 0.0450), (0.1050, 0.1000, 0.0880), 0.00, 1.00, 6.0, 0.35, ZGRAD)),
    ("black",      ((0.0103, 0.0130, 0.0160), (0.0168, 0.0212, 0.0262), 0.10, 0.88, 4.0, 0.10, None)),
])


def make_material(name: str, lo, hi, metallic, rough, noise_scale, bump, zgrad) -> bpy.types.Material:
    mat = bpy.data.materials.get(name) or bpy.data.materials.new(name)
    mat.use_nodes = True
    nt = mat.node_tree
    nt.nodes.clear()
    out = nt.nodes.new("ShaderNodeOutputMaterial")
    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.inputs["Metallic"].default_value = metallic
    bsdf.inputs["Roughness"].default_value = rough
    nt.links.new(bsdf.outputs["BSDF"], out.inputs["Surface"])

    if zgrad is not None:
        noise = nt.nodes.new("ShaderNodeTexNoise")
        noise.inputs["Scale"].default_value = noise_scale
        noise.inputs["Detail"].default_value = 5.0
        noise.inputs["Roughness"].default_value = 0.6
        ramp = nt.nodes.new("ShaderNodeValToRGB")
        ramp.color_ramp.elements[0].position = 0.0
        ramp.color_ramp.elements[0].color = (*lo, 1.0)
        ramp.color_ramp.elements[1].position = 1.0
        ramp.color_ramp.elements[1].color = (*hi, 1.0)
        nt.links.new(noise.outputs["Factor"], ramp.inputs["Factor"])

        if bump > 0.0:
            bmp = nt.nodes.new("ShaderNodeBump")
            bmp.inputs["Strength"].default_value = bump
            bmp.inputs["Distance"].default_value = 0.01
            nt.links.new(noise.outputs["Factor"], bmp.inputs["Height"])
            nt.links.new(bmp.outputs["Normal"], bsdf.inputs["Normal"])

        geo = nt.nodes.new("ShaderNodeNewGeometry")
        sep = nt.nodes.new("ShaderNodeSeparateXYZ")
        rng = nt.nodes.new("ShaderNodeMapRange")
        # 贴地暗、上部干净：世界 Z 越低越脏
        rng.inputs["From Min"].default_value = zgrad[0]
        rng.inputs["From Max"].default_value = zgrad[1]
        rng.inputs["To Min"].default_value = zgrad[2]
        rng.inputs["To Max"].default_value = zgrad[3]
        rng.clamp = True
        mix = nt.nodes.new("ShaderNodeMixRGB")
        mix.blend_type = "MULTIPLY"
        mix.inputs["Fac"].default_value = 1.0
        nt.links.new(geo.outputs["Position"], sep.inputs["Vector"])
        nt.links.new(sep.outputs["Z"], rng.inputs["Value"])
        nt.links.new(ramp.outputs["Color"], mix.inputs["Color1"])
        nt.links.new(rng.outputs["Result"], mix.inputs["Color2"])
        nt.links.new(mix.outputs["Color"], bsdf.inputs["Base Color"])
    else:
        bsdf.inputs["Base Color"].default_value = (*lo, 1.0)
    return mat


def build_materials(seat: int) -> dict[str, bpy.types.Material]:
    mats = {k: make_material(k, *v) for k, v in MATS.items()}
    # 玻璃：纯色、低粗糙（和 v2 一致）
    glass = bpy.data.materials.get("glass") or bpy.data.materials.new("glass")
    glass.use_nodes = True
    nt = glass.node_tree
    nt.nodes.clear()
    o = nt.nodes.new("ShaderNodeOutputMaterial")
    b = nt.nodes.new("ShaderNodeBsdfPrincipled")
    b.inputs["Base Color"].default_value = (0.8714, 0.5271, 0.1441, 1.0)
    b.inputs["Roughness"].default_value = 0.35
    nt.links.new(b.outputs["BSDF"], o.inputs["Surface"])
    mats["glass"] = glass

    base, light, dark = FCOL[seat % 8]
    for key, hx in (("faction", base), ("faction_l", light), ("faction_d", dark)):
        c = hex_lin(hx)
        name = f"fac_{FACTIONS[seat % 8]}" + ("" if key == "faction" else key[-2:])
        src = "faction" if key != "faction_l" else "faction_l"
        # 阵营色也用噪波 + 凹凸，但 Z 渐变压到 0.4 起（避免整块发黑）
        mats[src] = make_material(
            name,
            (c[0] * 0.82, c[1] * 0.82, c[2] * 0.82),
            c,
            0.0,
            0.80 if key == "faction" else 0.74,
            5.0,
            0.14,
            (0.02, 0.40, 0.62, 1.0),
        )
    return mats


# ---------------------------------------------------------------- 几何

class Model:
    """按材质分组的三角/多边形面集合（面 = 顶点列表）。"""

    def __init__(self) -> None:
        self.faces: dict[str, list[list[tuple[float, float, float]]]] = {}

    def add(self, verts, mat: str) -> None:
        self.faces.setdefault(mat, []).append([(float(x), float(y), float(z)) for (x, y, z) in verts])

    def box(self, mn, mx, mat: str) -> None:
        self.prism(rect(mn[0], mn[1], mx[0], mx[1]), mn[2], mx[2], mat)

    def prism(self, poly, z0: float, z1: float, mat: str) -> None:
        if z1 <= z0:
            return
        self.add([(x, y, z1) for (x, y) in poly], mat)
        self.add([(x, y, z0) for (x, y) in reversed(poly)], mat)
        n = len(poly)
        for i in range(n):
            x0, y0 = poly[i]
            x1, y1 = poly[(i + 1) % n]
            self.add([(x0, y0, z0), (x1, y1, z0), (x1, y1, z1), (x0, y0, z1)], mat)

    def taper(self, poly, z0: float, z1: float, inset: float, mat: str) -> None:
        """45° 倒角棱柱：下段直墙 + 上段斜面 + 顶面（同 art.rs `beveled`）。"""
        inner = shrink(poly, inset)
        zb = z1 - inset
        self.prism(poly, z0, zb, mat)
        n = len(poly)
        for i in range(n):
            x0, y0 = poly[i]
            x1, y1 = poly[(i + 1) % n]
            ix0, iy0 = inner[i]
            ix1, iy1 = inner[(i + 1) % n]
            self.add([(x0, y0, zb), (x1, y1, zb), (ix1, iy1, z1), (ix0, iy0, z1)], mat)
        self.add([(x, y, z1) for (x, y) in inner], mat)

    def cyl(self, cx: float, cy: float, r: float, z0: float, z1: float, mat: str, n: int = 12) -> None:
        self.prism(ngon(cx, cy, r, n), z0, z1, mat)

    def scale_xy(self, f: float, cx: float, cy: float) -> None:
        """绕 (cx, cy) 等比缩放平面轮廓（让建筑更贴满占地格）。"""
        if abs(f - 1.0) < 1e-6:
            return
        for faces in self.faces.values():
            for face in faces:
                for i, (x, y, z) in enumerate(face):
                    face[i] = (cx + (x - cx) * f, cy + (y - cy) * f, z)

    def ring(self, cx: float, cy: float, r_in: float, r_out: float, z0: float, z1: float, mat: str, n: int = 16) -> None:
        for i in range(n):
            a0 = 2 * math.pi * i / n
            a1 = 2 * math.pi * (i + 1) / n
            p = [
                (cx + r_out * math.cos(a0), cy + r_out * math.sin(a0)),
                (cx + r_out * math.cos(a1), cy + r_out * math.sin(a1)),
                (cx + r_in * math.cos(a1), cy + r_in * math.sin(a1)),
                (cx + r_in * math.cos(a0), cy + r_in * math.sin(a0)),
            ]
            self.prism(p, z0, z1, mat)


def rect(x0, y0, x1, y1):
    return [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]


def ngon(cx, cy, r, n=8):
    return [(cx + r * math.cos(2 * math.pi * i / n), cy + r * math.sin(2 * math.pi * i / n)) for i in range(n)]


def centroid(poly):
    return (sum(p[0] for p in poly) / len(poly), sum(p[1] for p in poly) / len(poly))


def shrink(poly, inset):
    cx, cy = centroid(poly)
    out = []
    for (x, y) in poly:
        dx, dy = cx - x, cy - y
        ln = math.hypot(dx, dy) or 1.0
        out.append((x + dx / ln * inset, y + dy / ln * inset))
    return out


def grow(poly, margin):
    return shrink(poly, -margin)


# ---------------------------------------------------------------- 细节件

def plinth(m: Model, poly, h=0.055, margin=0.08, mat="conc_d"):
    m.prism(grow(poly, margin), 0.0, h, mat)


def trim(m: Model, poly, z, h=0.045, inset=0.015, mat="faction"):
    m.prism(shrink(poly, inset), z, z + h, mat)


def roof_slab(m: Model, poly, z, h=0.05, inset=0.06, mat="roof"):
    inner = shrink(poly, inset)
    m.prism(inner, z, z + h, mat)
    return inner


def parapet(m: Model, poly, z, h=0.09, t=0.045, mat="conc"):
    """女儿墙：沿屋顶轮廓一圈薄墙（v2 电厂的做法）。"""
    inner = shrink(poly, t)
    n = len(poly)
    for i in range(n):
        x0, y0 = poly[i]
        x1, y1 = poly[(i + 1) % n]
        ix0, iy0 = inner[i]
        ix1, iy1 = inner[(i + 1) % n]
        m.add([(x0, y0, z), (x1, y1, z), (ix1, iy1, z), (ix0, iy0, z)], mat)
        m.add([(x0, y0, z), (x1, y1, z), (x1, y1, z + h), (x0, y0, z + h)], mat)
        m.add([(ix0, iy0, z), (ix1, iy1, z), (ix1, iy1, z + h), (ix0, iy0, z + h)], mat)
        m.add([(x0, y0, z + h), (x1, y1, z + h), (ix1, iy1, z + h), (ix0, iy0, z + h)], mat)


def ribs(m: Model, x0, x1, y0, y1, z, n, mat="steel_d", h=0.028):
    """屋顶肋条（波纹钢板）。"""
    for i in range(n):
        t = (i + 0.5) / n
        x = x0 + (x1 - x0) * t
        m.box([x - 0.013, y0, z], [x + 0.013, y1, z + h], mat)


def railing(m: Model, x0, y0, x1, y1, z, mat="steel"):
    for (ax, ay, bx, by) in [(x0, y1, x1, y1), (x1, y0, x1, y1)]:
        seg = math.hypot(bx - ax, by - ay)
        n = max(2, int(seg / 0.20))
        for i in range(n + 1):
            t = i / n
            x = ax + (bx - ax) * t
            y = ay + (by - ay) * t
            m.box([x - 0.011, y - 0.011, z], [x + 0.011, y + 0.011, z + 0.085], mat)
        m.box([min(ax, bx), min(ay, by) - 0.013, z + 0.075],
              [max(ax, bx) + 0.013, max(ay, by) + 0.013, z + 0.098], mat)


def corner_cols(m: Model, poly, z0, z1, mat="steel_d"):
    cx, cy = centroid(poly)
    for (x, y) in poly:
        px = x + (0.02 if x > cx else -0.02)
        py = y + (0.02 if y > cy else -0.02)
        m.box([px - 0.05, py - 0.05, z0], [px + 0.05, py + 0.05, z1], mat)


def dish(m: Model, x, y, z):
    m.box([x - 0.02, y - 0.02, z], [x + 0.02, y + 0.02, z + 0.19], "steel_d")
    m.prism(ngon(x, y, 0.10, 10), z + 0.19, z + 0.225, "steel_l")
    m.prism(ngon(x, y, 0.07, 10), z + 0.225, z + 0.255, "steel_b")


def vent(m: Model, x, y, z, w=0.22, d=0.22):
    m.box([x, y, z], [x + w, y + d, z + 0.055], "steel")
    m.box([x + 0.028, y + 0.028, z + 0.055], [x + w - 0.028, y + d - 0.028, z + 0.08], "black")


def window_row(m: Model, x0, x1, y, z, n=3, w=0.14):
    gap = (x1 - x0) / n
    for i in range(n):
        wx = x0 + i * gap + gap * 0.2
        m.box([wx, y, z - 0.07], [wx + w + 0.03, y + 0.02, z + 0.07], "steel_d")
        m.box([wx + 0.016, y + 0.02, z - 0.05], [wx + w + 0.014, y + 0.03, z + 0.05], "glass")
        m.box([wx + 0.016, y + 0.02, z + 0.028], [wx + w + 0.014, y + 0.035, z + 0.05], "steel_b")


def window_row_x(m: Model, x, y0, y1, z, n=3, w=0.14):
    gap = (y1 - y0) / n
    for i in range(n):
        wy = y0 + i * gap + gap * 0.2
        m.box([x, wy, z - 0.07], [x + 0.02, wy + w + 0.03, z + 0.07], "steel_d")
        m.box([x + 0.02, wy + 0.016, z - 0.05], [x + 0.03, wy + w + 0.014, z + 0.05], "glass")
        m.box([x + 0.02, wy + 0.016, z + 0.028], [x + 0.035, wy + w + 0.014, z + 0.05], "steel_b")


def door_frame(m: Model, x0, x1, y, z0, z1):
    m.box([x0 - 0.035, y, z0], [x0, y + 0.035, z1 + 0.045], "steel")
    m.box([x1, y, z0], [x1 + 0.035, y + 0.035, z1 + 0.045], "steel")
    m.box([x0 - 0.035, y, z1], [x1 + 0.035, y + 0.035, z1 + 0.045], "steel")


def roller_door(m: Model, x0, x1, y, z0, z1, slats=7, mat_a="steel", mat_b="steel_d"):
    m.box([x0, y, z0], [x1, y + 0.02, z1], mat_b)
    h = (z1 - z0) / slats
    for i in range(slats):
        z = z0 + i * h
        m.box([x0 + 0.012, y + 0.02, z + h * 0.14], [x1 - 0.012, y + 0.034, z + h * 0.90],
              mat_a if i % 2 == 0 else mat_b)


def hazard(m: Model, x0, y0, x1, y1, z0, z1, steps=6):
    dx = (x1 - x0) / steps
    for i in range(steps):
        m.box([x0 + i * dx, y0, z0], [x0 + (i + 1) * dx, y1, z1],
              "hazard" if i % 2 == 0 else "black")


def id_plate(m: Model, x, y, z):
    m.box([x, y, z], [x + 0.24, y + 0.018, z + 0.09], "steel_b")
    for i in range(3):
        m.box([x + 0.035 + i * 0.065, y + 0.018, z + 0.03],
              [x + 0.065 + i * 0.065, y + 0.028, z + 0.065], "black")


def pipe(m: Model, pts, z, r=0.03):
    for (a, b) in zip(pts, pts[1:]):
        (x0, y0), (x1, y1) = a, b
        m.box([min(x0, x1) - r, min(y0, y1) - r, z - r],
              [max(x0, x1) + r, max(y0, y1) + r, z + r], "steel_b")
    for (x, y) in pts:
        m.box([x - r * 1.35, y - r * 1.35, z - r * 1.35],
              [x + r * 1.35, y + r * 1.35, z + r * 1.35], "steel")


def ladder(m: Model, x, y, z0, z1):
    m.box([x, y, z0], [x + 0.024, y + 0.09, z1], "steel")
    m.box([x + 0.072, y, z0], [x + 0.096, y + 0.09, z1], "steel")
    z = z0 + 0.035
    while z < z1 - 0.015:
        m.box([x, y + 0.018, z], [x + 0.096, y + 0.075, z + 0.012], "steel_b")
        z += 0.062


def rivets(m: Model, poly, z, step=0.28, r=0.014):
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
            m.box([x - r, y - r, z], [x + r, y + r, z + 0.016], "steel_b")


def grime(m: Model, x, y, z0, z1, w=0.09, mat="conc_stain"):
    """墙面竖向污渍条（贴地积灰的竖向延伸）。"""
    m.box([x, y, z0], [x + w, y + 0.012, z1], mat)


def streak_x(m: Model, x, y, z0, z1, w=0.09, mat="conc_stain"):
    m.box([x, y, z0], [x + 0.012, y + w, z1], mat)


def rust_patch(m: Model, x, y, z, w, h):
    m.box([x, y, z], [x + w, y + 0.010, z + h], "rust")


def flag(m: Model, x, y, z, h=0.34):
    m.box([x - 0.012, y - 0.012, z], [x + 0.012, y + 0.012, z + h], "steel_d")
    m.box([x + 0.012, y - 0.005, z + h * 0.62], [x + 0.012 + 0.15, y + 0.10, z + h], "faction")


def bush(m: Model, x, y, r=0.09, z=0.0):
    m.box([x - r, y - r * 0.8, z], [x + r, y + r * 0.8, z + r * 1.5], "roof_d")
    m.box([x - r * 0.6, y - r * 0.5, z + r * 1.2], [x + r * 0.7, y + r * 0.9, z + r * 1.9], "roof")


def crate(m: Model, x, y, z, s=0.14):
    m.box([x, y, z], [x + s, y + s, z + s], "steel_d")
    m.box([x + 0.01, y + 0.01, z + s * 0.45], [x + s - 0.01, y + s - 0.01, z + s * 0.55], "steel")


def barrel(m: Model, cx, cy, z, r=0.055, h=0.15):
    m.cyl(cx, cy, r, z, z + h, "rust", 8)
    m.cyl(cx, cy, r * 1.06, z + h * 0.42, z + h * 0.56, "steel_d", 8)


def sandbag_wall(m: Model, x0, y, x1, z, rows=2, n=None):
    n = n or max(2, int((x1 - x0) / 0.075))
    dx = (x1 - x0) / n
    for r in range(rows):
        off = 0.0 if r % 2 == 0 else dx * 0.5
        for i in range(n - (1 if r % 2 else 0)):
            x = x0 + i * dx + off
            m.box([x, y - 0.035, z + r * 0.045], [x + dx * 0.94, y + 0.035, z + r * 0.045 + 0.05],
                  "conc" if (i + r) % 3 else "conc_l")


def stack(m: Model, cx, cy, r, z0, z1, n=10):
    """工业烟囱：基座 + 分节箍 + 顶部熏黑。"""
    m.cyl(cx, cy, r * 1.25, z0, z0 + 0.06, "steel_d", n)
    m.cyl(cx, cy, r, z0, z0 + (z1 - z0), "steel", n)
    for i in range(3):
        z = z0 + (z1 - z0) * (0.25 + i * 0.25)
        m.ring(cx, cy, r * 0.97, r * 1.12, z, z + 0.025, "steel_d", n)
    m.cyl(cx, cy, r * 1.06, z1 - 0.03, z1 + 0.02, "steel_d", n)
    m.cyl(cx, cy, r * 0.78, z1 + 0.02, z1 + 0.05, "black", n)


# ---------------------------------------------------------------- 建筑

def pent(m: Model, poly, z0, z1, mat="conc_l", inset=0.045):
    """屋顶设备房（比主厂房小一圈的二层体块）。"""
    m.taper(poly, z0, z1, inset, mat)
    cap = shrink(poly, 0.02)
    m.prism(cap, z1, z1 + 0.04, "roof")
    return cap


def conyard() -> Model:
    """建造厂（3×2）：高厂房 + 二层控制室 + 门架吊车 + 天线 + 露天装配场。"""
    m = Model()
    base = rect(0.25, 0.10, 2.75, 1.90)
    plinth(m, base, 0.07, 0.09)
    m.taper(base, 0.07, 1.02, 0.08, "conc")
    trim(m, base, 0.925, 0.095, 0.018)
    slab = roof_slab(m, base, 1.02, 0.05, 0.065)
    parapet(m, slab, 1.07, 0.085, 0.042)
    ribs(m, slab[0][0] + 0.10, slab[1][0] - 0.10, slab[1][1] - 0.62, slab[1][1] - 0.09, 1.07, 9)
    corner_cols(m, base, 0.07, 0.92)

    # 二层控制室
    up = rect(0.70, 0.50, 1.98, 1.42)
    cap = pent(m, up, 1.07, 1.62)
    m.box([0.94, 0.86, 1.66], [1.58, 1.12, 1.75], "steel_d")     # 屋顶空调
    m.box([1.00, 0.90, 1.75], [1.20, 1.08, 1.79], "steel")
    window_row(m, 0.78, 1.90, 1.42, 1.30, 3, 0.18)
    window_row_x(m, 1.98, 0.56, 1.36, 1.30, 2, 0.18)

    # 门架吊车
    m.box([0.36, 0.72, 0.07], [0.62, 0.98, 0.24], "conc_d")      # 柱基
    m.box([0.42, 0.78, 0.24], [0.56, 0.92, 2.02], "steel")       # 立柱
    m.box([0.42, 0.80, 1.94], [2.62, 0.90, 2.06], "steel_b")     # 悬臂
    for i in range(5):
        m.box([0.52 + i * 0.42, 0.78, 2.02], [0.60 + i * 0.42, 0.92, 2.10], "steel_d")
    m.box([2.26, 0.78, 1.74], [2.50, 0.92, 1.94], "steel")       # 小车
    m.box([2.36, 0.835, 1.36], [2.40, 0.865, 1.74], "steel_d")   # 吊索
    m.box([2.26, 0.78, 1.26], [2.50, 0.92, 1.36], "steel_b")     # 吊钩块
    m.box([0.42, 0.80, 2.04], [0.50, 0.88, 2.16], "hazard")      # 顶警示灯座

    # 天线 + 旗
    m.box([2.58, 0.18, 1.07], [2.64, 0.24, 2.10], "steel_d")
    m.box([2.58, 0.18, 2.06], [2.74, 0.24, 2.12], "steel_b")
    flag(m, 2.61, 1.70, 1.07, 0.72)
    dish(m, 1.32, 1.66, 1.66)

    # 大门 + 装配场
    roller_door(m, 0.86, 1.86, 1.90, 0.07, 0.66, 8)
    door_frame(m, 0.86, 1.86, 1.90, 0.07, 0.66)
    hazard(m, 0.80, 1.96, 1.92, 2.00, 0.68, 0.78, 8)
    m.prism(rect(0.30, 1.92, 2.70, 2.46), 0.0, 0.04, "pad")
    hazard(m, 0.34, 2.34, 1.36, 2.42, 0.042, 0.058, 7)
    crate(m, 2.18, 2.04, 0.042, 0.15)
    crate(m, 1.96, 2.16, 0.042, 0.13)
    barrel(m, 0.52, 2.20, 0.042)
    barrel(m, 0.70, 2.28, 0.042)

    window_row(m, 0.40, 1.30, 1.90, 0.52, 3, 0.16)
    window_row_x(m, 2.75, 0.28, 1.56, 0.52, 3, 0.16)
    window_row(m, 2.00, 2.62, 1.90, 0.52, 2, 0.16)
    id_plate(m, 0.34, 1.90, 0.20)
    pipe(m, [(0.28, 1.30), (0.28, 1.80)], 0.72, 0.028)
    ladder(m, 0.28, 1.56, 0.07, 1.02)
    rivets(m, shrink(base, 0.014), 0.99)
    grime(m, 0.45, 1.90, 0.07, 0.40, 0.11)
    grime(m, 1.06, 1.90, 0.07, 0.30, 0.08)
    streak_x(m, 2.75, 0.96, 0.07, 0.38, 0.11)
    rust_patch(m, 2.40, 1.90, 0.12, 0.15, 0.09)
    rust_patch(m, 2.755, 1.28, 0.80, 0.11, 0.18)
    bush(m, 0.12, 2.34, 0.09)
    bush(m, 2.84, 2.24, 0.09)
    return m


def refinery() -> Model:
    """矿石精炼厂（3×2）：双储罐 + 泵房 + 管廊 + 卸矿口 + 烟囱。"""
    m = Model()
    base = rect(0.20, 0.18, 2.80, 1.82)
    plinth(m, base, 0.07, 0.08)
    m.taper(base, 0.07, 0.88, 0.075, "conc")
    trim(m, base, 0.785, 0.095, 0.018)
    slab = roof_slab(m, base, 0.88, 0.05, 0.065)
    parapet(m, slab, 0.93, 0.08, 0.04)
    corner_cols(m, base, 0.07, 0.80)
    ribs(m, slab[0][0] + 0.10, slab[1][0] - 0.86, slab[1][1] - 0.10, slab[1][1] - 0.07, 0.93, 9)

    # 双储罐（主体：高圆柱 + 分节箍 + 阵营色顶）
    for cx in (0.86, 1.72):
        m.cyl(cx, 1.00, 0.34, 0.88, 0.96, "steel_d", 14)
        m.cyl(cx, 1.00, 0.29, 0.96, 1.92, "steel", 14)
        for z in (1.16, 1.44, 1.72):
            m.ring(cx, 1.00, 0.288, 0.312, z, z + 0.03, "steel_b", 14)
        m.cyl(cx, 1.00, 0.305, 1.92, 1.97, "faction", 14)
        m.cyl(cx, 1.00, 0.16, 1.97, 2.03, "steel_d", 10)
        m.cyl(cx, 1.00, 0.06, 2.03, 2.10, "steel", 8)
        ladder(m, cx + 0.32, 0.96, 0.92, 1.90)

    # 泵房 / 控制间
    pcap = pent(m, rect(2.02, 0.28, 2.64, 0.88), 0.88, 1.30)
    m.box([2.10, 0.34, 1.34], [2.40, 0.60, 1.42], "steel_d")
    vent(m, 2.44, 0.36, 1.34, 0.18)
    window_row_x(m, 2.64, 0.34, 0.82, 1.06, 2, 0.16)

    # 管廊
    pipe(m, [(1.20, 1.00), (1.40, 1.00)], 1.60, 0.032)
    pipe(m, [(1.72, 1.30), (1.72, 1.62), (2.24, 1.62)], 1.44, 0.032)
    pipe(m, [(0.86, 0.66), (0.86, 0.32), (1.44, 0.32)], 1.10, 0.028)
    m.box([1.40, 0.24, 0.96], [1.62, 0.42, 1.18], "steel")
    m.box([1.44, 0.26, 1.18], [1.58, 0.40, 1.24], "steel_d")

    # 卸矿口 + 卸料平台
    m.box([0.40, 1.60, 0.07], [1.70, 1.86, 0.52], "steel_d")
    m.box([0.46, 1.64, 0.14], [1.64, 1.82, 0.30], "black")
    hazard(m, 0.40, 1.86, 1.70, 1.90, 0.52, 0.62, 8)
    m.prism(rect(0.34, 1.90, 1.78, 2.34), 0.0, 0.04, "pad")
    hazard(m, 1.78, 1.98, 1.94, 2.28, 0.042, 0.058, 5)

    window_row(m, 0.34, 1.46, 1.82, 0.46, 4, 0.14)
    id_plate(m, 0.24, 1.82, 0.20)
    stack(m, 2.46, 1.56, 0.10, 0.88, 1.72, 10)
    ladder(m, 0.22, 0.62, 0.07, 0.88)
    rivets(m, shrink(base, 0.014), 0.85)
    grime(m, 0.50, 1.82, 0.07, 0.36, 0.12)
    grime(m, 1.10, 1.82, 0.07, 0.28, 0.09)
    rust_patch(m, 2.20, 1.82, 0.14, 0.20, 0.08)
    rust_patch(m, 0.58, 1.82, 0.46, 0.24, 0.06)
    streak_x(m, 2.80, 0.40, 0.07, 0.32, 0.12)
    barrel(m, 2.72, 2.04, 0.0)
    barrel(m, 2.54, 2.12, 0.0)
    bush(m, 0.08, 2.24, 0.10)
    return m


def barracks() -> Model:
    """兵营（2×2）：营房 + 雨棚门廊 + 旗杆 + 沙袋工事。"""
    m = Model()
    base = rect(0.16, 0.16, 1.84, 1.72)
    plinth(m, base, 0.06, 0.09)
    m.taper(base, 0.06, 0.92, 0.075, "conc")
    trim(m, base, 0.825, 0.095, 0.018)
    slab = roof_slab(m, base, 0.92, 0.05, 0.065)
    parapet(m, slab, 0.97, 0.08, 0.038)
    ribs(m, slab[0][0] + 0.09, slab[1][0] - 0.09, slab[0][1] + 0.14, slab[0][1] + 0.44, 0.97, 7)

    # 屋顶设施
    vent(m, 0.38, 0.74, 0.97, 0.20)
    vent(m, 0.90, 0.74, 0.97, 0.20)
    m.box([0.96, 1.16, 0.97], [1.44, 1.46, 1.16], "steel_d")     # 水箱
    m.box([1.00, 1.20, 1.16], [1.40, 1.42, 1.20], "steel")
    m.box([1.12, 1.28, 0.97], [1.28, 1.34, 1.16], "steel_d")
    dish(m, 1.54, 0.62, 0.97)
    m.cyl(0.36, 1.26, 0.085, 0.97, 1.44, "steel", 10)            # 小烟囱
    m.cyl(0.36, 1.26, 0.092, 1.44, 1.47, "steel_d", 10)
    m.cyl(0.36, 1.26, 0.070, 1.47, 1.50, "black", 10)
    m.box([0.50, 1.10, 0.97], [0.86, 1.42, 1.03], "glass")       # 天窗
    m.box([0.50, 1.10, 1.03], [0.86, 1.14, 1.05], "steel_d")

    # 门廊雨棚 + 双开门
    m.box([0.60, 1.72, 0.70], [1.42, 2.04, 0.76], "roof")
    m.box([0.60, 2.00, 0.70], [1.42, 2.04, 0.80], "steel_d")
    for x in (0.64, 1.38):
        m.box([x - 0.022, 1.96, 0.06], [x + 0.022, 2.00, 0.70], "steel")
    roller_door(m, 0.70, 1.32, 1.72, 0.06, 0.62, 6)
    door_frame(m, 0.70, 1.32, 1.72, 0.06, 0.62)
    hazard(m, 0.60, 1.76, 1.42, 1.80, 0.64, 0.74, 6)

    # 沙袋工事 + 弹药箱
    sandbag_wall(m, 0.18, 1.94, 0.58, 0.0, 2)
    sandbag_wall(m, 1.46, 1.88, 1.88, 0.0, 2)
    crate(m, 1.54, 2.06, 0.0, 0.14)
    crate(m, 1.68, 1.98, 0.14, 0.12)
    barrel(m, 0.20, 2.10, 0.0)

    window_row(m, 0.34, 1.24, 1.72, 0.50, 3, 0.16)
    window_row_x(m, 1.84, 0.28, 1.10, 0.50, 3, 0.16)
    window_row_x(m, 1.84, 1.24, 1.64, 0.50, 2, 0.16)
    id_plate(m, 0.22, 1.72, 0.24)
    flag(m, 1.59, 0.31, 0.97, 0.95)                              # 旗杆 + 阵营旗
    ladder(m, 0.16, 1.32, 0.06, 0.92)
    pipe(m, [(1.62, 0.58), (1.62, 1.28)], 0.80, 0.026)
    rivets(m, shrink(base, 0.014), 0.78)
    grime(m, 0.28, 1.72, 0.06, 0.34, 0.11)
    grime(m, 1.10, 1.72, 0.06, 0.26, 0.08)
    rust_patch(m, 1.50, 1.72, 0.12, 0.17, 0.07)
    streak_x(m, 1.84, 1.22, 0.06, 0.30, 0.10)
    bush(m, 1.94, 0.26, 0.09)
    return m


def war_factory() -> Model:
    """战车工厂（3×2）：大跨度厂房 + 卷帘大门 + 天车 + 天窗 + 烟囱。"""
    m = Model()
    base = rect(0.22, 0.14, 2.78, 1.86)
    plinth(m, base, 0.07, 0.09)
    m.taper(base, 0.07, 1.28, 0.09, "conc")
    trim(m, base, 1.175, 0.10, 0.020)
    slab = roof_slab(m, base, 1.28, 0.05, 0.095)
    parapet(m, slab, 1.33, 0.085, 0.042)
    ribs(m, slab[0][0] + 0.13, slab[1][0] - 0.13, slab[0][1] + 0.52, slab[1][1] - 0.12, 1.33, 12)
    corner_cols(m, base, 0.07, 1.16)

    # 三跨天窗
    for i in range(3):
        x = 0.50 + i * 0.62
        m.box([x, 1.06, 1.33], [x + 0.46, 1.46, 1.41], "black")
        m.box([x + 0.02, 1.08, 1.41], [x + 0.44, 1.18, 1.43], "glass")
        m.box([x + 0.02, 1.44, 1.38], [x + 0.44, 1.46, 1.41], "steel_d")
    vent(m, 1.80, 0.44, 1.33, 0.26)
    vent(m, 2.16, 0.44, 1.33, 0.26)
    m.box([0.38, 1.92, 1.33], [2.62, 2.00, 1.38], "steel")       # 檐口走道
    railing(m, 0.34, 2.42, 2.66, 2.42, 1.33)
    dish(m, 0.58, 0.42, 1.33)
    stack(m, 2.48, 0.44, 0.11, 1.33, 2.12, 10)
    m.box([1.30, 0.46, 1.33], [1.66, 0.86, 1.52], "steel_d")      # 屋顶空调
    m.box([1.34, 0.50, 1.52], [1.62, 0.82, 1.56], "roof")

    # 大门
    roller_door(m, 0.56, 2.44, 1.86, 0.07, 0.98, 10)
    door_frame(m, 0.56, 2.44, 1.86, 0.07, 0.98)
    hazard(m, 0.56, 1.92, 2.44, 1.96, 1.02, 1.12, 10)
    m.box([1.36, 1.90, 1.12], [1.64, 1.94, 1.20], "hazard")      # 门楣牌
    # 侧门
    m.box([2.60, 1.00, 0.07], [2.78, 1.44, 0.46], "steel_d")
    door_frame(m, 2.60, 2.78, 1.00, 0.07, 0.46)

    # 天车轨道（房内高处可见一截）
    m.box([0.40, 0.60, 1.10], [2.60, 0.64, 1.15], "steel_d")
    m.box([0.40, 1.54, 1.10], [2.60, 1.58, 1.15], "steel_d")
    m.box([1.58, 0.60, 1.15], [1.72, 1.54, 1.22], "steel")
    m.box([1.60, 0.96, 1.05], [1.70, 1.10, 1.15], "steel_b")

    window_row(m, 0.42, 2.58, 1.86, 0.50, 5, 0.16)
    window_row_x(m, 2.78, 0.30, 0.94, 0.50, 2, 0.18)
    window_row_x(m, 2.78, 1.50, 2.20, 0.50, 2, 0.18)
    window_row(m, 0.40, 1.30, 1.86, 0.96, 3, 0.16)
    id_plate(m, 0.28, 1.86, 0.80)
    pipe(m, [(2.62, 0.34), (2.62, 0.90), (2.28, 0.90)], 0.74, 0.028)
    ladder(m, 0.26, 1.42, 0.07, 1.28)
    rivets(m, shrink(base, 0.016), 1.235)
    grime(m, 0.44, 1.86, 0.07, 0.42, 0.12)
    grime(m, 1.28, 1.86, 0.07, 0.32, 0.09)
    grime(m, 2.06, 1.86, 0.07, 0.38, 0.11)
    rust_patch(m, 2.10, 1.86, 0.52, 0.22, 0.07)
    rust_patch(m, 0.48, 1.86, 0.60, 0.15, 0.05)
    streak_x(m, 2.78, 0.96, 0.07, 0.40, 0.13)
    barrel(m, 0.30, 2.12, 0.0)
    crate(m, 0.22, 1.96, 0.0, 0.15)
    bush(m, 2.88, 2.10, 0.10)
    return m




def bunker() -> Model:
    """机枪碉堡（1×1）：矮胖混凝土掩体 + 低矮射击孔 + 沙袋 + 屋顶矮机枪。"""
    m = Model()
    base = rect(0.06, 0.06, 0.94, 0.94)
    plinth(m, base, 0.05, 0.04)
    # 压低成矮胖掩体：墙身只到 0.34，顶盖+女儿墙约 0.44。
    m.taper(base, 0.05, 0.34, 0.10, "conc")
    trim(m, base, 0.26, 0.05, 0.02, "faction")
    slab = roof_slab(m, base, 0.34, 0.04, 0.09, "conc_l")
    parapet(m, slab, 0.38, 0.055, 0.045, "conc")
    # 低矮射击孔：正面 (+y) 与 侧面 (+x)
    m.box([0.26, 0.94, 0.13], [0.74, 0.965, 0.22], "black")
    m.box([0.94, 0.28, 0.13], [0.965, 0.72, 0.22], "black")
    m.box([0.24, 0.94, 0.22], [0.76, 0.972, 0.26], "steel_d")
    m.box([0.94, 0.26, 0.22], [0.972, 0.74, 0.26], "steel_d")
    # 沙袋工事
    sandbag_wall(m, 0.10, 0.04, 0.90, 0.0, 2)
    # 屋顶矮机枪（不再高耸，总高控制在 0.475 内）
    m.cyl(0.46, 0.46, 0.10, 0.38, 0.42, "steel_d", 10)
    m.box([0.38, 0.38, 0.42], [0.54, 0.54, 0.47], "steel")
    m.box([0.60, 0.45, 0.43], [0.88, 0.49, 0.465], "steel_d")
    m.box([0.86, 0.435, 0.425], [0.92, 0.505, 0.475], "black")
    rivets(m, shrink(base, 0.02), 0.24)
    grime(m, 0.20, 0.94, 0.05, 0.18, 0.10)
    hazard(m, 0.62, 0.945, 0.86, 0.965, 0.08, 0.125, 4)
    return m


def anti_tank_turret() -> Model:
    """反坦克炮塔（1×1）：加高混凝土炮座 + 高置旋转炮塔 + 长炮管（+x 朝向）。"""
    m = Model()
    base = rect(0.15, 0.18, 0.85, 0.82)
    plinth(m, base, 0.05, 0.05)
    m.taper(base, 0.05, 0.38, 0.10, "conc")
    trim(m, base, 0.28, 0.05, 0.02, "faction")
    # 加高的炮座 + 旋转炮塔（顶高 0.76，明显高于碉堡）
    m.prism(ngon(0.50, 0.50, 0.30, 8), 0.38, 0.46, "steel_d")
    m.prism(ngon(0.50, 0.50, 0.27, 8), 0.46, 0.48, "steel")
    m.prism(ngon(0.50, 0.50, 0.26, 8), 0.48, 0.66, "roof")
    m.prism(ngon(0.50, 0.50, 0.20, 8), 0.66, 0.72, "steel")
    m.prism(ngon(0.50, 0.50, 0.15, 8), 0.72, 0.76, "faction")
    # 防盾 + 长炮管（保持在 1×1 占地内）
    m.box([0.40, 0.27, 0.48], [0.66, 0.315, 0.68], "steel_d")
    m.box([0.40, 0.685, 0.48], [0.66, 0.73, 0.68], "steel_d")
    m.box([0.62, 0.455, 0.53], [0.86, 0.545, 0.61], "steel")
    m.box([0.84, 0.44, 0.51], [0.95, 0.56, 0.63], "steel_b")
    m.box([0.93, 0.46, 0.535], [1.00, 0.54, 0.605], "black")
    # 弹药箱 / 沙袋
    crate(m, 0.14, 0.74, 0.0, 0.12)
    sandbag_wall(m, 0.12, 0.12, 0.44, 0.0, 2)
    rivets(m, shrink(base, 0.025), 0.24)
    grime(m, 0.28, 0.82, 0.05, 0.24, 0.10)
    return m


# ---------------------------------------------------------------- 单位

def tracks(m: Model, x0, x1, y_out, frame: int, w=0.12, mat="steel_d"):
    """履带总成：导轨 + 负重轮 + 错位履刺（frame 推进齿位）。"""
    for sy in (-y_out, y_out - w):
        m.box([x0, sy, 0.0], [x1, sy + w, 0.13], "steel_d")
        m.box([x0 + 0.01, sy + 0.005, 0.115], [x1 - 0.01, sy + w - 0.005, 0.155], "steel_b")
        # 负重轮
        n_wheel = max(3, int((x1 - x0) / 0.19))
        for i in range(n_wheel):
            cx = x0 + 0.14 + i * (x1 - x0 - 0.24) / max(1, n_wheel - 1)
            m.cyl(cx, sy + w / 2, 0.075, 0.015, 0.04, "steel", 8)
            m.cyl(cx, sy + w / 2, 0.035, 0.04, 0.05, "steel_d", 6)
        # 履刺（错位）
        for i in range(7):
            bx = x0 + 0.04 + i * (x1 - x0 - 0.10) / 7 + 0.018 * (frame % 4)
            if (i + frame) % 2 == 0:
                m.box([bx, sy - 0.008, 0.02], [bx + 0.06, sy + w + 0.008, 0.125], "steel")


def miner(frame: int = 0) -> Model:
    """采矿车（1×1）：履带底盘 + 前置驾驶室 + 后置矿石货斗（+x = 车头）。"""
    m = Model()
    tracks(m, 0.02, 0.98, 0.32, frame)
    # 底盘
    m.prism([(0.06, -0.24), (0.94, -0.24), (0.94, 0.24), (0.06, 0.24)], 0.13, 0.20, "steel_d")
    # 驾驶室（车头）
    m.prism([(0.64, -0.23), (0.93, -0.23), (0.93, 0.23), (0.64, 0.23)], 0.20, 0.48, "faction")
    m.box([0.66, -0.20, 0.48], [0.94, 0.02, 0.52], "steel_d")     # 顶盖
    m.box([0.93, -0.18, 0.31], [0.945, 0.04, 0.44], "glass")      # 前风挡
    m.box([0.70, -0.235, 0.33], [0.88, -0.22, 0.44], "glass")     # 侧窗
    m.box([0.93, -0.06, 0.21], [0.965, 0.06, 0.27], "steel_b")    # 车灯
    # 货斗（车尾）+ 矿石
    m.prism([(0.04, -0.28), (0.62, -0.28), (0.62, 0.28), (0.04, 0.28)], 0.13, 0.32, "steel")
    for i in range(4):
        x = 0.09 + i * 0.14
        m.box([x, -0.265, 0.32], [x + 0.06, 0.265, 0.355], "steel_d")
    m.prism([(0.07, -0.245), (0.60, -0.245), (0.60, 0.245), (0.07, 0.245)], 0.32, 0.41, "roof_d")
    for i in range(4):
        x = 0.11 + i * 0.12
        m.box([x, -0.19 + 0.02 * i, 0.40], [x + 0.09, 0.04 + 0.03 * i, 0.47], "hazard" if i % 2 else "rust")
    # 排气管 + 侧裙危险条
    m.box([0.60, 0.20, 0.16], [0.645, 0.25, 0.50], "steel_d")
    m.box([0.595, 0.19, 0.48], [0.65, 0.26, 0.52], "black")
    hazard(m, 0.06, 0.285, 0.60, 0.305, 0.16, 0.26, 6)
    hazard(m, 0.06, -0.305, 0.60, -0.285, 0.16, 0.26, 6)
    return m


def mcv(frame: int = 0) -> Model:
    """基地车（2×2）：重载履带底盘 + 驾驶室（车头）+ 折叠建造臂 + 打包的建造厂底板。

    +x = 车头：驾驶室在最前端（x 1.26..1.90、风挡在 +x 面），
    折叠臂从驾驶室后方伸向车尾，压着打包好的建造厂钢板。
    """
    m = Model()
    tracks(m, 0.06, 1.94, 0.92, frame, w=0.18)
    # 底盘
    m.prism([(0.08, -0.72), (1.92, -0.72), (1.92, 0.72), (0.08, 0.72)], 0.14, 0.34, "steel_d")
    # 驾驶室（车头）
    m.prism([(1.26, -0.70), (1.62, -0.70), (1.66, -0.58), (1.66, 0.58), (1.62, 0.70), (1.26, 0.70)],
            0.34, 0.95, "faction")
    m.box([1.28, -0.62, 0.95], [1.88, 0.62, 1.00], "steel_d")      # 车顶
    m.box([1.66, -0.56, 0.62], [1.675, 0.56, 0.88], "glass")       # 前风挡
    m.box([1.34, -0.715, 0.60], [1.60, -0.70, 0.86], "glass")      # 侧窗
    m.box([1.34, 0.70, 0.60], [1.60, 0.715, 0.86], "glass")
    m.box([1.88, -0.70, 0.40], [1.925, -0.58, 0.50], "steel_b")    # 前灯
    m.box([1.88, 0.58, 0.40], [1.925, 0.70, 0.50], "steel_b")
    m.box([1.60, -0.72, 0.36], [1.66, 0.72, 0.44], "steel_b")      # 前保险杠
    # 设备舱
    m.prism([(0.92, -0.68), (1.26, -0.68), (1.26, 0.68), (0.92, 0.68)], 0.34, 0.80, "conc_l")
    m.box([0.94, -0.66, 0.80], [1.24, 0.66, 0.84], "roof")
    for i in range(3):
        m.box([0.96 + i * 0.09, -0.72, 0.42], [1.03 + i * 0.09, -0.68, 0.60], "black")
        m.box([0.96 + i * 0.09, 0.68, 0.42], [1.03 + i * 0.09, 0.72, 0.60], "black")
    # 打包的建造厂底板（车尾一叠钢板）
    m.box([0.10, -0.70, 0.34], [0.92, 0.70, 0.42], "steel_d")
    m.box([0.14, -0.66, 0.42], [0.88, 0.66, 0.48], "steel")
    m.box([0.18, -0.62, 0.48], [0.84, 0.62, 0.53], "conc")
    hazard(m, 0.10, 0.706, 0.92, 0.726, 0.34, 0.40, 6)
    hazard(m, 0.10, -0.726, 0.92, -0.706, 0.34, 0.40, 6)
    m.box([0.10, -0.66, 0.36], [0.14, 0.66, 0.46], "faction")       # 尾端阵营色
    # 折叠建造臂：立柱在设备舱顶，臂伸向车尾压着底板
    m.box([1.14, -0.12, 1.00], [1.28, 0.12, 1.16], "steel")         # 回转座
    m.box([0.30, -0.08, 1.10], [1.34, 0.08, 1.20], "steel_b")       # 平放主臂
    m.box([0.36, -0.09, 1.20], [1.24, 0.09, 1.24], "steel_d")       # 臂上盖板
    m.box([0.24, -0.09, 1.10], [0.34, 0.09, 1.34], "steel")         # 臂头
    m.box([0.26, -0.05, 0.98], [0.30, 0.05, 1.12], "steel_d")       # 吊索
    m.box([0.20, -0.10, 0.90], [0.36, 0.10, 0.99], "steel_b")       # 吊钩块
    m.box([1.08, -0.05, 0.62], [1.16, 0.05, 1.14], "steel_d")       # 支撑杆
    ladder(m, 0.92, -0.80, 0.34, 0.80)
    return m


def infantry(frame: int = 0) -> Model:
    """步兵（1×1）：大头 + 大盔 + 粗腿，4 帧行走摆动。

    1 格只有 64×32 px，真人比例在精灵里就是一坨色块 —— 这里**刻意夸张**：
    总高 ~0.62 格（≈34px）、头盔直径 0.17 格（≈8px）、上身加宽，
    靠剪影和明暗读「这是个人」，而不是靠细节。
    """
    m = Model()
    swing = [0.0, 0.06, 0.0, -0.06][frame % 4]
    bob = [0.0, 0.015, 0.0, 0.015][frame % 4]
    z = bob
    cx, cy = 0.5, 0.0
    # 腿（两条粗腿 + 靴子，交替前后）
    for side, s in ((-1, swing), (1, -swing)):
        y = side * 0.062
        m.box([cx - 0.042 + s, y - 0.040, z], [cx + 0.042 + s, y + 0.040, z + 0.24], "steel")
        m.box([cx - 0.055 + s, y - 0.048, z], [cx + 0.070 + s, y + 0.048, z + 0.06], "black")
    # 腰带
    m.box([cx - 0.060, cy - 0.072, z + 0.215], [cx + 0.060, cy + 0.072, z + 0.265], "steel_d")
    # 躯干（阵营色）
    m.prism([(cx - 0.072, cy - 0.082), (cx + 0.072, cy - 0.082), (cx + 0.072, cy + 0.082), (cx - 0.072, cy + 0.082)],
            z + 0.255, z + 0.455, "faction")
    # 防弹背心 + 肩带
    m.box([cx - 0.078, cy - 0.088, z + 0.295], [cx + 0.078, cy + 0.088, z + 0.412], "steel")
    m.box([cx - 0.072, cy - 0.090, z + 0.400], [cx + 0.072, cy + 0.090, z + 0.440], "steel_b")
    # 背包（车尾 = -x 侧）
    m.box([cx - 0.104, cy - 0.048, z + 0.275], [cx - 0.064, cy + 0.048, z + 0.440], "roof_d")
    # 脖子 + 大头盔（盔檐一圈更亮，远处也能读出「头」）
    m.cyl(cx, cy, 0.062, z + 0.450, z + 0.500, "steel_d", 10)
    m.cyl(cx, cy, 0.085, z + 0.495, z + 0.598, "faction", 10)
    m.cyl(cx, cy, 0.093, z + 0.552, z + 0.582, "faction_l", 12)
    m.cyl(cx, cy, 0.056, z + 0.598, z + 0.622, "faction_l", 10)
    # 面罩（+x 面暗带）
    m.box([cx + 0.072, cy - 0.058, z + 0.508], [cx + 0.084, cy + 0.058, z + 0.552], "black")
    # 手臂
    m.box([cx + 0.052, cy - 0.108, z + 0.285], [cx + 0.108, cy - 0.056, z + 0.435], "faction_l")
    m.box([cx + 0.052, cy + 0.056, z + 0.285], [cx + 0.108, cy + 0.108, z + 0.435], "faction")
    # 短步枪（端在身前）
    m.box([cx + 0.085, cy - 0.078, z + 0.330], [cx + 0.235, cy - 0.046, z + 0.362], "steel_d")
    m.box([cx + 0.235, cy - 0.072, z + 0.336], [cx + 0.266, cy - 0.050, z + 0.356], "black")
    m.box([cx + 0.112, cy - 0.074, z + 0.298], [cx + 0.150, cy - 0.050, z + 0.336], "steel")
    return m


# ---------------------------------------------------------------- 条目表

# key: (builder, kind, footprint, frames, zstretch, xy) —— xy = 平面轮廓绕占地中心缩放，
# 让建筑更贴满自己的格子（程序化美术的旧比例偏小，摆进游戏显得缩手缩脚）。
ITEMS = OrderedDict([
    ("conyard",     (conyard,     "building", (3, 2), 1, 1.5, 1.10)),
    ("power_plant", (None,        "building", (2, 2), 1, 1.5, 1.00)),
    ("refinery",    (refinery,    "building", (3, 2), 1, 1.5, 1.08)),
    ("barracks",    (barracks,    "building", (2, 2), 1, 1.5, 1.12)),
    ("war_factory", (war_factory, "building", (3, 2), 1, 1.5, 1.10)),
    ("miner",       (miner,       "unit",     (1, 1), 4, 1.3, 1.00)),
    ("mcv",         (mcv,         "unit",     (2, 2), 4, 1.3, 1.00)),
    ("infantry",    (infantry,    "unit",     (1, 1), 4, 1.42, 1.06)),
    ("bunker",            (bunker,            "building", (1, 1), 1, 1.5, 1.08)),
    ("anti_tank_turret",  (anti_tank_turret,  "building", (1, 1), 1, 1.5, 1.08)),
])
# 坦克不在本脚本里重建：沿用 out/blender_sample_v2 的既有烘焙（车体/炮塔分层）。
LEGACY = {"tank", "power_plant"}


# ---------------------------------------------------------------- Blender 场景

def setup_scene(res: int = 768) -> None:
    bpy.ops.wm.read_factory_settings(use_empty=True)
    sc = bpy.context.scene
    sc.render.engine = "BLENDER_EEVEE"
    sc.render.resolution_x = res
    sc.render.resolution_y = res
    sc.render.resolution_percentage = 100
    sc.render.film_transparent = True
    sc.render.image_settings.file_format = "PNG"
    sc.render.image_settings.color_mode = "RGBA"
    sc.render.image_settings.color_depth = "8"
    sc.view_settings.view_transform = "Standard"
    sc.view_settings.look = "None"
    ee = sc.eevee
    ee.taa_render_samples = 32
    ee.use_shadows = True
    ee.use_raytracing = False
    ee.use_fast_gi = True

    world = bpy.data.worlds.new("World")
    sc.world = world
    world.use_nodes = True
    bg = world.node_tree.nodes["Background"]
    bg.inputs[0].default_value = (0.19, 0.21, 0.24, 1.0)
    bg.inputs[1].default_value = 0.42

    cam_data = bpy.data.cameras.new("IsoCam")
    cam_data.type = "ORTHO"
    cam_data.clip_start = 0.1
    cam_data.clip_end = 100.0
    cam = bpy.data.objects.new("IsoCam", cam_data)
    cam.location = (4.6, 4.6, 2.457)
    sc.collection.objects.link(cam)
    sc.camera = cam
    # 与 sample_v2.blend 一致：相机用 Track To 锁死看向原点（方位 45°、仰角 20.7°）
    target = bpy.data.objects.new("Target", None)
    target.empty_display_size = 0.3
    target.location = (0.0, 0.0, 0.0)
    sc.collection.objects.link(target)
    con = cam.constraints.new("TRACK_TO")
    con.target = target
    con.track_axis = "TRACK_NEGATIVE_Z"
    con.up_axis = "UP_Y"

    def area(name, energy, size, loc, color):
        d = bpy.data.lights.new(name, "AREA")
        d.energy = energy
        d.size = size
        d.color = color
        o = bpy.data.objects.new(name, d)
        o.location = loc
        sc.collection.objects.link(o)
        return o

    area("Key", 700.0, 4.0, (3.4, -3.6, 6.0), (1.0, 0.96, 0.90))
    area("Fill", 300.0, 5.0, (-3.6, 4.0, 3.2), (0.72, 0.82, 1.0))
    area("Rim", 190.0, 3.2, (0.0, 0.0, 7.2), (1.0, 0.90, 0.78))
    sun_d = bpy.data.lights.new("Sun", "SUN")
    sun_d.energy = 0.85
    sun_d.angle = 0.2443
    sun = bpy.data.objects.new("Sun", sun_d)
    sun.location = (-3.0, -3.0, 6.0)
    sun.rotation_euler = (0.8727, 0.0, -0.6981)
    sc.collection.objects.link(sun)


class SceneBuilder:
    def __init__(self):
        self.mats_by_seat: dict[int, dict[str, bpy.types.Material]] = {}
        self.collection = bpy.data.collections.new("Models")
        bpy.context.scene.collection.children.link(self.collection)
        self.roots: list[bpy.types.Object] = []

    def materials(self, seat: int):
        if seat not in self.mats_by_seat:
            self.mats_by_seat[seat] = build_materials(seat)
        return self.mats_by_seat[seat]

    def clear(self):
        for ob in list(self.collection.objects):
            bpy.data.objects.remove(ob, do_unlink=True)
        self.roots = []
        for me in list(bpy.data.meshes):
            if me.users == 0:
                bpy.data.meshes.remove(me)

    def emit(self, model: Model, name: str, seat: int, zstretch: float, offset, rot_z=0.0):
        mats = self.materials(seat)
        root = bpy.data.objects.new(name, None)
        root.empty_display_size = 0.2
        root.scale = (1.0, 1.0, zstretch)
        root.rotation_euler = (0.0, 0.0, rot_z)
        self.collection.objects.link(root)
        for mat_key, faces in model.faces.items():
            verts = []
            face_idx = []
            for f in faces:
                base = len(verts)
                # 锚点搬到原点：旋转（8 方向）才是绕占地中心转
                verts.extend((x + offset[0], y + offset[1], z) for (x, y, z) in f)
                face_idx.append(list(range(base, base + len(f))))
            me = bpy.data.meshes.new(f"{name}_{mat_key}")
            me.from_pydata(verts, [], face_idx)
            bm = bmesh.new()
            bm.from_mesh(me)
            bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
            bm.to_mesh(me)
            bm.free()
            me.validate()
            ob = bpy.data.objects.new(f"{name}_{mat_key}", me)
            ob.data.materials.append(mats[mat_key])
            self.collection.objects.link(ob)
            ob.parent = root
        self.roots.append(root)
        return root


def model_offset(kind: str, fw: int, fh: int) -> tuple[float, float]:
    """把建模坐标搬到「锚点 = 占地中心」：建筑占 [0,fw]×[0,fh]，单位占 [0,fw] 且 y 已对称。"""
    return (-fw / 2.0, -fh / 2.0) if kind == "building" else (-fw / 2.0, 0.0)


def fit_ortho(model: Model, kind: str, fw: int, fh: int, zstretch: float = 1.0, margin: float = 1.10) -> float:
    """按模型的屏幕包围盒收紧正交尺度（越大越糊，越紧越锐）。

    相机右/上向量取自 sample_v2.blend 的实际朝向（方位 45°、仰角 20.7°）：
        right = (-0.7071, 0.7071, 0)      up = (-0.2498, -0.2498, 0.9355)
    `zstretch` 必须传 —— 纵轴预拉伸会实打实抬高屏幕包围盒；
    8 个朝向都要算：单位绕 Z 转 45° 后屏幕横向包围盒会变宽（漏算会裁边）。
    """
    off = model_offset(kind, fw, fh)
    pts = []
    for faces in model.faces.values():
        for f in faces:
            pts.extend((x + off[0], y + off[1], z * zstretch) for (x, y, z) in f)
    worst = 0.0
    for deg in range(0, 360, 45):
        c = math.cos(math.radians(deg))
        sn = math.sin(math.radians(deg))
        for (x, y, z) in pts:
            px = x * c - y * sn
            py = x * sn + y * c
            worst = max(worst, abs(-0.7071 * px + 0.7071 * py), abs(-0.2498 * px - 0.2498 * py + 0.9355 * z))
    return max(0.3, 2.0 * margin * worst)


def render_to(path: str) -> None:
    sc = bpy.context.scene
    sc.render.filepath = path
    bpy.ops.render.render(write_still=True)


def write_render_json(out_root: str, key: str, cam, args, dirs: int, frames: int) -> None:
    """把本次渲染的相机/帧信息写到资产根，`make_sprites.py` 靠它换算比例。"""
    import json

    fn, kind, fp, _, zs, xy = ITEMS[key]
    data = {
        "item": key,
        "kind": kind,
        "footprint": list(fp),
        "dirs": dirs,
        "frames": frames,
        "res": args.res,
        "ortho": round(cam.data.ortho_scale, 6),
        "zstretch": zs,
        "xy_scale": xy,
        "camera": {
            "loc": [4.6, 4.6, 2.457],
            "azimuth_deg": 45.0,
            "elevation_deg": 20.685,
            "right": [-0.7071, 0.7071, 0.0],
            "up": [-0.2498, -0.2498, 0.9355],
            "mirror": True,
        },
    }
    path = os.path.join(out_root, key, "render.json")
    with open(path, "w", encoding="utf-8") as f:
        json.dump(data, f, indent=2, ensure_ascii=False)
        f.write("\n")


def cmd_list() -> None:
    for key, (fn, kind, fp, frames, zs, xy) in ITEMS.items():
        tag = "legacy" if key in LEGACY else ("building" if kind == "building" else f"unit x{frames}f")
        print(f"{key:12s} {tag:12s} footprint={fp} zstretch={zs}")


def cmd_build(args) -> None:
    setup_scene(args.res)
    sb = SceneBuilder()
    seats = range(8) if args.faction == "all" else [int(args.faction)]
    keys = list(ITEMS) if args.item == "all" else [args.item]
    cam = bpy.data.objects["IsoCam"]
    for key in keys:
        fn, kind, fp, frames, zs, xy = ITEMS[key]
        if key in LEGACY or fn is None:
            print(f"skip {key} (legacy bake)")
            continue
        for seat in seats:
            outdir = os.path.join(args.out, key, f"f{seat}")
            os.makedirs(outdir, exist_ok=True)
            if kind == "building":
                model = fn()
                model.scale_xy(xy, fp[0] / 2.0, fp[1] / 2.0)
                cam.data.ortho_scale = fit_ortho(model, kind, *fp, zs) if args.auto_ortho else args.ortho
                sb.clear()
                sb.emit(model, key, seat, zs, model_offset(kind, *fp))
                render_to(os.path.join(outdir, "building.png"))
                write_render_json(args.out, key, cam, args, 1, 1)
                print(f"  {key} f{seat} ortho={cam.data.ortho_scale:.2f}")
            else:
                dirs = 8 if args.dirs == "all" else int(args.dirs)
                fr = range(frames) if args.frames == "all" else [int(args.frames)]
                # 先建一次拿 ortho（旋转不改变包围盒，取各帧上限）
                def build(fr):
                    mdl = fn(fr)
                    mdl.scale_xy(xy, fp[0] / 2.0, 0.0)
                    return mdl

                if args.auto_ortho:
                    cam.data.ortho_scale = max(fit_ortho(build(f), kind, *fp, zs) for f in range(frames))
                else:
                    cam.data.ortho_scale = args.ortho
                for d in range(dirs):
                    for f in fr:
                        sb.clear()
                        sb.emit(build(f), f"{key}_d{d}_f{f}", seat, zs,
                                model_offset(kind, *fp), rot_z=math.radians(45 * d))
                        render_to(os.path.join(outdir, f"body_d{d}_f{f}.png"))
                write_render_json(args.out, key, cam, args, dirs, len(list(fr)))
                print(f"  {key} f{seat} dirs={dirs} frames={len(list(fr))} ortho={cam.data.ortho_scale:.2f}")
    if args.save_blend:
        os.makedirs(os.path.dirname(args.save_blend), exist_ok=True)
        bpy.ops.wm.save_as_mainfile(filepath=args.save_blend)
        print(f"saved {args.save_blend}")


def main() -> None:
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    ap = argparse.ArgumentParser()
    ap.add_argument("--list", action="store_true")
    ap.add_argument("--item", default="all")
    ap.add_argument("--faction", default="all")
    ap.add_argument("--dirs", default="all")
    ap.add_argument("--frames", default="all")
    ap.add_argument("--out", default=os.path.join(ROOT, "out/blender_models/raw"))
    ap.add_argument("--res", type=int, default=768)
    ap.add_argument("--ortho", type=float, default=7.0)
    ap.add_argument("--auto-ortho", action="store_true", default=True)
    ap.add_argument("--no-auto-ortho", dest="auto_ortho", action="store_false")
    ap.add_argument("--save-blend", default=os.path.join(ROOT, "out/blender_models/models.blend"))
    args = ap.parse_args(argv)
    if args.list:
        cmd_list()
        return
    cmd_build(args)


if __name__ == "__main__":
    main()
