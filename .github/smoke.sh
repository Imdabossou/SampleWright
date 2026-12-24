#!/bin/bash
# Runs the programs just packaged into dist/ on this machine: downloads the
# models, separates a few made-up seconds on the CPU, cuts a loop from them and,
# on macOS, opens the app to see that it stays up.
set -euo pipefail
cd "$(dirname "$0")/.."
cli=$(find dist -type f \( -name samplewright-cli -o -name samplewright-cli.exe \) | grep -v AppDir | head -1)
if [ "$(uname)" = Darwin ]; then
  app=$(find dist -maxdepth 2 -name SampleWright.app | head -1)
  gui=$app/Contents/MacOS/samplewright
  for f in "$gui" "$cli"; do
    lipo -archs "$f"
    codesign --verify --verbose "$f" # Apple chips refuse to run unsigned programs
  done
  if ! lipo -archs "$cli" | grep -q "$(uname -m)"; then
    # packaged for the other kind of Mac: try the same code built for this one
    cargo build --release --locked -p sw-app -p sw-cli
    cli=target/release/samplewright-cli gui=target/release/samplewright
  fi
fi
echo "trying $cli"
py=$(command -v python3 || command -v python)
"$py" - <<'P'
import math, struct, wave
sr = 44100
w = wave.open("smoke.wav", "wb"); w.setnchannels(2); w.setsampwidth(2); w.setframerate(sr)
for i in range(sr * 8):
    t = i / sr; b = t % 0.5
    v = 0.4 * math.sin(6.2832 * 55 * t) + 0.5 * math.sin(6.2832 * 90 * b) * math.exp(-18 * b)
    w.writeframesraw(struct.pack("<hh", *[int(v * 30000)] * 2))
w.close()
P
"$cli" models download 2>&1 | tr '\r' '\n' | grep -v '%'
"$cli" separate smoke.wav --cpu 2>&1 | tr '\r' '\n' | grep -v '%'
"$cli" loop smoke.wav --stems bass --from 1 --to 3 --out smoke-out
[ "$(find smoke-out -name '*.wav' -size +100k | wc -l)" -eq 1 ]
if [ "$(uname)" = Darwin ]; then
  "$gui" smoke.wav > app.log 2>&1 &
  pid=$!
  sleep 15
  screencapture -x macos-window.png || true
  kill -0 $pid || { cat app.log; exit 1; }
  cat app.log
  kill $pid
fi
rm -rf smoke.wav smoke-out app.log
