//! `mapgen` 单测：确定性、点对称、地形比例。矿田/出生点见 Task 3。

use engine::mapgen::{generate, MapGenParams};
use engine::ruleset::Ruleset;
use engine::MapData;

fn rules() -> Ruleset {
    Ruleset::from_toml(include_str!("../../../../data/factions/first.toml")).expect("规则表")
}

fn gen(seed: u64) -> MapData {
    generate(&MapGenParams { seed, ..Default::default() }, &rules()).expect("生成")
}

#[test]
fn same_seed_same_hash_different_seed_differs() {
    let a = gen(7);
    let b = gen(7);
    assert_eq!(a.hash(), b.hash());
    assert_ne!(a.hash(), gen(8).hash());
}

#[test]
fn terrain_is_point_symmetric_and_within_budgets() {
    for seed in 1..=100u64 {
        let m = gen(seed);
        assert_eq!((m.w, m.h), (64, 64));
        for y in 0..m.h as i64 {
            for x in 0..m.w as i64 {
                let i = (y * m.w as i64 + x) as usize;
                let j = ((m.h as i64 - 1 - y) * m.w as i64 + (m.w as i64 - 1 - x)) as usize;
                assert_eq!(m.walk[i], m.walk[j], "walk 不对称 seed={seed} ({x},{y})");
                assert_eq!(m.build[i], m.build[j], "build 不对称 seed={seed}");
                assert_eq!(m.ore[i], m.ore[j], "ore 不对称 seed={seed}");
            }
        }
        let walk = m.walk.iter().filter(|&&v| v == 1).count() as f64 / (64.0 * 64.0);
        let build = m.build.iter().filter(|&&v| v == 1).count() as f64 / (64.0 * 64.0);
        assert!((0.80..=0.93).contains(&walk), "walk {walk} seed={seed}");
        assert!((0.75..=0.92).contains(&build), "build {build} seed={seed}");
        assert_eq!(m.walk.len(), 64 * 64);
    }
}

// ===========================================================================
// Task 3：矿田 / 出生点 / 连通性 / 数据根装载
// ===========================================================================

fn footprint(r: &Ruleset) -> (i32, i32) {
    let def = r.items.get(&1).expect("MCV 条目");
    (def.footprint.0 as i32, def.footprint.1 as i32)
}

/// 点对称 + 两席初始实体镜像。
fn mirrored(m: &MapData) -> bool {
    for y in 0..m.h as i64 {
        for x in 0..m.w as i64 {
            let i = (y * m.w as i64 + x) as usize;
            let j = ((m.h as i64 - 1 - y) * m.w as i64 + (m.w as i64 - 1 - x)) as usize;
            if m.walk[i] != m.walk[j] || m.build[i] != m.build[j] || m.ore[i] != m.ore[j] {
                return false;
            }
        }
    }
    if m.initial.len() != 2 {
        return false;
    }
    let (fw, fh) = footprint(&rules());
    let (a, b) = (&m.initial[0], &m.initial[1]);
    a.owner == 0
        && b.owner == 1
        && a.item == b.item
        && b.at.x == m.w as i32 - fw - a.at.x
        && b.at.y == m.h as i32 - fh - a.at.y
}

/// 席 0 锚点能否 4 邻洪泛到席 1 锚点。
fn starts_connected(m: &MapData) -> bool {
    let (w, h) = (m.w as i64, m.h as i64);
    let (a, b) = (&m.initial[0], &m.initial[1]);
    let start = (a.at.y as i64 * w + a.at.x as i64) as usize;
    let target = (b.at.y as i64 * w + b.at.x as i64) as usize;
    if m.walk[start] != 1 {
        return false;
    }
    let mut seen = vec![false; (w * h) as usize];
    let mut stack = vec![start];
    seen[start] = true;
    while let Some(idx) = stack.pop() {
        if idx == target {
            return true;
        }
        let (x, y) = (idx as i64 % w, idx as i64 / w);
        for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
            if nx < 0 || ny < 0 || nx >= w || ny >= h {
                continue;
            }
            let ni = (ny * w + nx) as usize;
            if !seen[ni] && m.walk[ni] == 1 {
                seen[ni] = true;
                stack.push(ni);
            }
        }
    }
    false
}

#[test]
fn generated_maps_validate_and_are_connected() {
    for seed in 1..=100u64 {
        let m = gen(seed);
        engine::validate_map(&m, &rules()).unwrap_or_else(|e| panic!("seed={seed}: {e}"));
        assert_eq!(m.initial.len(), 2);
        assert!(mirrored(&m), "初始实体不镜像 seed={seed}");
        assert!(starts_connected(&m), "双方不连通 seed={seed}");
    }
}

#[test]
fn ore_budget_and_proximity() {
    for seed in 1..=100u64 {
        let m = gen(seed);
        let total: u64 = m.ore.iter().map(|&v| v as u64).sum();
        assert!(total >= 400_000, "矿量 {total} seed={seed}");
        for e in &m.initial {
            let near = (0..m.h as i32).any(|y| (0..m.w as i32).any(|x| {
                m.ore[(y as usize) * m.w as usize + x as usize] > 0
                    && (x - e.at.x).abs() + (y - e.at.y).abs() <= 12
            }));
            assert!(near, "席位 {} 出生 12 格内无矿 seed={seed}", e.owner);
        }
    }
}

#[test]
fn generated_toml_loads_at_data_root() {
    // 模拟菜单落盘位置：<root>/maps/gen_*.toml + <root>/factions/first.toml
    let root = std::env::temp_dir().join(format!("mapgen-test-{}", std::process::id()));
    std::fs::create_dir_all(root.join("maps")).expect("建目录");
    std::fs::create_dir_all(root.join("factions")).expect("建目录");
    std::fs::write(
        root.join("factions/first.toml"),
        include_str!("../../../../data/factions/first.toml"),
    )
    .expect("写规则表");
    let m = gen(3);
    let path = root.join("maps/gen_test.toml");
    std::fs::write(&path, m.to_toml("gen_test")).expect("写地图");
    let (loaded, _rules) = engine::load_data(&path).expect("生成图必须能被 load_data 装载");
    assert_eq!(loaded.hash(), m.hash());
}
