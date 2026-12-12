# Processor仕様

本書はProcessorの配置ごとの制約、Field・Range、種類固有の動作をまとめます。Dynamic ParameterのIDとUnitは[Modulation仕様](modulation.md)を参照してください。

## 適用位置と種類

Processorは配列の順序で直列に適用されます。配置と種類は固定で、Processor間の接続先をDefinitionから指定することはできません。

| 配置 | 適用位置 | 使える種類 |
|---|---|---|
| Layer（`processors`） | Generatorの直後 | Filter、Ladder Filter、Formant、Drive、EQ、Resonator、Bitcrusher |
| Voice（`voice_processors`） | 全LayerのMix後 | Filter、Ladder Filter、Formant、Drive、EQ、Resonator、Gate、Transient Shaper、Compressor、Limiter（Gate / CompressorはSelf Signalのみ） |
| Global（`global_processors`） | 全Voiceの合計後 | Filter、Ladder Filter、Formant、Drive、EQ、Chorus、Flanger、Phaser、Frequency Shifter、Delay、Reverb、Convolution、Gate、Transient Shaper、Compressor、Limiter、Vocoder、Envelope Transfer、Spectral Morph |

LayerはGeneratorの出力がMonoでもStereoでも同じChainを使い、出力Channel数に応じたStateをCompile時に確保します。VoiceとGlobalのDynamicsはDetector Levelを左右でLinkし、`stereo_link`でLink比を決めます。Chorus、Flanger、PhaserはGlobal Chainに1つのStateを持ち、Voiceごとには複製しません。

## FieldとRange

| Type | FieldとRange | Dynamic Parameter（Catalog ID） | Static Field |
|---|---|---|---|
| Filter | `mode`: `low_pass` / `high_pass` / `band_pass` / `notch`（省略時`low_pass`）、`cutoff_hz`: 20〜20000 Hz、`resonance`: 0〜1 | `cutoff`、`resonance` | `mode` |
| Drive | `amount`: 0〜1（大きいほど強く歪む）、`mix`: 0〜1（Dry / Wet比）、`topology`: `soft_clip` / `tube` / `hard_clip` / `fold`（省略時`soft_clip`）、`oversampling`: `none` / `2x` / `4x`（省略時`2x`）、`pre_high_pass_hz`: 10〜2000 Hz（省略時20）、`post_low_pass_hz`: 1000〜20000 Hz（省略時18000） | `amount`、`mix` | `topology`、`oversampling`、`pre_high_pass_hz`、`post_low_pass_hz` |
| EQ | Low Shelf / Mid Peaking / High Shelfの3帯域。周波数は順に20〜500、100〜12000、2000〜20000 Hz、Gainは各-24〜24 dB、Mid Qは0.25〜8、Low / High Shelf Qは0.25〜4（省略時0.707）。`high_pass_hz` / `low_pass_hz`は省略時Bypassで、指定時は10〜20000 Hz / 20〜20000 Hz、`high_pass_slope` / `low_pass_slope`は`db12` / `db24`（省略時`db12`） | `low_gain_db`、`low_q`、`mid_gain_db`、`high_gain_db`、`high_q` | 3帯域の周波数、`mid_q`、`high_pass_hz`、`high_pass_slope`、`low_pass_hz`、`low_pass_slope` |
| Resonator | `frequency_hz`: 40〜12000 Hz、`decay_seconds`: 0.02〜10秒、`damping` / `mix`: 0〜1 | `frequency_hz`、`decay_seconds`、`damping`、`mix` | 最大Delay容量（Sample Rate依存） |
| Bitcrusher | `bit_depth`: 1〜16、`sample_rate_ratio`: 0.01〜1、`mix`: 0〜1、`dither`: true / false（省略時true）、`post_filter_hz`: 500〜20000 Hz（省略時Bypass） | `bit_depth`、`sample_rate_ratio`、`mix` | `dither`、`post_filter_hz` |
| Chorus | `delay_ms`: 5〜30、`rate_hz`: 0.01〜8、`depth` / `width` / `mix`: 0〜1、`feedback`: 0〜0.85 | `rate_hz`、`depth`、`feedback`、`width`、`mix` | `delay_ms` |
| Flanger | `delay_ms`: 0.5〜10、`rate_hz`: 0.01〜10、`depth` / `width` / `mix`: 0〜1、`feedback`: -0.95〜0.95、`through_zero`: bool（省略時`false`） | Chorusと同じ | `delay_ms`、`through_zero` |
| Phaser | `stages`: 2 / 4 / 6 / 8、`center_hz`: 100〜5000、`sweep_octaves`: 0.25〜6、`rate_hz`: 0.01〜8、`depth` / `width` / `mix`: 0〜1、`feedback`: -0.9〜0.9 | `rate_hz`、`depth`、`feedback`、`width`、`mix` | `stages`、`center_hz`、`sweep_octaves` |
| Ladder Filter | `cutoff_hz`: 20〜20000 Hz、`resonance` / `drive` / `passband_compensation`: 0〜1（`passband_compensation`省略時0.5）、`oversampling`: `none` / `2x` / `4x`（省略時`2x`） | `cutoff`、`resonance`、`drive` | `passband_compensation`、`oversampling`。cutoffの実効上限はSample Rate依存 |
| Formant | `vowel_position` / `throat` / `mix`: 0〜1、`formant_shift_cents`: 有限値（移動後の周波数・帯域幅が有限かつ正）、`profiles`: 1〜8個の5帯域Profile、`topology`: `parallel` / `cascade`（省略時`parallel`） | `vowel_position`、`formant_shift`、`throat`、`mix` | `profiles`、`topology` |
| Frequency Shifter（Globalのみ） | `shift_hz`: -5000〜5000 Hz、`mix`: 0〜1、`stereo_mode`: `linked` / `opposite`（省略時`linked`） | `shift_hz`、`mix` | `stereo_mode` |
| Delay（Globalのみ） | `time.value`: Secondsは0.001〜8秒、Beatsは0.015625〜2 beats、`feedback`: 0〜0.95、`taps`: 最大8個、`low_pass_hz`: 200〜20000（省略時12000）、`high_pass_hz`: 20〜2000（省略時80）、`drive` / `modulation`: 0〜1（省略時0）、`mix`: 0〜1。`low_pass_hz`は`high_pass_hz`より大きくする | `feedback`、`mix` | `time`、`feedback_mode`、`taps`、`low_pass_hz`、`high_pass_hz`、`drive`、`modulation`。Delay Processorは最大4個、Runtime bufferは16秒まで |
| Reverb（Globalのみ） | `topology`: `plate` / `hall`（省略時`plate`）、`pre_delay_seconds`: 0〜0.2秒、`decay`: 0〜0.98（大きいほど残響が長い）、`damping` / `width` / `mix`: 0〜1、`low_cut_hz`: 20〜500（省略時100）、`early_reflections_mix`: 0〜1（省略時0.25） | `decay`、`damping`、`width`、`mix` | `topology`、`pre_delay_seconds`、`low_cut_hz`、`early_reflections_mix` |
| Convolution（Globalのみ） | `ir`: Mono / Stereo / True Stereo 4ch WAV、`gain_db`: -24〜24 dB、`mix`: 0〜1 | `gain_db`、`mix` | IR。最大10秒、最大2個 |
| Gate（Voice / Global） | `threshold_db`: -80〜0 dB、`hysteresis_db`: 0〜12 dB、`attack_ms`: 0.1〜100 ms、`hold_ms`: 0〜500 ms、`release_ms`: 5〜2000 ms、`range_db`: -96〜0 dB（0 dBではGate閉時もUnity）、`detector`: `self_signal` / `external_audio`（`external_audio`はGlobalのみ）、`lookahead_ms`: 0〜3 ms（省略時2.0） | `threshold_db`、`range_db` | `detector`、`hysteresis_db`、`lookahead_ms`、各Time Field。Globalの`external_audio`は入力整列後に検出 |
| Transient Shaper（Voice / Global） | `attack` / `sustain`: -1〜1、`mix`: 0〜1 | `attack`、`sustain`、`mix` | Fast / Slow EnvelopeのTime Constant |
| Compressor（Voice / Global） | `threshold_db`: -60〜0 dB、`ratio`: 1〜20、`attack_ms`: 0.1〜200、`release_ms`: 5〜2000、`knee_db`: 0〜24、`makeup_gain_db`: -12〜24 dB、`mix`: 0〜1、`detector`: `self_signal` / `external_audio`（`external_audio`はGlobalのみ）、`detection_mode`: `peak` / `rms` / `peak_rms`（省略時`peak`）、`rms_window_ms`: 1〜50（省略時10）、`sidechain_hpf_hz`: 0または20〜250（省略時0でFlat）、`stereo_link`: 0〜1（省略時1）、`auto_release`: true / false（省略時true） | `threshold_db`、`ratio`、`makeup_gain_db`、`mix` | `detector`、`detection_mode`、`rms_window_ms`、`sidechain_hpf_hz`、`stereo_link`、`auto_release`、`attack_ms`、`release_ms`、`knee_db`。Globalの`external_audio`は入力整列後に検出 |
| Vocoder（Globalのみ） | `attack_ms`: 0.1〜100 ms、`release_ms`: 5〜1000 ms、`modulator_gain_db` / `output_gain_db`: -24〜24 dB、`unvoiced_mix`: 0〜1（省略時0.25）、`mix`: 0〜1 | `modulator_gain_db`、`output_gain_db`、`mix` | 24帯域、`unvoiced_mix`、0 frames |
| Envelope Transfer（Globalのみ） | `attack_ms`: 0.1〜200 ms、`release_ms`: 1〜2000 ms、`input_gain_db`: -24〜24 dB、`floor_db`: -96〜0 dB、`mix`: 0〜1、`detection_mode`: `peak` / `rms`（省略時`peak`）、`rms_window_ms`: 1〜50（省略時10）、`curve`: 0.25〜4（省略時1） | `input_gain_db`、`floor_db`、`mix` | `detection_mode`、`rms_window_ms`、`curve`、0 frames |
| Spectral Morph（Globalのみ） | `morph`: 0〜1、`output_gain_db`: -24〜24 dB | `morph`、`output_gain_db` | FFT 1024 / Hop 256 |
| Limiter（Voice / Global） | `ceiling_db`: -12〜0 dBFS、`release_ms`: 5〜1000、`input_gain_db`: -24〜24 dB、`lookahead_ms`: 1〜5 ms（省略時2.5）、`true_peak`: true / false（省略時true）、`hold_ms`: 0〜20 ms（省略時2.0） | `ceiling_db`、`input_gain_db` | `release_ms`、`lookahead_ms`、`true_peak`、`hold_ms` |

`Dynamic Parameter`列はRouteやParameter Changeで動かせるField、`Static Field`列はCompile時に確定するFieldです。Processorの種類・ID・配置・順序やStatic Fieldを変えた場合は、再Compileが必要です。

## EQ、Drive、Delay、Compressorの定義例

EQとDriveはLayer / Voice / Global Chainに、CompressorはVoice / Global Chainに、DelayはGlobal Chainに配置します。次のObjectをProcessor配列へ追加できます。

### EQ

```json
{
  "type": "eq",
  "id": "tone",
  "low_frequency_hz": 120.0,
  "low_gain_db": -2.0,
  "mid_frequency_hz": 1000.0,
  "mid_gain_db": 1.5,
  "mid_q": 1.0,
  "high_frequency_hz": 8000.0,
  "high_gain_db": -1.0,
  "low_q": 0.707,
  "high_q": 0.707,
  "high_pass_hz": 40.0,
  "high_pass_slope": "db24",
  "low_pass_hz": 16000.0,
  "low_pass_slope": "db12"
}
```

### Drive

`topology`は非線形Curve、`oversampling`は非線形段の倍率です。`pre_high_pass_hz`で歪み前の低域を落とし、`post_low_pass_hz`で歪み後の高域を整えます。

```json
{
  "type": "drive",
  "id": "edge",
  "amount": 0.6,
  "mix": 0.8,
  "topology": "tube",
  "oversampling": "4x",
  "pre_high_pass_hz": 40.0,
  "post_low_pass_hz": 14000.0
}
```

### Delay

```json
{
  "type": "delay",
  "id": "echo",
  "time": {"value": 0.25, "unit": "beats"},
  "feedback_mode": "ping_pong",
  "feedback": 0.3,
  "taps": [
    {"time": {"value": 0.5, "unit": "beats"}, "gain_db": -6.0}
  ],
  "mix": 0.3
}
```

### Compressor

GateとCompressorは検出信号を選ぶ`detector`が必須Fieldです。`self_signal`はProcessorへ入力される信号を検出し、`external_audio`は外部Audio Busを検出します。

```json
{
  "type": "compressor",
  "id": "glue",
  "threshold_db": -24.0,
  "ratio": 6.0,
  "attack_ms": 8.0,
  "release_ms": 180.0,
  "knee_db": 6.0,
  "makeup_gain_db": 0.0,
  "mix": 1.0,
  "detector": "self_signal"
}
```

## 種類ごとの補足

**Formant** — Profileは`id`と周波数昇順の5 Bandを持ち、Band FieldはGeneratorのFormantと共通です（`frequency_hz`: 100〜12000 Hz、`bandwidth_hz`: 20〜5000 Hz、`gain_db`: -60〜12 dB）。`topology`が`parallel`のときは5 Bandを交互極性で加算し、`cascade`のときは5 Bandを直列のPeaking Filterとして通過します。

**Delay** — `time`は`{"value": ..., "unit": "seconds" | "beats"}`で、`beats`は1 beatを4分音符1つとして現在のProcess Tempoから秒へ変換します。`feedback_mode`は`stereo`または`ping_pong`。Tapは`{"time": <timeと同じ形式>, "gain_db": ...}`を最大8個まで持ち、Wet出力だけへ加算されます。`low_pass_hz` / `high_pass_hz` / `drive`はFeedback経路のToneと飽和、`modulation`はWow / Flutterの深さを決めます。

**Reverb** — `plate`は密度の高いPlate残響、`hall`は8本のDelayをHadamard行列で結合したHall / Room残響です。`low_cut_hz`は残響Feedback内のLow-Cut、`early_reflections_mix`は初期反射のBlend量です。

**Flanger** — `through_zero: true`ではWet DelayがDryの固定遅延を通過し、ゼロ付近の相対遅延によるFlangingを得ます。この場合はDryの固定遅延分がLatencyとして報告されます。

**Gate / Compressor / Limiter** — DynamicsはDetector LevelとCarrierを分けて扱います。Gateは`lookahead_ms`だけCarrierを遅らせ、DetectorがThresholdを越えてからCarrierが届くため、開き始めのアタックを削りません。Compressorは`detection_mode`でPeak / RMS / 両者の平均を選び、`rms_window_ms`でRMSの平均区間を、`sidechain_hpf_hz`でDetectorだけのHigh-passを、`stereo_link`で左右DetectorのLink比を決めます。`auto_release: true`は圧縮が続いたProgramほどReleaseを長くします。Limiterは`true_peak: true`でSample間Peakも検出し、`hold_ms`の間はReductionを保持してからProgram依存のReleaseへ移ります。

**Transient Shaper** — 入力LevelのdB差分からAttackとSustainを分離するため、同じ波形ならLevelが変わっても適用Gainは同じです。`-72 dB`以下の微小信号はBypassします。

**Frequency Shifter** — `stereo_mode: opposite`ではLeftを`+shift_hz`、Rightを`-shift_hz`へShiftします。

**Convolution** — `ir`はAsset参照（`{"path": ..., "sha256": ...}`）です。1chは両Channelへ同じResponse、2chはLeft / Right、4chはTrue Stereoとして`ch0 = LL`、`ch1 = LR`、`ch2 = RL`、`ch3 = RR`の順に読みます。共通のPath・Hash・WAV準備規則は[Definition仕様](definition.md#コンパイル時の変換)を参照してください。

Gate / Compressorの`detector`と外部Audio入力の宣言条件は[Definition仕様](definition.md#external-audio)を参照してください。

FilterのCutoffが処理できる上限（20 kHzとSample Rateから決まる値の小さい方）を超える定義は、Warningを出して上限へ制限します。

## 固定Latency

Processorは次の固定Latencyを持ちます。

| Processor | 固定Latency |
|---|---:|
| Frequency Shifter | 0 frames |
| Convolution | 0 frames |
| Flanger | `through_zero: true`のとき`delay_ms`から決まるDry遅延。`false`のとき0 frames |
| Gate | `lookahead_ms`から決まるFrame数 |
| Limiter | `lookahead_ms`から決まるFrame数。`true_peak: true`では4x補間のGroup Delay 6 framesを加算 |
| Spectral Morph | 1024 frames |

合計は`instrument inspect`の`reported_latency_frames`へ反映されます。Offline Renderでの補償は[CLI詳細仕様](cli.md#latency補償)を参照してください。
