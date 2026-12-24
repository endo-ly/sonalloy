# 実行時の動作

本書ではSonalloy Coreが音を出す仕組みを、「1 Blockの処理 → 1つのNoteの一生 → Parameterの時間変化 → 実行上の約束事 → Realtime / Offlineの入り口」の順に説明します。音源定義（JSON）の各要素が、実際に鳴るときどう効くかを追えることが目的です。Generatorごとの違いは参照情報のため、末尾にまとめました。

| 本書で扱わない内容 | 参照先 |
|---|---|
| 部品の構造と所有関係 | `docs/architecture.md` |
| CLIの使い方・Option・Exit Code | create-instrument Skillの`references/cli.md` |
| 音源定義（JSON）の形式と制約 | create-instrument Skillのリファレンス（`.agents/skills/create-instrument/references/`） |

## Blockの処理

Coreへの1回の`process`呼び出しが、音の出力における最小単位です。音源は同時発音数分のVoiceを固定で持ち、呼び出しごとに最大Block SizeまでのStereo `f32` Bufferを埋めて返します。`process`には、処理するFrame数、Block先頭位置（`absolute_frame`）、そのBlockへ適用するEvent列、出力Bufferを渡します。

```mermaid
flowchart LR
    A[出力をゼロで埋める] --> B[Eventの位置で区切る]
    B --> C[その位置のEventを適用]
    C --> D[区間ごとにVoiceを鳴らす]
    D --> E{次のEvent}
    E -- あり --> B
    E -- なし --> F[Block末尾まで鳴らす]
```

- 出力は先にゼロで埋めるため、前のBlockの内容が混ざることはありません
- EventにはBlock先頭からのSample位置（`sample_offset`）が付いており、その位置で正確に適用されます。音の計算は毎Sample行います
- Frame数が0のBlockは何もせず成功として返します

**Eventの規則**

扱うEventはNote On / Note Off、Sustain Pedal、Parameter Change / Ramp、Pitch Bend、Mod Wheel、Aftertouchです。

| 規則 | 内容 |
|---|---|
| 順序 | Eventは`sample_offset`の昇順に並べ、同じ位置では渡された順番で適用します |
| 整列 | Event FileやMIDI FileなどOffline由来の入力は、同じFrameに重なったEventをSustain Pedal → Note Off → Parameter Change / Ramp → Pitch Bend → Mod Wheel → Aftertouch → Note Onの順へ並べ替えてから渡します。ChangeとRampは同じ優先順位で入力順を保ちます |
| 検証 | Parameter Handle、変換済みのParameter値、External Control値をBlock開始前に全件検証します。不正があれば、そのBlockを無音にしてErrorを返します。致命的なProcess ErrorではRuntimeがFaultedへ移行します |

Parameter Change / RampはParameter CatalogのRevisionとDense Handleを持つ正規化値で受け取ります。値域は各Descriptorの契約に従います。Native Unit（TuningはCents、Filter CutoffはHz、GainはdB）の入力は、Catalogの正規化・逆正規化を使ってEventへ変換します。

## Runtime Lifecycle

Runtimeは、音声処理に必要なResourceを準備する段階と、Audio Callbackから処理を受け付ける段階を分けて管理します。通常の流れは次のとおりです。

```text
Compile → Prepare → Activate → Process
                                  ├─ Reset（初期状態へ戻る）
                                  └─ Deactivate（準備済み状態へ戻る）
```

`prepare`ではVoice、Generator、Processor、Scratch Buffer、外部AudioのStateを確保します。`activate`は準備済みResourceを処理へ接続する操作で、追加のCompileやAllocationを行いません。`process`は`Active`状態だけで実行でき、`deactivate`後は次のStream開始まで処理を受け付けません。Process中の致命的なErrorは`Faulted`へ移行し、再利用にはPrepareが必要です。

`reset`はActive GenerationのVoice、Held Note、Sustain、Performance Control、Parameter Base、Global Processor、絶対Frameを初期状態へ戻します。旧Generationや切替途中のResourceはAudio Callbackで破棄せず、Control側で回収できるResourceへ移します。

### 外部Audioの処理

`ProcessBlock`は、出力とは別に定義が要求する0〜2個のRead-only Input Bufferを受け取ります。外部Audioを宣言しない音源はInputを持たず、Mono定義は1 Channel、Stereo定義は2 Channelを必ず渡します。Channel数、各BufferのFrame数、処理対象Sampleの有限性はProcess開始前に検証されます。

外部AudioのConsumerは固定されたGlobal経路へ接続されます。Envelope FollowerとDynamicsのExternal Sidechainは入力の振幅を左右リンクで解析し、Vocoderは左右別の24帯域Envelope、Envelope Transferは左右リンク振幅、Spectral Morphは左右別のSpectrumを使います。各ConsumerはCarrierと外部入力の処理遅延をCompile時に整列し、Spectral MorphはFFT 1024 / Hop 256で`-768`、`-512`、`-256`を含むVirtual leading zero paddingから解析を開始して1024 framesのLatencyを報告します。External Input Delayは0、1、2 framesをそれぞれ別の遅延として扱います。

Envelope Followerの値はInstrument ScopeのSourceとしてRouteへ供給されます。Global Processorは全Voiceの合計へ適用されるため、外部入力をOutputへ直接MixせずにSidechainや振幅・Spectrumの制御へ利用できます。外部入力を使うProcessorとFollowerの状態はResetで初期値へ戻ります。

## Noteの一生

1つのNoteは、発音から消音まで1つのVoiceに割り当てられます。Note Onから順に追います。

### 発音（Note On）

1. Trigger条件（Event・Key・Velocity）に合うLayerを持つNoteだけを受け付けます
2. Keyが`performance.choke_groups`に属する場合は、同Groupの鳴っているNoteを5msでフェードします
3. Voiceを1つ選びます。Note Chokeで再利用できるVoiceを優先し、なければ空きVoice（Idle）、音量の最も小さいReleasing、最古のActiveの順に選びます
4. `note_on`のLayerを開始し、`note_off`のLayerは対応するNote Offまで待機させます。待機Layerは音を出さずNote IDだけ保持します
5. 発音中のVoiceを再利用するときは、古いVoiceを予備のDrain枠へ移して5msのRaised Cosineでフェードし、新しいNoteを同じFrameから開始します。発音開始の遅延はありません

`choke_group`を持つLayerが発音すると、同じGroupの古いLayerだけを5msのRaised Cosineで消音します。ADSRのReleaseとは独立しており、Voice内の別GroupのLayerとGlobal Processorの残響は継続します。TriggerやSample Zoneに一致する発音LayerだけがChokeを起こします。消音済みLayerはNote OffやSustainで再開しません。

### Voiceの中の信号経路

Layer内ではGenerator → Layer Processor → ADSR → Gain → Panの順に処理し、Trigger条件に合ったLayerの出力をDefinition順に加算します。加算された信号はVoice Processor Chainを通り、全Voiceの合計がGlobal Processor Chainを通ります。

```mermaid
flowchart TD
    G[Generator Mono or Stereo] --> LP[Layer Processor Chain]
    LP --> E[ADSR]
    E --> A[Gain]
    A --> P[Pan or Stereo Balance]
    P --> M[Layer Mix]
    M --> VP[Voice Processor Chain]
    VP --> V[Voice合計]
    V --> GP[Global Processor Chain]
    GP --> O[Stereo出力]
    S[Voice Source] --> T[Route評価]
    X[共有: Base / External Control] --> T
    T --> A
    T --> P
    T --> G
    T --> LP
    T --> VP
    T --> GP
```

図の「Route評価」は、Modulation Sourceから各段階のTargetへ値を供給する経路です（詳細は次章）。信号経路の各段階は次のように振る舞います。

| 段階 | 振る舞い |
|---|---|
| **ADSR** | Note OnでAttackから始まり、Decayを経てSustainで待機する。Sustain中のKey Upでは待機し、実際のRelease位置（通常のNote OffまたはPedal Up）で現在値からReleaseへ進む。Attack / Decay / ReleaseはLogarithmic・Linear・Exponential・S-Curveから選び、ExponentialとLogarithmicの減衰深度は`decay_depth_db`で決まる。0秒のAttackとReleaseには0.5msのDeclick Floorを適用し、`declick: false`のときだけ0フレームにする |
| **Gain** | Base値とRouteをdB Domainで加算してClampし、線形Gainへ変換する。ADSRとDynamic Gainを順に乗算し、dBの変化は聴感上一定のGeometric補間で適用する |
| **Pan** | Mono Generatorは定電力Pan、Stereo GeneratorはCombined Panで左右へ振り分ける。Combined Panは中央でMono Panと同じ0.00 dBになり、Hard Panでも両Channelの情報を失わない |
| **Tuning** | Base値とRouteをCentで加算し、Oscillatorの周波数またはSampleの再生速度へ変換する |
| **Processor** | 各配置で使える種類とFieldは[`references/processors.md`](../.agents/skills/create-instrument/references/processors.md)を参照。Dynamic ParameterはBlock内で滑らかに変化する。Modulation FXはGlobal Chainに1つのStateを共有し、DynamicsはDetector Levelを`stereo_link`の比率で左右Linkして判定する。Stereo GeneratorのLayer Stateは左右独立で、Mono GeneratorではMono側だけを確保する |
| **Voice Headroom** | 全Voiceの合計へ`performance.headroom`のGainを乗算する。`auto`は`polyphony`の逆平方根、`none`は1.0、`fixed_db`は指定dBを使う |
| **Global Tail** | Global Delay・Reverb・Chorus・Flanger・PhaserはActive Voiceがいなくても毎Block処理する。Noteの終了やVoice Stealingで停止・初期化されない |
| **Voice Tail** | Lookaheadを持つVoice Processor（Gate / Limiter）は、全Layerが終わった後も`intrinsic_latency_frames`の合計分だけVoice BufferをドレインしてからVoiceをIdleへ戻す。最後のノートの末尾が欠けない |
| **DC Blocker** | Global Processor Chainの後、最終出力へ7 Hzの1次High-passを適用する。Generation切替でも同じFilter Stateを連続して使う |

### Note Off、Sustain、Stealing、Choke

| タイミング | 振る舞い |
|---|---|
| Note Off（Sustain Up） | Note IDでVoiceを探し、Activeな`note_on` Layerを現在のADSR値からReleaseへ移行 |
| Note Off（Sustain Down） | Key状態だけ解除し、VoiceはActiveのまま保持。Layer ADSR、Modulation Envelope、待機Layerの開始は行わない |
| Pedal Up | Key Up済みで保持中のVoiceへ、Note Offと同じRelease処理を適用。Keyが押下中のVoiceはReleaseしない |
| Note Off（待機Layerあり） | 待機していた`note_off` Layerを独立したADSRのAttackから開始。待機Layerがある間は、Note On Layerが先に終了してもVoiceを保持 |
| Steal開始 | 古いVoiceをDrain枠へ移し、Raised Cosineで5msかけてフェードする。新しいNoteは同じFrameから発音する |
| Steal完了 | Drain VoiceのFadeが終わったらDrain枠をIdleへ戻す |
| Choke | 同じChoke GroupのNote Onで、鳴っているNoteを5msで音量ゼロへFadeする。Voiceを再利用する場合は古いVoiceをDrain枠へ移し、新しいNoteを同じFrameから開始する |
| Voiceの解放 | Active Layerと待機Layerがすべて終わり、Voice Processorに残留したFrameを吐き出したらIdleへ戻る |

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Active: Note On
    Active --> Active: Note Off（Sustain Down）
    Active --> Releasing: Note Off（Sustain Up）
    Active --> Releasing: Pedal Up（Key Up済み）
    Releasing --> Idle: Release完了
    Active --> FadingOut: 同じChoke GroupのNote On
    Releasing --> FadingOut: 同じChoke GroupのNote On
    FadingOut --> Idle: Fade完了
```

Voice StealingではVoice SlotそのものをDrain枠へ退避するため、Active、Releasing、FadingOutのどの状態からでも新しいNoteを0フレーム遅延で開始できます。Drain Voiceは最大16枠をPrepare時に確保し、`polyphony`が16未満なら同時発音数分だけ用意します。

Sustain Down中のNote OffはReleaseを保留するだけなので、VoiceはActiveのまま残ります。保留中かどうかはKeyの押下状態とPedalの状態で管理し、保留中のVoiceも通常どおりVoice Stealingの対象です。

### Performance Mode

PolyphonicではNoteごとにVoiceを割り当てます。MonophonicではVoiceを1つだけ使い、最後に押されたNoteを発音します。Current Noteを離したときに他のHeld Noteがあれば、最後に押されたHeld Noteへ戻ります。Sustainだけで保持されている音はHeld Noteではないため、新しいNoteとのLegato接続には使いません。

Monophonicの`legato`が有効なConnected Transitionでは、同じVoiceのGenerator、Layer / Voice Processor、Envelope、Modulation Sourceを継続し、Note ID・Note Number・Velocityだけを更新します。`legato`が無効な場合もVoice・Layer Processor・Delay CompensationのStateを保持し、ADSRを現在値から再上昇させます。Generatorの位相は`phase_mode`に従い、`reset`と`random_deterministic`だけがNoteごとに初期化します。Note-off Trigger Layerは実際にReleaseへ入るNote Offでだけ開始します。

PortamentoはConnected TransitionとHeld Noteへの復帰にだけ適用され、Cents Domainで現在のPitchから新しいNoteへ滑らかに移動します。通常のLayer TuningやそのModulation Routeとは別に合成されるため、専用Parameterはありません。Sustainだけで残ったVoiceからの新しいNoteはFresh Startです。

## ParameterとModulation

音色の骨格は音源定義で決まりますが、フィルタの開きやビブラートのような動きは、実行中にParameterへ値を供給することで実現します。コンパイル済みの音源はParameter Catalog、Source Table、Target別Route Tableを持ち、音声処理では文字列IDではなく整数Handleだけを扱います。

| 要素 | 振る舞い |
|---|---|
| **Base Parameter** | Descriptorで変換したControl値をParameter Smootherへ入れ、各ParameterのSmoothing時間を時定数とする1次IIRでTargetへ近づける。Exponential Smoothingは4 Frameの線形Segmentとして描画するため、Blockの分割方法によらず同じSample値になる |
| **Route** | 同じTargetについてDefinition順に、Curve後のSourceへDepthを掛けて加算する。`depth_control: "mod_wheel"`があるRouteは、さらに共有Mod Wheelを倍率として使う。Linear TargetはNative Domain、Log2 TargetはOctave Domainで合計し、Targetの定義域に従って適用する |
| **Parameter Span** | 最大32 Frame単位で全Voiceへ同じ値を渡す。高速なLFO、短いModulation Envelope、Envelope Follower、32 Frame以下のStep、動作中のParameter Smoothing、Analog Driftがあるときは4 Frame単位へ細分化する。Span境界は絶対Frame位置の格子に整列し、細分化の判定も格子の終わりまで保つ。Analog Driftの評価点は4 Frame格子に整列する |
| **Source Span** | VoiceごとのSourceは、格子またはSource自身の境界（Envelopeの段階やStepの切替など）までを1つの直線で描く。BlockやEventで途中を区切っても同じ直線の一部を使うため、曲線のEnvelopeもBlockの分割方法に依存しない。Note Off、Legato、Tempo変更だけが、その位置から新しい直線を始める |
| **Sourceの所属** | `velocity`・`key_tracking`・LFO・Modulation Envelope・Random・MSEG・Step・Sample & Hold・Smooth RandomはVoiceごと。Pitch Bend・Mod Wheel・Aftertouch・Macro・Beat Phase・Bar Phaseは全Voiceで共有するInstrument Source |
| **Note Off伝播** | Layer ADSR・Operator ADSR・Modulation Envelopeへ伝える。LFOとRandomはVoiceの終了まで保持し、終了時に初期値へ戻す |
| **Reset** | Base Parameter、Macro、Vector Axis、External Control、Held Note、Portamentoを定義の初期状態へ戻す |

### Analog Drift

`analog_drift`を指定すると、Voiceごとに決定論的なPitchとFilterの揺らぎを加えます。`seed`、`voice_slot`、`note_id`、Channelから作る乱数を`rate_hz`で補間し、`pitch_cents`をLayer Tuningへ、`filter_cents`をFilter系ProcessorのCutoffへ乗算します。Driftは絶対4 Frame格子で評価し、その4 Frame区間では一定値として適用するため、Blockの分割方法によらず同じSample値になります。

### LFO位相モード

LFOは`phase_mode`でNote開始時の位相を決めます。`reset`は定義した初期位相へ戻し、`random_deterministic`はNote IDとSource IDから決定的な位相を作り、`free_run`はInstrument全体で共有する位相をNoteをまたいで進めます。`free_run`の位相はVoiceではなくGenerationが保持するため、同時に鳴るVoiceは同じ位相を参照し、Blockの分割方法にも依存しません。

連続するParameterはSpan内でStart / Endの値を受け取り、各Sampleへ補間します。Linear ScaleはNative Unitで線形補間し、Log2 ScaleはNative Unitで等比補間します。どちらも正規化座標での移動がSpan内で保たれるため、Parameter Change、Parameter Ramp、Modulation RouteのいずれでもNative Unitへの変換時刻に依存しない結果になります。Processorの種類・配置・順序、Filter Mode、EQ周波数、Delay容量などCompile時に決まる値は、Process中に変更できません。

Parameter Rampはその時点の実効値から開始し、指定された正のFrame数で終了値へ到達します。開始値はEventに含めず、常に現在値へ連続して接続するため、進行中のRampやSmoothingを置き換えてもStep Jumpは生じません。正規化座標で線形に進むため、Log2 ScaleのParameterではNative Unitで等比的に変化し、開始と終了のFrame位置と値はDurationによらず正確です。Mod WheelのDepth制御は共有Control Smoothingを使い、Wheelをゼロへ下げてもVoiceのLFO位相は進み続けます。

Pitch Offsetは外部Controlの0〜1区間を超える値も保持し、実周波数へ変換した段階でGeneratorのDSP境界を適用します。Panなど定義域を持つParameterはRoute加算後にその範囲へ収めます。Routeの加算順と値域の適用は、BlockやVoiceへの分割に依存しません。Control変換と加算の契約は`references/modulation.md`を参照してください。

## 実行上の約束事

RealtimeでもOfflineでも、Coreは次の契約に従います。ここがCoreの振る舞いに関する正本です。

**Prepare**

| フェーズ | 内容 |
|---|---|
| Prepare | 同時発音数分のVoiceとDrain Voice枠を作り、Scratch Buffer・FreeRun LFO位相・DC Blocker・Physical String Delay・Native Modal Handle・Time Stretch Latency・Grain Pool・Wave Sequence Slot・Layer遅延補償Buffer・Gate / LimiterのLookahead Bufferを確保します。Sample RateがCompile時と異なる場合は失敗します（Block Sizeの変更だけは許可） |
| Activate / Deactivate | Audio Streamの開始前にActivateし、停止後にDeactivateします。どちらも準備済みResourceを保持します |
| Reset | 全Voice・Drain Voice・位相・ADSR・Noise Stream・Physical StringのDelay / Filter / Dispersion・Modal Resonator・Sample Cursor・Grain Pool・Wave Sequence Slot・Processor・Gate / LimiterのLookahead BufferとDetector State・External Audio Delay / Follower・Base Parameter・External Control・DC Blocker・FreeRun LFO位相・絶対位置を、初期状態へ戻します |
| Prepare失敗 | 新しいResourceを公開せず、既存のPrepared Resourceがあればそのまま維持します |
| Process / Reset中のNative DSP失敗 | 出力を無音化してErrorを返し、RuntimeをFaultedまたは未準備状態へ移行します。再利用にはPrepareが必要です |

**Process中に禁止する操作**

- JSONの解析、Fileの読み書き、Assetの読み込み・Sample Rate変換・Hash計算
- メモリの新規確保
- 通信、同期Log、Blockする待ち合わせ

**決定性**

ProcessはPrepareで確保したStateを使い回し、実行中に新しいStateを確保しません。Resetではこれらを初期値へ戻すため、同じEvent Sequenceを初期化直後のRuntimeとReset後のRuntimeへ与えた結果は一致します。

ConvolutionはIRを64 tapのDirect FIRと4段の非均一FFT Partitionへ分割し、積和を処理Frame数に応じて分散します。Direct FIRがLag 0〜63を処理するため固定Latencyを持たず、IRが長くなると各Frameの計算量だけが増えます。Partition境界で行うFFTと出力生成の規模はIR長に依存せず、Blockの分割方法によらず同じ出力になります。

**固定Latency**

Processor固有のLatencyは`intrinsic_latency_frames`に集約し、Layerの最大Path LatencyにVoice Chain、Global Chainの順で加算した値が`reported_latency_frames`になります。Lookahead付きGateは`lookahead_ms`分だけCarrierを遅らせ、Limiterは`lookahead_ms`に`true_peak`の4x補間Group Delay 6 framesを加えます。外部Audioを検波するProcessorは、手前のLatencyを`ExternalInputDelay`で補償してCarrierと同じ時刻に整列させます。

**エラー時の扱い**

- 不正な入力やContextの不一致はErrorとし、そのBlockの出力を無音にします
- Native側の失敗もRust側Processorの失敗も、原因を示すErrorとして報告します

## Runtime Update

構成を変更する場合は、Control側で新しいDefinitionをCompileし、候補Runtimeが使用するProcessSpecで`PreparedInstrumentUpdate`を完全にPrepareします。Audio Callbackへ渡されたUpdateはBlockの開始時にだけPublishされます。CompileやPrepareが失敗した場合は、現在のRuntimeと再生を維持します。

Publish後は、新しいNoteがActive Generationで始まり、すでに発音中のNoteはRetired Generationで旧Definitionを保持します。Note Off、Sustain、Pitch Bend、Mod Wheel、Aftertouchは全Live Generationへ届き、Parameter Change / RampはActive Generationだけが受け取ります。Parameter EventのCatalog Revisionが現在のRevisionと異なる場合、Eventは無視されてStale Counterだけが増えます。

Retired Generationは、VoiceとHeld Noteがなくなるまで処理対象に残ります。旧Global Processorを含む不要なResourceは`take_reclaimable`でControl側へ移し、Audio CallbackでHeap Freeを発生させずに破棄します。Live Generationは最大8世代です。上限、ProcessSpec、入力Bus、または固定Latencyの条件を満たさないPublishは現行Runtimeを維持したまま失敗します。

Global ProcessorはInstrument全体に1組だけ存在します。Voice Sum後の各共通Spanで、そのSpanのActive GenerationのGlobal Targetを評価してからGlobal Chainへ渡します。共通SpanはEvent境界、量子化境界（通常32 Frame、高速変調時4 Frame）、Parameter Rampの終端、Transport境界で決まり、Retired Generationが存在する間もこの順序を保ちます。

Global Processorの構成変更は5msのEqual-power Crossfadeで切り替えます。切替中の再PublishはTransition Busyとなるため、FrontendはPrepared Updateを保持して切替完了後に再試行します。Crossfade中はOld / New Global Chainをそれぞれ同じSpanへ適用し、Span内の進行位置で混ぜます。Reported LatencyまたはExternal Input Channel数が変わるUpdateはLive Publishせず、Streamの再ActivateとHost側のLatency / Bus更新が必要です。

## Realtime Adapter

Realtime演奏でもCLIは同じ`process`経由でCoreを呼びます。CoreはAudio Device APIやMIDI APIを参照しません。

**Callbackへの分割**

Host Callbackに渡されるFrame数は要求値と異なることがあるため、Adapterは1回のCallbackを最大Block Size以下のBlockへ分割します。Blockの`absolute_frame`は連続させ、実際に渡されたFrame数は最小・最大・回数として記録します。

**MIDI Eventの受け渡し**

- Live MIDI Eventは、接続開始からのTimestampと到着順を保持したまま固定容量4096のQueueに入ります
- Audio Callbackが次のBlockの先頭でQueueから取り出し、Timestampと到着順で整列して適用します。Audio Clockへの精密な変換はしないため、EventはBlock先頭の位置で鳴ります
- Queueが満杯になった場合は破棄や上書きを行わず、Sessionを停止します

**出力とDeviceの条件**

- Coreの出力は確保済みPlanar `f32` Stereoです。AdapterがDeviceのSample Formatへ変換し、ch 0 / 1へLeft / Rightを出力します。3ch以上では残りを無音にします
- Mono Device、PCM以外のFormat、要求Buffer非対応のDeviceはStream開始前に拒否します

**Callback内での動き**

Callbackで行うのはInput Queueからの固定Frame取り出し、Event Queueからの取り出し、Block境界のPrepared Update Publish、`process`の呼び出しだけです。前章の禁止操作に加え、Device Queryも行いません。Device選択、DefinitionのCompile、RuntimeのPrepare / Activate、Input Streamの起動はCallback開始前に完了させておきます。Stream停止後はRuntimeをDeactivateしてからSessionを破棄します。

Audio Input CallbackはCPALのNative Sample Formatを`f32`のFrameへ変換して固定容量Queueへ書き込みます。Queueが空いたままOutput Callbackが進んだFrameは0で埋めてUnderflowを記録し、Queueが満杯のときは新しいInput Frameを破棄してOverflowを記録します。Input StreamのDevice Errorは致命的なAudio Input Errorです。Input Queueは固定容量で、Callback内のAllocationやBlockする待ち合わせを行いません。

`play`のTempoと拍子はSession開始時に固定されます。Audio CallbackのAbsolute FrameからBeat / Bar位置を求めて各Process Contextへ渡すため、Callbackの分割数が変わってもTempo同期Sourceの位置は変わりません。Macro CCは開始前にParameter Handleへ解決され、MIDI Callbackでは既存のParameter Changeへ変換されます。

**エラー時の扱い**

- Process Error、Audio Device Error、MIDI Error、Event Queue Overflowは出力を無音にして致命的状態へ遷移し、終了時に原因に対応する`PROCESS_ERROR` / `AUDIO_DEVICE_ERROR` / `MIDI_ERROR`を報告します。Input Underflow / OverflowはCounterを表示してSessionを継続します
- Realtime Schedulingの拒否はWarning、Xrunは回数として記録し、Sessionを継続します

## Offline Render

書き出しでは、CoreのRendererが同じ`process`をBlock単位で繰り返します。

```mermaid
flowchart LR
    A[長さをFrame数へ変換] --> B[Prepare]
    B --> C[Activate]
    C --> D[BlockごとにProcess]
    D --> E[Deactivate]
    E --> F[RenderedAudio]
```

- 長さは「秒 × Sample Rate」を整数へ丸め、Tail Frame数を足します
- `tempo_bpm`は正の有限値を受け付けます。Tempoと拍子を持つMusical Time Mapを使う場合、変更Frameを跨がないようにBlockを分割し、Beat / Bar位置をProcess Contextへ渡します
- 最後のBlockは残りFrame数だけ処理するため、余分なSampleはできません
- Coreは左右のSample列を返し、WAVへの変換はCLIが行います

### 観測

Rendererは、音を作る同じRuntimeから、発音中の値とLayerごとの音を取り出せます。

| 観測 | 取り出し方 |
|---|---|
| Trace | 観測するFrameでBlockを区切り、`process`の合間にRuntimeの現在値を読む。値の計算は発音と同じ関数を使う |
| Layer Stem | Layerの遅延補正とChokeの後、Voice Mixへ加算する位置で記録する。Block分割は増えないため、通常の出力は記録の有無で変わらない |

Layer Stemには、後段の線形な処理であるVoice Stealing時のFade、Voice Headroom、DC Blockerを同じ特性で適用します。先頭から取り除くのはLayer間の遅延補正の分だけで、Voice / Global ProcessorのLatencyは含みません。記録用のBufferはOffline Renderだけが確保します。

### Musical Time

`ProcessContext`の`beat_position`はQuarter-note単位の連続位置、`bar_position`は小節単位の連続位置です。Tempo変更ではBeat / Barを連続させ、拍子変更ではBeatを連続させたまま新しい小節境界からBarを始めます。`transport_beat_phase`と`transport_bar_phase`はこの位置の小数部分を共有して参照します。

LFO、Step、Sample & Hold、Smooth Randomの`per_beat`、およびMSEGの`beats`はこのBeat位置を時間基準にします。Step切替、MSEG Segment終端、Random更新、Transport PhaseのWrapはProcess内の境界として扱い、境界をまたぐ値を一つの線形Spanへ混ぜません。

**開発用のSine Runtime**

`dev render-sine`で使う最小のRuntimeです。Voiceの仕組みを持たず、Event列を受け取るとErrorになります。Prepareで周波数（Nyquist以下）を検証し、Native Oscillatorの信号を左右へコピーします。

## Generatorの実行時振る舞い

ここからは参照用です。ここまでのBlock処理・Noteの一生・Modulationは全Generator共通で、以下はGeneratorごとに異なる振る舞いだけを示します。Fieldの制約・Rangeは`references/generators.md`を参照してください。

### Oscillator

Note番号とTuningから周波数を決め、基本波形（Sine / Saw / Square / Triangle / Pulse）を生成します。

| 項目 | 振る舞い |
|---|---|
| 位相 | `phase_mode`が`reset`ならNoteごとにCompile時の初期位相へ戻し、`free_run`なら現在の位相を継続し、`random_deterministic`ならNote IDとComponent Indexから決定的な初期位相を作る |
| 基本波形 | Pulse Width・Hard Sync Ratio・Waveshaping Amountは滑らかに変化 |
| Hard Sync | Master / Slaveで倍音を合成。Sineでは使えない |
| Unison | 固定Component数でDetune・位相・Stereo配置。2 Voice以上でStereo出力 |
| Phase Distortion（Sine限定） | 位相の非線形Map。Hard Syncと併用不可 |
| Feedback（Sine限定） | 直前Sampleで自己変調。Hard Syncと併用不可 |
| Waveshaping | ADAA1の`tanh`とDC Blockerで整形し、AmountでDry / Wetを混ぜる |
| Wavefold | 全Waveformで使用できる。ADAA2の正弦折り返しを2x Oversamplingで処理する |

### Noise

White / Pink / Brownを決定的乱数で生成します。Stereo Correlationで左右の相関を制御し、常にStereo出力します。Pinkは16 RowのVoss-McCartneyで生成し、発音開始時に各行を乱数で埋めて定常Spectrumへ即座に入ります。White・Pink・Brownの定常RMSは同じ値になるよう正規化します。

### Physical String

Stereo Generatorです。Note開始時にDelay Line、Loop Filter、Dispersion All-pass、ExciterをResetし、Layer Hash・Note ID・定義のSeedから決まるExciterを1回だけ発生させます。Sustain中に自動で再励振することはありません。

```text
Exciter → Low-pass → DC Blocker → Pick Comb
   ├── x0.85 → Waveguide A（水平偏波）
   └── x0.52 → Waveguide B（鉛直偏波、+1.8 cent）
                     ↓
         Givens Coupling → Stereo Mix → 3-Band Body Resonator
```

各導波管はThiran 1次All-passのFractional Delay、1次Low-pass、4段Dispersion All-pass、Loop内DC Blockerで構成します。Note Frequencyと`brightness`・`stiffness`から各Filterの基本波位相遅延を求め、Delay長を補正して±1 cent以内のPitchに保ちます。`decay_seconds`は周波数ごとのFeedback GainへのT60変換、`pick_position`はNote On時に確定するExciterのコムFilter、`coupling`は偏波間のGivens回転、`body_resonance`は110 Hz / 240 Hz / 480 Hzの固定Peak EQのDry/Wetです。TuningとGenerator Targetは同じSpan位置式で補間するため、Block Sizeを変えても同じ時間軸をたどります。

Delay BufferとScratch BufferはPrepare時に確保し、Process中に拡張しません。Note OffではGeneratorを止めず、Layer ADSRのReleaseだけを後段で適用します。

### Modal

Stereo Generatorです。Note開始時に共通ExciterとNative SVF BankのStateをResetし、Exciterの出力をRender Spanにつき1回Native側へ渡します。Native側はSpanのStart / Endを16 frameの制御グリッドで補間し、グリッド間は係数を保持して、固定Mode数のStereo Cytomic SVF Band-pass Bankで共鳴を計算します。

`structure`は非調和Mode間隔、`brightness`は高次Modeの残留、`decay`は共鳴のDamping、`position`は打撃位置のMode重み、`stereo_width`は偶数次・奇数次ModeのL/R定位を制御します。`mode_count`はCompile時に決まり、Render中に変わらず、Resetでは同じMode数・Sample Rateで初期化し直します。Native Errorや非有限出力時はBufferを無音化してErrorにします。

### Additive

1〜64個のPartialのSineを加算します。出力はMonoです。

| 項目 | 振る舞い |
|---|---|
| Morph | A/Bの振幅だけを補間（周波数・位相は不変） |
| Spectrum Tilt | 高域Partialの減衰傾斜 |
| Inharmonicity | 高域の周波数比を非整数化 |
| 高域の扱い | NyquistへClampせずPartialごとの消え方を維持し、滑らかに減衰 |
| 正規化 | 全PartialのEnergyで正規化 |
| ADSR | Partial個別のADSRを指定可。Layer ADSRはPartial合計の後に適用 |

### Formant

整数倍Partialへ母音共鳴の5本Bandを適用します。出力はMonoです。

| 項目 | 振る舞い |
|---|---|
| Vowel Position | 隣接Profileを補間（周波数・帯域幅は幾何平均、GainはdB線形） |
| Formant Shift | Bandの中心周波数と帯域幅だけを移動（基音Pitchは不変） |
| Throat | 帯域幅を拡大・縮小 |
| 包絡 | 5本のBandをカスケード2極共振器のAll-pole声道包絡として合成し、Band Gainを帯域重みとして適用 |
| Aspiration | 2.2 kHz / Q 1.2のBand-pass Noiseを加算 |
| 初期位相 | Schroeder位相で倍音のOnsetを分散 |
| ADSR | Formant固有のものはなく、Layer ADSRをPartial合計の後に適用 |

### Wavetable

Compile時にWAVをFrame分割して帯域別Tableを作り、全Voiceで共有します。

| 項目 | 振る舞い |
|---|---|
| Voiceごとの状態 | Unison Component分の位相だけ |
| Table | Frameを2048 Sample以上へZero-paddingし、1/2 Octave刻みのHarmonic Band TableをCompile時に生成 |
| Position | Frame間を補間し、周波数帯に応じたTableを選ぶ |
| Crossfade | 選択Bandの境界から1.5半音幅だけで隣接する安全BandとCrossfade |
| 位相正規化 | `preserve` / `align_fundamental`（基本波をSineのZero-crossingへ）/ `minimum_phase`（実Cepstrum） |
| Sample Rate | SourceのSample RateはPitchに使わない |
| 無効化 | Asset準備に失敗したLayerは発音候補から除外 |

### Spectral

Compile時にSTFT解析でMagnitude・絶対位相・瞬時周波数を準備し、全Voiceで共有します。

| 項目 | 振る舞い |
|---|---|
| 再構成 | Mid振幅からPeakを検出し、Peak基準のIdentity Phase LockingでL/R位相を再構成する。Transient Frameは解析位相へReset |
| 位相差 | Stereoは優勢Channelの位相へLockし、従属Channelは解析時の位相差を保持 |
| Morph / Blur | A/B Morphと時間方向のBlur。Mono / Stereoを保持 |
| Latency | `fft_size - hop_size`分を報告し、他Layerへ補償される |
| 無効化 | A/B Channel不一致はCompile Error。Bの準備失敗はLayer無効化（Aだけへはフォールバックしない） |

### Operator Modulation

4 OperatorをCompile時に確定した固定Topology順に評価します。実行時にAlgorithm名を参照しません。

| 項目 | 振る舞い |
|---|---|
| Mode | Phase（PM）/ Frequency（FM）/ Amplitude（AM）/ Ring |
| Carrier | Carrierだけが出力を持ち、他のOperatorは変調信号だけを供給 |
| Feedback | 直前2 Sampleの平均で自己変調（AM / Ringでは不可） |
| Oversampling | `none` / `2x` / `4x`。`2x` / `4x`ではOperator Engine全体を高Sample Rateで評価し、Downsamplerで1xへ戻す |
| Unison | 2〜4 VoiceでStereo、ADSRは全Componentで共有 |

### Sample

Compile時にZoneごとのRegion・方向・Loop・Time Modeを確定し、同じAssetのPrepared Audioを全Voiceで共有します。

| 項目 | 振る舞い |
|---|---|
| Zone選択 | NoteとVelocityで選び、同一条件のRound Robin GroupはDefinition順に交代 |
| Cursor | Octave MipmapからPlayback Ratioに応じた帯域制限Levelを選び、4点補間で進む。Region外を参照しない |
| Loop | Region内に置き、Crossfadeで境界を滑らかに |
| Time Mode | `resample`（Pitchと連動）、`fixed_stretch` / `tempo_sync`（Pitchを保ってDurationだけ変える） |
| Stretch Preset | `default` / `percussive` / `pad`ごとに解析窓長を固定し、Runtimeでは再Prepareしない |
| Stretch 制御 | Formant Shift / Base、Tonality Limit、Output Seekによる先頭整列、Playback Rateを保ったFlush |
| Latency | Time StretchのLatencyは他Layerへ補償。Reverseとは併用不可 |

### Granular

アクティブ64 Slotと予備8 SlotのGrain PoolをVoiceごとに持ち、Sampleと同じPrepared AudioからGrainを生成します。

| 項目 | 振る舞い |
|---|---|
| Scheduler | 絶対Sampleタイムラインで動作し、Spawn位置にSchedulerの端数を使う。Block Sizeに依存しない |
| Parameter | Position・Grain Size・Density・Pitch・Randomness・Pan SpreadはGrain開始時に確定させ、発音中のGrainへは後から適用しない |
| Window | Hann / Tukey / Gaussian。Grainの境界で0になる |
| 正規化 | DensityとGrain Sizeから期待Overlap Energyを求め、20 msの一次平滑でGainを更新する |
| Pool枯渇 | 最古のGrainを4 msでFade-outし、予備Slotへ新規Grainを置く |
| 乱数 | 定義のSeed・Layer・Note・Grain番号から決定的に算出し、Voice処理順に依存しない |
| Position反射 | RandomnessによるずれはRegion端で鏡面反射する |
| 帯域制限 | Playback Ratioに応じたOctave Mipmapを4点補間で読む |
| Pan | Mono AssetはGrainごとに定電力PanでStereo配置 |
| Note Off | Grainを破棄せずLayer ADSRのReleaseへ進む。Positionを固定すればFreeze、LFO等で動かせばScrubになる |

### Wave Sequence

Compile時に各StepのAsset・Region・Duration・方向・Pitch・Gainを確定し、Voiceごとに現在Stepと次Stepの2 Slotを持ちます。

| 項目 | 振る舞い |
|---|---|
| Direction | Forward / Reverse / Ping Pong。Loop有効時だけ終端から先頭へ戻る |
| Duration | Seconds（Sample Rate基準）またはBeats（Tempo基準）。再生はOne-shotとLoopを選べる |
| Crossfade | 隣接Stepを定電力で混合 |
| One-shot終端 | 3 msのCosine Fadeで終端Clickを防ぐ |
| Loop境界 | 終端5 msでLoop先頭と等振幅Crossfadeする |
| 帯域制限 | Playback Ratioに応じたOctave Mipmapを4点補間で読む |
| 利用できないStep | 削除せず、Durationを保持した無音Stepとして進行（後続Stepの時間を変えない） |
| 終了 | 最後のOne-shot Stepを終えてLoop無しならGeneratorを終了。Note Off後は通常のLayer Lifecycleに従う |

### 複数Layerの同時発音

複数GeneratorはDefinitionのLayer順に同じVoiceへ加算されます。Formant（共鳴）+ Additive（倍音芯）+ Sample（Attack）+ Noise（Air）のように役割を分担できます。

| 項目 | 振る舞い |
|---|---|
| Parameter | 各GeneratorのDynamic Parameterは、単体と同じRoute評価へ統合される |
| Latency | SpectralのLatencyが最大のとき、他Layerへ遅延補償を確保してTransient位置を揃える |
| Voice Stealing | FreeRun設定のGenerator位相を引き継いだうえで、全Layer・Processor・Sourceを新しいNoteとして開始する |
