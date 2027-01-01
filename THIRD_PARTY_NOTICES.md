# Third-party Notices

Sonalloyは次の外部ソフトウェアを利用します。各Licenseの原文は依存SourceまたはCargo Registryに含まれるLicense Fileを参照してください。

## Native

### DaisySP V1.0.0

- Project: Electrosmith DaisySP
- Fixed Commit: `a0494a3adb67f549e18dfd71a35fa656f65b38b6`
- Repository: <https://github.com/electro-smith/DaisySP>
- License: MIT License
- Usage: `Source/Synthesis/oscillator.cpp`によるBasic Oscillator、`Source/Synthesis/variableshapeosc.cpp`によるHard Sync Oscillator、`Source/Filters/svf.cpp`によるFilter Processor、`Source/PhysicalModeling/resonator.cpp`によるModal Generator

SonalloyではDaisySPのSourceを変更せず、Sonalloy固有のOpaque HandleとResult CodeをWrapper側へ実装しています。

### Signalsmith Stretch 1.3.2

- Project: Signalsmith Stretch
- Fixed Commit: `57b93f4e9206a089a45387eaa39bdc9f310d3308`
- Repository: <https://github.com/Signalsmith-Audio/signalsmith-stretch>
- License: MIT License
- Usage: SampleのPitch分離、Fixed Stretch、Tempo Sync

### Signalsmith Linear 0.3.1

- Project: Signalsmith Linear
- Fixed Commit: `5668673560146a9cfe38c25315071e3fd68c8317`
- Repository: <https://github.com/Signalsmith-Audio/linear>
- License: MIT License
- Usage: Signalsmith Stretchが使用するSTFT / FFT基盤

## Rust crates

Rust crateの依存とVersionは`Cargo.lock`で固定しています。各crateはそれぞれのLicense条件に従います。
