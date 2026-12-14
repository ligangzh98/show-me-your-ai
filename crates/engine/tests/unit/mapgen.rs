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
