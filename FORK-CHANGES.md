# Sculta fork — changes

Local fork of [Sculta](https://github.com/wrong-nebula/sculta) v0.6.0
(MIT, see `LICENSE` — original copyright and attribution preserved).
The upstream checkout stays untouched; everything below is additive and
opt-in, so the original commands (`eval`, `lint`, `render`, `draw`,
`inspect`, `convert`, `ledger`, `spec`, `doctor`, `--help`) keep working
with the same flags. The one deliberate pixel-level change to existing
output is the emissive fix noted below.

Goal of the fork: real keyframed animation/motion with a cinematic
free-camera renderer, instead of stills on a light studio background.

## 1. Animation system (`crates/sculta-core/src/anim.rs`, new)

A JSON animation document drives a Sculta-Pipe scene over a timeline:

```jsonc
{
  "fps": 24, "duration": 36.0, "width": 1080, "height": 1920,
  "scene": "scene.sculta",
  "style": { "bg_top": [0.015,0.03,0.07], "bg_bottom": [0.05,0.02,0.09],
             "bloom": 0.85, "vignette": 0.42, "ground_z": 0.0,
             "ground_shadow": 0.55, "edge_color": [0.35,0.55,0.75] },
  "style_keys": [ { "t": 0, "key_color": [1,0.82,0.62], "exposure": 1.05 },
                  { "t": 12, "ease": "ease_in_out", "key_color": [0.75,0.92,1] } ],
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

- **Per-part keyframe tracks.** Channels: `pos`, `rot` (Euler degrees,
  X→Y→Z about `pivot`), `rot_axis` (`[ax,ay,az,degrees]`), `scale`
  (number or `[x,y,z]`), `color`, `alpha`, `emissive`,
  `emissive_strength`, `metallic`, `roughness`, `transmission`.
  Each channel interpolates independently between the keys that define
  it, using the easing named on the key being approached; values hold
  outside their key range.
- **Easing curves:** `linear`, `ease_in/out/in_out`, `cubic_in/out/in_out`,
  `quart_in_out`, `sine_in_out`, `back_in/out/in_out`, `elastic_out`,
  `bounce_out`, `steps(n)`.
- **Procedural modifiers** layered over the keys for continuous motion:
  `spin` (axis, deg/s), `orbit` (centre, radius, speed, phase, tilt,
  bob), `bob`/`sway` (axis, amp, freq, phase), `pulse` (scale),
  `rise` (looping rising particles with alpha fade + sway).
- **Free camera:** explicit `keys` (eye/target/up/fov) or smooth
  `orbit_keys` (azimuth/elevation/radius/target/fov — orbit, dolly and
  pan in one track), interpolated with the same easing rules.
- **Animated lighting/style:** `style_keys` animate key/fill/rim colour
  and intensity, environment tint/intensity, background gradient,
  exposure, bloom and vignette.
- Scene geometry is evaluated **once**; per frame only transforms and
  material overrides are applied (`build_frame_mesh`), so frame cost is
  the render itself. Parts without a track render unanimated; a track
  naming an unknown part is an error before any frame is written.

## 2. CLI: `sculta anim` (`crates/sculta-cli/src/anim.rs`, new)

```text
sculta anim [--out DIR] [--scene FILE] [--fps N] [--duration S]
            [--width PX] [--height PX] [--aa] [--jobs N]
            [--start-frame N] [--frames N] anim.json
```

Exports a numbered PNG sequence (`frame_0000.png`, …), rendering frames
in parallel across `--jobs` threads (default: CPU count), with progress
and a timing summary (wall ms/frame, frames/s). Wired into `--help` and
`sculta anim --help`; all pre-existing subcommands unchanged.

## 3. Cinematic render style (`crates/sculta-core/src/render.rs`)

New opt-in `RenderStyle` (via `PreviewOptions::style` or
`render_camera_styled_png_bytes`); `None`/default reproduces the original
studio look exactly:

- **Configurable background gradient** (dark cinematic gradients instead
  of the fixed near-white studio backdrop), threaded through the pooled
  framebuffer, dirty-region reset and PNG encoder.
- **Coloured three-point lighting:** key/fill/rim colour + intensity,
  tinted procedural softbox environment/ambient, and exposure before
  ACES tone mapping. (Upstream already had the 3-point rig, GGX PBR and
  environment reflections; they were fixed achromatic.)
- **Soft ground contact shadow for free-camera frames**
  (`ground_z` + `ground_shadow`): casters above the plane are projected
  along the key-light direction into a blurred grid and composited onto
  background pixels and ground-plane geometry (podium tops), so animated
  subjects stay grounded. Upstream had this only for the fixed ISO view.
- **Bloom + vignette post pass** (quarter-resolution threshold bloom,
  radial vignette) for emissive glow on dark backgrounds.
- **Feature-edge colour / toggle** for dark scenes.
- **2× supersampled AA now works on the free-camera path** (projected
  coordinates are scaled; upstream disabled AA whenever a camera frame
  was supplied).
- **Emissive fix:** emissive colour is converted sRGB→linear *before*
  scaling by `emissive_strength`. Upstream scaled in sRGB and squared
  values > 1, blowing saturated emissives out to white/yellow. This is
  the only change that alters existing renders, and only for materials
  with `emissive_strength != 1`.
- Transparency/glass keep upstream's back-to-front alpha blending, now
  animatable per part (`alpha`/`transmission` channels).

`render/camera.rs` gained `Frame::pixel_ray` / `Frame::depth_distance`
(inverses of project/buffer-depth, used by the ground shadow) and
`Camera: Clone`.

## 4. Example

`examples/anim/` — "orbital energy core": a 61-part mechanical scene
(gears, gimbal rings, glass dome, panels, pillars, orbiters, rising
sparks, backdrop arcs) with a 36 s / 24 fps / 1080×1920 choreography
(assemble → mechanism alive → transform → exploded view → hero settle),
orbiting/dollying camera and shifting coloured lighting.

```bash
cargo build --release -p sculta-cli
./target/release/sculta anim --aa --out frames examples/anim/anim.json
```

## Known limits

- No skeletal/skinned animation, morph targets, physics, or motion blur;
  parts are rigid bodies with material animation.
- No refraction: glass is alpha/transmission blending, not ray-traced.
- Bloom/vignette/ground-shadow are screen-space approximations.
- Camera width/height remain capped at 2048 px per side (upstream limit);
  AA renders internally at 2×.
- Animation documents are JSON only (no TOML), and there is no GUI/timeline
  editor — authoring is by file, in the Sculta-Pipe spirit.

## SCULTA X round (2026-12-30)
- `crates/sculta-core/src/scene_x.rs`: scene graph (stable u64 IDs, hierarchy,
  transforms, kinds, simple materials, inherited visibility), versioned JSON
  (`sculta-scene-x` v1, exact roundtrip), transactions + undo/redo (cap 128) +
  monotonic revision, manifest pagination/filters, inspect, validate,
  CPU hardware report (GPU: none).
- `crates/sculta-core/src/rig.rs`: skeleton (stable bone IDs), FK, linear-blend
  skinning (<=4 bones, normalized), analytic two-bone IK (pole + bend limits),
  pose blending, rotation/translation clips with slerp/looping.
- `crates/sculta-mcp/src/visual.rs` + MCP tools `viewport_capture` (real PNG
  image content, 8 views), `multiview_capture` (labeled contact sheet +
  metadata), `visual_compare` (changed pixels/RMSE/bbox/diff image),
  `engine_capabilities` (CPU/memory/GPU none).
- Tests: core rig+scene_x+anim 39 passed; MCP 29+2 passed; live stdio MCP and
  end-to-end demo verified (see docs/sculta-x/).
- Limits: no facial/blendshapes/retargeting/physics/motion blur/refraction;
  anim is CLI-only (not MCP); square captures 128-2048px.

## SCULTA X Phase 8 — MCP expansion (2026-12-30)
- `crates/sculta-mcp/src/x_tools.rs` (new, ~2,900 lines incl. tests): 13
  action-grouped tools over the merged core modules, session state with
  stable never-reused u64 ids, structured results (`structuredContent` +
  text JSON) and structured errors (`ERR: {"error":{"kind","message"}}`).
  `sculta-core` untouched; the original 8 tools unchanged and working.
  Total: 21 tools.
  - `mesh_op` / `mesh_inspect` (model_x): primitives, import/export
    OBJ/STL (ascii+binary, `--root`-checked), edit ops, modifier stack,
    sculpt brushes, procedural graph. `boolean_union` is approximate shell
    concatenation, NOT CSG (stated in description + result note).
    `mesh_inspect render` returns a real front-view PNG image content
    (CPU painter rasterizer over the evaluated mesh).
  - `anim_op` / `anim_evaluate` (anim_x): actions/curves/keys, dope sheet,
    graph editor, pose library; sample/layers/NLA/contact-sheet/onion/
    trail/defects with Proven vs Heuristic evidence preserved. Scalar
    channels only.
  - `character_op` / `character_face` (character_x): build/inspect/deform
    (pose + expression/viseme face) with front PNG image content and
    optional deformed OBJ out; retarget on the built-in skeleton (no
    external rig import); lip-sync sampling with head-region-crop PNG.
  - `sim_op` / `sim_environment` (sim_x): rigid world (translational,
    AABB, no torque/CCD), cloth (no self-collision), particle emitter;
    steps capped at 10,000/call, dt in (0,1], positions capped at 200.
    Terrain/scatter/camera FOV-DOF/lighting EV-kelvin, and comp pipe over
    real PNGs (decode via visual.rs, result as PNG image content;
    `alpha_over` not exposed).
  - `production_project` / `production_timeline` / `production_export` /
    `production_assets` / `production_agent` (production_x): productions/
    sequences/shots, timeline editing + sync report, assembly plan as data
    and `execute` running the plan's ffmpeg argv in the MCP layer as a
    tracked job (SRT written first, ffprobe duration verify; synchronous,
    no mid-run cancel), asset library with strict licence checks
    (unverified/unknown fails commercial), capability registry (incl. the
    13 x-tools with limits), workflows with deterministic fingerprint,
    cooperative job queue.
- `crates/sculta-mcp/src/main.rs`: registers the 13 tools in
  `tools_schema()` + argument table (unknown arguments refused, test keeps
  schema/table equal), dispatches to `x_tools::handle`.
- `crates/sculta-mcp/src/visual.rs`: `decode_png`/`encode_png_rgb` and
  `RgbaImage` accessors made `pub(crate)` for reuse; no behaviour change.
- Tests: `cargo test -p sculta-mcp` 35 passed + 2 root-args (was 29+2;
  6 new x-tool end-to-end tests). Real stdio JSON-RPC session
  (`local stdio test script (not included)`): 21 tools listed,
  34 calls verified incl. PNG image content (mesh/character/face) and a
  real ffmpeg `production_export execute` (58,179 B MP4, ffprobe 2.0 s).
- Limits: one session timeline/project in memory (no persistence), comp
  PNG decode is 8-bit non-interlaced (visual.rs decoder), character is the
  single built-in stylised rig, AGENTS.md tool table not yet updated
  (still describes the original 4).

## Character v2 (2026-12-30)
`character_x.rs` rebuilt after the v1 character was rejected on film:
continuous one-tube limbs (no joint balls), real 4-finger + thumb hands
(20 finger bones added; 19 body bones keep names/joints, 39 total,
`grip_curl` API), iris/eyelid eyes, attached brows, hair volume +
fringe/side locks, shaped ears, clothing detail, laced shoes, gentler
expression fields (no cone chin), and dual-quaternion skinning in
`Character::deform` (`skin_positions_dqs`; LBS `skin_positions` kept).
15 unit tests pass (`rustc --test character_x.rs`). Film re-rendered as
`sculta-x-film-v2.mp4 (demo film, not included)`; full report in
`character round v2 report (not included)`.

## Character v3 (2026-12-30)
Strict independent frame review rejected v2 (13 items). `character_x.rs`
+ film motion fixed: blush geometry deleted; ears on skull under a
hairline side notch; mouth/eyes/nose recessed into one profile contour
(automated test: no mouth vertex past z=0.195 in any expression/viseme);
visible neck+collar; strand-striped hair cap + back locks (fringe lock
tubes deleted); thicker pre-curled fingers, short thick opposing thumb,
differential `grip_curl`; flattened pelvis, pocket/stitching deleted,
shoe-coloured toe + laces, slimmer shoulder/sleeve. Film: planted
stance foot (root drops as legs split), arm swing, knee bend, linear
travel between keys, wide-V joy pose, real grip on the bucket bar.
18 unit tests pass (`rustc --test character_x.rs`). Film re-rendered as
`sculta-x-film-v3.mp4 (demo film, not included)` (same audio, AAC MD5
identical); report + proof frames in
the character round work directory (not included).

## Character v4 (2026-12-30)
Third round: independent reviewer rejected v3 (pelvis triangle +
profile nose as killer defects). `character_x.rs`: pelvis front
flattened via shaped tube (`tube_s`) with lifted crotch centre, no
hanging triangle or horizontal pocket bulge; silhouette-breaking nose
(bridge, tip z=0.220, nostril wings/shadows), recessed mouth, real
chin/jaw mass, features redistributed over a narrower head; proud
ears with helix arc + recessed cavity, lower/back; thumb base on the
palm side with frame-aligned thenar, notch-free wrist, finger grooves;
no rear hair handle, lower side hairline, visible skin neck; shoulder
root follows torso (clavicle influence 0.26, upper-arm 0.13) — no
armpit fin when arms raise; thin skin eyelids, lighter brows.
21 unit tests pass (3 new v4 geometry tests). Film re-rendered as
`sculta-x-film-v4.mp4 (demo film, not included)` (same audio, AAC MD5
identical); report + proof frames in
the character round work directory (not included).

## Character v5 (2026-12-30)
Fourth round: independent reviewer rejected v4 (5 items).
`character_x.rs`: thumb rebuilt segmented/tapered from the palm base
in the palm plane (no ball over wrist, no upright extra finger),
notch-free wrist, nonlinear `grip_curl` (96/68deg full wrap); film
aligns the bucket bar to the knuckle axis with the grip point under
the proximal segments. Shoulders merged into one torso slope (no
shoulder balls/epaulettes/armpit fin/boxy torso; clavicle influence
0.30, upper-arm 0.11) + visible short neck front/profile. Sculpted
profile (nose bridge grown from glabella, shaped cheek, forward
chin/jaw, recessed eye, readable mouth), ear back/down/flattened to
the skull, raised trouser fork with rounded hips, rear hair crown
fin/seam and serrated helmet edge removed.
24 unit tests pass (3 new v5 geometry tests). Film re-rendered as
`sculta-x-film-v5.mp4 (demo film, not included)` (same audio, AAC MD5
identical); report + proof frames in
the character round work directory (not included).

## Character v6 (2026-12-30)
Fifth round: independent reviewer rejected v5 as cosmetic.
Structural rebuild of `build_character_mesh` around
`Builder::loft_y` ring lofts: sculpted profile head (chin in line
under the lips, recessed socket, width 0.288), hair loft hugging
the skull with carved hairline, ear on station, centred visible
neck, one rounded tapered torso+pelvis loft, curved fork, thumb
on the palm front from the palm base, shorter separated fingers,
grip around the bar axis, knee/elbow radius pinches.
27 unit tests pass. Film `sculta-x-film-v6.mp4 (demo film, not included)`;
report `character round v6 report (not included)`.

## Character v7 (2026-12-30)
Sixth round: reviewer kept v6 neck/torso/fingers but rejected the
face as a regression vs v5 (long narrow mask). Loft
re-proportioned shorter+wider (cheek half-width 0.152, chin
raised/tapered with forward mentum, sculpted cheek ridge+hollow),
recessed almond eyes under lid caps, wide-based flat nose,
smaller integrated mouth, bigger C ear on the eye..nose-base
station, scalloped fringe locks + sideburns (no straight edge or
centre point), forward-angled articulated thumb from the thenar
mound staying on the index edge (never a strip across the back
of a hanging hand), stronger grip wrap (98/72deg) with opposing
thumb, rounded U-fork pelvis panel + no-V waistband, stronger
knee/elbow volume and creases.
29 unit tests pass (2 new v7). Film re-rendered as
`sculta-x-film-v7.mp4 (demo film, not included)` (same audio, AAC MD5
identical); report + proof in
the character round work directory (not included).

## Character v8 (2026-12-31)
Seventh round: reviewer rejected v7. Head rebuilt with new
proportions (short lower third, nose-base->chin 0.082; round
connected cheeks/jaw, small round chin, no flat shelf; bigger
lower eyes in sculpted sockets; one integrated nose with bridge
+ tip + nostrils; real lips with surprise-O/smile fields; ear on
the eye..nose-base station; hair volume + swept locks, irregular
fringe, no centre point/side droplet notches/nape point; head
seated 3.5cm down onto the neck). New hand: thumb from the
lateral palm base, graded jointed fingers, cupped palm, grip
wraps the bucket bar (skin weights fixed so forearm/hand bones
no longer steal fingertips). Connected trouser pelvis (fork
panel deleted, no triangle point, rounded hips, readable belt +
buckle + loops). Jointed limbs, one-piece shoe upper, chest/
shoulders + raised button placket. 31 unit tests pass (2 new
v8). Film re-rendered as `sculta-x-film-v8.mp4 (demo film, not included)`
(same audio, AAC MD5 identical); report + proof in
the character round work directory (not included).
