# CLAP / VST3プラグイン

`sonalloy-plugin`は、DAWからSonalloyの音源を演奏するためのInstrumentプラグインです。CLAPとVST3を同じ実装から生成し、音源定義のCompileと音声処理にはCLIと同じCoreとRuntimeを使います。

本書は「DAWでの使い方 → ホストとの対応 → 音源のロードとThread → ビルドと検証 → 互換性の維持」の順に説明します。Runtimeの処理契約そのものは[`runtime-processing.md`](runtime-processing.md)を参照してください。

## DAWでの使い方

1. 音源トラックへSonalloyを追加し、プラグイン画面を開く
2. **Open…**でInstrument Definition JSONを選ぶ
3. 定義したMacroが画面へ並び、DAWのオートメーションからも操作できる
4. 定義やAssetを編集したら**Reload**で読み直す

| 場面 | 振る舞い |
|---|---|
| 音源が未選択 | 無音を出力する |
| 定義が不正 | Field Path付きの診断を表示し、選択中の音源とMacroの値を変更しない |
| CompileやPrepareに失敗 | 診断を表示し、演奏中の音源を鳴らし続ける |
| 演奏中の差し替え | 発音中のNoteを止め、新しい音源へ切り替える |
| 演奏中にProcess Errorが発生 | 無音にして診断を表示する。Reloadで復帰する |

**プロジェクトの保存**: 選んだ定義のJSON本文とそのFile Path、Macroの値がDAWのプロジェクトへ保存されます。定義Fileをあとで編集や削除しても、プロジェクトは保存時の定義で開きます。WAVなどのAssetは保存せず、定義のFile Pathを基準に読み込むため、別の環境で開く場合は同じPathに置いてください。

## ホストとの対応

### Parameter

公開するParameterは`Macro 1`〜`Macro 16`で固定です。音源定義の`macros`と並び順で対応し、音源が使わない番号は何にも作用しません。

音源ごとに異なるParameter Catalogをそのまま公開すると、音源を差し替えるたびにDAWのオートメーションが別のParameterを指してしまいます。Schemaが許すMacroの上限と同じ数を固定で公開することで、どの音源でも割り当てを保てます。DAWから動かしたいParameterは、音源定義でMacroからModulation Routeを引きます。

Macroの既定値は、画面から音源を開いたときに適用されます。プロジェクトを開いたときは保存された値を使います。

### Event

| ホストの入力 | Runtime Event |
|---|---|
| Note On / Note Off | `NoteOn` / `NoteOff`。Voice ID・Channel・Keyで対応するNoteを特定し、Voice IDがなければ同じKeyの古いNoteから止める |
| Choke、CC 120 / 123 | 該当する押下中Noteの`NoteOff` |
| CC 1 / CC 64 | `ModWheel` / `SustainPedal` |
| Pitch Bend / Channel Pressure | `PitchBend` / `Aftertouch` |
| Macroのオートメーション | `ParameterChange`。変更位置でBlockを分割し、Sample単位の位置で適用する |

Noteごとの表現（Poly Pressure、CLAP / VST3 Note Expression）と、上記以外のCCは使用しません。

### Audio、Transport、Latency

- 出力はStereo 1系統です。Sidechain入力`External Audio`は、定義が`external_audio`を宣言した音源だけが使います。Mono定義には左右の平均を渡し、未接続なら無音として扱います
- Tempo、拍子、Beat / Bar位置、再生状態をProcess Contextへ渡します。ホストが提供しない項目は120 BPM、4/4、位置0で補います
- 音源の`reported_latency_frames`をホストへ報告します。Latencyが異なる音源へ切り替えると、ホストがプラグインを再起動して補正を更新します

## 音源のロードとThread

音源の差し替えは、画面の操作でもプロジェクトの復元でも同じ経路を通ります。

```mermaid
sequenceDiagram
    participant H as 画面 / ホスト
    participant S as InstrumentSlot
    participant B as Background Thread
    participant A as Audio Thread
    H->>S: 音源を選択（Revisionを進める）
    A->>S: BlockごとにRevisionを確認
    A->>B: ロードを依頼
    B->>B: Compile・Prepare・Activate
    B->>A: 準備済みRuntimeをQueueで渡す
    A->>A: Block先頭で差し替え、Latencyを通知
    A->>B: 古いRuntimeを返却
    B->>B: 破棄
```

| モジュール | 責務 |
|---|---|
| `params` | プロジェクトへ保存する状態（音源とMacro） |
| `loader` | Compile結果の保持、Runtimeの準備と破棄、診断の集約 |
| `engine` | Audio Threadが所有するRuntimeの処理、Process Contextの構築 |
| `events` | ホストのNote EventからRuntime Eventへの変換 |
| `editor` | 音源の選択、Macro、診断の表示 |
| `plugin` | 上記とホストのCallbackの接続、プラグインの識別情報 |

- Audio ThreadはLock-free QueueとAtomicだけでLoaderとやり取りし、Runtimeの確保と破棄を行いません
- ホストはプラグインを再起動せずに状態を復元することがあります。このためAudio ThreadがBlockごとにRevisionを確認し、差し替えを検知します
- `activate`ではロードを同期で完了させ、オフライン書き出しの先頭から音源が鳴る状態にします。Sample Rateが同じ再起動ではCompile結果を再利用します

## ビルドと検証

`cargo-nice-plug`がプラグインをビルドし、各OSの配置に合わせたBundleを`target/bundled/`へ作ります。

```bash
cargo install cargo-nice-plug --version 0.1.1 --locked
cargo nice-plug bundle sonalloy-plugin --release
```

生成された`Sonalloy.clap`と`Sonalloy.vst3`を、DAWが検索するディレクトリへ置きます。

| OS | CLAP | VST3 |
|---|---|---|
| Windows | `%LOCALAPPDATA%\Programs\Common\CLAP` | `%LOCALAPPDATA%\Programs\Common\VST3` |
| macOS | `~/Library/Audio/Plug-Ins/CLAP` | `~/Library/Audio/Plug-Ins/VST3` |
| Linux | `~/.clap` | `~/.vst3` |

CIはWindows・macOS・Linuxで、Bundleを`clap-validator`と`pluginval`（Strictness 10）へ通します。検証用のBundleは`--features nice-plug/assert_process_allocs`でビルドし、Process中にメモリを確保すると異常終了します。

## 互換性の維持

次の値はDAWのプロジェクトがプラグインと保存データを特定するために使います。変更すると既存のプロジェクトが開けなくなるか、オートメーションが外れます。

| 値 | 定義場所 |
|---|---|
| `CLAP_ID`、`VST3_CLASS_ID` | `plugin.rs` |
| Parameter ID `macro_1`〜`macro_16` | `params.rs` |
| 保存Field `instrument`とその構造 | `params.rs` |

`MAX_MACROS`を増やすと末尾へParameterが追加され、既存のIDは変わりません。

`egui`は`nice-plug-egui`が使うものと同じVersionにそろえ、両者を同時に更新します。プラグインフレームワークへの依存は`sonalloy-plugin`だけに許し、`scripts/verify/crate-deps.mjs`で検証します。
