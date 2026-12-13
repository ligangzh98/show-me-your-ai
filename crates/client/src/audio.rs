//! 音频：EVA 播报（VoiceMagic TTS，中文）+ 程序化音效。
//!
//! # 语义契约
//!
//! - **音频不含任何模拟语义**：只有「播放」这一动作；播什么由调用点按观察
//!   事件决定（新建筑出现 / 终局），不改变权威状态。
//! - 资源**编译期内嵌**（`include_bytes!`）：不依赖运行目录，单文件分发可用。
//! - 加载失败（无音频设备 / 格式不支持）时整体降级为 `None`，游戏照常跑。
//!
//! 文案与语音文件对应关系见 `assets/audio/eva/README.md`。

use std::sync::atomic::{AtomicBool, Ordering};

use macroquad::audio::{load_sound_from_bytes, play_sound, PlaySoundParams, Sound};

macro_rules! snd {
    ($bytes:expr) => {
        include_bytes!(concat!("../../../assets/audio/", $bytes))
    };
}

/// 一组音效（EVA + SFX）。任一加载失败则整组不可用（降级为静音）。
pub struct Audio {
    pub conyard_ready: Sound,
    pub building_complete: Sound,
    pub unit_ready: Sound,
    pub base_attacked: Sound,
    pub enemy_conyard_down: Sound,
    pub enemy_incoming: Sound,
    pub no_funds: Sound,
    pub low_power: Sound,
    pub victory: Sound,
    pub defeat: Sound,
    pub click: Sound,
    pub shot: Sound,
    pub build: Sound,
    pub harvest: Sound,
    pub boom: Sound,
    /// 通道门控（UI 每帧同步；默认：总音效开、EVA 开、**建造音关**）。
    master_on: AtomicBool,
    eva_on: AtomicBool,
    build_on: AtomicBool,
}

impl Audio {
    /// 异步加载全部音效；失败返回 `None`（静音降级）。
    pub async fn load() -> Option<Audio> {
        macro_rules! l {
            ($bytes:expr) => {
                load_sound_from_bytes($bytes).await.ok()?
            };
        }
        Some(Audio {
            conyard_ready: l!(snd!("eva/conyard_ready.wav")),
            building_complete: l!(snd!("eva/building_complete.wav")),
            unit_ready: l!(snd!("eva/unit_ready.wav")),
            base_attacked: l!(snd!("eva/base_attacked.wav")),
            enemy_conyard_down: l!(snd!("eva/enemy_conyard_down.wav")),
            enemy_incoming: l!(snd!("eva/enemy_incoming.wav")),
            no_funds: l!(snd!("eva/no_funds.wav")),
            low_power: l!(snd!("eva/low_power.wav")),
            victory: l!(snd!("eva/victory.wav")),
            defeat: l!(snd!("eva/defeat.wav")),
            click: l!(snd!("sfx/click.wav")),
            shot: l!(snd!("sfx/shot.wav")),
            build: l!(snd!("sfx/build.wav")),
            harvest: l!(snd!("sfx/harvest.wav")),
            boom: l!(snd!("sfx/boom.wav")),
            master_on: AtomicBool::new(true),
            eva_on: AtomicBool::new(true),
            build_on: AtomicBool::new(false),
        })
    }

    /// 同步设置面板的三个开关（主音效 / EVA 播报 / 建造音）。
    pub fn set_channels(&self, master: bool, eva: bool, build: bool) {
        self.master_on.store(master, Ordering::Relaxed);
        self.eva_on.store(eva, Ordering::Relaxed);
        self.build_on.store(build, Ordering::Relaxed);
    }

    /// 播放一次（不循环；不做门控）。
    fn play_raw(&self, s: &Sound) {
        play_sound(
            s,
            PlaySoundParams {
                looped: false,
                volume: 0.85,
            },
        );
    }

    /// 普通音效（点击/枪声/爆炸/采矿）。
    pub fn sfx(&self, s: &Sound) {
        if self.master_on.load(Ordering::Relaxed) {
            self.play_raw(s);
        }
    }

    /// EVA 播报（受「EVA 播报」开关控制）。
    pub fn eva(&self, s: &Sound) {
        if self.master_on.load(Ordering::Relaxed) && self.eva_on.load(Ordering::Relaxed) {
            self.play_raw(s);
        }
    }

    /// 建造推进音（默认关；玩家可在设置 → 音频里打开）。
    pub fn build(&self, s: &Sound) {
        if self.master_on.load(Ordering::Relaxed) && self.build_on.load(Ordering::Relaxed) {
            self.play_raw(s);
        }
    }
}
