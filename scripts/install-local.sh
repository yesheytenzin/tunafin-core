#!/bin/sh
# Builds a release binary into ~/.local/bin (replacing any older one), then
# restarts the core the planned way so running terminals pick up the new build
# (never handing this shell's environment to a core it has to start).
set -eu
cd "$(dirname "$0")/.."
nice -n 10 cargo build --release
bin="${HC_INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$bin"
if [ "$(uname -s)" = Darwin ]; then
  app="target/release/Tunafin Core.app"
  rm -rf "$app"
  sh scripts/mac-bundle target/release/tunafin-core "$app"
  bash scripts/mac-sign "$app"
  "$app/Contents/MacOS/tunafin-core" --hc-install-bundle "$app/Contents/MacOS/tunafin-core" "$bin/tunafin-core"
else
  install -m 755 target/release/tunafin-core "$bin/tunafin-core.new"
  mv -f "$bin/tunafin-core.new" "$bin/tunafin-core"
fi
[ -e "$bin/hc" ] || [ -L "$bin/hc" ] || ln -s tunafin-core "$bin/hc"
sh scripts/restart-core.sh "$bin/tunafin-core"
