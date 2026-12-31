# SCULTA X skill

Headless CPU-only Rust 3D animation/cinematic engine for AI agents. Fork of
Sculta v0.6.0 (MIT, wrong-nebula). Full manual: `INSTRUCTIONS.md` in the
repo root — read it before first use. Compact modeling loop: `AGENTS.md`.
Honest limits: `docs/sculta-x/KNOWN_LIMITATIONS.md`.

## Build

```bash
cargo build --release -p sculta-cli -p sculta-mcp
./target/release/sculta spec     # Sculta-Pipe language, authoritative
```

## Model + preview (one turn)

```bash
./target/release/sculta eval --strict --critique --scene \
  --out scene.glb --render preview.png --view quad --size 1024 scene.sculta
```

Check `WT=ok NM=0 B=0`, look at the PNG, patch-edit, re-export on `sync:`
staleness. Always `--scene` for multi-part scripts.

## Animate + render frames

```bash
./target/release/sculta anim --out frames examples/anim/anim.json
ffmpeg -framerate 24 -i frames/frame_%04d.png -c:v libx264 -pix_fmt yuv420p out.mp4
```

`anim.json`: per-part keyframe channels (pos/rot/scale/color/alpha/emissive/
metallic/roughness/transmission), easings, modifiers (spin/orbit/bob/sway/
pulse/rise), free/orbit camera, animated style keys. Geometry evaluates
once; frames render in parallel.

## MCP (21 tools)

```bash
./target/release/sculta-mcp --root /path/to/project
```

4 original (eval/inspect/tx/export) + 4 visual (viewport_capture,
multiview_capture, visual_compare, engine_capabilities) + 13 SCULTA X
(mesh_op, mesh_inspect, anim_op, anim_evaluate, character_op,
character_face, sim_op, sim_environment, production_project,
production_timeline, production_export, production_assets,
production_agent). Every x-tool requires `action`; unknown args refused;
state is session-memory only. Call `production_agent` capabilities first.

## Character

One built-in chibi character in code (`character_x.rs`): 39-bone skeleton,
fingers + opposing thumb + procedural grip, expressions, visemes, phoneme
lip-sync, DQS deform. Drive via MCP `character_op`/`character_face` (returns
PNG image content) or the Rust API. Stylised only; no external rig import;
no blink/hair/cloth sim; lip-sync approximate.

## Never claim

CSG for `boolean_union` (approximate shell concatenation), Bullet-grade
physics (translational AABB only, no torque/CCD), a realistic/importable
character, persistent MCP state, GPU/ray tracing/refraction/motion blur, or
generated audio. Verify exported files with ffprobe and inspect contact
sheets before reporting success.
