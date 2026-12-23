# AGENTS.md

Desktop app that separates songs into stems (Demucs v4 through vendored demucs-rs) and cuts loops, one-shots and slices for a DAW. Rust workspace, egui app, plus `samplewright-cli`.

## Commands

- Tests: `cargo test --workspace --release --locked`
- Lint: `cargo clippy --workspace --all-targets --locked -- -D warnings`
- Run: `./run.sh` (app), `./run.sh cli --help`
- Package: `cargo xtask package`
- More in [BUILDING.md](BUILDING.md)

## Conventions

- Branches: work on `development`; `main` only gets tested releases.
- SampleWright is standalone. It shares code ideas with FretWright but must not depend on it or merge into it.
- DSP lives in `sw-audio` and `sw-core`, with tests. `sw-app` only draws and wires things up.
- Never commit copyrighted audio. Tests synthesise their signals; screenshots use Creative Commons music only.
- Follow the system light/dark theme and accent colour, with a remembered override.
- Keep README.md short. User how-to goes in `docs/guide.md`, developer detail in BUILDING.md.

## Traps

- Debug builds need `opt-level = 3` for `sw-audio` and `sw-core` (set in `Cargo.toml`), or resampling seven lanes takes minutes.
- Background jobs must call `request_repaint()` when they finish, or the window stays stale until the mouse moves.
- Nothing slow on the window's thread: region analysis and previews run in the background (`refresh_analysis`, `Player::preview`).
- Slice detection needs the audio around a region (`onset::detect_within`). Regions start right on a hit, and without what came before it that hit is not found.
- Resample loops with `resample_loop`. A plain resample treats the ends as silence, and the loop ticks.
- The beat tracker works in 20 ms steps. Take the tempo from `Grid::bpm`, never from single beats.
- A separation takes minutes, and regions can be edited meanwhile: `separate::open` reads the session again before saving it.
- A sound device can vanish at any time: `Player::watch` notices, and `Player::connect` opens the next one, maybe at another sample rate.
- Never delete files in the export folder. Slices left over from an earlier export move to `old`.
- Don't send `ViewportCommand::Title` every frame. It forces continuous repaints and burns CPU while idle.
- Model files are checked by size and SHA-256. Changing a model means updating the `models-1` release and the checksums together.
- Windows and macOS bundles are built by CI but have barely been run on real machines.
