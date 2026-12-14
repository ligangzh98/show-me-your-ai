# EVA 播报音（VoiceMagic TTS）

> 音色：**冰糖**（预置女声）· 风格：`军事指挥系统播报，冷静、简短、有力，语速偏快，不带情绪起伏`
> 生成：VoiceMagic MCP（`voicemagic_generate_speech`，`output_format: mp3` → 本地转 44.1kHz 单声道 WAV）
> 原始文件另存于 `~/Desktop/素材/声音合成/冰糖_<文本>.mp3`（按全局约定）

| 文件 | 中文文案 | 触发点 |
|---|---|---|
| `conyard_ready.wav` | 建造厂已就绪 | 己方建造厂出现 |
| `building_complete.wav` | 建筑完成 | 己方其它建筑出现 |
| `unit_ready.wav` | 单位就绪 | 己方单位出现 |
| `no_funds.wav` | 资金不足 | 资金低于 600（限流 8s） |
| `low_power.wav` | 电力不足 | 供需翻转（只播一次） |
| `base_attacked.wav` | 我方基地遭到攻击 | 己方实体掉血（限流 1.2s） |
| `enemy_conyard_down.wav` | 敌方建造厂已被摧毁 | 敌方建造厂消失 |
| `enemy_incoming.wav` | 敌军来袭 | 敌方**作战单位**（带武器）进入己方实体 8 格内；只报新进入的，限流 8s |
| `victory.wav` | 战斗胜利 | 终局己方胜 |
| `defeat.wav` | 战斗失败 | 终局己方负 |

## 为什么转 WAV

`quad-snd`（macroquad 的音频后端）对 24kHz 单声道 MP3 报 `UnsupportedFormat`。
统一转 **44.1kHz / 单声道 / 16-bit PCM WAV**，体积可接受（约 1.5MB 全量），
且解码路径最短、跨平台最稳。

```sh
ffmpeg -i in.mp3 -ac 1 -ar 44100 -c:a pcm_s16le out.wav
```

## 音效（非语音）

`assets/audio/sfx/*.wav` 由 `tools/art/sfx.py` **程序化合成**（噪声包络 + 扫频 +
一阶低通），文件名固定，未来换 CC0 素材可原位替换：

| 文件 | 用途 |
|---|---|
| `boom.wav` | 实体消灭（爆炸） |
| `shot.wav` | 开火（预留，暂未接线） |
| `build.wav` | 建造循环（预留） |
| `click.wav` | UI 指令点击 |
| `harvest.wav` | 采矿（预留） |
