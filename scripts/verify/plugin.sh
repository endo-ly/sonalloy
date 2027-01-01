#!/usr/bin/env bash
# Validates the Sonalloy CLAP and VST3 bundles with clap-validator and pluginval.
#
# Usage: scripts/verify/plugin.sh <bundle-directory>
#
# Requires the GitHub CLI authenticated through GH_TOKEN, and xvfb-run on Linux.
set -euo pipefail

CLAP_VALIDATOR_VERSION=0.4.1
CLAP_VALIDATOR_BUILD=0.4.1-127-g152b982
PLUGINVAL_VERSION=v1.0.4

bundles="$(cd "$1" && pwd)"
launcher=()
case "$(uname -s)" in
  Linux)
    clap_validator_platform=ubuntu-22.04
    pluginval_platform=Linux
    # pluginval opens the editor, which needs a display.
    launcher=(xvfb-run --auto-servernum)
    ;;
  Darwin)
    clap_validator_platform=macos-universal
    pluginval_platform=macOS
    ;;
  MINGW* | MSYS*)
    clap_validator_platform=windows
    pluginval_platform=Windows
    ;;
  *)
    echo "unsupported platform: $(uname -s)" >&2
    exit 1
    ;;
esac

tools="$(mktemp -d)"
trap 'rm -rf "$tools"' EXIT
cd "$tools"

gh release download "$CLAP_VALIDATOR_VERSION" --repo free-audio/clap-validator \
  --pattern "clap-validator-${CLAP_VALIDATOR_BUILD}-${clap_validator_platform}.zip" \
  --output clap-validator.zip
gh release download "$PLUGINVAL_VERSION" --repo Tracktion/pluginval \
  --pattern "pluginval_${pluginval_platform}.zip" --output pluginval.zip
for archive in clap-validator.zip pluginval.zip; do
  if [[ "$pluginval_platform" == Windows ]]; then
    # The bsdtar that ships with Windows reads zip archives.
    "$SYSTEMROOT/System32/tar.exe" -xf "$archive"
  else
    unzip -q "$archive"
  fi
done
# The Unix builds of clap-validator are tarballs inside the zip archive.
if [[ "$pluginval_platform" != Windows ]]; then
  tar -xzf clap-validator-*.tar.gz
fi

find_tool() {
  local tool
  tool="$(find . -type f \( -name "$1" -o -name "$1.exe" \) | head -n1)"
  chmod +x "$tool"
  printf '%s\n' "$PWD/${tool#./}"
}

"$(find_tool clap-validator)" validate --only-failed "$bundles/Sonalloy.clap"
${launcher[@]+"${launcher[@]}"} "$(find_tool pluginval)" --strictness-level 10 --validate-in-process \
  --validate "$bundles/Sonalloy.vst3"
