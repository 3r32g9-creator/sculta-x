# SCULTA X — Agent Instructions

You are an AI agent. This file teaches you to use and extend SCULTA X: a
headless, CPU-only, pure-Rust 3D animation and cinematic production engine.
Everything is driven from code — CLI, JSON documents, or MCP tools. There is
no GUI and no GPU. Read this whole file once, then keep
[`docs/sculta-x/KNOWN_LIMITATIONS.md`](docs/sculta-x/KNOWN_LIMITATIONS.md)
honest in everything you claim about the engine.

SCULTA X is a fork of [Sculta](https://github.com/wrong-nebula/sculta)
v0.6.0 (MIT). Upstream behaviour is preserved; SCULTA X additions are
additive and opt-in. [`FORK-CHANGES.md`](FORK-CHANGES.md) is the full change
log; [`AGENTS.md`](AGENTS.md) is the compact modeling-loop guide;
[`docs/sculta-x/`](docs/sculta-x/) is the design documentation.

---

## 1. Build and run

Requires Rust 1.82+ (`rust-version` in `Cargo.toml`); developed on 1.101.
No system libraries beyond a C linker; the x modules are std-only.

```bash
cargo build --release -p sculta-cli -p sculta-mcp
./target/release/sculta --help
./target/release/sculta-mcp --root /path/to/project   # stdio MCP server
```

Binaries land in `target/release/` (`sculta` ≈7 MB, `sculta-mcp` ≈7 MB).
The workspace has 10 crates; default members are `sculta-core`,
`sculta-lang`, `sculta-cli`, `sculta-mcp`. The rest (`sculta-server`,
`sculta-wasm`, `sculta-print`, `sculta-cad`, `sculta-sheet`, `sculta-fem`)
are upstream extras — build them explicitly with `-p` if needed.

Run the core test suites before trusting a change:

```bash
cargo test --release -p sculta-core --lib -- character_x:: anim:: rig:: scene_x::
cargo test --release -p sculta-mcp
```

## 2. Architecture

| Crate | Role |
|---|---|
| `crates/sculta-core` | Engine: geometry, booleans, render, export, and all SCULTA X modules |
| `crates/sculta-lang` | Sculta-Pipe language (parser/evaluator/spec) |
| `crates/sculta-cli` | `sculta` CLI incl. `sculta anim` |
| `crates/sculta-mcp` | `sculta-mcp` stdio JSON-RPC server, 21 tools |
| others | upstream server/WASM/print/CAD/sheet/FEM |

SCULTA X modules, all in `crates/sculta-core/src/`:

| Module | What it does |
|---|---|
| `anim.rs` | JSON keyframe timeline over a Sculta-Pipe scene: per-part channels, easings, procedural modifiers, free camera, animated style keys |
| `render.rs` (extended) | Cinematic `RenderStyle`: gradient bg, 3-point lighting, ACES, ground shadow, bloom/vignette, 2× AA |
| `scene_x.rs` | Scene graph: stable never-reused u64 IDs, hierarchy, transactions, undo/redo (cap 128), JSON `format=sculta-scene-x`, validation, hardware report |
| `rig.rs` | Skeleton, FK, LBS + dual-quaternion skinning, two-bone IK with pole/limits, pose blend, clips (slerp/loop) |
| `model_x.rs` | Triangle mesh: primitives, OBJ/STL import/export, edit ops, modifier stack, sculpt brushes, procedural graph, UV, validate |
| `anim_x.rs` | Scalar F-curves (constant/linear/Bezier), actions, dope sheet, graph editor, layers, NLA, pose library, onion/trails, defect detection |
| `character_x.rs` | Built-in chibi character: procedural mesh, 39-bone skeleton, fingers+thumb+grip, auto-weights, DQS deform, expressions, visemes, lip-sync, retarget |
| `sim_x.rs` | Rigid bodies (translational AABB), Verlet cloth, particles, terrain/scatter, camera/lighting math, PNG compositing |
| `production_x.rs` | Productions/sequences/shots, assembly timeline, ffmpeg plan/execute, asset licence checks, capability registry, workflows, job queue |

Design rules you must preserve when extending: deterministic f64 math,
std-only in x modules, stable never-reused IDs, structured errors, honest
limit reporting (never upgrade a heuristic to "proven", never call the
approximate `boolean_union` CSG), and upstream commands keep exact flags and
output.

## 3. CLI

```bash
sculta spec [--topic deform|curves|uv|remesh|scene|patterns]  # language spec
sculta eval --strict --critique --scene --out part.glb --render preview.png scene.sculta
sculta render --out part.png part.sculta
sculta draw --out part.svg part.sculta
sculta lint --json script.sculta
sculta inspect part.glb
sculta convert part.glb -o part.step,part.3mf
sculta anim [--out DIR] [--scene FILE] [--fps N] [--duration S]
            [--width PX] [--height PX] [--aa] [--jobs N]
            [--start-frame N] [--frames N] anim.json
```

Rules that save you turns:

- Always pass `--scene` when a script defines several named parts, or only
  one part exports/renders. Never boolean-merge parts just to preview them.
- `--strict` auto-rolls-back any non-manifold result; check `WT=ok NM=0 B=0`
  in the output before proceeding.
- Cutting holes: make the cutter slightly taller than the plate to avoid
  coplanar caps. Multi-hole patterns: one `cut(..., at=[...])` call.
- Preview with `--view quad --size 1024` and actually look at the PNG before
  declaring a model done. Iterate with targeted patch edits, not rewrites.
- `sculta anim` evaluates scene geometry once; per frame it applies
  transforms/material overrides and renders in parallel across `--jobs`
  threads (default: CPU count). Output: `frame_0000.png`, …

### Sculta-Pipe in 30 seconds

```text
units("mm")
base = box(40, 30, 5, z0=0)
pin  = cyl(2, 10, z0=5) | mat("steel", color=(0.55,0.68,0.85), metallic=0.9, roughness=0.25)
flange = box(4, 2, 0.4) | cut(cyl(0.5, 1))
  | cut(cyl(0.25, 1), at=[(-1.4,-0.5,0), (-1.4,0.5,0), (1.4,-0.5,0), (1.4,0.5,0)])
```

Primitives include `box cyl sphere torus revolve extrude2d gear text3d`;
ops include `add cut bevel move rot mat radial fillet2d offset2d subsurf
unwrap map_surface loft sweep`. Run `sculta spec` for the authoritative list
— do not guess syntax. Materials: `mat(name, color=(r,g,b[,a]), metallic=,
roughness=, alpha=, transmission=, emissive=(r,g,b), emissive_strength=,
double_sided=)`; colors are display sRGB.

### Animation document (`anim.json`)

```jsonc
{
  "fps": 24, "duration": 36.0, "width": 1080, "height": 1920,
  "scene": "scene.sculta",
  "style": { "bg_top": [0.015,0.03,0.07], "bg_bottom": [0.05,0.02,0.09],
             "bloom": 0.85, "vignette": 0.42, "ground_z": 0.0,
             "ground_shadow": 0.55, "edge_color": [0.35,0.55,0.75] },
  "camera": { "orbit_keys": [
      { "t": 0, "azimuth": -42, "elevation": 27, "radius": 17.6,
        "target": [0,0,1.75], "fov": 38 },
      { "t": 4, "ease": "ease_in_out", "azimuth": -12, "radius": 14.3 } ] },
  "parts": {
    "gear_big": {
      "pivot": [0,0,0.72],
      "keys": [ { "t": 0, "pos": [0,0,-0.55], "alpha": 0 },
                { "t": 2.2, "ease": "back_out", "pos": [0,0,0], "alpha": 1 } ],
      "modifiers": [ { "type": "spin", "axis": [0,0,1], "speed": 36 } ]
    }
  }
}
```

Channels: `pos`, `rot` (Euler degrees X→Y→Z about `pivot`), `rot_axis`
(`[ax,ay,az,degrees]`), `scale`, `color`, `alpha`, `emissive`,
`emissive_strength`, `metallic`, `roughness`, `transmission`. Each channel
interpolates independently between the keys that define it; the easing is
named on the key being approached; values hold outside their key range.
Easings: `linear`, `ease_in/out/in_out`, `cubic_*`, `quart_in_out`,
`sine_in_out`, `back_in/out/in_out`, `elastic_out`, `bounce_out`, `steps(n)`.
Modifiers layer over keys: `spin`, `orbit`, `bob`, `sway`, `pulse`, `rise`.
Camera: explicit `keys` (eye/target/up/fov) or `orbit_keys`
(azimuth/elevation/radius/target/fov). `style_keys` animate lighting,
background, exposure, bloom, vignette. A track naming an unknown part is an
error before any frame is written. Working example: `examples/anim/`
(61-part orbital core, 36 s, 864 frames at 1080×1920).

## 4. MCP server — 21 tools

Start: `sculta-mcp --root <dir>` (stdio JSON-RPC 2.0). **Always pass
`--root`** with untrusted input: it confines import/export/compositing paths
(unrestricted by default). X-tool session state (meshes, actions, characters,
sims, production, assets) lives in memory only and is lost on exit. Every
x-tool takes a required `action`; unknown arguments are refused; results
carry `structuredContent` plus text JSON; errors are structured
`ERR: {"error":{"kind","message"}}`.

Original 4: `eval` (transactional Sculta-Pipe; `strict: true` auto-rollback;
`out: [...]` builds+renders+exports in one turn), `inspect` (invariants,
per-part CAD facts, `lint: true`, spec topics), `tx`
(checkpoint/rollback/undo/reset), `export` (glb/step/3mf/stl/obj/svg/blend/
png, `scene: true`, `view: quad|front|back|right|left|top|iso`).

Visual 4: `viewport_capture` (one view as real PNG image content, 128–2048px
square), `multiview_capture` (labelled contact sheet), `visual_compare`
(pixel diff/RMSE/bbox — deterministic, not semantic), `engine_capabilities`
(CPU/threads/memory, GPU explicitly none, limits).

SCULTA X 13: `mesh_op`, `mesh_inspect`, `anim_op`, `anim_evaluate`,
`character_op`, `character_face`, `sim_op`, `sim_environment`,
`production_project`, `production_timeline`, `production_export`,
`production_assets`, `production_agent`. [`AGENTS.md`](AGENTS.md) has the
per-tool table with limits; `production_agent` action `capabilities` returns
the live registry — call it first in a new session.

Agent loop: build with `eval(strict=true, out=["preview.png","scene.glb"],
scene=true)` → look at the PNG → patch-edit → re-export if a `sync:` stale
line appears. For character work: `character_op` deform returns a front PNG;
`character_face` returns a head-crop PNG. Never claim a visual result you
have not captured and inspected.

## 5. The character

`character_x.rs` builds one stylised chibi cartoon character entirely in
code: big round head (~33% of height), sculpted profile loft, hair mass,
expressive brows/eyes, one rigid nose in every morph, detailed clothes
(collar, buttons, pocket, belt with buckle), plump limbs, hands with four
graded fingers + opposing thumb on 20 finger bones (39-bone skeleton),
procedural grip curl that wraps a bar, big shoes. Deform is dual-quaternion
skinning over anatomical auto-weights (top-4 + Laplacian smoothing), with
blendshape deltas applied before skinning. Expressions and visemes are
morph fields; `character_face` maps timed phonemes to viseme weights for
lip-sync. Retargeting works on the built-in skeleton only.

To use it from Rust: build the character mesh + skeleton via the public API
in `character_x.rs`, pose with bone rotations, apply expression/viseme
weights, deform, and render through the cinematic renderer — or drive it
over MCP with `character_op` / `character_face`. A full film was produced
this way (37.8 s, 1080×1920, 24 fps, 907 frames, internal render 720×1280
upscaled): story beats as poses/expressions over time, frames rendered by
the engine, assembled with ffmpeg, voiceover and captions added externally
(the engine generates no audio).

Limits: stylised, not realistic; no external rigged-character import;
fingers have 2 joints and grip is a procedural curl, not finger IK; no
hair/cloth simulation; no eye blink; lip-sync approximate.

## 6. Produce a film, step by step

1. **Script and timing first.** Write the narration, record/generate voice
   externally, measure its real duration, and derive shot timings from the
   audio — never the reverse.
2. **Scene.** Model props/sets in Sculta-Pipe (`scene.sculta`), verify
   `WT=ok`, preview quad views, patch until the stills read clearly.
3. **Animation.** Either `anim.json` keyframes over the scene (rigid parts +
   materials + camera + lighting) via `sculta anim`, or a Rust driver using
   `character_x`/`rig`/`anim_x` for skeletal character work. Keep motion
   meaningful: elements enter/transform with the narration, then settle; no
   idle wiggle.
4. **Render frames.** `sculta anim --out frames anim.json` (parallel). For
   vertical film, 720×1280 internal upscaled to 1080×1920 is the proven
   cost/quality point on a small CPU.
5. **Inspect.** Build a contact sheet (ffmpeg tile) and look at frames at
   every beat: grounding, grip, face readability, overlaps, cuts. Fix at the
   source (pose/scene), re-render only affected ranges with
   `--start-frame/--frames`.
6. **Assemble.** ffmpeg: frames + voice + captions (ASS) + SFX. Or use
   `production_timeline` + `production_export`: `plan` first (pure data —
   review the ffmpeg argv/filter graph before executing), then `execute`
   (runs ffmpeg, ffprobe-verifies duration).
7. **Verify the exported file**: duration, resolution, fps, audio present,
   loudness, captions in sync, no freeze segments
   (`ffmpeg -vf freezedetect`). Report measured numbers, not intentions.

## 7. Honest limits (do not oversell)

- No GUI, GPU, ray tracing, refraction, motion blur, or generated audio.
  Glass is alpha/transmission blending; bloom/vignette/shadow are
  screen-space approximations. Camera capped at 2048px/side (AA at 2×).
- `model_x` `boolean_union` is approximate shell concatenation, **not CSG**;
  face ops act on one triangle; decimate is naive (no QEM); subdivide is
  midpoint without smoothing; mirror does not weld; sculpt moves existing
  vertices only; UV is planar/box per-vertex; validation does not check
  self-intersection.
- `anim_x` channels are scalar only (quaternion/slerp live in `rig`);
  mirror is a naming heuristic; no animation file format or GUI;
  `anim.json` is CLI-only, not exposed via MCP.
- `sim_x` rigid bodies are translational only — AABB boxes never rotate, no
  torque/CCD/sleep; fast bodies tunnel, tall stacks jitter. Cloth has no
  self-collision; particles do not interact; no fluids. MCP caps: steps
  ≤10,000/call, dt in (0,1], reply positions ≤200.
- Character: one built-in stylised rig, no import, 2-joint fingers,
  procedural grip, no blink/hair/cloth sim, approximate lip-sync.
- Production: one session project/timeline in memory; `execute` is
  synchronous with no mid-run cancel, first non-muted video track only,
  gaps render black, crossfade freezes the last frame; asset library does
  no file hashing; unverified/unknown licences fail commercial checks.
- MCP x-state is session memory only. PNG decode is 8-bit non-interlaced
  only. `scene_x` uses linear search and full snapshots; no nested
  transactions; materials have no textures.
- Test evidence: x modules 97 unit tests; MCP 35+2; full workspace CI
  profile 1,333 passed / 2 failed (both perf-time budgets on a throttled
  CPU). See `docs/sculta-x/TESTING.md`. No phase is production-complete by
  Blender/Maya standards.

## 8. Extend the engine

1. Read the module you will touch plus its section in `docs/sculta-x/` and
   `FORK-CHANGES.md`. Match existing style: deterministic f64, std-only,
   structured errors, stable IDs.
2. Add unit tests in-module; run the module suite, then
   `cargo test --release -p sculta-core --lib` and `-p sculta-mcp`.
3. Expose new capability through MCP only as an `action` on the matching
   x-tool (or a new tool with a capability-registry entry including limits),
   refuse unknown arguments, and return `structuredContent`.
4. Document honestly: update `FORK-CHANGES.md`, the relevant
   `docs/sculta-x/` file, and `KNOWN_LIMITATIONS.md` — implemented, partial,
   and planned are different words; use the right one.
5. Prove it visually: capture/render the result and inspect the image
   yourself before reporting success. A passing test is not a good-looking
   frame.

## 9. Licence and attribution

MIT. Original Sculta © 2026 wrong-nebula and Sculta contributors
(https://github.com/wrong-nebula/sculta); SCULTA X modifications under the
same licence. Keep the copyright notice in redistributions.
