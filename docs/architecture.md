# アーキテクチャ

## 本書の範囲

本書ではSonalloyの**静的な構造**（クレート構成、依存方向、外部との境界、所有関係）を説明します。読後に、どのクレートが何を所有し、外部依存をどこで止めているかを判断できることを目的とします。

| 本書で扱わない内容 | 参照先 |
|---|---|
| 実行時の動作（処理契約、ライフサイクル、エラー時の扱い） | `docs/runtime-processing.md` |
| CLIの使い方・Option・Exit Code | create-instrument Skillの`references/cli.md` |
| 音源定義（JSON）の形式と制約 | create-instrument Skillのリファレンス（`.agents/skills/create-instrument/references/`） |

## クレート構成

7つのRustクレートと、C/C++のネイティブDSPライブラリから成ります。参照は上から下への一方向で、循環はありません。

```mermaid
flowchart TD
    CLI[sonalloy-cli] --> Core[sonalloy-core]
    CLI --> Runtime[sonalloy-runtime]
    CLI --> Schema[sonalloy-schema]
    CLI --> Audio[CPAL Audio Adapter]
    CLI --> Midi[Midir MIDI Adapter]
    CLI --> Queue[Crossbeam Queue]
    CAPI[sonalloy-capi] --> Core[sonalloy-core]
    CAPI --> Runtime[sonalloy-runtime]
    CAPI --> Schema[sonalloy-schema]
    Plugin[sonalloy-plugin] --> Core[sonalloy-core]
    Plugin --> Runtime[sonalloy-runtime]
    Plugin --> Schema[sonalloy-schema]
    Plugin --> Host[nice-plug CLAP / VST3 Adapter]
    Core --> Runtime[sonalloy-runtime]
    Core --> Schema[sonalloy-schema]
    Core --> Sys[sonalloy-dsp-sys]
    Runtime --> Schema[sonalloy-schema]
    Runtime --> Sys[sonalloy-dsp-sys]
    Sys --> ABI[Internal C ABI]
    ABI --> DSP[DaisySP]
    ABI --> Stretch[Signalsmith Stretch / Linear]
```

| クレート | 役割 | 依存しないもの |
|---|---|---|
| `sonalloy-cli` | 引数解釈、Offline MIDI→Event変換、WAV出力、Realtime Session、Audio Input Queue、診断表示、終了コード | DaisySPのFFIを直接呼ぶこと |
| `sonalloy-capi` | C / C++ Application向けの公開C ABI、Opaque Handle、Diagnostics、Runtime Lifecycle | CLI、CPAL / Midir、JUCE、Plugin SDK |
| `sonalloy-plugin` | DAW向けのCLAP / VST3 Instrument、ホストEventの変換、音源のバックグラウンドロード、プロジェクトへの状態保存、最小限のプラグイン画面 | CPAL / Midir、`sonalloy-cli`、`sonalloy-capi` |
| `sonalloy-core` | Assetの読込・デコード・リサンプル、DefinitionからIRへのCompile、オフラインレンダリング、音質分析、ErrorからDiagnosticへの変換 | CLIフレームワーク（clap）、WAV / MIDI入出力（hound / midly）、オーディオAPI（cpal / midir / crossbeam-queue）、C++ヘッダー |
| `sonalloy-runtime` | 処理契約、IR型、Prepared Audio、Voice / Generator / Processor Runtime、共通DSP、Trace | `sonalloy-core`、音声デコード（symphonia / rubato）、ラウドネス計測（ebur128）、FFT（rustfft） |
| `sonalloy-schema` | 音源定義Schema、正規パラメータCatalog、Diagnosticデータ型 | 音声・FFI・FFT・`sonalloy-dsp-sys` |
| `sonalloy-dsp-sys` | 内部C ABIの宣言と、生ポインタを隠蔽するSafe Rustラッパー | — |

このクレート間の依存方向と外部依存の禁止境界は `scripts/verify/crate-deps.mjs` で検証し、CIで実行します。

RealtimeでもOfflineでも音声は同じ`sonalloy-runtime`の処理契約を通ります。そのためDeviceやQueueといった外部I/Oの依存を`sonalloy-cli`へ集約し、RuntimeとSchemaを環境非依存に保ちます。

## `sonalloy-cli`

CLIはユーザー入力の解釈と、OSのAudio / MIDI Deviceとのやり取りを担います。

楽譜の入力はScore YAMLに集約します。`score`は構文・参照・音高・有理数の音楽時間を解決し、`performance`は共通の時間軸、楽器別の演奏Lane、音声配線、MixとMasterを所有します。Offline Render、Realtime Audition、MIDI出力はこの演奏計画を共有し、音源定義のCompileと音声処理をCoreとRuntimeへ渡します。

Realtime Sessionは、次の要素で構成されます。

| 要素 | 責務 |
|---|---|
| Main Thread | Device選択、DefinitionのCompile、RuntimeのPrepare、Streamの起動 |
| Audio Output Callback | 準備済みRuntimeとNative DSP Handleを排他的に所有し、固定容量Input Queueから外部Audioを受け取り、Planar Stereo出力をDevice形式へ変換する |
| Audio Input Callback | CPAL入力を`f32`のMono / Stereo Frameへ変換し、固定容量Queueへ書き込む。Queue満杯時は新しいFrameを破棄してCounterへ記録する |
| MIDI Callback | Live MessageをProcess Eventへ変換し、固定容量Queueへ送る |
| Status | Queue Overflow・Input Underflow / Overflow・Process Error・Device ErrorをSessionへ伝える |

RuntimeはDevice名、Port ID、CPAL / Midir型を参照しません。

## `sonalloy-plugin`

`sonalloy-plugin`は、DAWが所有するAudio・MIDI・Transport・状態保存を、CoreとRuntimeの契約へ接続するAdapterです。CLAPとVST3の差異はnice-plugが吸収し、プラグイン規格の型はこのクレートの外へ出ません。

CompileとRuntimeの生成・破棄はBackground Threadが担い、Audio Threadは準備済みRuntimeを排他的に所有して処理だけを行います。ホストは再起動せずに状態を復元することがあるため、Audio ThreadがBlockごとに音源の変更を検知します。利用者から見た動作は[`plugin.md`](plugin.md)を参照してください。

## 公開C ABI

`sonalloy-capi`は、Rustの所有権や内部DSP型をC / C++側へ公開せずに、DefinitionのCompile、Parameter Catalogの参照、RuntimeのLifecycle、Planar AudioのProcessを提供します。外部Applicationは[`sonalloy.h`](../crates/sonalloy-capi/include/sonalloy.h)に定義されたOpaque Handleだけを保持します。

公開C ABIはCoreとRuntimeの公開契約を変換する境界です。ネイティブDSPへ接続する`sonalloy-dsp-sys`のInternal C ABIとは用途と所有者が異なります。依存方向は次のとおりです。

```text
CLI ─────────────→ Core ─────→ Runtime ─→ Schema
 │                   │           │
 │                   └────→ Schema └────→ DSP Sys ─→ Internal C ABI ─→ DSP
 └──────────────────────────────────────→ Runtime / Schema
Plugin ──────────────────────────────────→ Core / Runtime / Schema
C / C++ Application ────────→ Public C ABI ─→ Core / Runtime / Schema
```

## `sonalloy-core`

音源定義を実行可能なIRへ変換し、オフライン処理を提供します。

| モジュール | 担当 |
|---|---|
| `asset` | SHA-256照合、WAV読み込み、Planar化、サンプルレート変換、`PreparedAudio`の構築 |
| `compiler` | 音源定義から`CompiledInstrument`へのlowering。Asset読み込み、Generator / ProcessorのIR構築、Layer遅延補償を含む |
| `render` | オフラインレンダリングループ、Event、Tempo Mapの供給 |
| `analysis` | ラウドネス、True Peak、スペクトル、ステレオ相関などの音質分析 |
| `diagnostics` | Runtime / Render Errorから表示用Diagnosticへの変換 |

## `sonalloy-runtime`

リアルタイム処理に必要なIRと実行時状態を所有します。

| モジュール | 担当 |
|---|---|
| `process` | 処理契約と共通ライフサイクル |
| `ir` | Compiled Instrument / Generator / Processor / Modulation / Convolution / Spectral / WavetableのIR型と、Prepared AudioからIRを準備する純粋ヘルパ |
| `audio` | デコード済みメモリ上オーディオ、Octave Mipmap Pyramid、帯域制限読み出し |
| `adsr` / `voice` / `source` / `modulation` / `smoothing` | Voice、Source、Route、ADSR、パラメータ平滑化 |
| `generator` | 各Generatorの実行時実装 |
| `processor` | Processor Chainと各Processorの実行時実装 |
| `dsp` | 共通DSP基盤（ハーフバンドOversampler、ADAA、DC Blocker、Cytomic SVF、Smoothstep、One-pole、dB変換、RMS/Attack-Release） |
| `external_audio` | 外部AudioのRead-only Block、入力遅延補償、Envelope Followerの状態 |
| `instrument` | Runtime Lifecycle、Generation管理、Event適用、Trace観測 |
| `trace` | オフラインレンダリング中のRuntimeの値の観測 |

GeneratorはネイティブDSPへの依存の有無で2系統に分かれます。

| 分類 | Generator | 備考 |
|---|---|---|
| Core Rust専用 | Additive、Formant、Spectral、Physical String | Physical Stringは共通Fractional Delay（Thiran）とDeterministic Exciter、2偏波導波管、Body共鳴をRuntimeが所有 |
| ネイティブDSP利用 | Oscillator、Modal、Time Stretch | Modalは`sonalloy-dsp-sys`経由の24 Mode Stereo Cytomic SVF Bank。Oscillatorの基本波形とHard Syncも同じNative境界を使う |

Filter、Drive、EQ、Formant、Resonator、Bitcrusher、Wavefold、Waveshaping、Operator ModulationはRuntimeのRustで実装し、共通`dsp`のOversampler・ADAA・DC Blocker・SVFを共有します。

Assetはコンパイル時に読み込み、デコード済みの`PreparedAudio`を`Arc`で共有します。Sample・Granular・Wave Sequence・SpectralはStereo Channelを保持し、WavetableだけMonoへDownmixします。Sample・Granular・Wave Sequenceは、それぞれが参照するAssetについてのみコンパイル時にOctave Mipmap Pyramidを生成し、Playback Ratioに応じた帯域制限Levelを選んで4点補間で読みます。SpectralやConvolutionはMipmapを生成しません。

## `sonalloy-schema`

音源定義と制御契約のデータ型を提供します。

| モジュール | 担当 |
|---|---|
| `definition` | 音源定義の読み込み、検証、JSON Schema（v7） |
| `parameter` | 正規パラメータID、記述子、カタログ、正規化・逆正規化 |
| `diagnostics` | 表示に依存しないDiagnosticCode、重要度、メッセージ、文脈 |

`sonalloy-schema`は音声処理、FFI、FFTの依存を持ちません。DefinitionとParameterの相互参照はクレート内に閉じます。

## `sonalloy-dsp-sys`

ネイティブDSPライブラリのビルドと、Rustからの安全な呼び出し窓口を提供します。

| 項目 | 内容 |
|---|---|
| DaisySP | V1.0.0を固定Commitで取得し、CMakeでビルドして静的リンクする。OscillatorとVariableShapeOscillatorだけをビルドし、Modalはラッパー内のSVF Bankで実装する |
| Time Stretch | Signalsmith Stretch 1.3.2とSignalsmith Linear 0.3.1をリポジトリ同梱のソースからビルドする（ネットワーク接続不要）。解析窓PresetとFormant・Tonality Limit・Output SeekをC ABIで公開する |
| 公開範囲 | DaisySPのクラス名・列挙型はラッパーの内部に留め、DefinitionとRuntimeの公開APIでは波形・Noise・出力Modeといった音源上の概念として扱う。これらの概念の所有はSchemaとRuntimeにある |
| ハンドル | ModalのNative Objectは不透明ハンドルへ閉じ込め、Frequency・Structure・Brightness・Decay・Position・Stereo Widthの固定Ramp APIとStereo出力だけを公開する |

## Native境界

`sonalloy-dsp-sys`のC ABIは、ネイティブDSPとの間の**内部境界**であり、外部製品向けの公開ABIではありません。外部Applicationが利用する公開境界は`sonalloy-capi`です。

Rust側はネイティブのC++ Objectを不透明ハンドルとして所有し、生ポインタをSafe Rustラッパーの内側に隠します。ハンドルの`Send`実装は、一意所有・非共有アクセス・Thread affinityなしの条件を満たすWrapperに限定して許可します。これはAudio Callbackへの所有移動に必要な最小範囲です。

ネイティブ側の異常（ヌルハンドル、引数・バッファ違反、NaN・Infinity、C++例外）はすべて整数の結果コードへ正規化され、Rust側へは安全な値だけが渡ります。バッファ容量は`prepare`で確定し、処理中にネイティブ側で拡張しません。Time Stretchが報告するOutput LatencyはCompiled Layerへ渡り、Layer間の遅延補償に使われます。

## 所有関係

フェーズごとに誰が何を所有するかを示します。

| フェーズ | 所有するもの |
|---|---|
| Compile | 変更不能な`CompiledInstrument`（Metadata、Performance、有効Layer、Processor Chain、Parameter Catalog、Source、Route、Compile Warning）。IR型は`sonalloy-runtime`が定義し、`sonalloy-core`が構築する。Parameter IDをDense Handleへ解決する |
| Prepare | `InstrumentRuntime`の可変状態。Scratch Buffer、Generator State、同時発音数分のVoiceを実行前に確保する |
| Activate | 準備済みのRuntimeをAudio Streamへ接続できる状態にする。CompileやResource確保は行わない |
| Process / Reset / Deactivate | Prepareで確保した状態を再利用する。Resetは準備時と同じ初期状態を復元し、DeactivateはResourceを保持したままProcessを停止する |
| Publish / Reclaim | Control側で準備した更新をBlock境界でActive Generationへ移し、旧Generationと旧Global ProcessorはControl側で破棄できるResourceとして回収する |
| Realtime Session | `sonalloy-cli`がCPALのOutput / optional Input Stream、Midir Connection、固定容量Event / Input Queue、Statusを所有する |

`CompiledInstrument`は変更不能で、Runtimeが持つ可変状態（Base Smoother、External Control、Voice Source、Generator Cursor、Processor State）を書き戻す先はありません。Voice Stealingでは、鳴っているVoiceを予備のDrain VoiceとSwapして並行にFadeし、新しいNoteを同じFrameから開始します。
