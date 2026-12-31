# SCULTA X

**An agent-first, headless, CPU-only 3D animation and cinematic production
engine in pure Rust — built so an AI agent can model, animate, light, render
and assemble a short film entirely from code, with no GUI and no GPU.**

SCULTA X is a fork of [Sculta](https://github.com/wrong-nebula/sculta)
v0.6.0 (MIT, by wrong-nebula and contributors — original copyright and
attribution preserved in [`LICENSE`](LICENSE)). Everything upstream still
works unchanged; SCULTA X adds, additively and opt-in:

- **Keyframe animation** (`anim.rs`): a JSON timeline drives a Sculta-Pipe
  scene — per-part position/rotation/scale/color/alpha/emissive/metallic/
  roughness/transmission channels, independent interpolation, 15+ easings,
  procedural modifiers (spin/orbit/bob/sway/pulse/rise), a free camera
  (explicit or orbit keys), and animated lighting/style keys.
- **Cinematic renderer**: dark gradient background, coloured three-point
  lighting, ACES exposure, soft ground shadow, bloom + vignette, 2× AA —
  on top of upstream's studio preview. CLI: `sculta anim` renders a numbered
  PNG sequence in parallel.
- **Scene graph** (`scene_x.rs`): stable never-reused IDs, parent/children,
  transactions with undo/redo, JSON roundtrip, validation, hardware report.
- **Rigging** (`rig.rs`): skeleton, FK, LBS + dual-quaternion skinning,
  analytic two-bone IK, pose blending, clips with slerp/loop.
- **Modelling** (`model_x.rs`): triangle meshes, primitives, OBJ/STL
  import/export, edit ops, modifier stack, sculpt brushes, procedural
  graph, planar/box UV, validation.
- **Animation system** (`anim_x.rs`): scalar F-curves (constant/linear/
  Bezier), actions, dope sheet, graph editor ops, layers, NLA strips, pose
  library, onion/trails, defect detection with Proven/Heuristic evidence.
- **Character** (`character_x.rs`): one built-in stylised chibi cartoon
  character built entirely in code — 39-bone skeleton, real fingers with an
  opposing thumb and procedural grip, expressions, visemes, phoneme
  lip-sync, retargeting on the built-in skeleton. A complete 37.8 s vertical
  film ("The Glowing Seed", 907 frames at 24 fps) was produced with it.
- **Simulation** (`sim_x.rs`): translational rigid bodies (AABB), Verlet
  cloth, particles, fBm terrain + scatter, camera/lighting math, PNG
  compositing.
- **Production** (`production_x.rs`): productions/sequences/shots, assembly
  timeline, ffmpeg assembly plan + verified execute, asset library with
  strict licence checks, capability registry, replayable workflows, job queue.
- **MCP server with 21 tools**: the 4 original Sculta-Pipe tools, 4 visual
  tools (viewport/multiview capture as real PNG image content, visual
  compare, engine capabilities), and 13 action-grouped SCULTA X tools.

## Quick start

Requires Rust 1.82+ (developed/tested on 1.101).

```bash
cargo build --release -p sculta-cli -p sculta-mcp
./target/release/sculta --help
./target/release/sculta spec            # the Sculta-Pipe language on one page

# Model a part, check it, export + render a preview
./target/release/sculta eval --strict --scene --out flange.glb --render flange.png <<'EOF'
flange = box(4, 2, 0.4)
  | mat("steel", color=(0.55, 0.68, 0.85), metallic=0.9, roughness=0.25)
  | cut(cyl(0.5, 1))
  | cut(cyl(0.25, 1), at=[(-1.4,-0.5,0), (-1.4,0.5,0), (1.4,-0.5,0), (1.4,0.5,0)])
EOF

# Render the bundled animated example (orbital energy core) to PNG frames
./target/release/sculta anim --out frames examples/anim/anim.json
ffmpeg -framerate 24 -i frames/frame_%04d.png -c:v libx264 -pix_fmt yuv420p core.mp4
```

## For AI agents

**Start with [`INSTRUCTIONS.md`](INSTRUCTIONS.md)** — the complete agent
manual: architecture, every CLI command, all 21 MCP tools, the character and
animation systems, a step-by-step film-production recipe, honest limits, and
how to extend the engine. [`AGENTS.md`](AGENTS.md) is the compact modeling
loop guide, [`skills/sculta-x/SKILL.md`](skills/sculta-x/SKILL.md) is a
drop-in skill file, and [`docs/sculta-x/`](docs/sculta-x/) holds the full
design documentation including
[`KNOWN_LIMITATIONS.md`](docs/sculta-x/KNOWN_LIMITATIONS.md).

Connect the MCP server to any MCP client:

```json
{
  "mcpServers": {
    "sculta-x": {
      "command": "/path/to/sculta-x/target/release/sculta-mcp",
      "args": ["--root", "/path/to/project"]
    }
  }
}
```

`--root` confines file import/export/compositing paths; always pass it with
untrusted input.

## Honest limits

No GUI, no GPU, no ray tracing, no refraction, no motion blur, no generated
audio. `boolean_union` in `model_x` is approximate shell concatenation, **not
CSG**. Rigid bodies never rotate (no torque/CCD/sleep). One built-in
stylised character; no external rigged-character import; no hair/cloth
simulation on the character; no eye blink; lip-sync is approximate. MCP
x-tool state lives in session memory only. This is a capable agent-driven
production engine, not a Blender/Maya replacement. Full list:
[`docs/sculta-x/KNOWN_LIMITATIONS.md`](docs/sculta-x/KNOWN_LIMITATIONS.md).

## Upstream

The original Sculta — headless CAD/B-rep polyhedral modeling for AI agents,
Sculta-Pipe language, watertight checks, GLB/STEP/3MF/STL/OBJ/SVG export,
WASM/npm package `sculta-3d` — is by
[wrong-nebula](https://github.com/wrong-nebula/sculta). Upstream commands
(`eval`, `lint`, `render`, `draw`, `inspect`, `convert`, `ledger`, `spec`,
`doctor`) keep their exact behaviour here. [`FORK-CHANGES.md`](FORK-CHANGES.md)
documents every SCULTA X change.

## License

[MIT](LICENSE) — original Sculta copyright preserved; SCULTA X modifications
under the same licence.
