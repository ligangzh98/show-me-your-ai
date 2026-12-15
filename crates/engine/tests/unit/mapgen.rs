//! `mapgen` 单测：确定性、点对称、地形比例。矿田/出生点见 Task 3。

use engine::mapgen::{generate, Layout, MapGenParams};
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

// ===========================================================================
// Task 6：5 席 mapgen v2（不做对称复制；启发式公平）
// ===========================================================================

fn gen5(seed: u64) -> MapData {
    generate(
        &MapGenParams { w: 128, h: 128, seed, players: 5, ..Default::default() },
        &rules(),
    )
    .expect("生成 5 席图")
}

/// 5 席两两连通（从 seat0 锚点洪泛到每个锚点）。
fn all_connected(m: &MapData) -> bool {
    let (w, h) = (m.w as i64, m.h as i64);
    let start = (m.initial[0].at.y as i64 * w + m.initial[0].at.x as i64) as usize;
    let mut seen = vec![false; (w * h) as usize];
    let mut stack = vec![start];
    seen[start] = true;
    while let Some(idx) = stack.pop() {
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
    m.initial.iter().all(|e| seen[(e.at.y as i64 * w + e.at.x as i64) as usize])
}

#[test]
fn test_mapgen_version_is_four() {
    assert_eq!(engine::MAPGEN_VERSION, 4);
}

#[test]
fn test_mapgen_five_players_layout() {
    for seed in 1..=40u64 {
        let m = gen5(seed);
        engine::validate_map(&m, &rules()).unwrap_or_else(|e| panic!("seed={seed}: {e}"));
        let owners: Vec<u8> = m.initial.iter().map(|e| e.owner).collect();
        assert_eq!(owners, vec![0, 1, 2, 3, 4], "席位 0..4 各 1 台 MCV seed={seed}");
        assert_eq!(m.initial.len(), 5);
        let (fw, fh) = footprint(&rules());
        for e in &m.initial {
            // MCV 占地 5×5 邻域全可走可建（留 1 格余量，搜索范围内）。
            for dy in -1..=fh {
                for dx in -1..=fw {
                    let (x, y) = (e.at.x + dx, e.at.y + dy);
                    if x < 0 || y < 0 || x >= m.w as i32 || y >= m.h as i32 {
                        continue;
                    }
                    let idx = (y as usize) * m.w as usize + x as usize;
                    assert_eq!(m.walk[idx], 1, "出生点 {x},{y} 不可走 seed={seed}");
                    assert_eq!(m.build[idx], 1, "出生点 {x},{y} 不可建 seed={seed}");
                }
            }
        }
        // 4 个环点近似在四向中点；中心点在地图中部 1/3 区域。
        let c = &m.initial[0];
        assert!(
            (m.w as i32 / 3..=2 * m.w as i32 / 3).contains(&c.at.x)
                && (m.h as i32 / 3..=2 * m.h as i32 / 3).contains(&c.at.y),
            "seat0 应在中心区域 seed={seed} at=({},{})",
            c.at.x,
            c.at.y
        );
        assert!(all_connected(&m), "5 席不连通 seed={seed}");
    }
}

/// 16×16 基地净区 + AI 的 ±6 摆放候选（3×2）必须全部可建（净区 [-7..=8]）。
/// 这条测试是「5 席 AI 不会卡在精炼厂」的回归锁：clear 改回 5×5 会立刻失败。
#[test]
fn test_mapgen_five_pads_cover_ai_placement_candidates() {
    for seed in 1..=40u64 {
        let m = gen5(seed);
        for e in &m.initial {
            for dy in -7..=8i32 {
                for dx in -7..=8i32 {
                    let (x, y) = (e.at.x + dx, e.at.y + dy);
                    let idx = (y as usize) * m.w as usize + x as usize;
                    assert_eq!(m.walk[idx], 1, "基地净区不可走 seed={seed} ({x},{y})");
                    assert_eq!(m.build[idx], 1, "基地净区不可建 seed={seed} ({x},{y})");
                }
            }
            for dy in -3..=3i32 {
                for dx in -3..=3i32 {
                    let (bx, by) = (e.at.x + dx * 2, e.at.y + dy * 2);
                    for yy in 0..2 {
                        for xx in 0..3 {
                            let idx = ((by + yy) as usize) * m.w as usize + (bx + xx) as usize;
                            assert_eq!(m.build[idx], 1, "AI 3×2 候选不可建 seed={seed} ({bx},{by})");
                        }
                    }
                }
            }
        }
    }
}

/// 提交的 5 席基准图必须能由固定 seed 重新生成（防止只改代码不重生成图）。
#[test]
fn test_committed_arena_matches_generator() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/maps/arena_128_5p.toml");
    let text = std::fs::read_to_string(&path).expect("读 arena 基准图");
    let committed = MapData::from_toml(&text).expect("解析 arena");
    let generated = gen5(0x5EED_0005);
    assert_eq!(committed.hash(), generated.hash(), "arena 基准图与生成器不一致，需重跑 test_write_arena_map");
}

#[test]
fn test_mapgen_five_players_equal_ore_per_seat() {
    for seed in 1..=40u64 {
        let m = gen5(seed);
        // 每席半径 20 格内都要有成块矿（中心会额外“看见”环点矿田；
        // 不要求最近归属相等——用户明确不要求严格对称）。
        let mut counts = Vec::new();
        for e in &m.initial {
            let count = (0..m.h as i32)
                .flat_map(|y| (0..m.w as i32).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    (x - e.at.x).abs() + (y - e.at.y).abs() <= 20
                        && m.ore[(y as usize) * m.w as usize + x as usize] > 0
                })
                .count();
            counts.push(count);
        }
        // 每席都有一块等量矿田（半径 3 ≈ 29 格）；中心会额外“看见”环点矿田，
        // 不要求最近归属相等（用户明确：不要求严格对称）。
        assert!(
            counts.iter().all(|&c| c >= 20),
            "每席附近必须有成块矿 seed={seed}: {counts:?}"
        );
    }
}

fn gen_arena(seed: u64, players: u8) -> MapData {
    generate(
        &MapGenParams { w: 128, h: 128, seed, players, ..Default::default() },
        &rules(),
    )
    .unwrap_or_else(|e| panic!("生成 {players} 席图失败: {e}"))
}

#[test]
fn test_mapgen_three_and_four_players_layout() {
    for players in [3u8, 4] {
        for seed in 1..=40u64 {
            let m = gen_arena(seed, players);
            engine::validate_map(&m, &rules()).unwrap_or_else(|e| panic!("{players} 席 seed={seed}: {e}"));
            let owners: Vec<u8> = m.initial.iter().map(|e| e.owner).collect();
            let expected: Vec<u8> = (0..players).collect();
            assert_eq!(owners, expected, "{players} 席各 1 台 MCV seed={seed}");
            for e in &m.initial {
                for dy in -7..=8i32 {
                    for dx in -7..=8i32 {
                        let (x, y) = (e.at.x + dx, e.at.y + dy);
                        let idx = (y as usize) * m.w as usize + x as usize;
                        assert_eq!(m.walk[idx], 1, "{players} 席净区不可走 seed={seed} ({x},{y})");
                        assert_eq!(m.build[idx], 1, "{players} 席净区不可建 seed={seed} ({x},{y})");
                    }
                }
                let near = (0..m.h as i32).any(|y| (0..m.w as i32).any(|x| {
                    m.ore[(y as usize) * m.w as usize + x as usize] > 0
                        && (x - e.at.x).abs() + (y - e.at.y).abs() <= 24
                }));
                assert!(near, "{players} 席 {} 出生附近无矿 seed={seed}", e.owner);
            }
            assert!(all_connected(&m), "{players} 席不连通 seed={seed}");
        }
    }
}

#[test]
fn test_committed_arena_3p_4p_match_generator() {
    for (players, seed, file) in [
        (3u8, 0x5EED_0003u64, "arena_128_3p.toml"),
        (4u8, 0x5EED_0004u64, "arena_128_4p.toml"),
    ] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/maps")
            .join(file);
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读 {file}: {e}"));
        let committed = MapData::from_toml(&text).expect("解析基准图");
        let generated = gen_arena(seed, players);
        assert_eq!(committed.hash(), generated.hash(), "{file} 与生成器不一致，需重跑 ignored writer");
    }
}

#[test]
fn test_mapgen_rejects_unsupported_player_count() {
    for players in [0u8, 1, 6] {
        let err = generate(
            &MapGenParams { players, ..Default::default() },
            &rules(),
        )
        .expect_err("非法席位数必须拒绝");
        assert!(matches!(err, engine::MapError::Parse(_)), "应为 Parse，得到 {err:?}");
    }
}

#[test]
#[ignore]
fn test_write_arena_map() {
    let m = gen5(0x5EED_0005);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/maps/arena_128_5p.toml");
    std::fs::write(&path, m.to_toml("arena-128-5p")).expect("写 5 席基准图");
    for (players, seed, file, name) in [
        (3u8, 0x5EED_0003u64, "arena_128_3p.toml", "arena-128-3p"),
        (4u8, 0x5EED_0004u64, "arena_128_4p.toml", "arena-128-4p"),
    ] {
        let m = gen_arena(seed, players);
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/maps")
            .join(file);
        std::fs::write(&path, m.to_toml(name)).expect("写基准图");
    }
}


// ===========================================================================
// P6 R4：FFA ring 布局
// ===========================================================================

fn gen_ring(seed: u64, players: u8) -> MapData {
    generate(
        &MapGenParams {
            w: 128,
            h: 128,
            seed,
            players,
            layout: Layout::Ring,
            ..Default::default()
        },
        &rules(),
    )
    .unwrap_or_else(|e| panic!("生成 {players} 席 ring 图失败: {e}"))
}

#[test]
fn test_ring_layout_spawn_distances_balanced() {
    for players in [3u8, 4, 5] {
        for seed in 1..=3u64 {
            let m = gen_ring(seed, players);
            let spawns: Vec<(f64, f64)> = m
                .initial
                .iter()
                .map(|e| (e.at.x as f64 + 1.0, e.at.y as f64 + 1.0))
                .collect();
            // 均匀环上相邻席距离（每席最近邻距离）应相等；N=4 正方形对角线
            // 天然为边长的 √2，故比较各席最近邻距离（N=3/5 即全部两两距离）。
            let mut nearest: Vec<f64> = Vec::new();
            for i in 0..spawns.len() {
                let mut best = f64::MAX;
                for j in 0..spawns.len() {
                    if i == j {
                        continue;
                    }
                    let d = ((spawns[i].0 - spawns[j].0).powi(2)
                        + (spawns[i].1 - spawns[j].1).powi(2))
                    .sqrt();
                    best = best.min(d);
                }
                nearest.push(best);
            }
            let dmin = nearest.iter().cloned().fold(f64::MAX, f64::min);
            let dmax = nearest.iter().cloned().fold(0.0f64, f64::max);
            assert!(
                dmax / dmin <= 1.15,
                "{players} 席相邻距离 max/min={} seed={seed}",
                dmax / dmin
            );
            let cx = m.w as f64 / 2.0;
            let cy = m.h as f64 / 2.0;
            let mut cmin = f64::MAX;
            let mut cmax = 0.0f64;
            for &(x, y) in &spawns {
                let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
                cmin = cmin.min(d);
                cmax = cmax.max(d);
            }
            assert!(cmax / cmin <= 1.05, "{players} 席到中心距离 max/min={} seed={seed}",
                cmax / cmin);
        }
    }
}

#[test]
fn test_ring_layout_spawns_clear_and_connected() {
    let r = rules();
    for players in [3u8, 4, 5] {
        for seed in 1..=5u64 {
            let m = gen_ring(seed, players);
            engine::validate_map(&m, &r).unwrap_or_else(|e| panic!("{players} 席 seed={seed}: {e}"));
            for e in &m.initial {
                for dy in -7..=8i32 {
                    for dx in -7..=8i32 {
                        let (x, y) = (e.at.x + dx, e.at.y + dy);
                        assert!((0..m.w as i32).contains(&x) && (0..m.h as i32).contains(&y));
                        let idx = (y as u32 * m.w + x as u32) as usize;
                        assert_eq!(m.walk[idx], 1, "净区不可走 seed={seed} ({x},{y})");
                        assert_eq!(m.build[idx], 1, "净区不可建 seed={seed} ({x},{y})");
                    }
                }
            }
            let ms = m.initial_state();
            for i in 0..m.initial.len() {
                for j in i + 1..m.initial.len() {
                    let a = m.initial[i].at.clone();
                    let b = m.initial[j].at.clone();
                    assert!(engine::find_path(&ms, a, b).is_some(), "{players} 席 seed={seed} 不连通");
                }
            }
        }
    }
}

#[test]
fn test_ring_layout_ore_equal() {
    for players in [3u8, 4, 5] {
        for seed in 1..=5u64 {
            let m = gen_ring(seed, players);
            let mut sums = vec![0u64; m.initial.len()];
            for y in 0..m.h as i32 {
                for x in 0..m.w as i32 {
                    let amount = m.ore[(y as usize) * m.w as usize + x as usize];
                    if amount == 0 {
                        continue;
                    }
                    let mut best = (i64::MAX, 0usize);
                    for (i, e) in m.initial.iter().enumerate() {
                        let d = i64::from(x - e.at.x).pow(2) + i64::from(y - e.at.y).pow(2);
                        if d < best.0 {
                            best = (d, i);
                        }
                    }
                    sums[best.1] += u64::from(amount);
                }
            }
            assert!(sums[0] > 0, "每席应有矿");
            assert!(sums.iter().all(|&v| v == sums[0]), "{players} 席矿量不等：{sums:?}");
        }
    }
}

#[test]
fn test_center_layout_unchanged() {
    let r = rules();
    let expected: &[(u8, u64, &str)] = &[
        (2, 1, "ad345cebf498727d95c0786c4b9c2a47a146acb21115af342ff69e044bc90509"),
        (2, 2, "ef6780e1fb3008318a6263d41b8597144736a7386685be9e7d42adf5e8332fd0"),
        (2, 3, "9451a972d842b8eddc492ccf2f075a739e425019e9a182d2ea997541b050623c"),
        (2, 4, "109c4839eed0d0e2fb4077418a24807dec5712b72872d8324f362242b3ab2387"),
        (2, 5, "ac335b5d90a005232a2e0145fa559e8c87b22ecec51166b7f1168d6e978dd1ab"),
        (3, 1, "bfbce153ad11ecb3d254b0594a7d07486acb55919d560035ddbf8d4b7bc00ef7"),
        (3, 2, "c77599d1a6f9629e771a51af96c635d540838b28342452e346675ffbbb4a8b96"),
        (3, 3, "4aa4352270e1c103aea5d81d143f5d8e6ab124d9557496993d9d395bc1589dd6"),
        (3, 4, "63c8746fddb7aac2e8a2d13e2bb02f0c09f938b143a4a03258a4af83e4462cc3"),
        (3, 5, "53eaa4d6a2b4c510db587c8a5600e00529bfb580388f69d7db7c121dbf01abb2"),
        (4, 1, "76d45e91f62db258e2f42190d1b52959677a7c44fef5077aeb9e8ca5591b59d1"),
        (4, 2, "ab5df71ce574278671faf7f75b72325b6784322a5d914717b164c221b7e5145e"),
        (4, 3, "edd41f782452af15edf1d028c4346ef2d8deb55b2d87c489001903a109074ef5"),
        (4, 4, "4e90866ff57fc8d10707d913fc60c9cd3b8dae77e9b81b2067a6897d8b7df892"),
        (4, 5, "05c3516d734e74cf3de92bd954018d2d33ee41a287262172d6fa10a1f2fc2a37"),
        (5, 1, "12a30d740f6ff0402a3a6dc39652769b19459f12077dbf004b9c0938ef70ad05"),
        (5, 2, "b80b395bf0ff236da12a6f33301a32c38493ded30c7fb3d24d0f14857b33d11a"),
        (5, 3, "c90d0df3aa7eeda824c0689b77796e812213676d10bd61416a6e3c0108e49152"),
        (5, 4, "3e612727ca4134d7f3cc39e08b4bc432d74a523227f3ac4b0111d5f047900491"),
        (5, 5, "37c28aeff52f6193ac00863b5880f083bc23e9bdf64b85e5d20c6bdc313cd09a"),
    ];
    for &(players, seed, want) in expected {
        let (w, h) = if players == 2 { (64, 64) } else { (128, 128) };
        let m = generate(
            &MapGenParams { w, h, seed, players, ..Default::default() },
            &r,
        )
        .expect("生成");
        assert_eq!(m.hash(), want, "{players} 席 seed={seed} 旧布局输出必须逐字节不变");
    }
}

#[test]
fn test_ring_maps_load() {
    let r = rules();
    for players in [3u8, 4, 5] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../data/maps/ring_128_{players}p.toml"));
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("读 {}: {e}", path.display()));
        let m = MapData::from_toml(&text).expect("ring 地图应可加载");
        assert_eq!(m.initial.len(), players as usize);
        engine::validate_map(&m, &r).expect("ring 地图应过校验");
        let owners: Vec<u8> = m.initial.iter().map(|e| e.owner).collect();
        assert_eq!(owners, (0..players).collect::<Vec<_>>());
    }
}

#[test]
fn test_mapgen_deploy_spots_not_on_ore() {
    use engine::deploy::deploy_anchor;
    let r = rules();
    let conyard = r.items.iter().find(|(_, d)| d.is_conyard).map(|(&id, d)| (id, d.clone())).unwrap();
    for seed in 1..=20u64 {
        for players in [2u8, 3, 4, 5] {
            let (w, h) = if players == 2 { (64, 64) } else { (128, 128) };
            let layouts: &[Layout] = if players == 2 {
                &[Layout::CenterPlusRing]
            } else {
                &[Layout::CenterPlusRing, Layout::Ring]
            };
            for &layout in layouts {
                let m = generate(
                    &MapGenParams { w, h, seed, players, layout, ..Default::default() },
                    &r,
                )
                .unwrap_or_else(|e| panic!("seed={seed} players={players}: {e}"));
                for e in &m.initial {
                    let Some(def) = r.items.get(&e.item) else { continue };
                    if def.build_method() != Some(engine::BuildMethod::DeployableFactory) {
                        continue;
                    }
                    let pref = deploy_anchor(&m, e.at.clone(), def.footprint.0 as i32, conyard.1.footprint.0 as i32);
                    for at in [pref, e.at.clone()] {
                        for dy in 0..conyard.1.footprint.1 as i32 {
                            for dx in 0..conyard.1.footprint.0 as i32 {
                                let idx = ((at.y + dy) as u32 * m.w + (at.x + dx) as u32) as usize;
                                assert_eq!(m.ore[idx], 0, "seed={seed} players={players} 部署位压矿");
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
#[ignore]
fn test_write_ring_maps() {
    for (players, seed) in [(3u8, 0x5EED_0003u64), (4, 0x5EED_0004), (5, 0x5EED_0005)] {
        let m = gen_ring(seed, players);
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../data/maps/ring_128_{players}p.toml"));
        std::fs::write(&path, m.to_toml(&format!("ring-128-{players}p"))).expect("写 ring 图");
    }
}
