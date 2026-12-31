# Using Sculta with AI Agents

Sculta is a ~6–9 MB native (~3 MB WASM) pure-Rust headless 3D polyhedral modeling engine built so any LLM or coding agent can create, inspect, and export watertight 3D models in milliseconds with minimal token overhead.

---

## 1. Connect via MCP (`sculta-mcp`) — Recommended

`sculta-mcp` is a stateful stdio JSON-RPC 2.0 server with **21 tools** (4 original Sculta-Pipe tools, 4 visual tools, and 13 SCULTA X action-grouped tools; see `FORK-CHANGES.md`), with automatic zero-token-when-clean lint on `eval`, and optional `--log <path>` / `SCULTA_MCP_LOG` JSONL session journaling. Pass `--root <dir>` to confine file import/export/comp paths (unrestricted by default). X-tool session state (meshes/actions/characters/sims/production/assets) lives in memory only and is lost when the server exits.

Build the binary once:
```bash
cargo build --release
```

Add to your MCP client config (Claude Code, Cursor, Codex, Antigravity, etc.) — either zero-install via npm (`sculta-3d`) or pointing directly at the compiled native binary:
```json
{
  "mcpServers": {
    "sculta": {
      "command": "npx",
      "args": ["-y", "-p", "sculta-3d", "sculta-mcp", "--root", "/path/to/project"]
    }
  }
}
```

> Also see [`docs/agent-setup.md`](docs/agent-setup.md) for an agent-driven interactive setup runbook and [`skills/sculta/SKILL.md`](skills/sculta/SKILL.md) for a compact, drop-in Agent Skill file ready for LLM skill loaders.

### Exposed Tools (21)

Original 4 (Sculta-Pipe), then 4 visual, then 13 SCULTA X tools (all x-tools take a required `action`; unknown arguments are refused; results carry `structuredContent` plus text JSON; errors are structured `ERR: {"error":{"kind","message"}}`).
| Tool | Purpose |
|---|---|
| `eval` | Execute transactional `Sculta-Pipe` code (`strict: true` auto-rolls back any non-manifold result); scalar variables persist across `eval` calls; delta-first `observe()` collapses unchanged healthy parts on >2-part incremental edits and emits `sync:` only when prior renders/exports go stale. Pass `out: ["preview.png", "part.glb", ...]` (with optional `scene`, `size`, `view`) to build, render, and export in **1 turn**. |
| `inspect` | Inspect scene invariants without mutating state, drill into one part with compiled CAD facts (`part: "name"` — invariants, sync status, planes, cylindrical bores/bosses, symmetry, `min`/`p01`/`med` wall thickness), run deterministic Layer A craftsmanship lint + pairwise assembly contact graph (`lint: true`), or load a progressive spec (`topic`: `deform`, `curves`, `uv`, `remesh`, `scene`). |
| `tx` | O(1) copy-on-write state control: `checkpoint`, `rollback`, `undo`, `reset` (rolls back both geometry and scalar variables). |
| `export` | Export to `.glb` (glTF 2.0 Y-up, PBR + UVs via `unwrap()`), analytic B-Rep `.step` (AP214), `.3mf`, `.stl`, `.obj`, `.svg` blueprint, `.blend` (via Blender bridge), or render a zero-GPU studio `.png` preview (`~20–75 KB` in ~2.8 ms). Supports `paths: [...]` batching, `scene: true` multi-part export/render, and `view: "quad\|front\|back\|right\|left\|top\|iso"`. |
| `viewport_capture` | Capture one view (front/back/left/right/top/bottom/three-quarter/iso) as a real PNG returned as MCP image content plus metadata; square 128–2048px, writes no file. Optional `code` renders in an isolated scene. |
| `multiview_capture` | Several views as one labelled contact-sheet PNG (image content) plus tile metadata; per-tile 128–1024px. |
| `visual_compare` | Pixel-compare two PNGs (8-bit non-interlaced) or two Sculta-Pipe states: changed pixels/percent, RMSE, changed bbox, diff PNG. Deterministic, not semantic. |
| `engine_capabilities` | CPU model/threads, memory, GPU explicitly none, capture views, size limits, export formats, explicit limits. |
| `mesh_op` | SCULTA X `model_x` meshes (session `mesh_id`, stable never-reused): `create` primitive, `import` OBJ/STL, `edit` ops, `modifier` stack, `sculpt` brushes, procedural `graph`, `list`/`remove`. Face ops act on ONE triangle; decimate is naive (no QEM); graph `boolean_union` is APPROXIMATE shell concatenation, **not CSG**. |
| `mesh_inspect` | `summary` / `validate` (manifold/boundary/degenerate/Euler/watertight) / `export` OBJ/STL (root-checked) / `render` front-view PNG image content (CPU painter rasterizer, inspection-grade). |
| `anim_op` | SCULTA X `anim_x` actions, scalar channels only (no quaternion curves): create/add_curve/insert_key/remove_key, dope-sheet ops, graph-editor ops, pose library (save/capture/restore/blend/mirror). |
| `anim_evaluate` | Sample pose, animation layers, NLA strips, contact-sheet frame metadata, onion poses, motion trails, numeric defect detection with Proven vs Heuristic evidence preserved (never upgraded). |
| `character_op` | SCULTA X `character_x` built-in stylised character (only rig; no external character import): build/inspect/deform (pose + expression/viseme face; front PNG image content + optional deformed OBJ)/retarget on the built-in skeleton. |
| `character_face` | Lip-sync/face state from timed phonemes (viseme weights), optional head-region-crop PNG image content. |
| `sim_op` | SCULTA X `sim_x`: rigid world (translational only, AABB boxes never rotate, no torque/CCD/sleep), Verlet cloth (no self-collision), particle emitter (no interaction/fluids). Steps capped at 10,000/call, dt in (0,1], reply positions capped at 200. |
| `sim_environment` | Terrain heightfield sample, scatter, camera FOV/DOF math, lighting EV/Kelvin, and compositing over real PNGs (result as PNG image content; `alpha_over` not exposed; PNG decode 8-bit non-interlaced). |
| `production_project` | SCULTA X `production_x`: productions/sequences/shots with stable ids, inspect/manifest/validate. One session project, in memory. |
| `production_timeline` | Assembly timeline (one session timeline): tracks/clips, trim/split/move/ripple-delete/speed, adjacent-clip transitions, markers, sync report, validate. Same-track clips never overlap. |
| `production_export` | `plan` = assembly plan as data (ffmpeg argv/filter graph/SRT, executes nothing — review before executing untrusted timelines); `render_steps`; `execute` runs ffmpeg in the MCP layer as a tracked job with ffprobe duration verify (synchronous, no mid-run cancel; first non-muted video track only). |
| `production_assets` | Asset library (tags/categories/search/duplicates) with strict licence checks: unverified/unknown licences FAIL commercial/redistribution checks. In memory; no file hashing. |
| `production_agent` | Capability registry (incl. the 13 x-tools, with limits), limit checking, replayable workflows with deterministic fingerprint, cooperative job queue (no threads spawned). |

---

## 2. Use via Shell / Unix CLI (`sculta`)

If your agent already has a shell tool, you don't even need MCP—pipe scripts directly into `sculta`:

```bash
# 1. Read the compact zero-shot language spec (~820 o200k tokens) and optional topics
sculta spec
sculta spec --topic deform   # also: curves, uv, remesh, scene

# 2. Build, verify watertightness + zero-overhead critique, export CAD/mesh, and render a 4-view preview in ~15 ms
#    (Add --scene for multi-part scripts so ALL named parts export/render together!)
sculta eval --strict --critique --scene --out part.glb --render preview.png --draw blueprint.svg <<'EOF'
flange = box(4, 2, 0.4)
  | mat("steel", color=(0.55, 0.68, 0.85), metallic=0.9, roughness=0.25)
  | cut(cyl(0.5, 1))
  | cut(cyl(0.25, 1), at=[(-1.4,-0.5,0), (-1.4,0.5,0), (1.4,-0.5,0), (1.4,0.5,0)])
section(flange, 0.0)
EOF

# 3. Standalone deterministic geometric lint + pairwise assembly contact graph
sculta lint --json script.sculta
```

Example compact diagnostic returned to the agent (~85 tokens):
```text
OK [6.92ms] parts=1
- flange: V=265 F=546 WT=ok NM=0 B=0 g=5 vol=2.576 bbox=[-2.00,-1.00,-0.20]..[2.00,1.00,0.20] size=[4.00,2.00,0.40]
  tags: back(2) bottom(196) front(2) left(2) right(2) side(146) top(196)
diff: +flange (vol=2.576)
query: section(part, z=0.000): loops=6 area=6.4393 perim=21.4096 xy=[-2.000,-1.000]..[2.000,1.000] size=[4.000,2.000]
```

### Export two named parts in one GLB

The pin sits on the base. Use `--scene` to export both parts together.

```bash
sculta eval --strict --scene --out assembly.glb <<'EOF'
units("mm")
base = box(40, 30, 5, z0=0)
pin = cyl(2, 10, z0=5)
EOF
```

For the same export over MCP, pass these arguments to `eval` in a fresh session.

```json
{
  "code": "units(\"mm\")\nbase = box(40, 30, 5, z0=0)\npin = cyl(2, 10, z0=5)",
  "strict": true,
  "scene": true,
  "out": ["assembly.glb"]
}
```

Open `assembly.glb` in a glTF viewer. The scene tree should contain two independently selectable mesh nodes, `base` and `pin`. Exporting one merged mesh is a separate workflow ([#68](https://github.com/wrong-nebula/sculta/issues/68)).

---

## 3. Agent Modeling Loop (Exact CAD vs. Detailed Multi-Part Assets)

1. **Choose Iteration Depth Based on Prompt Complexity**:
   - **Exact-spec CAD parts** (dimensions provided): batch parametrically into **1–2 `eval` calls** with `out: ["preview.png", "assembly.glb", "blueprint.svg"]` (`scene: true`), verify invariants/dimensions, and preview once.
   - **Open-ended / complex multi-part props** (no dimensions given): **do NOT stop at a 1-shot primitive blockout just because `WT=ok` returned in milliseconds.** Load `sculta spec --topic patterns` (CLI) or `inspect({ topic: "patterns" })` (MCP), decompose into functional sub-parts using contoured `fillet2d([(x,z,r),...])` + `extrude2d(..., plane="xz"|"yz")` profiles, `map_surface(...)` curved-surface detailing, `revolve`/`loft`/`sweep`, and distinct `mat(...)` finishes, then run a **2–3 pass visual refinement loop** (render `--strict --critique --profile visual --scene --view quad --size 1024`, inspect the PNG, and apply **targeted patch edits** rather than rewriting the whole script).
2. **Use Parametric Reuse & Clean Helpers**: Use persistent scalars, `def name(p1, p2=default) = expr` macros, inline `a if cond else b`, filtered/nested comprehensions `[e for i in range(nx) for j in range(ny) if cond]`, `fillet2d`/`offset2d`, `gear(...)`, `tan`/`atan`/`atan2`, and `%`/`floor`/`min`/`max`/`clamp`/`pow`/`rand(i, seed)`. Prefix temporary helpers with `_` (`_tmp = ...`); use `del("name")` to remove stale parts.
3. **Verify Invariants, Contacts & Critique**: Check `WT=ok NM=0 B=0`, `size=[x,y,z]`, `vol`, and Euler genus `g` in the delta-first diff (on >2-part edits, unchanged healthy parts collapse to one line). Use `inspect({ part: "name" })` to drill into one part (-82% tokens) or `inspect({ lint: true })` / CLI `--critique --profile visual` to detect floating shells, paper-thin walls, grazing gaps, and volumetric part interpenetration (0 extra tokens on clean builds; if `--critique` prints no `lint[...]` lines, skip any separate `sculta lint` pass).
4. **Skip Routine Checkpoints & Watch `sync:` Staleness**: `eval(strict=true)` auto-rolls back on any error or non-manifold result. Only call `tx(action="checkpoint", tag="v1")` before genuinely exploratory edits. If `sync: rev=rN render=rM(stale) export=rM(stale)` appears after an edit, re-export before finishing.
5. **Preview Multi-Part Assemblies Cleanly**: Render a `quad` (`Front / Right / Top / Iso`) or single (`iso`/`front`/`top`) studio preview via `eval(out=["preview.png"], scene=true, view="quad", size=1024)` or `export(paths=["preview.png", "scene.glb"], scene=true)` in milliseconds with zero GPU. `scene: true` / `--scene` renders all named scene parts together with their PBR materials and subtle ISO ground contact shadow — do not boolean-merge a dummy assembly just to preview.

---

## 4. Zero-Syntax-Error Constrained Decoding (GBNF)

For local or self-hosted inference engines (`llama.cpp`, `vLLM`, `XGrammar`), export the formal GBNF grammar directly from the CLI or repo:

```bash
sculta spec --gbnf > sculta_pipe.gbnf
# or use grammar/sculta_pipe.gbnf directly
```

---

## 5. Common Pitfalls & Best Practices

- **Cutting through-holes cleanly:** Make cutting cylinders slightly taller than the target plate (e.g., `cyl(0.5, 1.0)` for a `0.4` thick plate) to avoid grazing coplanar caps.
- **Multi-hole patterns:** Pass `at=[(x1,y1,z1), ...]` or a list comprehension `at=[(r*cos(2*pi*i/n), r*sin(2*pi*i/n), 0) for i in range(n)]` in a single `| cut(...)` or `| add(...)` call—Sculta automatically batches pairwise-disjoint booleans in one pass.
- **Meshing spur gears.** The first tooth of `gear(z, module=m, h=h, bore=...)` points along `+X`. Place the other gear at center distance `m * (z1 + z2) / 2`. Rotate it around Z by `180 / z2` degrees for even `z2` or zero for odd `z2`. The 32-sided bore rotates too. For a flush fit, turn `cyl(bore, h)` with the gear. Otherwise allow clearance.
- **Sharp revolved/mechanical subsurf:** Use `subsurf(1, crease=true)` if you want smooth curvature without shrinking sharp rims.
- **Multi-part scenes & translucency:** Always pass `--scene` (CLI) or `scene: true` (MCP) when exporting/rendering scripts with multiple named parts — never boolean-merge separate objects just to export them together (`--scene` supports `.glb`, `.blend`, `.obj`, `.3mf`, `.stl`, `.step`, `.png`, `.svg`). For steam, glass, water, or lamps, use `mat(..., color=(r,g,b[,a]), alpha=, transmission=, ior=, emissive=(r,g,b), emissive_strength=, double_sided=)` (colors are display sRGB and automatically converted to linear RGB in `.glb`).
- **Exporting for downstream tools:** Use `.glb` for web/Blender/Three.js (glTF 2.0 Y-up, sRGB→linear PBR materials + `alphaMode: "BLEND"` + `KHR_materials_transmission`/`emissive_strength` + LSCM UVs via `unwrap()`; pass `--scene` / `scene: true` for multi-part scenes), analytic B-Rep `.step` (watertight ISO 10303-21 AP214 solid lifting planes, cylinders, cones, spheres, and tori with exact intersection curves; supports multi-solid `--scene`), `.3mf`/`.stl` for 3D printing (model in mm? start the script with `units("mm")` so `.3mf`/`.step` declare millimetres; `.3mf` supports multi-object `--scene`; `.stl`/`.obj` have no unit field and keep model units; `.obj` supports multi-object `o <name>` `--scene`), `.svg` for dimensioned blueprints (supports `--scene` / `scene: true`), and `.blend` via Blender bridge.
