//! Phase 8 MCP expansion: action-grouped tools over the SCULTA X core
//! modules (`model_x`, `anim_x`, `character_x`, `sim_x`, `production_x`).
//!
//! Design (see `the SCULTA X MCP expansion plan`):
//! - 13 tools grouped by `action`, mirroring the existing `tx` tool.
//! - Session state lives here (the core modules have no internal IDs for
//!   meshes/actions/characters/sims; this layer assigns stable, never-reused
//!   `u64` ids). Production objects keep their own ids from `production_x`.
//! - Every file path goes through the same `--root` check as `eval`/`export`.
//! - Errors are structured: `ERR: {"error":{"kind":...,"message":...}}`.
//! - Visual actions return a real PNG as MCP image content, rasterized here
//!   (CPU painter's algorithm over the actual deformed/edited triangles).
//! - Honest limits are stated in each tool description: no CSG (graph
//!   `boolean_union` concatenates shells), scalar anim channels only, one
//!   built-in stylised character, translational rigid bodies (AABB, no
//!   rotation/torque/CCD), cloth without self-collision, first-video-track
//!   assembly only, unverified licences fail commercial checks.

use crate::visual::{decode_png, encode_png_rgb, RgbaImage};
use crate::{check_out_paths, InlineImage, ToolOk};
use sculta_core::anim_x::{
    contact_sheet, detect_curve_jumps, detect_foot_slide, detect_position_jumps,
    detect_sphere_penetration, detect_velocity_spikes, motion_trail, onion_skin, Action,
    AnimLayer, ContactSheetSpec, DopeSheet, FCurve, GraphEditor, HandleSide, Interp, Keyframe,
    LayerMode, LayerStack, NlaStrip, NlaTrack, PathSample, PoseLibrary, Sphere,
};
use sculta_core::character_x::{
    retarget, Character, Expression, FaceState, LipSync, Pose as CharPose, Quat, RetargetMap,
    Vec3 as CVec3, Viseme,
};
use sculta_core::model_x::{
    export_obj, export_stl_ascii, export_stl_binary, import_obj, import_stl_ascii,
    import_stl_binary, Axis, Brush, BrushKind, Graph, Mesh, Modifier, ModifierStack, Node,
    PrimitiveKind,
};
use sculta_core::production_x::{
    build_assembly_plan, default_registry, render_steps_for_production, timeline_from_production,
    Asset, AssetKind, AssetLibrary, AssetQuery, CameraSpec, Capability, Clip, ExportSettings,
    FieldSchema, IntendedUse, JobQueue, License, Limit, ParamDef, ParamValue, ProdError, Project,
    ShotStatus, SourceKind, SubtitleMode, Timeline, TrackKind, TransitionKind, Workflow,
    WorkflowLibrary, WorkflowStep,
};
use sculta_core::render::PreviewFormat;
use sculta_core::sim_x::{
    kelvin_to_rgb, point_light_intensity, run_comp_pipe, scatter, shutter_for_ev, sun_direction,
    Body, CameraModel, Cloth, CompNode, Emitter, Heightfield, Image as SimImage, RigidWorld,
    ScatterParams, Shape, Vec3 as SVec3,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

pub(crate) const X_TOOL_NAMES: [&str; 13] = [
    "mesh_op",
    "mesh_inspect",
    "anim_op",
    "anim_evaluate",
    "character_op",
    "character_face",
    "sim_op",
    "sim_environment",
    "production_project",
    "production_timeline",
    "production_export",
    "production_assets",
    "production_agent",
];

const MAX_STEPS: u64 = 10_000;
const MAX_POSITIONS: usize = 200;

// ------------------------------------------------------------------ session

enum SimEntry {
    World(RigidWorld),
    Cloth(Cloth),
    Emitter(Emitter),
}

struct SessionX {
    next_id: u64,
    meshes: HashMap<u64, ModifierStack>,
    actions: HashMap<u64, Action>,
    pose_library: PoseLibrary,
    characters: HashMap<u64, Character>,
    sims: HashMap<u64, SimEntry>,
    heightfield: Option<Heightfield>,
    project: Project,
    timeline: Timeline,
    assets: AssetLibrary,
    workflows: WorkflowLibrary,
    jobs: JobQueue,
    registry: sculta_core::production_x::CapabilityRegistry,
}

impl SessionX {
    fn new() -> Self {
        let mut registry = default_registry();
        // Register the real operations this layer exposes, so workflow steps
        // validate against them and limits are checkable (plan principle:
        // each module registers its own capabilities; no invented claims).
        for (name, module, desc, limit) in [
            ("mesh_op", "model_x", "Create/edit/sculpt/import triangle meshes", ("subdivide_levels", 4.0)),
            ("mesh_inspect", "model_x", "Validate/export/render a mesh", ("render_px", 1024.0)),
            ("anim_op", "anim_x", "Build/edit scalar-channel actions", ("keys_per_curve", 100_000.0)),
            ("anim_evaluate", "anim_x", "Sample/layers/NLA/defects", ("contact_frames", 512.0)),
            ("character_op", "character_x", "Build/deform/retarget built-in character", ("render_px", 1024.0)),
            ("character_face", "character_x", "Expressions/visemes/lip-sync", ("phonemes", 10_000.0)),
            ("sim_op", "sim_x", "Rigid/cloth/particle stepping", ("steps_per_call", MAX_STEPS as f64)),
            ("sim_environment", "sim_x", "Terrain/scatter/camera/lighting/comp", ("terrain_cells", 1_048_576.0)),
            ("production_project", "production_x", "Productions/sequences/shots", ("shots", 100_000.0)),
            ("production_timeline", "production_x", "Tracks/clips/transitions/sync", ("clips", 100_000.0)),
            ("production_export", "production_x", "Assembly plan / ffmpeg execute", ("width", 8192.0)),
            ("production_assets", "production_x", "Asset library + licence checks", ("assets", 1_000_000.0)),
            ("production_agent", "production_x", "Capabilities/workflows/jobs", ("jobs", 100_000.0)),
        ] {
            let _ = registry.register(Capability {
                name: name.into(),
                module: module.into(),
                description: desc.into(),
                inputs: vec![FieldSchema::new("action", "string", true, "action discriminator")],
                outputs: vec![FieldSchema::new("result", "object", true, "structured result")],
                limits: vec![Limit { name: limit.0.into(), max: limit.1, unit: "count".into() }],
                cpu_only: true,
                deterministic: true,
            });
        }
        Self {
            next_id: 0,
            meshes: HashMap::new(),
            actions: HashMap::new(),
            pose_library: PoseLibrary::new(),
            characters: HashMap::new(),
            sims: HashMap::new(),
            heightfield: None,
            project: Project::new(),
            timeline: Timeline::new(24).expect("24fps is valid"),
            assets: AssetLibrary::new(),
            workflows: WorkflowLibrary::new(),
            jobs: JobQueue::new(),
            registry,
        }
    }
    fn alloc(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

fn session() -> &'static Mutex<SessionX> {
    static SESSION: OnceLock<Mutex<SessionX>> = OnceLock::new();
    SESSION.get_or_init(|| Mutex::new(SessionX::new()))
}

pub(crate) fn is_x_tool(name: &str) -> bool {
    X_TOOL_NAMES.contains(&name)
}

pub(crate) fn handle(name: &str, args: &Value) -> Result<ToolOk, String> {
    let mut s = session().lock().unwrap_or_else(|p| p.into_inner());
    let (meta, images) = dispatch(&mut s, name, args)?;
    Ok(ToolOk::structured(meta, images))
}

fn dispatch(s: &mut SessionX, name: &str, args: &Value) -> Result<(Value, Vec<InlineImage>), String> {
    match name {
        "mesh_op" => mesh_op(s, args).map(|v| (v, vec![])),
        "mesh_inspect" => mesh_inspect(s, args),
        "anim_op" => anim_op(s, args).map(|v| (v, vec![])),
        "anim_evaluate" => anim_evaluate(s, args).map(|v| (v, vec![])),
        "character_op" => character_op(s, args),
        "character_face" => character_face(s, args),
        "sim_op" => sim_op(s, args).map(|v| (v, vec![])),
        "sim_environment" => sim_environment(s, args),
        "production_project" => production_project(s, args).map(|v| (v, vec![])),
        "production_timeline" => production_timeline(s, args).map(|v| (v, vec![])),
        "production_export" => production_export(s, args).map(|v| (v, vec![])),
        "production_assets" => production_assets(s, args).map(|v| (v, vec![])),
        "production_agent" => production_agent(s, args).map(|v| (v, vec![])),
        other => Err(err("unknown_tool", format!("unknown tool '{other}'"))),
    }
}

// ------------------------------------------------------------------ errors / arg helpers

fn err(kind: &str, message: impl Into<String>) -> String {
    format!("ERR: {}", json!({ "error": { "kind": kind, "message": message.into() } }))
}
fn bad(msg: impl Into<String>) -> String {
    err("invalid_params", msg)
}
fn prod_err(e: ProdError) -> String {
    err("production", e.to_string())
}

fn action_of(args: &Value) -> Result<&str, String> {
    args.get("action").and_then(Value::as_str).ok_or_else(|| bad("missing 'action' string"))
}
fn unknown_action(tool: &str, action: &str, valid: &str) -> String {
    err("unknown_action", format!("{tool}: unknown action '{action}' (valid: {valid})"))
}

fn obj<'a>(args: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    args.get(key).and_then(Value::as_object)
}
fn req_obj<'a>(args: &'a Value, key: &str) -> Result<&'a Map<String, Value>, String> {
    obj(args, key).ok_or_else(|| bad(format!("missing '{key}' object")))
}
fn fnum(v: Option<&Value>, what: &str) -> Result<f64, String> {
    let n = v.and_then(Value::as_f64).ok_or_else(|| bad(format!("'{what}' must be a number")))?;
    if n.is_finite() { Ok(n) } else { Err(bad(format!("'{what}' must be finite"))) }
}
fn ofnum(args: &Value, key: &str) -> Result<Option<f64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        v => fnum(v, key).map(Some),
    }
}
fn mfnum(m: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        v => fnum(v, key).map(Some),
    }
}
fn uint(v: Option<&Value>, what: &str) -> Result<u64, String> {
    v.and_then(Value::as_u64).ok_or_else(|| bad(format!("'{what}' must be a non-negative integer")))
}
fn ouint(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        v => uint(v, key).map(Some),
    }
}
fn muint(m: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        v => uint(v, key).map(Some),
    }
}
fn ostr<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().map(Some).ok_or_else(|| bad(format!("'{key}' must be a string"))),
    }
}
fn mstr<'a>(m: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().map(Some).ok_or_else(|| bad(format!("'{key}' must be a string"))),
    }
}
fn obool(args: &Value, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_bool().map(Some).ok_or_else(|| bad(format!("'{key}' must be a boolean"))),
    }
}
fn mbool(m: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_bool().map(Some).ok_or_else(|| bad(format!("'{key}' must be a boolean"))),
    }
}
fn vec3(v: Option<&Value>, what: &str) -> Result<[f64; 3], String> {
    let a = v.and_then(Value::as_array).ok_or_else(|| bad(format!("'{what}' must be [x,y,z]")))?;
    if a.len() != 3 {
        return Err(bad(format!("'{what}' must have 3 numbers")));
    }
    Ok([fnum(a.first(), what)?, fnum(a.get(1), what)?, fnum(a.get(2), what)?])
}
fn ovec3(args: &Value, key: &str) -> Result<Option<[f64; 3]>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        v => vec3(v, key).map(Some),
    }
}
fn mvec3(m: &Map<String, Value>, key: &str) -> Result<Option<[f64; 3]>, String> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        v => vec3(v, key).map(Some),
    }
}
fn req_id(args: &Value, key: &str) -> Result<u64, String> {
    ouint(args, key)?.ok_or_else(|| bad(format!("missing '{key}'")))
}
fn check_path(p: &str) -> Result<(), String> {
    check_out_paths(&[p.to_string()]).map_err(|e| err("path_outside_root", e.trim_start_matches("ERR: ").to_string()))
}
fn cap_usize(n: u64, max: u64, what: &str) -> Result<usize, String> {
    if n > max {
        return Err(bad(format!("'{what}' {n} exceeds cap {max}")));
    }
    Ok(n as usize)
}

// ------------------------------------------------------------------ rasterizer (front view, painter)

/// Rasterize triangles (positions + per-vertex sRGB colours) from the front
/// (-Y looking toward +Y, X right, Z up) into a real PNG. `crop` optionally
/// restricts to a [min,max] X/Z window (used for the character head region).
fn raster_png(
    positions: &[[f64; 3]],
    colors: &[[f64; 3]],
    indices: &[[usize; 3]],
    size: usize,
    crop: Option<([f64; 2], [f64; 2])>,
) -> Vec<u8> {
    let size = size.clamp(64, 1024);
    let mut img = RgbaImage::filled_pub(size as u32, size as u32, [24, 26, 32, 255]);
    if positions.is_empty() || indices.is_empty() {
        return encode_png_rgb(&img);
    }
    let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for p in positions {
        lo[0] = lo[0].min(p[0]);
        lo[1] = lo[1].min(p[2]);
        hi[0] = hi[0].max(p[0]);
        hi[1] = hi[1].max(p[2]);
    }
    if let Some((clo, chi)) = crop {
        lo = clo;
        hi = chi;
    }
    let span = [(hi[0] - lo[0]).max(1e-9), (hi[1] - lo[1]).max(1e-9)];
    let scale = (size as f64 * 0.92) / span[0].max(span[1]);
    let (cx, cz) = ((lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0);
    let project = |p: [f64; 3]| -> (f64, f64) {
        (
            size as f64 / 2.0 + (p[0] - cx) * scale,
            size as f64 / 2.0 - (p[2] - cz) * scale,
        )
    };
    // Painter: far (large Y) first, camera at -Y.
    let mut order: Vec<usize> = (0..indices.len()).collect();
    order.sort_by(|&a, &b| {
        let ya: f64 = indices[a].iter().map(|&i| positions[i][1]).sum();
        let yb: f64 = indices[b].iter().map(|&i| positions[i][1]).sum();
        yb.partial_cmp(&ya).unwrap_or(std::cmp::Ordering::Equal)
    });
    let light = {
        let l = [-0.4f64, -0.75, 0.55];
        let n = (l[0] * l[0] + l[1] * l[1] + l[2] * l[2]).sqrt();
        [l[0] / n, l[1] / n, l[2] / n]
    };
    for ti in order {
        let tri = indices[ti];
        if tri.iter().any(|&i| i >= positions.len()) {
            continue;
        }
        let (a, b, c) = (positions[tri[0]], positions[tri[1]], positions[tri[2]]);
        if crop.is_some() {
            let cen = [(a[0] + b[0] + c[0]) / 3.0, (a[2] + b[2] + c[2]) / 3.0];
            if cen[0] < lo[0] || cen[0] > hi[0] || cen[1] < lo[1] || cen[1] > hi[1] {
                continue;
            }
        }
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        let nl = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-12);
        let diffuse = ((n[0] * light[0] + n[1] * light[1] + n[2] * light[2]) / nl).abs();
        let shade = 0.35 + 0.65 * diffuse;
        let base = [
            (colors[tri[0]][0] + colors[tri[1]][0] + colors[tri[2]][0]) / 3.0,
            (colors[tri[0]][1] + colors[tri[1]][1] + colors[tri[2]][1]) / 3.0,
            (colors[tri[0]][2] + colors[tri[1]][2] + colors[tri[2]][2]) / 3.0,
        ];
        let px = [
            (base[0].clamp(0.0, 1.0) * shade * 255.0) as u8,
            (base[1].clamp(0.0, 1.0) * shade * 255.0) as u8,
            (base[2].clamp(0.0, 1.0) * shade * 255.0) as u8,
            255,
        ];
        let (pa, pb, pc) = (project(a), project(b), project(c));
        let minx = pa.0.min(pb.0).min(pc.0).floor().max(0.0) as i64;
        let maxx = pa.0.max(pb.0).max(pc.0).ceil().min(size as f64 - 1.0) as i64;
        let miny = pa.1.min(pb.1).min(pc.1).floor().max(0.0) as i64;
        let maxy = pa.1.max(pb.1).max(pc.1).ceil().min(size as f64 - 1.0) as i64;
        let denom = (pb.1 - pc.1) * (pa.0 - pc.0) + (pc.0 - pb.0) * (pa.1 - pc.1);
        if denom.abs() < 1e-12 {
            continue;
        }
        for y in miny..=maxy {
            for x in minx..=maxx {
                let (fx, fy) = (x as f64 + 0.5, y as f64 + 0.5);
                let w0 = ((pb.1 - pc.1) * (fx - pc.0) + (pc.0 - pb.0) * (fy - pc.1)) / denom;
                let w1 = ((pc.1 - pa.1) * (fx - pc.0) + (pa.0 - pc.0) * (fy - pc.1)) / denom;
                let w2 = 1.0 - w0 - w1;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    img.set_pub(x as u32, y as u32, px);
                }
            }
        }
    }
    encode_png_rgb(&img)
}

fn png_image(bytes: Vec<u8>) -> Vec<InlineImage> {
    vec![InlineImage { format: PreviewFormat::Png, bytes }]
}

// ------------------------------------------------------------------ model_x

fn mesh_summary(id: u64, m: &Mesh) -> Value {
    let (lo, hi) = m.bbox().unwrap_or(([0.0; 3], [0.0; 3]));
    json!({
        "mesh_id": id, "name": m.name, "vertices": m.vertices.len(), "faces": m.faces.len(),
        "volume": m.volume(), "surface_area": m.surface_area(),
        "bbox": { "min": lo, "max": hi }, "centroid": m.centroid(),
        "summary": m.validate().summary(),
    })
}

fn axis_of(s: &str) -> Result<Axis, String> {
    match s.to_ascii_lowercase().as_str() {
        "x" => Ok(Axis::X),
        "y" => Ok(Axis::Y),
        "z" => Ok(Axis::Z),
        _ => Err(bad(format!("axis must be x|y|z, got '{s}'"))),
    }
}

fn primitive_mesh(p: &Map<String, Value>) -> Result<Mesh, String> {
    let kind = mstr(p, "kind")?.ok_or_else(|| bad("primitive.kind required"))?;
    let size = mvec3(p, "size")?.unwrap_or([1.0, 1.0, 1.0]);
    Ok(match kind {
        "box" => Mesh::box_mesh(size[0], size[1], size[2]),
        "plane" => Mesh::plane(size[0], size[1], cap_usize(muint(p, "seg")?.unwrap_or(1), 512, "seg")?),
        "sphere" => Mesh::sphere(
            mfnum(p, "radius")?.unwrap_or(0.5),
            cap_usize(muint(p, "width_seg")?.unwrap_or(24), 512, "width_seg")?,
            cap_usize(muint(p, "height_seg")?.unwrap_or(16), 512, "height_seg")?,
        ),
        "cylinder" => Mesh::cylinder(
            mfnum(p, "radius")?.unwrap_or(0.5),
            mfnum(p, "height")?.unwrap_or(1.0),
            cap_usize(muint(p, "seg")?.unwrap_or(24), 512, "seg")?,
        ),
        other => return Err(bad(format!("primitive.kind '{other}' (valid: box, plane, sphere, cylinder)"))),
    })
}

fn modifier_of(m: &Map<String, Value>) -> Result<Modifier, String> {
    let name = mstr(m, "name")?.ok_or_else(|| bad("modifier.name required"))?;
    Ok(match name {
        "mirror" => Modifier::Mirror {
            axis: axis_of(mstr(m, "axis")?.unwrap_or("x"))?,
            plane_at: mfnum(m, "plane_at")?.unwrap_or(0.0),
        },
        "array" => Modifier::Array {
            count: cap_usize(muint(m, "count")?.unwrap_or(2), 1000, "count")?,
            step: mvec3(m, "step")?.unwrap_or([1.0, 0.0, 0.0]),
        },
        "solidify" => Modifier::Solidify { thickness: mfnum(m, "thickness")?.unwrap_or(0.05) },
        "subdivide" => Modifier::Subdivide {
            levels: cap_usize(muint(m, "levels")?.unwrap_or(1), 4, "levels")?,
        },
        "smooth" => Modifier::Smooth {
            iterations: cap_usize(muint(m, "iterations")?.unwrap_or(5), 1000, "iterations")?,
            lambda: mfnum(m, "lambda")?.unwrap_or(0.5),
        },
        "decimate" => Modifier::Decimate {
            target_faces: cap_usize(muint(m, "target_faces")?.unwrap_or(100), 10_000_000, "target_faces")?,
        },
        "flip_normals" => Modifier::FlipNormals,
        "translate" => Modifier::Translate { delta: mvec3(m, "delta")?.unwrap_or([0.0; 3]) },
        "scale" => Modifier::Scale { factor: mvec3(m, "factor")?.unwrap_or([1.0; 3]) },
        "rotate" => Modifier::Rotate {
            axis: mvec3(m, "axis_vec")?.unwrap_or([0.0, 0.0, 1.0]),
            degrees: mfnum(m, "degrees")?.unwrap_or(0.0),
        },
        "inset_top_face" => Modifier::InsetTopFace { amount: mfnum(m, "amount")?.unwrap_or(0.1) },
        other => return Err(bad(format!("modifier.name '{other}' unknown"))),
    })
}

fn get_mesh<'a>(s: &'a mut SessionX, args: &Value) -> Result<(u64, &'a mut ModifierStack), String> {
    let id = req_id(args, "mesh_id")?;
    s.meshes
        .get_mut(&id)
        .map(|m| (id, m))
        .ok_or_else(|| err("not_found", format!("mesh_id {id} not found (create/import first)")))
}

fn mesh_op(s: &mut SessionX, args: &Value) -> Result<Value, String> {
    match action_of(args)? {
        "create" => {
            let mut mesh = primitive_mesh(req_obj(args, "primitive")?)?;
            if let Some(n) = ostr(args, "name")? {
                mesh.name = n.to_string();
            }
            let id = s.alloc();
            let out = mesh_summary(id, &mesh);
            s.meshes.insert(id, ModifierStack::new(mesh));
            Ok(out)
        }
        "import" => {
            let imp = req_obj(args, "import")?;
            let format = mstr(imp, "format")?.unwrap_or("obj");
            let mesh = if let Some(text) = mstr(imp, "text")? {
                match format {
                    "obj" => import_obj(text),
                    "stl_ascii" => import_stl_ascii(text),
                    _ => return Err(bad("import.text supports obj|stl_ascii; use path for stl_binary")),
                }
            } else {
                let path = mstr(imp, "path")?.ok_or_else(|| bad("import.path or import.text required"))?;
                check_path(path)?;
                match format {
                    "obj" => import_obj(&std::fs::read_to_string(path).map_err(|e| err("io", e.to_string()))?),
                    "stl_ascii" => import_stl_ascii(&std::fs::read_to_string(path).map_err(|e| err("io", e.to_string()))?),
                    "stl_binary" => import_stl_binary(&std::fs::read(path).map_err(|e| err("io", e.to_string()))?),
                    other => return Err(bad(format!("import.format '{other}' (valid: obj, stl_ascii, stl_binary)"))),
                }
            }
            .map_err(|e| err("import", e))?;
            let id = s.alloc();
            let out = mesh_summary(id, &mesh);
            s.meshes.insert(id, ModifierStack::new(mesh));
            Ok(out)
        }
        "graph" => {
            let g = req_obj(args, "graph")?;
            let nodes = g.get("nodes").and_then(Value::as_array).ok_or_else(|| bad("graph.nodes array required"))?;
            if nodes.len() > 1000 {
                return Err(bad("graph.nodes exceeds cap 1000"));
            }
            let mut graph = Graph::default();
            for n in nodes {
                let n = n.as_object().ok_or_else(|| bad("graph node must be an object"))?;
                let kind = mstr(n, "kind")?.ok_or_else(|| bad("graph node kind required"))?;
                let idx = |n: &Map<String, Value>, k: &str| -> Result<usize, String> {
                    Ok(cap_usize(muint(n, k)?.ok_or_else(|| bad(format!("graph node '{k}' required")))?, 100_000, k)?)
                };
                let node = match kind {
                    "primitive" => {
                        let p = n.get("primitive").and_then(Value::as_object).ok_or_else(|| bad("primitive node needs primitive{}"))?;
                        let pk = mstr(p, "kind")?.unwrap_or("box");
                        let size = mvec3(p, "size")?.unwrap_or([1.0; 3]);
                        Node::Primitive(match pk {
                            "box" => PrimitiveKind::Box { size },
                            "plane" => PrimitiveKind::Plane { size: [size[0], size[1]], seg: cap_usize(muint(p, "seg")?.unwrap_or(1), 512, "seg")? },
                            "sphere" => PrimitiveKind::Sphere {
                                radius: mfnum(p, "radius")?.unwrap_or(0.5),
                                width: cap_usize(muint(p, "width_seg")?.unwrap_or(24), 512, "width_seg")?,
                                height: cap_usize(muint(p, "height_seg")?.unwrap_or(16), 512, "height_seg")?,
                            },
                            "cylinder" => PrimitiveKind::Cylinder {
                                radius: mfnum(p, "radius")?.unwrap_or(0.5),
                                height: mfnum(p, "height")?.unwrap_or(1.0),
                                seg: cap_usize(muint(p, "seg")?.unwrap_or(24), 512, "seg")?,
                            },
                            other => return Err(bad(format!("primitive.kind '{other}' unknown"))),
                        })
                    }
                    "transform" => Node::Transform {
                        input: idx(n, "input")?,
                        translate: mvec3(n, "translate")?.unwrap_or([0.0; 3]),
                        rotate_deg: mvec3(n, "rotate_deg")?.unwrap_or([0.0; 3]),
                        scale: mvec3(n, "scale")?.unwrap_or([1.0; 3]),
                    },
                    "merge" | "boolean_union" => {
                        let inputs: Vec<usize> = n
                            .get("inputs")
                            .and_then(Value::as_array)
                            .ok_or_else(|| bad("merge node needs inputs[]"))?
                            .iter()
                            .map(|v| uint(Some(v), "inputs").map(|u| u as usize))
                            .collect::<Result<_, _>>()?;
                        if kind == "merge" {
                            Node::Merge { inputs }
                        } else {
                            if inputs.len() != 2 {
                                return Err(bad("boolean_union needs exactly 2 inputs (approximate: shell concatenation, NO CSG)"));
                            }
                            Node::BooleanUnion { a: inputs[0], b: inputs[1] }
                        }
                    }
                    "distribute" => Node::Distribute {
                        input: idx(n, "input")?,
                        count: cap_usize(muint(n, "count")?.unwrap_or(2), 1000, "count")?,
                        step: mvec3(n, "step")?.unwrap_or([1.0, 0.0, 0.0]),
                        radial_radius: mfnum(n, "radial_radius")?.unwrap_or(0.0),
                    },
                    "modifier" => Node::Modifier {
                        input: idx(n, "input")?,
                        modifier: modifier_of(n.get("modifier").and_then(Value::as_object).ok_or_else(|| bad("modifier node needs modifier{}"))?)?,
                    },
                    other => return Err(bad(format!("graph node kind '{other}' unknown"))),
                };
                graph.add(node);
            }
            graph.output = cap_usize(muint(g, "output")?.unwrap_or_else(|| nodes.len().saturating_sub(1) as u64), 100_000, "output")?;
            let mesh = graph.evaluate().map_err(|e| err("graph", e))?;
            let id = s.alloc();
            let mut out = mesh_summary(id, &mesh);
            out["note"] = json!("boolean_union is approximate shell concatenation, not CSG");
            s.meshes.insert(id, ModifierStack::new(mesh));
            Ok(out)
        }
        "edit" => {
            let op = req_obj(args, "op")?.clone();
            let name = mstr(&op, "name")?.ok_or_else(|| bad("op.name required"))?.to_string();
            // merge needs the other mesh first (borrow rules).
            let other = if name == "merge" {
                let oid = muint(&op, "other_id")?.ok_or_else(|| bad("op.other_id required for merge"))?;
                Some(s.meshes.get(&oid).map(|st| st.evaluate()).ok_or_else(|| err("not_found", format!("mesh_id {oid} not found")))?)
            } else {
                None
            };
            let (id, stack) = get_mesh(s, args)?;
            let m = &mut stack.base;
            let mut extra = json!({});
            match name.as_str() {
                "translate" => m.translate(mvec3(&op, "delta")?.unwrap_or([0.0; 3])),
                "scale_about" => m.scale_about(mvec3(&op, "scale")?.unwrap_or([1.0; 3]), mvec3(&op, "pivot")?.unwrap_or([0.0; 3])),
                "rotate" => m.rotate(mvec3(&op, "axis_vec")?.unwrap_or([0.0, 0.0, 1.0]), mfnum(&op, "degrees")?.unwrap_or(0.0), mvec3(&op, "pivot")?.unwrap_or([0.0; 3])),
                "flip_normals" => m.flip_normals(),
                "extrude_face" => m.extrude_face(cap_usize(muint(&op, "face")?.unwrap_or(0), 10_000_000, "face")?, mfnum(&op, "dist")?.unwrap_or(0.1)).map_err(|e| err("mesh_op", e))?,
                "inset_face" => m.inset_face(cap_usize(muint(&op, "face")?.unwrap_or(0), 10_000_000, "face")?, mfnum(&op, "amount")?.unwrap_or(0.1)).map_err(|e| err("mesh_op", e))?,
                "bevel_face" => m.bevel_face(cap_usize(muint(&op, "face")?.unwrap_or(0), 10_000_000, "face")?, mfnum(&op, "amount")?.unwrap_or(0.05), mfnum(&op, "height")?.unwrap_or(0.05)).map_err(|e| err("mesh_op", e))?,
                "subdivide" => m.subdivide(cap_usize(muint(&op, "levels")?.unwrap_or(1), 4, "levels")?),
                "mirror" => m.mirror(axis_of(mstr(&op, "axis")?.unwrap_or("x"))?, mfnum(&op, "plane_at")?.unwrap_or(0.0), mbool(&op, "keep_original")?.unwrap_or(true)),
                "array" => m.array(cap_usize(muint(&op, "count")?.unwrap_or(2), 1000, "count")?, mvec3(&op, "step")?.unwrap_or([1.0, 0.0, 0.0])),
                "merge" => m.merge(&other.unwrap()),
                "solidify" => m.solidify(mfnum(&op, "thickness")?.unwrap_or(0.05)),
                "merge_vertices" => extra["merged"] = json!(m.merge_vertices(mfnum(&op, "eps")?.unwrap_or(1e-6))),
                "smooth_laplacian" => m.smooth_laplacian(cap_usize(muint(&op, "iterations")?.unwrap_or(5), 1000, "iterations")?, mfnum(&op, "lambda")?.unwrap_or(0.5)),
                "decimate" => extra["removed_faces"] = json!(m.decimate(cap_usize(muint(&op, "target_faces")?.unwrap_or(100), 10_000_000, "target_faces")?)),
                "uv_planar" => m.uv_planar(axis_of(mstr(&op, "axis")?.unwrap_or("z"))?),
                "uv_box" => m.uv_box(mfnum(&op, "scale")?.unwrap_or(1.0)),
                other => return Err(bad(format!("op.name '{other}' unknown"))),
            }
            let mut out = mesh_summary(id, &stack.evaluate());
            if let (Some(o), Some(e)) = (out.as_object_mut(), extra.as_object()) {
                for (k, v) in e {
                    o.insert(k.clone(), v.clone());
                }
            }
            Ok(out)
        }
        "modifier" => {
            let mo = req_obj(args, "modifier")?.clone();
            let mop = mstr(&mo, "op")?.unwrap_or("push").to_string();
            let (id, stack) = get_mesh(s, args)?;
            match mop.as_str() {
                "push" => {
                    let modifier = modifier_of(&mo)?;
                    stack.push(mstr(&mo, "label")?.unwrap_or("modifier"), modifier);
                }
                "set_enabled" => {
                    let i = cap_usize(muint(&mo, "index")?.ok_or_else(|| bad("modifier.index required"))?, 100_000, "index")?;
                    if !stack.set_enabled(i, mbool(&mo, "enabled")?.unwrap_or(true)) {
                        return Err(err("not_found", format!("modifier index {i} out of range")));
                    }
                }
                "remove" => {
                    let i = cap_usize(muint(&mo, "index")?.ok_or_else(|| bad("modifier.index required"))?, 100_000, "index")?;
                    if !stack.remove(i) {
                        return Err(err("not_found", format!("modifier index {i} out of range")));
                    }
                }
                "move" => {
                    let from = cap_usize(muint(&mo, "from")?.ok_or_else(|| bad("modifier.from required"))?, 100_000, "from")?;
                    let to = cap_usize(muint(&mo, "to")?.ok_or_else(|| bad("modifier.to required"))?, 100_000, "to")?;
                    if !stack.move_entry(from, to) {
                        return Err(err("not_found", "modifier move index out of range"));
                    }
                }
                "evaluate" => {}
                "apply_all" => stack.apply_all(),
                other => return Err(bad(format!("modifier.op '{other}' (valid: push, set_enabled, remove, move, evaluate, apply_all)"))),
            }
            let mut out = mesh_summary(id, &stack.evaluate());
            out["modifiers"] = json!(stack.entries.iter().map(|e| json!({"name": e.name, "enabled": e.enabled})).collect::<Vec<_>>());
            Ok(out)
        }
        "sculpt" => {
            let b = req_obj(args, "brush")?.clone();
            let kind = match mstr(&b, "kind")?.unwrap_or("draw") {
                "draw" => BrushKind::Draw,
                "smooth" => BrushKind::Smooth,
                "grab" => BrushKind::Grab,
                "inflate" => BrushKind::Inflate,
                "flatten" => BrushKind::Flatten,
                other => return Err(bad(format!("brush.kind '{other}' unknown"))),
            };
            let mut brush = Brush::new(kind, mvec3(&b, "center")?.unwrap_or([0.0; 3]), mfnum(&b, "radius")?.unwrap_or(0.5), mfnum(&b, "strength")?.unwrap_or(0.1));
            if let Some(d) = mvec3(&b, "direction")? {
                brush.direction = d;
            }
            if let Some(sym) = mstr(&b, "symmetry")? {
                brush.symmetry = Some(axis_of(sym)?);
            }
            let (id, stack) = get_mesh(s, args)?;
            let touched = brush.apply(&mut stack.base);
            let mut out = mesh_summary(id, &stack.evaluate());
            out["touched_vertices"] = json!(touched);
            Ok(out)
        }
        "list" => Ok(json!({ "meshes": s.meshes.keys().copied().collect::<Vec<_>>() })),
        "remove" => {
            let id = req_id(args, "mesh_id")?;
            if s.meshes.remove(&id).is_none() {
                return Err(err("not_found", format!("mesh_id {id} not found")));
            }
            Ok(json!({ "removed": id }))
        }
        other => Err(unknown_action("mesh_op", other, "create, import, graph, edit, modifier, sculpt, list, remove")),
    }
}

fn mesh_inspect(s: &mut SessionX, args: &Value) -> Result<(Value, Vec<InlineImage>), String> {
    let id = req_id(args, "mesh_id")?;
    let stack = s.meshes.get(&id).ok_or_else(|| err("not_found", format!("mesh_id {id} not found")))?;
    let mesh = stack.evaluate();
    match action_of(args)? {
        "summary" => Ok((mesh_summary(id, &mesh), vec![])),
        "validate" => {
            let r = mesh.validate();
            Ok((json!({
                "mesh_id": id, "vertices": r.vertices, "faces": r.faces, "edges": r.edges,
                "boundary_edges": r.boundary_edges, "non_manifold_edges": r.non_manifold_edges,
                "degenerate_faces": r.degenerate_faces, "unused_vertices": r.unused_vertices,
                "euler": r.euler, "watertight": r.watertight, "volume": r.volume, "area": r.area,
                "summary": r.summary(),
                "vertex_normals_sample": mesh.vertex_normals().iter().take(4).collect::<Vec<_>>(),
            }), vec![]))
        }
        "export" => {
            let ex = req_obj(args, "export")?;
            let format = mstr(ex, "format")?.unwrap_or("obj");
            let path = mstr(ex, "path")?.ok_or_else(|| bad("export.path required"))?;
            check_path(path)?;
            let bytes: Vec<u8> = match format {
                "obj" => export_obj(&mesh).into_bytes(),
                "stl_ascii" => export_stl_ascii(&mesh).into_bytes(),
                "stl_binary" => export_stl_binary(&mesh),
                other => return Err(bad(format!("export.format '{other}' (valid: obj, stl_ascii, stl_binary)"))),
            };
            std::fs::write(path, &bytes).map_err(|e| err("io", e.to_string()))?;
            Ok((json!({ "mesh_id": id, "path": path, "format": format, "bytes": bytes.len() }), vec![]))
        }
        "render" => {
            let size = cap_usize(ouint(args, "size")?.unwrap_or(512), 1024, "size")?;
            let c = mesh.material.base_color;
            let colors: Vec<[f64; 3]> = vec![[c[0], c[1], c[2]]; mesh.vertices.len()];
            let png = raster_png(&mesh.vertices, &colors, &mesh.faces, size, None);
            let mut meta = mesh_summary(id, &mesh);
            meta["view"] = json!("front (CPU painter rasterizer over evaluated mesh)");
            meta["png_bytes"] = json!(png.len());
            Ok((meta, png_image(png)))
        }
        other => Err(unknown_action("mesh_inspect", other, "summary, validate, export, render")),
    }
}

// ------------------------------------------------------------------ anim_x

fn interp_of(s: &str) -> Result<Interp, String> {
    match s {
        "constant" => Ok(Interp::Constant),
        "linear" => Ok(Interp::Linear),
        "bezier" => Ok(Interp::Bezier),
        other => Err(bad(format!("interp '{other}' (valid: constant, linear, bezier)"))),
    }
}

fn keyframe_of(v: &Value) -> Result<Keyframe, String> {
    let k = v.as_object().ok_or_else(|| bad("key must be an object {time, value}"))?;
    let mut key = Keyframe::new(
        mfnum(k, "time")?.ok_or_else(|| bad("key.time required"))?,
        mfnum(k, "value")?.ok_or_else(|| bad("key.value required"))?,
    );
    if let Some(i) = mstr(k, "interp")? {
        key = key.with_interp(interp_of(i)?);
    }
    let handle = |k: &Map<String, Value>, name: &str| -> Result<Option<(f64, f64)>, String> {
        match k.get(name).and_then(Value::as_array) {
            Some(a) if a.len() == 2 => Ok(Some((fnum(a.first(), name)?, fnum(a.get(1), name)?))),
            Some(_) => Err(bad(format!("key.{name} must be [dt, dv]"))),
            None => Ok(None),
        }
    };
    if let (Some(l), Some(r)) = (handle(k, "handle_left")?, handle(k, "handle_right")?) {
        key = key.with_handles(l, r);
    }
    Ok(key)
}

fn curve_of(v: &Value) -> Result<FCurve, String> {
    let c = v.as_object().ok_or_else(|| bad("curve must be an object {channel, keys}"))?;
    let channel = mstr(c, "channel")?.ok_or_else(|| bad("curve.channel required"))?;
    let keys = c.get("keys").and_then(Value::as_array).cloned().unwrap_or_default();
    if keys.len() > 100_000 {
        return Err(bad("curve keys exceed cap 100000"));
    }
    let keys: Vec<Keyframe> = keys.iter().map(keyframe_of).collect::<Result<_, _>>()?;
    FCurve::from_keys(channel, keys).map_err(|e| err("anim", e))
}

fn action_summary(id: u64, a: &Action) -> Value {
    json!({
        "action_id": id, "name": a.name, "channels": a.channels(),
        "duration": a.duration(),
        "curves": a.curves.iter().map(|c| json!({
            "channel": c.channel, "keys": c.keys().len(),
            "key_times": c.keys().iter().map(|k| k.time).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

fn get_action<'a>(s: &'a mut SessionX, args: &Value) -> Result<(u64, &'a mut Action), String> {
    let id = req_id(args, "action_id")?;
    s.actions.get_mut(&id).map(|a| (id, a)).ok_or_else(|| err("not_found", format!("action_id {id} not found")))
}

fn range_of(args: &Value) -> Result<(Option<String>, f64, f64), String> {
    let r = obj(args, "range");
    let channel = match r {
        Some(r) => mstr(r, "channel")?.map(str::to_string),
        None => ostr(args, "channel")?.map(str::to_string),
    };
    let t0 = match r { Some(r) => mfnum(r, "t0")?, None => None }.unwrap_or(0.0);
    let t1 = match r { Some(r) => mfnum(r, "t1")?, None => None }.unwrap_or(f64::MAX / 4.0);
    Ok((channel, t0, t1))
}

fn anim_op(s: &mut SessionX, args: &Value) -> Result<Value, String> {
    match action_of(args)? {
        "create" => {
            let mut a = Action::new(ostr(args, "name")?.unwrap_or("action"));
            if let Some(curves) = args.get("curves").and_then(Value::as_array) {
                for c in curves {
                    a.add_curve(curve_of(c)?);
                }
            }
            a.validate().map_err(|e| err("anim", e))?;
            let id = s.alloc();
            let out = action_summary(id, &a);
            s.actions.insert(id, a);
            Ok(out)
        }
        "add_curve" => {
            let curve = curve_of(args.get("curve").ok_or_else(|| bad("missing 'curve' object"))?)?;
            let (id, a) = get_action(s, args)?;
            a.add_curve(curve);
            Ok(action_summary(id, a))
        }
        "insert_key" => {
            let channel = ostr(args, "channel")?.ok_or_else(|| bad("missing 'channel'"))?.to_string();
            let key = keyframe_of(args.get("key").ok_or_else(|| bad("missing 'key' object"))?)?;
            let (id, a) = get_action(s, args)?;
            if a.curve(&channel).is_none() {
                a.add_curve(FCurve::new(channel.clone()));
            }
            let idx = a.curve_mut(&channel).unwrap().insert_key(key).map_err(|e| err("anim", e))?;
            let mut out = action_summary(id, a);
            out["key_index"] = json!(idx);
            Ok(out)
        }
        "remove_key" => {
            let channel = ostr(args, "channel")?.ok_or_else(|| bad("missing 'channel'"))?.to_string();
            let time = ofnum(args, "time")?.ok_or_else(|| bad("missing 'time'"))?;
            let (id, a) = get_action(s, args)?;
            let removed = a.curve_mut(&channel).and_then(|c| c.remove_key(time)).is_some();
            let mut out = action_summary(id, a);
            out["removed"] = json!(removed);
            Ok(out)
        }
        "dope" => {
            let dope_op = ostr(args, "dope_op")?.ok_or_else(|| bad("missing 'dope_op' (move|scale|delete|duplicate|summary)"))?.to_string();
            let (channel, t0, t1) = range_of(args)?;
            let (id, a) = get_action(s, args)?;
            let mut sheet = DopeSheet::new(a.clone());
            let affected = match dope_op.as_str() {
                "summary" => {
                    return Ok(json!({
                        "action_id": id,
                        "channels": sheet.channels().iter().map(|c| json!({
                            "channel": c.channel, "key_count": c.key_count,
                            "first_time": c.first_time, "last_time": c.last_time, "key_times": c.key_times,
                        })).collect::<Vec<_>>(),
                        "keys_in_range": sheet.keys_in_range(channel.as_deref(), t0, t1)
                            .iter().map(|(ch, t)| json!({"channel": ch, "time": t})).collect::<Vec<_>>(),
                    }));
                }
                "move" => sheet.move_keys(channel.as_deref(), t0, t1, ofnum(args, "dt")?.unwrap_or(0.0)),
                "scale" => sheet.scale_keys(channel.as_deref(), t0, t1, ofnum(args, "pivot")?.unwrap_or(0.0), ofnum(args, "factor")?.unwrap_or(1.0)).map_err(|e| err("anim", e))?,
                "delete" => sheet.delete_keys(channel.as_deref(), t0, t1),
                "duplicate" => sheet.duplicate_keys(channel.as_deref(), t0, t1, ofnum(args, "dt")?.unwrap_or(0.0)),
                other => return Err(bad(format!("dope_op '{other}' (valid: move, scale, delete, duplicate, summary)"))),
            };
            *a = sheet.action;
            let mut out = action_summary(id, a);
            out["affected_keys"] = json!(affected);
            Ok(out)
        }
        "graph" => {
            let graph_op = ostr(args, "graph_op")?.ok_or_else(|| bad("missing 'graph_op'"))?.to_string();
            let channel = ostr(args, "channel")?.ok_or_else(|| bad("missing 'channel'"))?.to_string();
            let time = ofnum(args, "time")?.unwrap_or(0.0);
            let (id, a) = get_action(s, args)?;
            let mut ed = GraphEditor::new(a.clone());
            let mut affected = json!(null);
            match graph_op.as_str() {
                "set_value" => ed.set_key_value(&channel, time, ofnum(args, "value")?.ok_or_else(|| bad("missing 'value'"))?).map_err(|e| err("anim", e))?,
                "set_time" => ed.set_key_time(&channel, time, ofnum(args, "new_time")?.ok_or_else(|| bad("missing 'new_time'"))?).map_err(|e| err("anim", e))?,
                "set_interp" => ed.set_interp(&channel, time, interp_of(ostr(args, "interp")?.unwrap_or("linear"))?).map_err(|e| err("anim", e))?,
                "set_handle" => {
                    let side = match ostr(args, "side")?.unwrap_or("right") {
                        "left" => HandleSide::Left,
                        "right" => HandleSide::Right,
                        other => return Err(bad(format!("side '{other}' (valid: left, right)"))),
                    };
                    let h = args.get("handle").and_then(Value::as_array).ok_or_else(|| bad("missing 'handle' [dt,dv]"))?;
                    if h.len() != 2 {
                        return Err(bad("'handle' must be [dt, dv]"));
                    }
                    ed.set_handle(&channel, time, side, (fnum(h.first(), "handle")?, fnum(h.get(1), "handle")?)).map_err(|e| err("anim", e))?;
                }
                "flatten_handles" => {
                    let (_, t0, t1) = range_of(args)?;
                    affected = json!(ed.flatten_handles(&channel, t0, t1).map_err(|e| err("anim", e))?);
                }
                "auto_handles" => affected = json!(ed.auto_handles(&channel).map_err(|e| err("anim", e))?),
                "smooth_values" => {
                    let (_, t0, t1) = range_of(args)?;
                    affected = json!(ed.smooth_values(&channel, t0, t1, ofnum(args, "strength")?.unwrap_or(0.5), cap_usize(ouint(args, "iterations")?.unwrap_or(1), 1000, "iterations")?).map_err(|e| err("anim", e))?);
                }
                other => return Err(bad(format!("graph_op '{other}' (valid: set_value, set_time, set_interp, set_handle, flatten_handles, auto_handles, smooth_values)"))),
            }
            *a = ed.action;
            let mut out = action_summary(id, a);
            out["affected_keys"] = affected;
            Ok(out)
        }
        "pose_library" => {
            let pose_op = ostr(args, "pose_op")?.ok_or_else(|| bad("missing 'pose_op' (save|capture|restore|remove|blend|mirror|list)"))?;
            let pose_name = ostr(args, "pose_name")?.unwrap_or("pose").to_string();
            match pose_op {
                "save" => {
                    let pose = pose_of(args.get("pose"))?;
                    Ok(json!({ "saved": pose_name, "replaced": s.pose_library.save(pose_name, pose), "poses": s.pose_library.names() }))
                }
                "capture" => {
                    let time = ofnum(args, "time")?.unwrap_or(0.0);
                    let (_, a) = get_action(s, args)?;
                    let a = a.clone();
                    Ok(json!({ "saved": pose_name, "replaced": s.pose_library.capture(pose_name, &a, time), "poses": s.pose_library.names() }))
                }
                "restore" => match s.pose_library.restore(&pose_name) {
                    Some(p) => Ok(json!({ "pose_name": pose_name, "pose": p })),
                    None => Err(err("not_found", format!("pose '{pose_name}' not in library"))),
                },
                "remove" => Ok(json!({ "removed": s.pose_library.remove(&pose_name).is_some(), "poses": s.pose_library.names() })),
                "blend" => {
                    let other = ostr(args, "other_pose")?.ok_or_else(|| bad("missing 'other_pose'"))?;
                    match s.pose_library.blend(&pose_name, other, ofnum(args, "blend_t")?.unwrap_or(0.5)) {
                        Some(p) => Ok(json!({ "pose": p })),
                        None => Err(err("not_found", "pose blend source missing")),
                    }
                }
                "mirror" => match s.pose_library.mirrored(&pose_name) {
                    Some(p) => Ok(json!({ "pose": p })),
                    None => Err(err("not_found", format!("pose '{pose_name}' not in library"))),
                },
                "list" => Ok(json!({ "poses": s.pose_library.names() })),
                other => Err(bad(format!("pose_op '{other}' unknown"))),
            }
        }
        "summary" => {
            let (id, a) = get_action(s, args)?;
            Ok(action_summary(id, a))
        }
        "list" => Ok(json!({ "actions": s.actions.keys().copied().collect::<Vec<_>>() })),
        "remove" => {
            let id = req_id(args, "action_id")?;
            if s.actions.remove(&id).is_none() {
                return Err(err("not_found", format!("action_id {id} not found")));
            }
            Ok(json!({ "removed": id }))
        }
        other => Err(unknown_action("anim_op", other, "create, add_curve, insert_key, remove_key, dope, graph, pose_library, summary, list, remove")),
    }
}

fn pose_of(v: Option<&Value>) -> Result<BTreeMap<String, f64>, String> {
    let mut out = BTreeMap::new();
    if let Some(m) = v.and_then(Value::as_object) {
        for (k, val) in m {
            out.insert(k.clone(), fnum(Some(val), k)?);
        }
    }
    Ok(out)
}

fn anim_evaluate(s: &mut SessionX, args: &Value) -> Result<Value, String> {
    let time = ofnum(args, "time")?.unwrap_or(0.0);
    let rest = pose_of(args.get("rest_pose"))?;
    match action_of(args)? {
        "sample" => {
            let (id, a) = get_action(s, args)?;
            Ok(json!({ "action_id": id, "time": time, "pose": a.sample(time), "duration": a.duration() }))
        }
        "layers" => {
            let layers = args.get("layers").and_then(Value::as_array).ok_or_else(|| bad("missing 'layers' array"))?;
            let mut stack = LayerStack::new();
            for l in layers {
                let l = l.as_object().ok_or_else(|| bad("layer must be an object"))?;
                let aid = muint(l, "action_id")?.ok_or_else(|| bad("layer.action_id required"))?;
                let act = s.actions.get(&aid).cloned().ok_or_else(|| err("not_found", format!("action_id {aid} not found")))?;
                let mode = match mstr(l, "mode")?.unwrap_or("base") {
                    "base" => LayerMode::Base,
                    "additive" => LayerMode::Additive,
                    "override" => LayerMode::Override,
                    other => return Err(bad(format!("layer.mode '{other}' (valid: base, additive, override)"))),
                };
                let mut layer = AnimLayer::new(mstr(l, "name")?.unwrap_or("layer"), act, mode)
                    .with_weight(mfnum(l, "weight")?.unwrap_or(1.0));
                layer.muted = mbool(l, "muted")?.unwrap_or(false);
                layer.time_offset = mfnum(l, "time_offset")?.unwrap_or(0.0);
                layer.reference = pose_of(l.get("reference"))?;
                stack.push(layer);
            }
            Ok(json!({ "time": time, "order": stack.order(), "pose": stack.evaluate(time, &rest) }))
        }
        "nla" => {
            let strips = args.get("strips").and_then(Value::as_array).ok_or_else(|| bad("missing 'strips' array"))?;
            let mut track = NlaTrack::new();
            for st in strips {
                let st = st.as_object().ok_or_else(|| bad("strip must be an object"))?;
                let aid = muint(st, "action_id")?.ok_or_else(|| bad("strip.action_id required"))?;
                let act = s.actions.get(&aid).cloned().ok_or_else(|| err("not_found", format!("action_id {aid} not found")))?;
                let mut strip = NlaStrip::new(mstr(st, "name")?.unwrap_or("strip"), act, mfnum(st, "start")?.unwrap_or(0.0));
                if let Some(d) = mfnum(st, "duration")? { strip.duration = d; }
                if let Some(v) = mfnum(st, "clip_offset")? { strip.clip_start = v; }
                if let Some(v) = mfnum(st, "repeat")? { strip.repeat = v; }
                if let Some(v) = mfnum(st, "speed")? { strip.speed = v; }
                if let Some(v) = mfnum(st, "blend_in")? { strip.blend_in = v; }
                if let Some(v) = mfnum(st, "blend_out")? { strip.blend_out = v; }
                if let Some(v) = mfnum(st, "weight")? { strip.weight = v; }
                strip.muted = mbool(st, "muted")?.unwrap_or(false);
                track.add_strip(strip).map_err(|e| err("anim", e))?;
            }
            Ok(json!({ "time": time, "track_end": track.end(), "pose": track.evaluate(time, &rest) }))
        }
        "contact_sheet" => {
            let c = obj(args, "contact").cloned().unwrap_or_default();
            let spec = ContactSheetSpec {
                start: mfnum(&c, "start")?.unwrap_or(0.0),
                end: mfnum(&c, "end")?.unwrap_or(1.0),
                fps: mfnum(&c, "fps")?.unwrap_or(24.0),
                max_frames: cap_usize(muint(&c, "max_frames")?.unwrap_or(24), 512, "max_frames")?,
                include_keyframes: mbool(&c, "include_keyframes")?.unwrap_or(false),
            };
            let act = match ouint(args, "action_id")? {
                Some(id) => Some(s.actions.get(&id).cloned().ok_or_else(|| err("not_found", format!("action_id {id} not found")))?),
                None => None,
            };
            let sheet = contact_sheet(act.as_ref(), spec).map_err(|e| err("anim", e))?;
            Ok(json!({
                "fps": sheet.fps, "start": sheet.start, "end": sheet.end,
                "columns": sheet.columns, "rows": sheet.rows,
                "frames": sheet.frames.iter().map(|f| json!({
                    "index": f.index, "frame": f.frame, "time": f.time,
                    "label": f.label, "from_keyframe": f.from_keyframe,
                })).collect::<Vec<_>>(),
            }))
        }
        "onion" => {
            let offsets: Vec<f64> = args.get("offsets").and_then(Value::as_array)
                .map(|a| a.iter().map(|v| fnum(Some(v), "offsets")).collect::<Result<_, _>>())
                .transpose()?
                .unwrap_or_else(|| vec![-0.2, -0.1, 0.0, 0.1, 0.2]);
            if offsets.len() > 64 {
                return Err(bad("offsets exceed cap 64"));
            }
            let (id, a) = get_action(s, args)?;
            Ok(json!({
                "action_id": id, "time": time,
                "frames": onion_skin(a, time, &offsets).iter().map(|f| json!({
                    "time": f.time, "offset": f.offset, "alpha": f.alpha, "pose": f.pose,
                })).collect::<Vec<_>>(),
            }))
        }
        "trail" => {
            let channels = args.get("channels").and_then(Value::as_array)
                .ok_or_else(|| bad("missing 'channels' [x,y,z] channel names"))?;
            if channels.len() != 3 {
                return Err(bad("'channels' must be 3 channel names"));
            }
            let names: Vec<String> = channels.iter().map(|v| v.as_str().map(str::to_string).ok_or_else(|| bad("channel names must be strings"))).collect::<Result<_, _>>()?;
            let (id, a) = get_action(s, args)?;
            let samples = motion_trail(
                a,
                [&names[0], &names[1], &names[2]],
                ofnum(args, "t0")?.unwrap_or(0.0),
                ofnum(args, "t1")?.unwrap_or_else(|| a.duration()),
                cap_usize(ouint(args, "steps")?.unwrap_or(24), 4096, "steps")?,
            )
            .map_err(|e| err("anim", e))?;
            Ok(json!({
                "action_id": id,
                "samples": samples.iter().map(|t| json!({
                    "time": t.time, "position": t.position, "velocity": t.velocity, "speed": t.speed,
                })).collect::<Vec<_>>(),
            }))
        }
        "defects" => {
            let checks = obj(args, "defect_checks").cloned().unwrap_or_default();
            let path: Vec<PathSample> = args.get("path").and_then(Value::as_array)
                .map(|a| a.iter().map(|p| {
                    let p = p.as_object().ok_or_else(|| bad("path sample must be {time, position}"))?;
                    Ok(PathSample { time: mfnum(p, "time")?.unwrap_or(0.0), position: mvec3(p, "position")?.unwrap_or([0.0; 3]) })
                }).collect::<Result<_, String>>())
                .transpose()?
                .unwrap_or_default();
            if path.len() > 100_000 {
                return Err(bad("path exceeds cap 100000"));
            }
            let subject = mstr(&checks, "subject")?.unwrap_or("path");
            let mut defects = Vec::new();
            if let Some(max_speed) = mfnum(&checks, "max_speed")? {
                defects.extend(detect_position_jumps(&path, subject, max_speed));
            }
            if mfnum(&checks, "velocity_ratio")?.is_some() || mfnum(&checks, "min_speed")?.is_some() {
                defects.extend(detect_velocity_spikes(&path, subject, mfnum(&checks, "velocity_ratio")?.unwrap_or(3.0), mfnum(&checks, "min_speed")?.unwrap_or(1.0)));
            }
            if mfnum(&checks, "ground_z")?.is_some() {
                defects.extend(detect_foot_slide(&path, subject, mfnum(&checks, "ground_z")?.unwrap_or(0.0), mfnum(&checks, "height_eps")?.unwrap_or(0.02), mfnum(&checks, "min_slide")?.unwrap_or(0.05)));
            }
            if let Some(spheres) = checks.get("spheres").and_then(Value::as_array) {
                let spheres: Vec<Sphere> = spheres.iter().map(|sp| {
                    let sp = sp.as_object().ok_or_else(|| bad("sphere must be {name, center, radius}"))?;
                    Ok(Sphere {
                        name: mstr(sp, "name")?.unwrap_or("sphere").to_string(),
                        center: mvec3(sp, "center")?.unwrap_or([0.0; 3]),
                        radius: mfnum(sp, "radius")?.unwrap_or(0.1),
                    })
                }).collect::<Result<_, String>>()?;
                defects.extend(detect_sphere_penetration(&spheres, time, mfnum(&checks, "min_depth")?.unwrap_or(0.0)));
            }
            if let (Some(channel), Some(min_jump)) = (ostr(args, "channel")?, mfnum(&checks, "curve_min_jump")?) {
                let (_, a) = get_action(s, args)?;
                if let Some(curve) = a.curve(channel) {
                    defects.extend(detect_curve_jumps(curve, min_jump));
                }
            }
            Ok(json!({
                "defects": defects.iter().map(|d| json!({
                    "kind": format!("{:?}", d.kind), "subject": d.subject, "time": d.time,
                    "magnitude": d.magnitude, "evidence": format!("{:?}", d.evidence),
                    "detail": d.detail,
                })).collect::<Vec<_>>(),
                "note": "evidence Proven = arithmetic fact vs given threshold; Heuristic needs human review",
            }))
        }
        other => Err(unknown_action("anim_evaluate", other, "sample, layers, nla, contact_sheet, onion, trail, defects")),
    }
}

// ------------------------------------------------------------------ character_x

fn expression_of(s: &str) -> Result<Expression, String> {
    match s.to_ascii_lowercase().as_str() {
        "happy" => Ok(Expression::Happy),
        "sad" => Ok(Expression::Sad),
        "surprised" => Ok(Expression::Surprised),
        "angry" => Ok(Expression::Angry),
        other => Err(bad(format!("expression '{other}' (valid: happy, sad, surprised, angry)"))),
    }
}

fn viseme_of(s: &str) -> Result<Viseme, String> {
    Ok(match s.to_ascii_uppercase().as_str() {
        "REST" => Viseme::Rest,
        "A" => Viseme::A,
        "E" => Viseme::E,
        "I" => Viseme::I,
        "O" => Viseme::O,
        "U" => Viseme::U,
        "M" => Viseme::M,
        "F" => Viseme::F,
        other => return Err(bad(format!("viseme '{other}' (valid: Rest, A, E, I, O, U, M, F)"))),
    })
}

fn face_state_of(face: Option<&Map<String, Value>>) -> Result<FaceState, String> {
    let mut state = FaceState::default();
    if let Some(f) = face {
        if let Some(e) = mstr(f, "expression")? {
            state.expressions.insert(expression_of(e)?, mfnum(f, "expression_weight")?.unwrap_or(1.0));
        }
        if let Some(vs) = f.get("visemes").and_then(Value::as_object) {
            for (name, w) in vs {
                state.visemes.insert(viseme_of(name)?, fnum(Some(w), name)?);
            }
        }
    }
    Ok(state)
}

fn char_pose_of(pose: Option<&Map<String, Value>>) -> Result<CharPose, String> {
    let mut p = CharPose::new();
    if let Some(pose) = pose {
        if let Some(root) = mvec3(pose, "root_offset")? {
            p.root_translation = CVec3::new(root[0], root[1], root[2]);
        }
        if let Some(bones) = pose.get("bones").and_then(Value::as_object) {
            for (name, spec) in bones {
                let spec = spec.as_object().ok_or_else(|| bad(format!("pose.bones.{name} must be {{axis, degrees}}")))?;
                let axis = mvec3(spec, "axis")?.unwrap_or([0.0, 0.0, 1.0]);
                let degrees = mfnum(spec, "degrees")?.unwrap_or(0.0);
                p.set(name, Quat::deg(CVec3::new(axis[0], axis[1], axis[2]), degrees));
            }
        }
    }
    Ok(p)
}

fn get_or_build_character<'a>(s: &'a mut SessionX, args: &Value) -> Result<(u64, &'a Character), String> {
    match ouint(args, "character_id")? {
        Some(id) => s
            .characters
            .get(&id)
            .map(|c| (id, c))
            .ok_or_else(|| err("not_found", format!("character_id {id} not found (build first)"))),
        None => {
            let id = s.alloc();
            s.characters.insert(id, Character::new());
            Ok((id, s.characters.get(&id).unwrap()))
        }
    }
}

fn character_summary(id: u64, c: &Character) -> Value {
    let (lo, hi) = c.mesh.bounds();
    json!({
        "character_id": id,
        "vertices": c.mesh.vertices.len(),
        "triangles": c.mesh.indices.len(),
        "bones": c.skeleton.bones.iter().map(|b| b.name.clone()).collect::<Vec<_>>(),
        "blendshapes": c.blendshapes.iter().map(|b| b.name.clone()).collect::<Vec<_>>(),
        "bounds": { "min": [lo.x, lo.y, lo.z], "max": [hi.x, hi.y, hi.z] },
        "leg_length": c.skeleton.leg_length(),
    })
}

fn render_character(c: &Character, pose: &CharPose, face: &FaceState, size: usize, head_crop: bool) -> (Vec<u8>, Value) {
    let (positions, _normals) = c.deform(pose, face);
    let pos: Vec<[f64; 3]> = positions.iter().map(|p| [p.x, p.y, p.z]).collect();
    let colors: Vec<[f64; 3]> = c.mesh.vertices.iter().map(|v| v.color).collect();
    let indices: Vec<[usize; 3]> = c.mesh.indices.iter().map(|t| [t[0] as usize, t[1] as usize, t[2] as usize]).collect();
    let crop = if head_crop {
        let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        for p in &pos {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        let height = hi[2] - lo[2];
        let width = hi[0] - lo[0];
        let cx = (lo[0] + hi[0]) / 2.0;
        Some(([cx - width * 0.22, hi[2] - height * 0.30], [cx + width * 0.22, hi[2] + height * 0.02]))
    } else {
        None
    };
    let png = raster_png(&pos, &colors, &indices, size, crop);
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for p in &pos {
        for i in 0..3 {
            lo[i] = lo[i].min(p[i]);
            hi[i] = hi[i].max(p[i]);
        }
    }
    (png, json!({ "deformed_bounds": { "min": lo, "max": hi }, "vertices": pos.len() }))
}

fn character_op(s: &mut SessionX, args: &Value) -> Result<(Value, Vec<InlineImage>), String> {
    match action_of(args)? {
        "build" => {
            let id = s.alloc();
            let c = Character::new();
            let out = character_summary(id, &c);
            s.characters.insert(id, c);
            Ok((out, vec![]))
        }
        "inspect" => {
            let (id, c) = get_or_build_character(s, args)?;
            let pose = char_pose_of(obj(args, "pose"))?;
            let mut out = character_summary(id, c);
            out["bone_joints"] = json!(c.skeleton.bones.iter().map(|b| {
                let j = c.skeleton.world_joint(&pose, &b.name);
                json!({ "name": b.name, "parent": b.parent, "joint": j.map(|v| [v.x, v.y, v.z]) })
            }).collect::<Vec<_>>());
            Ok((out, vec![]))
        }
        "deform" => {
            let pose = char_pose_of(obj(args, "pose"))?;
            let face = face_state_of(obj(args, "face"))?;
            let (id, c) = get_or_build_character(s, args)?;
            let size = cap_usize(ouint(args, "size")?.unwrap_or(512), 1024, "size")?;
            let mut meta = json!({ "character_id": id });
            let mut images = vec![];
            if obool(args, "render")?.unwrap_or(true) {
                let (png, info) = render_character(c, &pose, &face, size, false);
                meta["png_bytes"] = json!(png.len());
                meta["view"] = json!("front (CPU painter rasterizer over deformed triangles)");
                if let (Some(m), Some(i)) = (meta.as_object_mut(), info.as_object()) {
                    for (k, v) in i {
                        m.insert(k.clone(), v.clone());
                    }
                }
                images = png_image(png);
            } else {
                let (positions, _) = c.deform(&pose, &face);
                meta["vertices"] = json!(positions.len());
            }
            if let Some(path) = ostr(args, "out_path")? {
                check_path(path)?;
                let (positions, normals) = c.deform(&pose, &face);
                let mut text = String::from("# sculta character deform (positions + normals + faces)\n");
                for p in &positions {
                    text.push_str(&format!("v {} {} {}\n", p.x, p.y, p.z));
                }
                for n in &normals {
                    text.push_str(&format!("vn {} {} {}\n", n.x, n.y, n.z));
                }
                for t in &c.mesh.indices {
                    text.push_str(&format!("f {}//{} {}//{} {}//{}\n", t[0] + 1, t[0] + 1, t[1] + 1, t[1] + 1, t[2] + 1, t[2] + 1));
                }
                std::fs::write(path, &text).map_err(|e| err("io", e.to_string()))?;
                meta["out_path"] = json!(path);
                meta["out_bytes"] = json!(text.len());
            }
            Ok((meta, images))
        }
        "retarget" => {
            // Only the built-in skeleton exists; retarget is identity-name
            // mapping with optional axis correction (stated honestly).
            let rt = obj(args, "retarget").cloned().unwrap_or_default();
            let src_pose = char_pose_of(rt.get("source_pose").and_then(Value::as_object))?;
            let (id, c) = get_or_build_character(s, args)?;
            let mut map = RetargetMap::identity_names(&c.skeleton);
            if let Some(corr) = rt.get("axis_correction").and_then(Value::as_object) {
                let axis = mvec3(corr, "axis")?.unwrap_or([0.0, 0.0, 1.0]);
                map.axis_correction = Quat::deg(CVec3::new(axis[0], axis[1], axis[2]), mfnum(corr, "degrees")?.unwrap_or(0.0));
            }
            if let Some(pairs) = rt.get("bone_map").and_then(Value::as_object) {
                map.pairs = pairs.iter().map(|(a, b)| {
                    Ok((a.clone(), b.as_str().ok_or_else(|| bad("bone_map values must be strings"))?.to_string()))
                }).collect::<Result<_, String>>()?;
            }
            let out_pose = retarget(&c.skeleton, &src_pose, &c.skeleton, &map);
            let mut meta = json!({
                "character_id": id,
                "note": "source and destination are the built-in skeleton (no external rig import yet)",
                "root_translation": [out_pose.root_translation.x, out_pose.root_translation.y, out_pose.root_translation.z],
                "rotations": out_pose.rotations.iter().map(|(name, q)| (name.clone(), json!({"w": q.w, "x": q.x, "y": q.y, "z": q.z}))).collect::<Map<_, _>>(),
            });
            let mut images = vec![];
            if obool(args, "render")?.unwrap_or(false) {
                let face = face_state_of(obj(args, "face"))?;
                let (png, _) = render_character(c, &out_pose, &face, cap_usize(ouint(args, "size")?.unwrap_or(512), 1024, "size")?, false);
                meta["png_bytes"] = json!(png.len());
                images = png_image(png);
            }
            Ok((meta, images))
        }
        "list" => Ok((json!({ "characters": s.characters.keys().copied().collect::<Vec<_>>() }), vec![])),
        "remove" => {
            let id = req_id(args, "character_id")?;
            if s.characters.remove(&id).is_none() {
                return Err(err("not_found", format!("character_id {id} not found")));
            }
            Ok((json!({ "removed": id }), vec![]))
        }
        other => Err(unknown_action("character_op", other, "build, inspect, deform, retarget, list, remove")),
    }
}

fn character_face(s: &mut SessionX, args: &Value) -> Result<(Value, Vec<InlineImage>), String> {
    match action_of(args)? {
        "lipsync_sample" | "face_state" => {
            let phonemes = args.get("phonemes").and_then(Value::as_array).cloned().unwrap_or_default();
            if phonemes.len() > 10_000 {
                return Err(bad("phonemes exceed cap 10000"));
            }
            let items: Vec<(f64, f64, String)> = phonemes.iter().map(|p| {
                let p = p.as_object().ok_or_else(|| bad("phoneme must be {start, end, label}"))?;
                Ok((
                    mfnum(p, "start")?.ok_or_else(|| bad("phoneme.start required"))?,
                    mfnum(p, "end")?.ok_or_else(|| bad("phoneme.end required"))?,
                    mstr(p, "label")?.unwrap_or("").to_string(),
                ))
            }).collect::<Result<_, String>>()?;
            let refs: Vec<(f64, f64, &str)> = items.iter().map(|(a, b, l)| (*a, *b, l.as_str())).collect();
            let sync = LipSync::from_phonemes(&refs, ofnum(args, "blend_s")?.unwrap_or(0.06));
            let times: Vec<f64> = args.get("times").and_then(Value::as_array)
                .map(|a| a.iter().map(|v| fnum(Some(v), "times")).collect::<Result<_, _>>())
                .transpose()?
                .unwrap_or_else(|| vec![0.0]);
            if times.len() > 4096 {
                return Err(bad("times exceed cap 4096"));
            }
            let samples: Vec<Value> = times.iter().map(|&t| {
                let state = sync.face_state(t);
                json!({
                    "time": t,
                    "visemes": sync.sample(t).iter().map(|(v, w)| json!({"viseme": format!("{v:?}"), "weight": w})).collect::<Vec<_>>(),
                    "face_state": {
                        "expressions": state.expressions.iter().map(|(e, w)| (format!("{e:?}"), json!(w))).collect::<Map<_, _>>(),
                        "visemes": state.visemes.iter().map(|(v, w)| (format!("{v:?}"), json!(w))).collect::<Map<_, _>>(),
                    },
                })
            }).collect();
            let mut meta = json!({ "samples": samples });
            let mut images = vec![];
            if obool(args, "render")?.unwrap_or(false) {
                let t = times.first().copied().unwrap_or(0.0);
                let mut face = sync.face_state(t);
                if let Some(e) = ostr(args, "expression")? {
                    face.expressions.insert(expression_of(e)?, ofnum(args, "expression_weight")?.unwrap_or(1.0));
                }
                let (id, c) = get_or_build_character(s, args)?;
                let (png, _) = render_character(c, &CharPose::new(), &face, cap_usize(ouint(args, "size")?.unwrap_or(512), 1024, "size")?, true);
                meta["character_id"] = json!(id);
                meta["render_time"] = json!(t);
                meta["view"] = json!("head-region crop, front (CPU painter rasterizer)");
                meta["png_bytes"] = json!(png.len());
                images = png_image(png);
            }
            Ok((meta, images))
        }
        "render" => {
            let face = face_state_of(obj(args, "face"))?;
            let pose = char_pose_of(obj(args, "pose"))?;
            let (id, c) = get_or_build_character(s, args)?;
            let (png, info) = render_character(c, &pose, &face, cap_usize(ouint(args, "size")?.unwrap_or(512), 1024, "size")?, true);
            let mut meta = json!({
                "character_id": id, "view": "head-region crop, front (CPU painter rasterizer)",
                "png_bytes": png.len(),
            });
            if let (Some(m), Some(i)) = (meta.as_object_mut(), info.as_object()) {
                for (k, v) in i {
                    m.insert(k.clone(), v.clone());
                }
            }
            Ok((meta, png_image(png)))
        }
        other => Err(unknown_action("character_face", other, "lipsync_sample, face_state, render")),
    }
}

// ------------------------------------------------------------------ sim_x

fn svec(v: [f64; 3]) -> SVec3 {
    SVec3::new(v[0], v[1], v[2])
}

fn sim_state(id: u64, entry: &SimEntry) -> Value {
    match entry {
        SimEntry::World(w) => json!({
            "sim_id": id, "kind": "rigid_world", "bodies": w.bodies.len(),
            "kinetic_energy": w.total_kinetic_energy(),
            "momentum": { "x": w.total_momentum().x, "y": w.total_momentum().y, "z": w.total_momentum().z },
            "positions": w.bodies.iter().take(MAX_POSITIONS).map(|b| json!({
                "pos": [b.pos.x, b.pos.y, b.pos.z], "vel": [b.vel.x, b.vel.y, b.vel.z],
                "mass": b.mass(), "static": b.is_static(),
            })).collect::<Vec<_>>(),
            "positions_truncated": w.bodies.len() > MAX_POSITIONS,
        }),
        SimEntry::Cloth(c) => json!({
            "sim_id": id, "kind": "cloth", "nx": c.nx, "ny": c.ny,
            "particles": c.pos.len(), "max_strain": c.max_strain(),
            "positions": c.pos.iter().take(MAX_POSITIONS).map(|p| [p.x, p.y, p.z]).collect::<Vec<_>>(),
            "positions_truncated": c.pos.len() > MAX_POSITIONS,
        }),
        SimEntry::Emitter(e) => json!({
            "sim_id": id, "kind": "emitter", "particles": e.particles.len(),
            "positions": e.particles.iter().take(MAX_POSITIONS).map(|p| json!({
                "pos": [p.pos.x, p.pos.y, p.pos.z], "age": p.age, "life": p.life, "alpha": p.alpha(),
            })).collect::<Vec<_>>(),
            "positions_truncated": e.particles.len() > MAX_POSITIONS,
        }),
    }
}

fn step_params(args: &Value) -> Result<(f64, usize), String> {
    let dt = ofnum(args, "dt")?.unwrap_or(1.0 / 60.0);
    if dt <= 0.0 || dt > 1.0 {
        return Err(bad(format!("dt must be in (0, 1], got {dt}")));
    }
    let steps = cap_usize(ouint(args, "steps")?.unwrap_or(1), MAX_STEPS, "steps")?;
    Ok((dt, steps))
}

fn sim_op(s: &mut SessionX, args: &Value) -> Result<Value, String> {
    match action_of(args)? {
        "world_create" => {
            let mut w = RigidWorld::default();
            if let Some(g) = ovec3(args, "gravity")? {
                w.gravity = svec(g);
            }
            if let Some(gz) = ofnum(args, "ground_z")? {
                w.ground_z = gz;
            }
            let id = s.alloc();
            s.sims.insert(id, SimEntry::World(w));
            Ok(sim_state(id, s.sims.get(&id).unwrap()))
        }
        "world_add" => {
            let b = req_obj(args, "body")?.clone();
            let shape_obj = b.get("shape").and_then(Value::as_object).cloned().unwrap_or_default();
            let shape = if let Some(r) = mfnum(&shape_obj, "radius")? {
                Shape::Sphere { radius: r }
            } else if let Some(half) = mvec3(&shape_obj, "half")? {
                Shape::Box { half: svec(half) }
            } else {
                Shape::Sphere { radius: 0.5 }
            };
            let mut body = Body::new(
                svec(mvec3(&b, "pos")?.unwrap_or([0.0, 0.0, 1.0])),
                shape,
                mfnum(&b, "mass")?.unwrap_or(1.0),
            );
            if let Some(v) = mvec3(&b, "velocity")? {
                body.vel = svec(v);
            }
            if let Some(v) = mfnum(&b, "restitution")? {
                body.restitution = v;
            }
            if let Some(v) = mfnum(&b, "friction")? {
                body.friction = v;
            }
            let id = req_id(args, "sim_id")?;
            match s.sims.get_mut(&id) {
                Some(SimEntry::World(w)) => {
                    if w.bodies.len() >= 10_000 {
                        return Err(bad("rigid world body cap 10000"));
                    }
                    let idx = w.add(body);
                    let mut out = sim_state(id, s.sims.get(&id).unwrap());
                    out["body_index"] = json!(idx);
                    Ok(out)
                }
                Some(_) => Err(bad(format!("sim_id {id} is not a rigid world"))),
                None => Err(err("not_found", format!("sim_id {id} not found"))),
            }
        }
        "cloth_create" => {
            let c = req_obj(args, "cloth")?.clone();
            let nx = cap_usize(muint(&c, "nx")?.unwrap_or(10), 512, "nx")?;
            let ny = cap_usize(muint(&c, "ny")?.unwrap_or(10), 512, "ny")?;
            if nx * ny > 100_000 {
                return Err(bad("cloth particle cap 100000"));
            }
            let mut cloth = Cloth::new(
                nx,
                ny,
                mfnum(&c, "width")?.unwrap_or(1.0),
                mfnum(&c, "height")?.unwrap_or(1.0),
                svec(mvec3(&c, "origin")?.unwrap_or([0.0, 0.0, 1.0])),
            );
            if mbool(&c, "pin_top_row")?.unwrap_or(true) {
                cloth.pin_top_row();
            }
            if let Some(wind) = mvec3(&c, "wind")? {
                cloth.wind = svec(wind);
            }
            let id = s.alloc();
            s.sims.insert(id, SimEntry::Cloth(cloth));
            Ok(sim_state(id, s.sims.get(&id).unwrap()))
        }
        "emitter_create" => {
            let e = req_obj(args, "emitter")?.clone();
            let mut emitter = Emitter::new(
                svec(mvec3(&e, "origin")?.unwrap_or([0.0, 0.0, 0.0])),
                muint(&e, "seed")?.unwrap_or(1),
            );
            if let Some(d) = mvec3(&e, "direction")? {
                emitter.direction = svec(d);
            }
            if let Some(v) = mfnum(&e, "rate")? {
                emitter.rate = v;
            }
            if let Some(v) = mfnum(&e, "spread")? {
                emitter.spread = v;
            }
            let id = s.alloc();
            s.sims.insert(id, SimEntry::Emitter(emitter));
            Ok(sim_state(id, s.sims.get(&id).unwrap()))
        }
        "world_step" | "cloth_step" | "emitter_step" | "emitter_burst" => {
            let (dt, steps) = step_params(args)?;
            let id = req_id(args, "sim_id")?;
            match s.sims.get_mut(&id) {
                Some(SimEntry::World(w)) => {
                    for _ in 0..steps {
                        w.step(dt);
                    }
                }
                Some(SimEntry::Cloth(c)) => {
                    for _ in 0..steps {
                        c.step(dt);
                    }
                }
                Some(SimEntry::Emitter(e)) => {
                    if action_of(args)? == "emitter_burst" {
                        e.burst(cap_usize(ouint(args, "count")?.unwrap_or(100), 100_000, "count")?);
                    }
                    for _ in 0..steps {
                        e.step(dt);
                    }
                }
                None => return Err(err("not_found", format!("sim_id {id} not found"))),
            }
            let mut out = sim_state(id, s.sims.get(&id).unwrap());
            out["stepped"] = json!({ "dt": dt, "steps": steps });
            Ok(out)
        }
        "state" => {
            let id = req_id(args, "sim_id")?;
            s.sims.get(&id).map(|e| sim_state(id, e)).ok_or_else(|| err("not_found", format!("sim_id {id} not found")))
        }
        "list" => Ok(json!({ "sims": s.sims.keys().copied().collect::<Vec<_>>() })),
        "remove" => {
            let id = req_id(args, "sim_id")?;
            if s.sims.remove(&id).is_none() {
                return Err(err("not_found", format!("sim_id {id} not found")));
            }
            Ok(json!({ "removed": id }))
        }
        other => Err(unknown_action("sim_op", other, "world_create, world_add, world_step, cloth_create, cloth_step, emitter_create, emitter_burst, emitter_step, state, list, remove")),
    }
}

fn terrain_of(s: &mut SessionX, args: &Value) -> Result<(), String> {
    let t = obj(args, "terrain").cloned().unwrap_or_default();
    let w = cap_usize(muint(&t, "width")?.unwrap_or(65), 1024, "width")?;
    let h = cap_usize(muint(&t, "height")?.unwrap_or(65), 1024, "height")?;
    if w * h > 1_048_576 {
        return Err(bad("terrain cell cap 1048576"));
    }
    s.heightfield = Some(Heightfield::generate(
        w,
        h,
        mfnum(&t, "cell")?.unwrap_or(1.0),
        muint(&t, "seed")?.unwrap_or(1),
        mfnum(&t, "amplitude")?.unwrap_or(2.0),
        mfnum(&t, "frequency")?.unwrap_or(0.05),
        cap_usize(muint(&t, "octaves")?.unwrap_or(4), 12, "octaves")? as u32,
    ));
    Ok(())
}

fn sim_environment(s: &mut SessionX, args: &Value) -> Result<(Value, Vec<InlineImage>), String> {
    match action_of(args)? {
        "terrain" => {
            terrain_of(s, args)?;
            let f = s.heightfield.as_ref().unwrap();
            let (ex, ey) = f.extent();
            let min = f.heights.iter().copied().fold(f64::INFINITY, f64::min);
            let max = f.heights.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let mut out = json!({
                "width": f.w, "height": f.h, "cell": f.cell,
                "extent": [ex, ey], "height_min": min, "height_max": max,
            });
            let point = args.get("point").and_then(Value::as_array).and_then(|a| {
                if a.len() >= 2 {
                    Some([a[0].as_f64()?, a[1].as_f64()?])
                } else {
                    None
                }
            });
            if let Some(p) = point {
                let n = f.normal_at(p[0], p[1]);
                out["sample"] = json!({
                    "x": p[0], "y": p[1], "height": f.height_at(p[0], p[1]),
                    "normal": [n.x, n.y, n.z], "slope_deg": f.slope_deg_at(p[0], p[1]),
                });
            }
            Ok((out, vec![]))
        }
        "scatter" => {
            if s.heightfield.is_none() || obj(args, "terrain").is_some() {
                terrain_of(s, args)?;
            }
            let sc = obj(args, "scatter").cloned().unwrap_or_default();
            let mut params = ScatterParams::default();
            if let Some(v) = muint(&sc, "count")? {
                params.count = cap_usize(v, 100_000, "count")?;
            }
            if let Some(v) = muint(&sc, "seed")? {
                params.seed = v;
            }
            if let Some(v) = mfnum(&sc, "max_slope_deg")? {
                params.max_slope_deg = v;
            }
            if let Some(v) = mfnum(&sc, "min_spacing")? {
                params.min_spacing = v;
            }
            if let Some(v) = mfnum(&sc, "density_threshold")? {
                params.density_threshold = v;
            }
            let instances = scatter(s.heightfield.as_ref().unwrap(), &params);
            Ok((json!({
                "requested": params.count, "placed": instances.len(),
                "instances": instances.iter().take(MAX_POSITIONS).map(|i| json!({
                    "pos": [i.pos.x, i.pos.y, i.pos.z], "scale": i.scale,
                    "yaw_deg": i.yaw_deg, "kind": i.kind, "radius": i.radius,
                })).collect::<Vec<_>>(),
                "instances_truncated": instances.len() > MAX_POSITIONS,
            }), vec![]))
        }
        "camera" => {
            let c = req_obj(args, "camera")?.clone();
            let focal = mfnum(&c, "focal_mm")?.unwrap_or(35.0);
            let f_number = mfnum(&c, "f_number")?.unwrap_or(2.8);
            let focus = mfnum(&c, "focus_m")?.unwrap_or(3.0);
            let cam = match mstr(&c, "sensor")?.unwrap_or("full_frame") {
                "full_frame" => CameraModel::full_frame(focal, f_number, focus),
                "aps_c" => CameraModel::aps_c(focal, f_number, focus),
                "micro_four_thirds" => CameraModel::micro_four_thirds(focal, f_number, focus),
                other => return Err(bad(format!("camera.sensor '{other}' (valid: full_frame, aps_c, micro_four_thirds)"))),
            };
            let mut out = json!({
                "sensor_mm": [cam.sensor_w_mm, cam.sensor_h_mm], "focal_mm": cam.focal_mm,
                "hfov_deg": cam.hfov_deg(), "vfov_deg": cam.vfov_deg(), "diag_fov_deg": cam.diag_fov_deg(),
                "hyperfocal_m": cam.hyperfocal_m(), "dof_near_m": cam.dof_near_m(), "dof_far_m": cam.dof_far_m(),
            });
            if let Some(d) = mfnum(&c, "coc_at_m")? {
                out["coc_mm_at"] = json!({ "dist_m": d, "coc_mm": cam.coc_at_m(d) });
            }
            if let Some(hfov) = mfnum(&c, "focal_for_hfov_deg")? {
                out["focal_for_hfov_mm"] = json!(cam.focal_for_hfov(hfov));
            }
            Ok((out, vec![]))
        }
        "lighting" => {
            let l = req_obj(args, "lighting")?.clone();
            let mut out = json!({});
            if let Some(k) = mfnum(&l, "kelvin")? {
                out["kelvin_rgb"] = json!(kelvin_to_rgb(k));
            }
            if let Some(sun) = l.get("sun").and_then(Value::as_object) {
                let d = sun_direction(mfnum(sun, "azimuth_deg")?.unwrap_or(0.0), mfnum(sun, "elevation_deg")?.unwrap_or(45.0));
                out["sun_direction"] = json!([d.x, d.y, d.z]);
            }
            if let Some(p) = l.get("point").and_then(Value::as_object) {
                out["point_intensity"] = json!(point_light_intensity(
                    mfnum(p, "intensity_at_1m")?.unwrap_or(1.0),
                    mfnum(p, "dist_m")?.unwrap_or(1.0),
                ));
            }
            if let Some(e) = l.get("exposure").and_then(Value::as_object) {
                let f = mfnum(e, "f_number")?.unwrap_or(2.8);
                let shutter = mfnum(e, "shutter_s")?.unwrap_or(1.0 / 125.0);
                let iso = mfnum(e, "iso")?.unwrap_or(100.0);
                let ev = sculta_core::sim_x::ev100(f, shutter);
                out["exposure"] = json!({
                    "ev100": ev,
                    "shutter_for_ev_s": shutter_for_ev(ev, f, iso),
                });
            }
            Ok((out, vec![]))
        }
        "comp" => {
            let comp = req_obj(args, "comp")?.clone();
            let input = mstr(&comp, "input_path")?.ok_or_else(|| bad("comp.input_path required"))?;
            check_path(input)?;
            let bytes = std::fs::read(input).map_err(|e| err("io", e.to_string()))?;
            let decoded = decode_png(&bytes).map_err(|e| err("png_decode", e))?;
            if (decoded.width as u64) * (decoded.height as u64) > 16_777_216 {
                return Err(bad("comp image pixel cap 16777216"));
            }
            let mut img = SimImage::new(decoded.width as usize, decoded.height as usize, [0.0; 4]);
            for (i, px) in decoded.rgba.chunks_exact(4).enumerate() {
                img.px[i] = [px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0, px[3] as f32 / 255.0];
            }
            let nodes_json = comp.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut nodes: Vec<CompNode> = Vec::new();
            for n in &nodes_json {
                let n = n.as_object().ok_or_else(|| bad("comp node must be an object"))?;
                let f32v = |k: &str, d: f64| -> Result<f32, String> { Ok(mfnum(n, k)?.unwrap_or(d) as f32) };
                nodes.push(match mstr(n, "kind")?.ok_or_else(|| bad("comp node kind required"))? {
                    "exposure" => CompNode::Exposure { ev: f32v("ev", 0.0)? },
                    "contrast" => CompNode::Contrast { amount: f32v("amount", 1.0)?, pivot: f32v("pivot", 0.5)? },
                    "saturation" => CompNode::Saturation { amount: f32v("amount", 1.0)? },
                    "gamma" => CompNode::Gamma { gamma: f32v("gamma", 1.0)? },
                    "blur_box" => CompNode::BlurBox { radius: cap_usize(muint(n, "radius")?.unwrap_or(1), 64, "radius")? },
                    "vignette" => CompNode::Vignette { strength: f32v("strength", 0.5)?, feather: f32v("feather", 0.5)? },
                    "glare" => CompNode::Glare { threshold: f32v("threshold", 0.8)?, strength: f32v("strength", 0.5)?, radius: cap_usize(muint(n, "radius")?.unwrap_or(4), 64, "radius")? },
                    other => return Err(bad(format!("comp node kind '{other}' (valid: exposure, contrast, saturation, gamma, blur_box, vignette, glare; alpha_over needs a second image and is not exposed)"))),
                });
            }
            run_comp_pipe(&mut img, &nodes);
            let mut out_img = RgbaImage::filled_pub(img.w as u32, img.h as u32, [0, 0, 0, 255]);
            for (i, px) in img.px.iter().enumerate() {
                for c in 0..4 {
                    out_img.rgba[i * 4 + c] = (px[c].clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
            let png = encode_png_rgb(&out_img);
            let mut meta = json!({
                "input_path": input, "width": img.w, "height": img.h,
                "nodes_applied": nodes.len(), "png_bytes": png.len(),
            });
            if let Some(output) = mstr(&comp, "output_path")? {
                check_path(output)?;
                std::fs::write(output, &png).map_err(|e| err("io", e.to_string()))?;
                meta["output_path"] = json!(output);
            }
            Ok((meta, png_image(png)))
        }
        other => Err(unknown_action("sim_environment", other, "terrain, scatter, camera, lighting, comp")),
    }
}

// ------------------------------------------------------------------ production_x

fn camera_spec_of(args: &Value) -> Result<CameraSpec, String> {
    let c = obj(args, "camera").cloned().unwrap_or_default();
    CameraSpec::new(
        mstr(&c, "name")?.unwrap_or("camera"),
        mvec3(&c, "position")?.unwrap_or([0.0, -5.0, 1.6]),
        mvec3(&c, "target")?.unwrap_or([0.0, 0.0, 1.0]),
        mfnum(&c, "fov_deg")?.unwrap_or(50.0),
    )
    .map_err(prod_err)
}

fn issues_json(issues: &[sculta_core::production_x::ProjectIssue]) -> Value {
    json!(issues.iter().map(|i| json!({ "severity": i.severity, "message": i.message })).collect::<Vec<_>>())
}

fn production_project(s: &mut SessionX, args: &Value) -> Result<Value, String> {
    match action_of(args)? {
        "create_production" => {
            let id = s.project.add_production(
                ostr(args, "name")?.ok_or_else(|| bad("missing 'name'"))?,
                cap_usize(ouint(args, "fps")?.unwrap_or(24), 240, "fps")? as u32,
                cap_usize(ouint(args, "width")?.unwrap_or(1920), 8192, "width")? as u32,
                cap_usize(ouint(args, "height")?.unwrap_or(1080), 8192, "height")? as u32,
            ).map_err(prod_err)?;
            Ok(json!({ "production_id": id, "revision": s.project.revision() }))
        }
        "add_sequence" => {
            let id = s.project.add_sequence(
                req_id(args, "production_id")?,
                ostr(args, "name")?.ok_or_else(|| bad("missing 'name'"))?,
            ).map_err(prod_err)?;
            Ok(json!({ "sequence_id": id, "revision": s.project.revision() }))
        }
        "add_shot" => {
            let camera = camera_spec_of(args)?;
            let seq = req_id(args, "sequence_id")?;
            let id = s.project.add_shot(
                seq,
                ostr(args, "name")?.ok_or_else(|| bad("missing 'name'"))?,
                ofnum(args, "duration_s")?.ok_or_else(|| bad("missing 'duration_s'"))?,
                camera,
            ).map_err(prod_err)?;
            if ostr(args, "scene_ref")?.is_some() || ostr(args, "status")?.is_some() || ostr(args, "notes")?.is_some() {
                let shot = s.project.shot_mut(id).map_err(prod_err)?;
                if let Some(v) = ostr(args, "scene_ref")? {
                    shot.scene_ref = Some(v.to_string());
                }
                if let Some(v) = ostr(args, "notes")? {
                    shot.notes = v.to_string();
                }
                if let Some(v) = ostr(args, "status")? {
                    shot.status = shot_status_of(v)?;
                }
            }
            Ok(json!({
                "shot_id": id,
                "sequence_duration_s": s.project.sequence_duration_s(seq).map_err(prod_err)?,
                "shot_start_offset_s": s.project.shot_start_offset_s(id).map_err(prod_err)?,
                "shot_frames": s.project.shot_frames(id).map_err(prod_err)?,
            }))
        }
        "remove_shot" => {
            let shot = s.project.remove_shot(req_id(args, "shot_id")?).map_err(prod_err)?;
            Ok(json!({ "removed_shot_id": shot.id, "name": shot.name }))
        }
        "reorder_shot" => {
            s.project.reorder_shot(
                req_id(args, "sequence_id")?,
                req_id(args, "shot_id")?,
                cap_usize(ouint(args, "new_index")?.ok_or_else(|| bad("missing 'new_index'"))?, 1_000_000, "new_index")?,
            ).map_err(prod_err)?;
            Ok(json!({ "reordered": true, "revision": s.project.revision() }))
        }
        "set_shot" => {
            let id = req_id(args, "shot_id")?;
            if let Some(d) = ofnum(args, "duration_s")? {
                if d <= 0.0 {
                    return Err(bad("duration_s must be > 0"));
                }
            }
            let camera = if obj(args, "camera").is_some() { Some(camera_spec_of(args)?) } else { None };
            let shot = s.project.shot_mut(id).map_err(prod_err)?;
            if let Some(v) = ostr(args, "name")? {
                shot.name = v.to_string();
            }
            if let Some(v) = ofnum(args, "duration_s")? {
                shot.duration_s = v;
            }
            if let Some(c) = camera {
                shot.camera = c;
            }
            if let Some(v) = ostr(args, "scene_ref")? {
                shot.scene_ref = Some(v.to_string());
            }
            if let Some(v) = ostr(args, "notes")? {
                shot.notes = v.to_string();
            }
            if let Some(v) = ostr(args, "status")? {
                shot.status = shot_status_of(v)?;
            }
            Ok(json!({
                "shot_id": id, "name": shot.name, "duration_s": shot.duration_s,
                "status": shot.status.as_str(), "scene_ref": shot.scene_ref,
                "shot_frames": s.project.shot_frames(id).map_err(prod_err)?,
            }))
        }
        "inspect" => {
            let pid = req_id(args, "production_id")?;
            let p = s.project.production(pid).map_err(prod_err)?.clone();
            Ok(json!({
                "production_id": p.id, "name": p.name, "fps": p.fps,
                "width": p.width, "height": p.height,
                "duration_s": s.project.production_duration_s(pid).map_err(prod_err)?,
                "sequences": p.sequence_ids.iter().map(|sid| {
                    let seq = s.project.sequence(*sid).ok();
                    json!({
                        "sequence_id": sid,
                        "name": seq.map(|q| q.name.clone()),
                        "duration_s": s.project.sequence_duration_s(*sid).ok(),
                        "shots": seq.map(|q| q.shot_ids.iter().map(|shid| {
                            let sh = s.project.shot(*shid).ok();
                            json!({
                                "shot_id": shid, "name": sh.map(|x| x.name.clone()),
                                "duration_s": sh.map(|x| x.duration_s),
                                "status": sh.map(|x| x.status.as_str()),
                                "scene_ref": sh.and_then(|x| x.scene_ref.clone()),
                                "start_offset_s": s.project.shot_start_offset_s(*shid).ok(),
                                "frames": s.project.shot_frames(*shid).ok(),
                            })
                        }).collect::<Vec<_>>()),
                    })
                }).collect::<Vec<_>>(),
            }))
        }
        "manifest" => Ok(json!({ "manifest": s.project.manifest(), "revision": s.project.revision() })),
        "validate" => Ok(json!({ "issues": issues_json(&s.project.validate()) })),
        other => Err(unknown_action("production_project", other, "create_production, add_sequence, add_shot, remove_shot, reorder_shot, set_shot, inspect, manifest, validate")),
    }
}

fn shot_status_of(s: &str) -> Result<ShotStatus, String> {
    match s {
        "planned" => Ok(ShotStatus::Planned),
        "blocked" => Ok(ShotStatus::Blocked),
        "rendered" => Ok(ShotStatus::Rendered),
        "approved" => Ok(ShotStatus::Approved),
        other => Err(bad(format!("status '{other}' (valid: planned, blocked, rendered, approved)"))),
    }
}

fn timeline_state(t: &Timeline) -> Value {
    json!({
        "fps": t.fps, "duration_s": t.duration_s(),
        "tracks": t.tracks().iter().map(|tr| json!({
            "track_id": tr.id, "kind": tr.kind.as_str(), "name": tr.name,
            "muted": tr.muted, "locked": tr.locked,
            "clips": t.clips_on(tr.id).iter().map(|c| json!({
                "clip_id": c.id, "label": c.label, "start_s": c.start_s,
                "duration_s": c.duration_s, "end_s": c.end_s(), "speed": c.speed,
                "source_path": c.source_path, "shot_id": c.shot_id,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "transitions": t.transitions().iter().map(|tr| json!({
            "transition_id": tr.id, "from_clip": tr.from_clip, "to_clip": tr.to_clip,
            "kind": tr.kind.as_str(), "duration_s": tr.duration_s,
        })).collect::<Vec<_>>(),
        "markers": t.markers.iter().map(|m| json!({ "time_s": m.time_s, "label": m.label })).collect::<Vec<_>>(),
    })
}

fn production_timeline(s: &mut SessionX, args: &Value) -> Result<Value, String> {
    match action_of(args)? {
        "reset" => {
            s.timeline = Timeline::new(cap_usize(ouint(args, "fps")?.unwrap_or(24), 240, "fps")? as u32).map_err(prod_err)?;
            Ok(timeline_state(&s.timeline))
        }
        "from_production" => {
            let pid = req_id(args, "production_id")?;
            let root = ostr(args, "frames_root")?.unwrap_or("frames").to_string();
            s.timeline = timeline_from_production(&s.project, pid, |shot| {
                format!("{root}/shot_{:04}/frame_%04d.png", shot.id)
            }).map_err(prod_err)?;
            Ok(timeline_state(&s.timeline))
        }
        "add_track" => {
            let kind = match ostr(args, "kind")?.unwrap_or("video") {
                "video" => TrackKind::Video,
                "audio" => TrackKind::Audio,
                "subtitle" => TrackKind::Subtitle,
                other => return Err(bad(format!("kind '{other}' (valid: video, audio, subtitle)"))),
            };
            let id = s.timeline.add_track(kind, ostr(args, "name")?.unwrap_or("track")).map_err(prod_err)?;
            Ok(json!({ "track_id": id }))
        }
        "add_clip" => {
            let c = req_obj(args, "clip")?.clone();
            let source_kind = match mstr(&c, "source_kind")?.unwrap_or("video_file") {
                "frame_sequence" => SourceKind::FrameSequence,
                "video_file" => SourceKind::VideoFile,
                "audio_file" => SourceKind::AudioFile,
                "subtitle_text" => SourceKind::SubtitleText,
                other => return Err(bad(format!("clip.source_kind '{other}' unknown"))),
            };
            let mut clip: Clip = Timeline::simple_clip(
                mstr(&c, "label")?.unwrap_or("clip"),
                source_kind,
                mstr(&c, "source_path")?.unwrap_or(""),
                mfnum(&c, "start_s")?.unwrap_or(0.0),
                mfnum(&c, "duration_s")?.ok_or_else(|| bad("clip.duration_s required"))?,
            );
            if let Some(v) = mfnum(&c, "source_in_s")? { clip.source_in_s = v; }
            clip.source_duration_s = mfnum(&c, "source_duration_s")?;
            if let Some(v) = mfnum(&c, "speed")? { clip.speed = v; }
            if let Some(v) = mfnum(&c, "gain_db")? { clip.gain_db = v; }
            clip.text = mstr(&c, "text")?.map(str::to_string);
            clip.asset_id = muint(&c, "asset_id")?;
            clip.shot_id = muint(&c, "shot_id")?;
            let id = s.timeline.add_clip(req_id(args, "track_id")?, clip).map_err(prod_err)?;
            Ok(json!({ "clip_id": id, "duration_s": s.timeline.duration_s() }))
        }
        "trim_head" => {
            s.timeline.trim_head(req_id(args, "clip_id")?, ofnum(args, "delta_s")?.ok_or_else(|| bad("missing 'delta_s'"))?).map_err(prod_err)?;
            Ok(timeline_state(&s.timeline))
        }
        "trim_tail" => {
            s.timeline.trim_tail(req_id(args, "clip_id")?, ofnum(args, "delta_s")?.ok_or_else(|| bad("missing 'delta_s'"))?).map_err(prod_err)?;
            Ok(timeline_state(&s.timeline))
        }
        "split" => {
            let id = s.timeline.split_clip(req_id(args, "clip_id")?, ofnum(args, "at_s")?.ok_or_else(|| bad("missing 'at_s'"))?).map_err(prod_err)?;
            Ok(json!({ "new_clip_id": id, "duration_s": s.timeline.duration_s() }))
        }
        "move" => {
            s.timeline.move_clip(req_id(args, "clip_id")?, ofnum(args, "new_start_s")?.ok_or_else(|| bad("missing 'new_start_s'"))?).map_err(prod_err)?;
            Ok(timeline_state(&s.timeline))
        }
        "remove" => {
            let clip = s.timeline.remove_clip(req_id(args, "clip_id")?, obool(args, "ripple")?.unwrap_or(false)).map_err(prod_err)?;
            Ok(json!({ "removed_clip_id": clip.id, "label": clip.label, "duration_s": s.timeline.duration_s() }))
        }
        "set_speed" => {
            s.timeline.set_speed(req_id(args, "clip_id")?, ofnum(args, "speed")?.ok_or_else(|| bad("missing 'speed'"))?).map_err(prod_err)?;
            Ok(timeline_state(&s.timeline))
        }
        "transition" => {
            let t = req_obj(args, "transition")?.clone();
            let kind = match mstr(&t, "kind")?.unwrap_or("cut") {
                "cut" => TransitionKind::Cut,
                "crossfade" => TransitionKind::Crossfade,
                "dip_to_black" => TransitionKind::DipToBlack,
                "wipe_left" => TransitionKind::WipeLeft,
                other => return Err(bad(format!("transition.kind '{other}' unknown"))),
            };
            let id = s.timeline.add_transition(
                muint(&t, "from_clip")?.ok_or_else(|| bad("transition.from_clip required"))?,
                muint(&t, "to_clip")?.ok_or_else(|| bad("transition.to_clip required"))?,
                kind,
                mfnum(&t, "duration_s")?.unwrap_or(0.0),
            ).map_err(prod_err)?;
            Ok(json!({ "transition_id": id }))
        }
        "marker" => {
            s.timeline.add_marker(ofnum(args, "time_s")?.ok_or_else(|| bad("missing 'time_s'"))?, ostr(args, "label")?.unwrap_or("")).map_err(prod_err)?;
            Ok(timeline_state(&s.timeline))
        }
        "snap" => {
            let references: Vec<f64> = args.get("references").and_then(Value::as_array)
                .map(|a| a.iter().map(|v| fnum(Some(v), "references")).collect::<Result<_, _>>())
                .transpose()?
                .unwrap_or_default();
            let snapped = s.timeline.snap_clip(
                req_id(args, "clip_id")?,
                &references,
                ofnum(args, "tolerance_s")?.unwrap_or(0.25),
            ).map_err(prod_err)?;
            Ok(json!({ "snapped_to": snapped }))
        }
        "shift_track" => {
            s.timeline.shift_track(req_id(args, "track_id")?, ofnum(args, "delta_s")?.ok_or_else(|| bad("missing 'delta_s'"))?).map_err(prod_err)?;
            Ok(timeline_state(&s.timeline))
        }
        "sync_report" => Ok(json!({
            "issues": s.timeline.sync_report(ofnum(args, "tolerance_s")?.unwrap_or(0.04)).iter().map(|i| json!({
                "kind": i.kind, "message": i.message, "at_s": i.at_s, "delta_s": i.delta_s,
            })).collect::<Vec<_>>(),
        })),
        "validate" => Ok(json!({ "issues": issues_json(&s.timeline.validate()) })),
        "state" => Ok(timeline_state(&s.timeline)),
        other => Err(unknown_action("production_timeline", other, "reset, from_production, add_track, add_clip, trim_head, trim_tail, split, move, remove, set_speed, transition, marker, snap, shift_track, sync_report, validate, state")),
    }
}

fn export_settings_of(args: &Value) -> Result<ExportSettings, String> {
    let mut st = ExportSettings::default();
    if let Some(v) = ostr(args, "output_path")? { st.output_path = v.to_string(); }
    if let Some(v) = ouint(args, "width")? { st.width = cap_usize(v, 8192, "width")? as u32; }
    if let Some(v) = ouint(args, "height")? { st.height = cap_usize(v, 8192, "height")? as u32; }
    if let Some(v) = ouint(args, "fps")? { st.fps = cap_usize(v, 240, "fps")? as u32; }
    if let Some(v) = ostr(args, "video_codec")? { st.video_codec = v.to_string(); }
    if let Some(v) = ouint(args, "crf")? { st.crf = cap_usize(v, 51, "crf")? as u32; }
    if let Some(v) = ostr(args, "preset")? { st.preset = v.to_string(); }
    if let Some(v) = ostr(args, "audio_codec")? { st.audio_codec = v.to_string(); }
    if let Some(v) = ouint(args, "audio_bitrate_kbps")? { st.audio_bitrate_kbps = cap_usize(v, 4096, "audio_bitrate_kbps")? as u32; }
    if let Some(v) = ostr(args, "subtitle_mode")? {
        st.subtitle_mode = match v {
            "none" => SubtitleMode::None,
            "burn_in" => SubtitleMode::BurnIn,
            "soft_mux" => SubtitleMode::SoftMux,
            other => return Err(bad(format!("subtitle_mode '{other}' (valid: none, burn_in, soft_mux)"))),
        };
    }
    if let Some(v) = ostr(args, "subtitle_path")? { st.subtitle_path = v.to_string(); }
    Ok(st)
}

fn plan_json(plan: &sculta_core::production_x::AssemblyPlan) -> Value {
    json!({
        "steps": plan.steps.iter().map(|st| json!({
            "order": st.order, "kind": format!("{:?}", st.kind),
            "description": st.description, "argv": st.argv,
        })).collect::<Vec<_>>(),
        "inputs": plan.inputs.iter().map(|i| json!({
            "index": i.index, "path": i.path, "role": i.role, "clip_id": i.clip_id,
        })).collect::<Vec<_>>(),
        "filter_complex": plan.filter_complex,
        "ffmpeg_argv": plan.ffmpeg_argv,
        "command_line": plan.command_line,
        "subtitle_srt": plan.subtitle_srt,
        "expected_duration_s": plan.expected_duration_s,
        "warnings": plan.warnings,
    })
}

fn production_export(s: &mut SessionX, args: &Value) -> Result<Value, String> {
    match action_of(args)? {
        "plan" => {
            let settings = export_settings_of(args)?;
            let plan = build_assembly_plan(&s.timeline, &settings).map_err(prod_err)?;
            Ok(plan_json(&plan))
        }
        "render_steps" => {
            let pid = req_id(args, "production_id")?;
            let root = ostr(args, "frames_root")?.unwrap_or("frames");
            let steps = render_steps_for_production(&s.project, pid, root).map_err(prod_err)?;
            Ok(json!({
                "steps": steps.iter().map(|st| json!({
                    "order": st.order, "kind": format!("{:?}", st.kind),
                    "description": st.description, "argv": st.argv,
                })).collect::<Vec<_>>(),
                "note": "data only; shots without scene_ref produce a warning step with empty argv",
            }))
        }
        "execute" => {
            // Real execution in this layer (production_x never spawns):
            // build plan, root-check outputs, write SRT, run ffmpeg argv
            // synchronously as a tracked job, verify with ffprobe if present.
            let settings = export_settings_of(args)?;
            check_path(&settings.output_path)?;
            check_path(&settings.subtitle_path)?;
            let plan = build_assembly_plan(&s.timeline, &settings).map_err(prod_err)?;
            let job_id = s.jobs.submit("ffmpeg_export", &settings.output_path, 1).map_err(prod_err)?;
            let _ = s.jobs.start(job_id);
            let run = (|| -> Result<Value, String> {
                if let Some(srt) = &plan.subtitle_srt {
                    std::fs::write(&settings.subtitle_path, srt).map_err(|e| err("io", e.to_string()))?;
                }
                if plan.ffmpeg_argv.is_empty() {
                    return Err(err("export", "plan has empty ffmpeg argv"));
                }
                let output = std::process::Command::new(&plan.ffmpeg_argv[0])
                    .args(&plan.ffmpeg_argv[1..])
                    .output()
                    .map_err(|e| err("ffmpeg_spawn", format!("could not run {}: {e}", plan.ffmpeg_argv[0])))?;
                if !output.status.success() {
                    let tail: String = String::from_utf8_lossy(&output.stderr).chars().rev().take(2000).collect::<String>().chars().rev().collect();
                    return Err(err("ffmpeg", format!("ffmpeg exited {}: {tail}", output.status)));
                }
                let bytes = std::fs::metadata(&settings.output_path).map(|m| m.len()).unwrap_or(0);
                let mut probed_duration: Option<f64> = None;
                if let Ok(probe) = std::process::Command::new("ffprobe")
                    .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", &settings.output_path])
                    .output()
                {
                    probed_duration = String::from_utf8_lossy(&probe.stdout).trim().parse().ok();
                }
                Ok(json!({
                    "output_path": settings.output_path, "bytes": bytes,
                    "expected_duration_s": plan.expected_duration_s,
                    "probed_duration_s": probed_duration,
                    "warnings": plan.warnings,
                }))
            })();
            match run {
                Ok(mut out) => {
                    let _ = s.jobs.report_progress(job_id, 1, Some(1), "done");
                    let _ = s.jobs.complete(job_id, "ffmpeg export finished");
                    out["job_id"] = json!(job_id);
                    out["job_state"] = json!("succeeded");
                    Ok(out)
                }
                Err(e) => {
                    let _ = s.jobs.fail(job_id, &e);
                    Err(e)
                }
            }
        }
        other => Err(unknown_action("production_export", other, "plan, render_steps, execute")),
    }
}

fn asset_kind_of(s: &str) -> Result<AssetKind, String> {
    Ok(match s {
        "model" => AssetKind::Model,
        "texture" => AssetKind::Texture,
        "material" => AssetKind::Material,
        "audio" => AssetKind::Audio,
        "image" => AssetKind::Image,
        "video" => AssetKind::Video,
        "animation" => AssetKind::Animation,
        "hdri" => AssetKind::Hdri,
        "font" => AssetKind::Font,
        "other" => AssetKind::Other,
        other => return Err(bad(format!("asset.kind '{other}' unknown"))),
    })
}

fn intended_use_of(s: &str) -> Result<IntendedUse, String> {
    match s {
        "commercial" => Ok(IntendedUse::Commercial),
        "non_commercial" => Ok(IntendedUse::NonCommercial),
        "redistribution" => Ok(IntendedUse::Redistribution),
        other => Err(bad(format!("intended_use '{other}' (valid: commercial, non_commercial, redistribution)"))),
    }
}

fn asset_json(a: &Asset) -> Value {
    json!({
        "asset_id": a.id, "name": a.name, "kind": a.kind.as_str(), "category": a.category,
        "tags": a.tags.iter().collect::<Vec<_>>(), "path": a.path, "size_bytes": a.size_bytes,
        "checksum": a.checksum,
        "license": {
            "name": a.license.name, "spdx": a.license.spdx,
            "commercial_use": a.license.commercial_use,
            "attribution_required": a.license.attribution_required,
            "share_alike": a.license.share_alike,
            "redistribution": a.license.redistribution,
            "verified": a.license.verified,
            "source_url": a.license.source_url, "author": a.license.author,
        },
    })
}

fn production_assets(s: &mut SessionX, args: &Value) -> Result<Value, String> {
    match action_of(args)? {
        "add" => {
            let a = req_obj(args, "asset")?.clone();
            let lic_obj = a.get("license").and_then(Value::as_object).cloned().unwrap_or_default();
            let mut license = match mstr(&lic_obj, "spdx")? {
                Some(spdx) => License::from_spdx(spdx).unwrap_or_else(License::unknown),
                None => License::unknown(),
            };
            if let Some(v) = mstr(&lic_obj, "name")? { license.name = v.to_string(); }
            if let Some(v) = mbool(&lic_obj, "commercial_use")? { license.commercial_use = v; }
            if let Some(v) = mbool(&lic_obj, "attribution_required")? { license.attribution_required = v; }
            if let Some(v) = mbool(&lic_obj, "share_alike")? { license.share_alike = v; }
            if let Some(v) = mbool(&lic_obj, "redistribution")? { license.redistribution = v; }
            if let Some(v) = mbool(&lic_obj, "verified")? { license.verified = v; }
            license.source_url = mstr(&lic_obj, "source_url")?.map(str::to_string);
            license.author = mstr(&lic_obj, "author")?.map(str::to_string);
            let metadata: BTreeMap<String, String> = a.get("metadata").and_then(Value::as_object)
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect())
                .unwrap_or_default();
            let asset = Asset {
                id: 0,
                name: mstr(&a, "name")?.ok_or_else(|| bad("asset.name required"))?.to_string(),
                kind: asset_kind_of(mstr(&a, "kind")?.unwrap_or("other"))?,
                category: mstr(&a, "category")?.unwrap_or("").to_string(),
                tags: a.get("tags").and_then(Value::as_array)
                    .map(|t| t.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                    .unwrap_or_default(),
                path: mstr(&a, "path")?.unwrap_or("").to_string(),
                size_bytes: muint(&a, "size_bytes")?.unwrap_or(0),
                metadata,
                license,
                checksum: mstr(&a, "checksum")?.map(str::to_string),
            };
            let id = s.assets.add(asset).map_err(prod_err)?;
            Ok(json!({ "asset_id": id, "library_size": s.assets.len() }))
        }
        "search" => {
            let q = obj(args, "query").cloned().unwrap_or_default();
            let query = AssetQuery {
                text: mstr(&q, "text")?.unwrap_or("").to_string(),
                kind: match mstr(&q, "kind")? { Some(k) => Some(asset_kind_of(k)?), None => None },
                category: mstr(&q, "category")?.map(str::to_string),
                tag: mstr(&q, "tag")?.map(str::to_string),
                offset: cap_usize(muint(&q, "offset")?.unwrap_or(0), 1_000_000, "offset")?,
                limit: cap_usize(muint(&q, "limit")?.unwrap_or(50), 10_000, "limit")?,
            };
            let (page, total) = s.assets.search(&query);
            Ok(json!({
                "total": total,
                "assets": page.iter().map(|a| asset_json(a)).collect::<Vec<_>>(),
            }))
        }
        "categories" => Ok(json!({
            "categories": s.assets.categories().iter().map(|(n, c)| json!({"name": n, "count": c})).collect::<Vec<_>>(),
        })),
        "tags" => Ok(json!({
            "tags": s.assets.tags().iter().map(|(n, c)| json!({"name": n, "count": c})).collect::<Vec<_>>(),
        })),
        "duplicates" => Ok(json!({ "duplicate_groups": s.assets.duplicates() })),
        "license_check" => {
            let verdict = s.assets.check_license(
                req_id(args, "asset_id")?,
                intended_use_of(ostr(args, "intended_use")?.unwrap_or("commercial"))?,
            ).map_err(prod_err)?;
            Ok(json!({
                "allowed": verdict.allowed, "warnings": verdict.warnings,
                "required_attribution": verdict.required_attribution,
            }))
        }
        "license_audit" => {
            let failures = s.assets.license_audit(intended_use_of(ostr(args, "intended_use")?.unwrap_or("commercial"))?);
            Ok(json!({
                "failures": failures.iter().map(|(id, v)| json!({
                    "asset_id": id, "allowed": v.allowed, "warnings": v.warnings,
                    "required_attribution": v.required_attribution,
                })).collect::<Vec<_>>(),
            }))
        }
        "remove" => {
            let a = s.assets.remove(req_id(args, "asset_id")?).map_err(prod_err)?;
            Ok(json!({ "removed_asset_id": a.id, "name": a.name }))
        }
        other => Err(unknown_action("production_assets", other, "add, search, categories, tags, duplicates, license_check, license_audit, remove")),
    }
}

fn param_value_of(v: &Value) -> ParamValue {
    match v {
        Value::String(s) => ParamValue::Text(s.clone()),
        Value::Number(n) => ParamValue::Number(n.as_f64().unwrap_or(0.0)),
        Value::Bool(b) => ParamValue::Bool(*b),
        Value::Array(items) => ParamValue::List(items.iter().map(|i| i.as_str().unwrap_or_default().to_string()).collect()),
        _ => ParamValue::Text(v.to_string()),
    }
}

fn job_json(j: &sculta_core::production_x::Job) -> Value {
    json!({
        "job_id": j.id, "kind": j.kind, "label": j.label, "state": j.state.as_str(),
        "done_units": j.done_units, "total_units": j.total_units,
        "progress": j.progress(), "message": j.message, "error": j.error,
        "cancel_requested": j.cancel_requested,
    })
}

fn production_agent(s: &mut SessionX, args: &Value) -> Result<Value, String> {
    match action_of(args)? {
        "capabilities" => {
            let module = ostr(args, "module")?;
            let caps = s.registry.list(module);
            Ok(json!({
                "count": caps.len(),
                "capabilities": caps.iter().map(|c| json!({
                    "name": c.name, "module": c.module, "description": c.description,
                    "cpu_only": c.cpu_only, "deterministic": c.deterministic,
                    "limits": c.limits.iter().map(|l| json!({"name": l.name, "max": l.max, "unit": l.unit})).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
                "registry_json": s.registry.to_json(),
            }))
        }
        "check_limits" => {
            let capability = ostr(args, "capability")?.ok_or_else(|| bad("missing 'capability'"))?;
            let values_obj = obj(args, "values").cloned().unwrap_or_default();
            let values: Vec<(String, f64)> = values_obj.iter().map(|(k, v)| Ok((k.clone(), fnum(Some(v), k)?))).collect::<Result<_, String>>()?;
            let refs: Vec<(&str, f64)> = values.iter().map(|(k, v)| (k.as_str(), *v)).collect();
            let violations = s.registry.check_limits(capability, &refs).map_err(prod_err)?;
            Ok(json!({ "capability": capability, "violations": violations, "within_limits": violations.is_empty() }))
        }
        "workflow_add" => {
            let w = req_obj(args, "workflow")?.clone();
            let params: Vec<ParamDef> = w.get("params").and_then(Value::as_array).cloned().unwrap_or_default().iter().map(|p| {
                let p = p.as_object().ok_or_else(|| bad("workflow param must be an object"))?;
                Ok(ParamDef {
                    name: mstr(p, "name")?.ok_or_else(|| bad("param.name required"))?.to_string(),
                    required: mbool(p, "required")?.unwrap_or(false),
                    default: p.get("default").map(param_value_of),
                    description: mstr(p, "description")?.unwrap_or("").to_string(),
                })
            }).collect::<Result<_, String>>()?;
            let steps: Vec<WorkflowStep> = w.get("steps").and_then(Value::as_array).cloned().unwrap_or_default().iter().map(|st| {
                let st = st.as_object().ok_or_else(|| bad("workflow step must be an object"))?;
                Ok(WorkflowStep {
                    capability: mstr(st, "capability")?.ok_or_else(|| bad("step.capability required"))?.to_string(),
                    params: st.get("params").and_then(Value::as_object)
                        .map(|m| m.iter().map(|(k, v)| (k.clone(), param_value_of(v))).collect())
                        .unwrap_or_default(),
                })
            }).collect::<Result<_, String>>()?;
            let id = s.workflows.add(Workflow {
                id: 0,
                name: mstr(&w, "name")?.ok_or_else(|| bad("workflow.name required"))?.to_string(),
                version: cap_usize(muint(&w, "version")?.unwrap_or(1), 1_000_000, "version")? as u32,
                params,
                steps,
            }).map_err(prod_err)?;
            Ok(json!({ "workflow_id": id }))
        }
        "workflow_validate" => {
            s.workflows.validate_against(req_id(args, "workflow_id")?, &s.registry).map_err(prod_err)?;
            Ok(json!({ "valid": true }))
        }
        "workflow_instantiate" => {
            let overrides: BTreeMap<String, ParamValue> = obj(args, "overrides")
                .map(|m| m.iter().map(|(k, v)| (k.clone(), param_value_of(v))).collect())
                .unwrap_or_default();
            let plan = s.workflows.instantiate(req_id(args, "workflow_id")?, &overrides).map_err(prod_err)?;
            Ok(json!({
                "workflow_id": plan.workflow_id, "workflow_name": plan.workflow_name,
                "workflow_version": plan.workflow_version, "fingerprint": plan.fingerprint,
                "resolved_params": plan.resolved_params.iter().map(|(k, v)| (k.clone(), json!(v.render()))).collect::<Map<_, _>>(),
                "steps": plan.steps.iter().map(|st| json!({
                    "order": st.order, "capability": st.capability,
                    "params": st.params.iter().map(|(k, v)| (k.clone(), json!(v.render()))).collect::<Map<_, _>>(),
                })).collect::<Vec<_>>(),
            }))
        }
        "job_submit" => {
            let j = obj(args, "job").cloned().unwrap_or_default();
            let id = s.jobs.submit(
                mstr(&j, "kind")?.unwrap_or("task"),
                mstr(&j, "label")?.unwrap_or(""),
                muint(&j, "total_units")?.unwrap_or(1),
            ).map_err(prod_err)?;
            Ok(job_json(s.jobs.get(id).map_err(prod_err)?))
        }
        "job_start_next" => Ok(json!({ "started_job_id": s.jobs.start_next() })),
        "job_start" => {
            let id = req_id(args, "job_id")?;
            s.jobs.start(id).map_err(prod_err)?;
            Ok(job_json(s.jobs.get(id).map_err(prod_err)?))
        }
        "job_progress" => {
            let id = req_id(args, "job_id")?;
            let progress = s.jobs.report_progress(
                id,
                ouint(args, "done_units")?.unwrap_or(0),
                ouint(args, "total_units")?,
                ostr(args, "message")?.unwrap_or(""),
            ).map_err(prod_err)?;
            let mut out = job_json(s.jobs.get(id).map_err(prod_err)?);
            out["reported_progress"] = json!(progress);
            out["should_cancel"] = json!(s.jobs.should_cancel(id));
            Ok(out)
        }
        "job_pause" => {
            let id = req_id(args, "job_id")?;
            s.jobs.pause(id).map_err(prod_err)?;
            Ok(job_json(s.jobs.get(id).map_err(prod_err)?))
        }
        "job_resume" => {
            let id = req_id(args, "job_id")?;
            s.jobs.resume(id).map_err(prod_err)?;
            Ok(job_json(s.jobs.get(id).map_err(prod_err)?))
        }
        "job_cancel" => {
            let id = req_id(args, "job_id")?;
            let state = s.jobs.request_cancel(id).map_err(prod_err)?;
            if s.jobs.should_cancel(id) {
                let _ = s.jobs.mark_cancelled(id);
            }
            let mut out = job_json(s.jobs.get(id).map_err(prod_err)?);
            out["cancel_result_state"] = json!(state.as_str());
            Ok(out)
        }
        "job_complete" => {
            let id = req_id(args, "job_id")?;
            s.jobs.complete(id, ostr(args, "message")?.unwrap_or("done")).map_err(prod_err)?;
            Ok(job_json(s.jobs.get(id).map_err(prod_err)?))
        }
        "job_fail" => {
            let id = req_id(args, "job_id")?;
            s.jobs.fail(id, ostr(args, "error")?.unwrap_or("failed")).map_err(prod_err)?;
            Ok(job_json(s.jobs.get(id).map_err(prod_err)?))
        }
        "job_list" => {
            let state = match ostr(args, "state")? {
                Some(st) => Some(match st {
                    "queued" => sculta_core::production_x::JobState::Queued,
                    "running" => sculta_core::production_x::JobState::Running,
                    "paused" => sculta_core::production_x::JobState::Paused,
                    "succeeded" => sculta_core::production_x::JobState::Succeeded,
                    "failed" => sculta_core::production_x::JobState::Failed,
                    "cancelled" => sculta_core::production_x::JobState::Cancelled,
                    other => return Err(bad(format!("state '{other}' unknown"))),
                }),
                None => None,
            };
            Ok(json!({ "jobs": s.jobs.list(state).iter().map(|j| job_json(j)).collect::<Vec<_>>() }))
        }
        "job_summary" => Ok(json!({
            "summary": s.jobs.summary().iter().map(|(state, count)| json!({"state": state, "count": count})).collect::<Vec<_>>(),
        })),
        other => Err(unknown_action("production_agent", other, "capabilities, check_limits, workflow_add, workflow_validate, workflow_instantiate, job_submit, job_start_next, job_start, job_progress, job_pause, job_resume, job_cancel, job_complete, job_fail, job_list, job_summary")),
    }
}

// ------------------------------------------------------------------ schemas

/// Argument names per tool, alphabetical, matching `x_tools_schema()`
/// property order (a test in main.rs keeps schema and table equal).
pub(crate) const X_TOOL_ARGUMENTS: &[(&str, &[&str])] = &[
    ("mesh_op", &["action", "brush", "graph", "import", "mesh_id", "modifier", "name", "op", "primitive"]),
    ("mesh_inspect", &["action", "export", "mesh_id", "size"]),
    ("anim_op", &["action", "action_id", "blend_t", "channel", "curve", "curves", "dope_op", "dt", "factor", "graph_op", "handle", "interp", "iterations", "key", "name", "new_time", "other_pose", "pivot", "pose", "pose_name", "pose_op", "range", "side", "strength", "time", "value"]),
    ("anim_evaluate", &["action", "action_id", "channel", "channels", "contact", "defect_checks", "layers", "offsets", "path", "rest_pose", "steps", "strips", "t0", "t1", "time"]),
    ("character_op", &["action", "character_id", "face", "out_path", "pose", "render", "retarget", "size"]),
    ("character_face", &["action", "blend_s", "character_id", "expression", "expression_weight", "face", "phonemes", "pose", "render", "size", "times"]),
    ("sim_op", &["action", "body", "cloth", "count", "dt", "emitter", "gravity", "ground_z", "sim_id", "steps"]),
    ("sim_environment", &["action", "camera", "comp", "lighting", "point", "scatter", "terrain"]),
    ("production_project", &["action", "camera", "duration_s", "fps", "height", "name", "new_index", "notes", "production_id", "scene_ref", "sequence_id", "shot_id", "status", "width"]),
    ("production_timeline", &["action", "at_s", "clip", "clip_id", "delta_s", "fps", "frames_root", "kind", "label", "name", "new_start_s", "production_id", "references", "ripple", "speed", "time_s", "tolerance_s", "track_id", "transition"]),
    ("production_export", &["action", "audio_bitrate_kbps", "audio_codec", "crf", "fps", "frames_root", "height", "output_path", "preset", "production_id", "subtitle_mode", "subtitle_path", "video_codec", "width"]),
    ("production_assets", &["action", "asset", "asset_id", "intended_use", "query"]),
    ("production_agent", &["action", "capability", "done_units", "error", "job", "job_id", "message", "module", "overrides", "state", "total_units", "values", "workflow", "workflow_id"]),
];

fn prop_type(name: &str) -> &'static str {
    match name {
        "action" | "name" | "channel" | "dope_op" | "graph_op" | "interp" | "other_pose"
        | "pose_name" | "pose_op" | "side" | "expression" | "out_path" | "kind" | "label"
        | "scene_ref" | "status" | "notes" | "frames_root" | "output_path" | "preset"
        | "subtitle_mode" | "subtitle_path" | "video_codec" | "audio_codec" | "intended_use"
        | "capability" | "error" | "message" | "module" | "state" => "string",
        "mesh_id" | "size" | "action_id" | "iterations" | "steps" | "character_id" | "count"
        | "sim_id" | "fps" | "height" | "width" | "new_index" | "production_id" | "sequence_id"
        | "shot_id" | "clip_id" | "track_id" | "audio_bitrate_kbps" | "crf" | "asset_id"
        | "done_units" | "job_id" | "total_units" | "workflow_id" => "integer",
        "blend_t" | "dt" | "factor" | "new_time" | "pivot" | "strength" | "time" | "value"
        | "t0" | "t1" | "blend_s" | "expression_weight" | "ground_z" | "duration_s" | "at_s"
        | "delta_s" | "new_start_s" | "speed" | "time_s" | "tolerance_s" => "number",
        "render" | "ripple" => "boolean",
        "curves" | "channels" | "layers" | "offsets" | "path" | "strips" | "phonemes" | "times"
        | "gravity" | "point" | "handle" | "references" => "array",
        _ => "object",
    }
}

fn x_tool(name: &str, description: &str, actions: &[&str]) -> Value {
    let (_, arg_names) = X_TOOL_ARGUMENTS.iter().find(|(n, _)| *n == name).unwrap();
    let mut props = Map::new();
    for arg in *arg_names {
        let mut p = Map::new();
        p.insert("type".into(), json!(prop_type(arg)));
        if *arg == "action" {
            p.insert("enum".into(), json!(actions));
        }
        props.insert((*arg).into(), Value::Object(p));
    }
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": props,
            "required": ["action"],
        },
    })
}

pub(crate) fn x_tools_schema() -> Vec<Value> {
    vec![
        x_tool("mesh_op",
            "model_x triangle meshes, session state with stable mesh_id. create primitive{kind:box|plane|sphere|cylinder,size,radius,height,seg}; import{format:obj|stl_ascii|stl_binary,path|text}; edit op{name:translate|scale_about|rotate|flip_normals|extrude_face|inset_face|bevel_face|subdivide|mirror|array|merge|solidify|merge_vertices|smooth_laplacian|decimate|uv_planar|uv_box,...} (face ops act on ONE triangle; decimate is naive, no QEM); modifier{op:push|set_enabled|remove|move|evaluate|apply_all,name:mirror|array|solidify|subdivide|smooth|decimate|flip_normals|translate|scale|rotate|inset_top_face}; sculpt brush{kind:draw|smooth|grab|inflate|flatten,center,radius,strength}; graph{nodes:[{kind:primitive|transform|merge|boolean_union|distribute|modifier}],output} — boolean_union is APPROXIMATE shell concatenation, NOT CSG. Returns mesh summary (vertices/faces/volume/bbox).",
            &["create", "import", "graph", "edit", "modifier", "sculpt", "list", "remove"]),
        x_tool("mesh_inspect",
            "Inspect a mesh_op mesh: summary, validate (manifold/boundary/degenerate/euler/watertight), export{format:obj|stl_ascii|stl_binary,path} (root-checked), or render = real front-view PNG as MCP image content (CPU painter rasterizer over the evaluated mesh).",
            &["summary", "validate", "export", "render"]),
        x_tool("anim_op",
            "anim_x actions: scalar channels only (no quaternion curves here). create{name,curves:[{channel,keys:[{time,value,interp:constant|linear|bezier,handles}]}]}, add_curve curve{}, insert_key/remove_key channel+key/time, dope dope_op:move|scale|delete|duplicate|summary with range{channel,t0,t1}, graph graph_op:set_value|set_time|set_interp|set_handle|flatten_handles|auto_handles|smooth_values, pose_library pose_op:save|capture|restore|remove|blend|mirror|list.",
            &["create", "add_curve", "insert_key", "remove_key", "dope", "graph", "pose_library", "summary", "list", "remove"]),
        x_tool("anim_evaluate",
            "Evaluate anim_x: sample pose at time, layers[{action_id,mode:base|additive|override,weight,muted}] + rest_pose, nla strips[{action_id,start,duration,clip_offset,repeat,speed,blend_in,blend_out}], contact_sheet contact{start,end,fps,max_frames,include_keyframes}, onion offsets[], trail channels[x,y,z]+t0/t1/steps, defects path[{time,position}]+defect_checks{max_speed,velocity_ratio,ground_z,spheres,curve_min_jump} — evidence Proven vs Heuristic is preserved, never upgraded.",
            &["sample", "layers", "nla", "contact_sheet", "onion", "trail", "defects"]),
        x_tool("character_op",
            "character_x built-in stylised character (only rig; no external GLB character import). build, inspect (bones/joints/blendshapes), deform pose{bones:{name:{axis,degrees}},root_offset}+face{expression,expression_weight,visemes:{A|E|I|O|U|M|F:weight}} returns deformed bounds + front PNG image content (render=false to skip) and optional out_path OBJ of deformed positions/normals; retarget retarget{source_pose,bone_map,axis_correction} on the built-in skeleton (identity names by default).",
            &["build", "inspect", "deform", "retarget", "list", "remove"]),
        x_tool("character_face",
            "Face/lip-sync: lipsync_sample|face_state phonemes[{start,end,label}]+blend_s+times[] -> viseme weights + FaceState per time; render=true (or action render with face{}) returns a real head-region-crop PNG as MCP image content from the deformed character.",
            &["lipsync_sample", "face_state", "render"]),
        x_tool("sim_op",
            "sim_x simulation, session sim_id, steps capped at 10000/call, dt in (0,1]. world_create/world_add body{pos,shape:{radius}|{half},mass,velocity,restitution,friction}/world_step — translational bodies only, AABB boxes never rotate, no torque/CCD/sleep. cloth_create cloth{nx,ny,width,height,origin,pin_top_row,wind}/cloth_step — no self-collision. emitter_create emitter{origin,seed,rate}/emitter_burst count/emitter_step — particles do not interact, no fluids. Positions capped at 200 in replies.",
            &["world_create", "world_add", "world_step", "cloth_create", "cloth_step", "emitter_create", "emitter_burst", "emitter_step", "state", "list", "remove"]),
        x_tool("sim_environment",
            "sim_x environment: terrain{seed,width,height,cell,amplitude,frequency,octaves}+point[x,y] sample (height/normal/slope), scatter{count,seed,max_slope_deg,min_spacing} on the stored terrain, camera{sensor:full_frame|aps_c|micro_four_thirds,focal_mm,f_number,focus_m} -> FOV/hyperfocal/DOF, lighting{kelvin,sun{azimuth_deg,elevation_deg},point,exposure} -> RGB/direction/EV, comp{input_path,nodes:[{kind:exposure|contrast|saturation|gamma|blur_box|vignette|glare}],output_path} -> composited PNG image content + optional file (alpha_over not exposed).",
            &["terrain", "scatter", "camera", "lighting", "comp"]),
        x_tool("production_project",
            "production_x project: create_production{name,fps,width,height}, add_sequence, add_shot{duration_s,camera{name,position,target,fov_deg},scene_ref,status}, remove_shot, reorder_shot, set_shot, inspect (durations/offsets/frames), manifest, validate. Ids are stable and never reused.",
            &["create_production", "add_sequence", "add_shot", "remove_shot", "reorder_shot", "set_shot", "inspect", "manifest", "validate"]),
        x_tool("production_timeline",
            "production_x timeline (one session timeline): reset{fps}, from_production{production_id,frames_root}, add_track{kind:video|audio|subtitle}, add_clip clip{label,source_kind:frame_sequence|video_file|audio_file|subtitle_text,source_path,start_s,duration_s,source_in_s,speed,gain_db,text}, trim_head/trim_tail delta_s, split at_s, move new_start_s, remove ripple, set_speed, transition{from_clip,to_clip,kind:cut|crossfade|dip_to_black|wipe_left,duration_s} (adjacent clips only; same-track clips never overlap), marker, snap references[], shift_track, sync_report tolerance_s, validate, state.",
            &["reset", "from_production", "add_track", "add_clip", "trim_head", "trim_tail", "split", "move", "remove", "set_speed", "transition", "marker", "snap", "shift_track", "sync_report", "validate", "state"]),
        x_tool("production_export",
            "production_x export: plan -> full AssemblyPlan as data (steps/inputs/filter_complex/ffmpeg_argv/command_line/subtitle_srt/expected_duration_s/warnings), executes nothing; render_steps{production_id,frames_root} -> per-shot render steps as data; execute -> runs the plan's ffmpeg argv in this MCP layer as a tracked job (writes SRT first, ffprobe-verifies duration; synchronous, so no mid-run cancel). Assembly uses the first non-muted video track only (no multi-track compositing; warned), gaps are black, crossfade freezes the last frame to keep total duration.",
            &["plan", "render_steps", "execute"]),
        x_tool("production_assets",
            "production_x asset library + licences: add asset{name,kind,category,tags,path,size_bytes,license{spdx|name,commercial_use,attribution_required,share_alike,redistribution,verified,source_url,author}}, search query{text,kind,category,tag,offset,limit}, categories, tags, duplicates, license_check/license_audit intended_use:commercial|non_commercial|redistribution. Strict rule: unverified or unknown licences FAIL commercial/redistribution checks.",
            &["add", "search", "categories", "tags", "duplicates", "license_check", "license_audit", "remove"]),
        x_tool("production_agent",
            "production_x agent layer: capabilities (registry incl. the 13 x-tools, with limits), check_limits capability+values{}, workflow_add workflow{name,version,params,steps:[{capability,params}]}, workflow_validate, workflow_instantiate overrides{} -> deterministic RunPlan+fingerprint, job_submit/start_next/start/progress/pause/resume/cancel/complete/fail/list/summary (cooperative queue; progress 0..1).",
            &["capabilities", "check_limits", "workflow_add", "workflow_validate", "workflow_instantiate", "job_submit", "job_start_next", "job_start", "job_progress", "job_pause", "job_resume", "job_cancel", "job_complete", "job_fail", "job_list", "job_summary"]),
    ]
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    fn call(tool: &str, args: Value) -> Value {
        let ok = handle(tool, &args).unwrap_or_else(|e| panic!("{tool} {args}: {e}"));
        ok.structured.expect("structured result")
    }
    fn call_img(tool: &str, args: Value) -> (Value, Vec<u8>) {
        let ok = handle(tool, &args).unwrap_or_else(|e| panic!("{tool} {args}: {e}"));
        assert_eq!(ok.images.len(), 1, "{tool} must return one PNG image");
        let bytes = ok.images.into_iter().next().unwrap().bytes;
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']), "{tool} image is not PNG");
        assert!(bytes.len() > 1000, "{tool} PNG suspiciously small: {}", bytes.len());
        let distinct: std::collections::HashSet<u8> = bytes.iter().copied().collect();
        assert!(distinct.len() > 16, "{tool} PNG looks blank");
        (ok.structured.expect("structured result"), bytes)
    }
    fn err_of(tool: &str, args: Value) -> String {
        match handle(tool, &args) {
            Ok(_) => panic!("{tool} {args} should have failed"),
            Err(e) => e,
        }
    }
    fn tmpdir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sculta-x-mcp-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mesh_tools_end_to_end() {
        let created = call("mesh_op", json!({"action":"create","name":"crate","primitive":{"kind":"box","size":[2,2,2]}}));
        let id = created["mesh_id"].as_u64().unwrap();
        assert_eq!(created["faces"], 12);
        assert!((created["volume"].as_f64().unwrap() - 8.0).abs() < 1e-9);

        let moved = call("mesh_op", json!({"action":"edit","mesh_id":id,"op":{"name":"translate","delta":[1,0,0]}}));
        assert_eq!(moved["bbox"]["min"][0], 0.0);

        let stacked = call("mesh_op", json!({"action":"modifier","mesh_id":id,"modifier":{"op":"push","name":"array","count":3,"step":[3,0,0]}}));
        assert_eq!(stacked["faces"], 36);
        let baked = call("mesh_op", json!({"action":"modifier","mesh_id":id,"modifier":{"op":"apply_all"}}));
        assert_eq!(baked["faces"], 36);
        assert_eq!(baked["modifiers"].as_array().unwrap().len(), 0);

        let valid = call("mesh_inspect", json!({"action":"validate","mesh_id":id}));
        assert_eq!(valid["vertices"], 24);

        let (meta, _png) = call_img("mesh_inspect", json!({"action":"render","mesh_id":id,"size":256}));
        assert_eq!(meta["mesh_id"], id);

        // export -> import roundtrip through real files
        let dir = tmpdir("mesh");
        let path = dir.join("crate.obj");
        let exported = call("mesh_inspect", json!({"action":"export","mesh_id":id,"export":{"format":"obj","path":path.to_str().unwrap()}}));
        assert!(exported["bytes"].as_u64().unwrap() > 100);
        let imported = call("mesh_op", json!({"action":"import","import":{"format":"obj","path":path.to_str().unwrap()}}));
        assert_eq!(imported["faces"], 36);

        // sculpt + graph (boolean_union honesty note)
        let sphere = call("mesh_op", json!({"action":"create","primitive":{"kind":"sphere","radius":1,"width_seg":16,"height_seg":12}}));
        let sid = sphere["mesh_id"].as_u64().unwrap();
        let sculpted = call("mesh_op", json!({"action":"sculpt","mesh_id":sid,"brush":{"kind":"inflate","center":[0,0,1],"radius":0.8,"strength":0.2}}));
        assert!(sculpted["touched_vertices"].as_u64().unwrap() > 0);
        let graph = call("mesh_op", json!({"action":"graph","graph":{"output":2,"nodes":[
            {"kind":"primitive","primitive":{"kind":"box","size":[1,1,1]}},
            {"kind":"primitive","primitive":{"kind":"sphere","radius":0.6}},
            {"kind":"boolean_union","inputs":[0,1]}
        ]}}));
        assert!(graph["note"].as_str().unwrap().contains("not CSG"));

        let err = err_of("mesh_inspect", json!({"action":"summary","mesh_id":999999999}));
        assert!(err.contains("\"kind\":\"not_found\""), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn anim_tools_end_to_end() {
        let created = call("anim_op", json!({"action":"create","name":"walk","curves":[
            {"channel":"hip.pos.x","keys":[{"time":0,"value":0},{"time":1,"value":2}]},
            {"channel":"hip.pos.z","keys":[{"time":0,"value":1},{"time":1,"value":1}]}
        ]}));
        let id = created["action_id"].as_u64().unwrap();
        assert_eq!(created["duration"], 1.0);

        let sampled = call("anim_evaluate", json!({"action":"sample","action_id":id,"time":0.5}));
        assert!((sampled["pose"]["hip.pos.x"].as_f64().unwrap() - 1.0).abs() < 1e-9);

        call("anim_op", json!({"action":"insert_key","action_id":id,"channel":"hip.pos.x","key":{"time":0.5,"value":1.5,"interp":"bezier"}}));
        call("anim_op", json!({"action":"graph","action_id":id,"graph_op":"auto_handles","channel":"hip.pos.x"}));
        let moved = call("anim_op", json!({"action":"dope","action_id":id,"dope_op":"move","range":{"t0":0,"t1":2},"dt":0.25}));
        assert_eq!(moved["affected_keys"], 5);
        assert!((moved["duration"].as_f64().unwrap() - 1.25).abs() < 1e-9);

        call("anim_op", json!({"action":"pose_library","pose_op":"capture","pose_name":"mid","action_id":id,"time":0.75}));
        let restored = call("anim_op", json!({"action":"pose_library","pose_op":"restore","pose_name":"mid"}));
        assert!(restored["pose"]["hip.pos.x"].as_f64().unwrap() > 0.0);

        let layers = call("anim_evaluate", json!({"action":"layers","time":0.75,"rest_pose":{"hip.pos.x":0},
            "layers":[{"name":"base","action_id":id,"mode":"base","weight":1}]}));
        assert!(layers["pose"]["hip.pos.x"].as_f64().unwrap() > 0.0);
        let nla = call("anim_evaluate", json!({"action":"nla","time":0.75,"rest_pose":{},
            "strips":[{"name":"s","action_id":id,"start":0,"blend_in":0.1}]}));
        assert!(nla["track_end"].as_f64().unwrap() > 1.0);
        let sheet = call("anim_evaluate", json!({"action":"contact_sheet","action_id":id,
            "contact":{"start":0,"end":1.25,"fps":24,"max_frames":10,"include_keyframes":true}}));
        assert!(!sheet["frames"].as_array().unwrap().is_empty());
        let onion = call("anim_evaluate", json!({"action":"onion","action_id":id,"time":0.75,"offsets":[-0.1,0,0.1]}));
        assert_eq!(onion["frames"].as_array().unwrap().len(), 3);
        let trail = call("anim_evaluate", json!({"action":"trail","action_id":id,
            "channels":["hip.pos.x","hip.pos.y","hip.pos.z"],"t0":0,"t1":1.25,"steps":8}));
        assert_eq!(trail["samples"].as_array().unwrap().len(), 9);

        let defects = call("anim_evaluate", json!({"action":"defects",
            "path":[{"time":0,"position":[0,0,0]},{"time":0.1,"position":[5,0,0]}],
            "defect_checks":{"max_speed":10,"subject":"hip"}}));
        let list = defects["defects"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["evidence"], "Proven");
    }

    #[test]
    fn character_tools_render_real_png() {
        let built = call("character_op", json!({"action":"build"}));
        let id = built["character_id"].as_u64().unwrap();
        assert!(built["vertices"].as_u64().unwrap() > 100);
        assert!(!built["bones"].as_array().unwrap().is_empty());
        assert!(!built["blendshapes"].as_array().unwrap().is_empty());

        let (meta, _png) = call_img("character_op", json!({"action":"deform","character_id":id,"size":320,
            "face":{"expression":"happy","expression_weight":0.9,"visemes":{"A":0.7}}}));
        assert_eq!(meta["character_id"], id);

        let (face_meta, _png) = call_img("character_face", json!({"action":"lipsync_sample","character_id":id,
            "phonemes":[{"start":0,"end":0.2,"label":"AA"},{"start":0.2,"end":0.4,"label":"M"}],
            "times":[0.1,0.3],"render":true,"size":320}));
        let samples = face_meta["samples"].as_array().unwrap();
        assert_eq!(samples.len(), 2);
        assert!(samples[0]["visemes"].as_array().unwrap().iter().any(|v| v["viseme"] == "A"));

        let retargeted = call("character_op", json!({"action":"retarget","character_id":id,
            "retarget":{"source_pose":{"bones":{}}}}));
        assert!(retargeted["note"].as_str().unwrap().contains("built-in skeleton"));
    }

    #[test]
    fn sim_tools_end_to_end() {
        let world = call("sim_op", json!({"action":"world_create"}));
        let wid = world["sim_id"].as_u64().unwrap();
        call("sim_op", json!({"action":"world_add","sim_id":wid,
            "body":{"pos":[0,0,3],"shape":{"radius":0.5},"mass":1}}));
        let stepped = call("sim_op", json!({"action":"world_step","sim_id":wid,"dt":0.016,"steps":30}));
        let z = stepped["positions"][0]["pos"][2].as_f64().unwrap();
        assert!(z < 3.0 && z >= 0.5, "sphere must fall toward ground, z={z}");

        let cloth = call("sim_op", json!({"action":"cloth_create","cloth":{"nx":8,"ny":8,"pin_top_row":true}}));
        let cid = cloth["sim_id"].as_u64().unwrap();
        let cloth_state = call("sim_op", json!({"action":"cloth_step","sim_id":cid,"dt":0.016,"steps":20}));
        assert_eq!(cloth_state["particles"], 64);

        let emitter = call("sim_op", json!({"action":"emitter_create","emitter":{"origin":[0,0,0],"seed":7}}));
        let eid = emitter["sim_id"].as_u64().unwrap();
        let burst = call("sim_op", json!({"action":"emitter_burst","sim_id":eid,"count":50,"dt":0.016,"steps":5}));
        assert!(burst["particles"].as_u64().unwrap() > 0);

        let terrain = call("sim_environment", json!({"action":"terrain",
            "terrain":{"seed":3,"width":33,"height":33,"cell":1.0},"point":[10,10]}));
        assert!(terrain["sample"]["height"].is_number());
        let scatter = call("sim_environment", json!({"action":"scatter","scatter":{"count":20,"seed":2}}));
        assert!(scatter["placed"].as_u64().unwrap() > 0);
        let camera = call("sim_environment", json!({"action":"camera",
            "camera":{"sensor":"full_frame","focal_mm":35,"f_number":2.8,"focus_m":3}}));
        let hfov = camera["hfov_deg"].as_f64().unwrap();
        assert!(hfov > 50.0 && hfov < 60.0, "35mm full-frame hfov ~54deg, got {hfov}");
        let lighting = call("sim_environment", json!({"action":"lighting",
            "lighting":{"kelvin":5600,"sun":{"azimuth_deg":90,"elevation_deg":45},
                        "exposure":{"f_number":2.8,"shutter_s":0.008,"iso":100}}}));
        assert!(lighting["exposure"]["ev100"].as_f64().unwrap() > 0.0);

        // comp over a real PNG written by the mesh renderer
        let dir = tmpdir("comp");
        let mesh = call("mesh_op", json!({"action":"create","primitive":{"kind":"sphere","radius":1}}));
        let (_meta, png) = call_img("mesh_inspect", json!({"action":"render","mesh_id":mesh["mesh_id"],"size":128}));
        let input = dir.join("in.png");
        let output = dir.join("out.png");
        std::fs::write(&input, &png).unwrap();
        let (comp_meta, comp_png) = call_img("sim_environment", json!({"action":"comp","comp":{
            "input_path":input.to_str().unwrap(),"output_path":output.to_str().unwrap(),
            "nodes":[{"kind":"exposure","ev":0.5},{"kind":"saturation","amount":1.4}]}}));
        assert_eq!(comp_meta["nodes_applied"], 2);
        assert!(output.exists());
        assert_ne!(comp_png, png, "comp must change pixels");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn production_tools_end_to_end() {
        let prod = call("production_project", json!({"action":"create_production","name":"film","fps":24,"width":1280,"height":720}));
        let pid = prod["production_id"].as_u64().unwrap();
        let seq = call("production_project", json!({"action":"add_sequence","production_id":pid,"name":"opening"}));
        let sid = seq["sequence_id"].as_u64().unwrap();
        let shot1 = call("production_project", json!({"action":"add_shot","sequence_id":sid,"name":"wide",
            "duration_s":2.0,"scene_ref":"scene_a","camera":{"name":"cam","position":[0,-6,2],"target":[0,0,1],"fov_deg":45}}));
        call("production_project", json!({"action":"add_shot","sequence_id":sid,"name":"close","duration_s":1.5}));
        assert_eq!(shot1["shot_frames"], 48);
        let inspected = call("production_project", json!({"action":"inspect","production_id":pid}));
        assert!((inspected["duration_s"].as_f64().unwrap() - 3.5).abs() < 1e-9);

        let tl = call("production_timeline", json!({"action":"from_production","production_id":pid,"frames_root":"frames"}));
        assert!((tl["duration_s"].as_f64().unwrap() - 3.5).abs() < 1e-9);
        let video_track = tl["tracks"][0]["track_id"].as_u64().unwrap();
        let clip1 = tl["tracks"][0]["clips"][0]["clip_id"].as_u64().unwrap();
        let clip2 = tl["tracks"][0]["clips"][1]["clip_id"].as_u64().unwrap();
        let _ = video_track;
        call("production_timeline", json!({"action":"transition","transition":
            {"from_clip":clip1,"to_clip":clip2,"kind":"crossfade","duration_s":0.5}}));
        let audio = call("production_timeline", json!({"action":"add_track","kind":"audio","name":"music"}));
        call("production_timeline", json!({"action":"add_clip","track_id":audio["track_id"],"clip":
            {"label":"music","source_kind":"audio_file","source_path":"music.wav","start_s":0,"duration_s":3.5}}));
        let subs = call("production_timeline", json!({"action":"add_track","kind":"subtitle","name":"subs"}));
        call("production_timeline", json!({"action":"add_clip","track_id":subs["track_id"],"clip":
            {"label":"line","source_kind":"subtitle_text","source_path":"","start_s":0.5,"duration_s":1.0,"text":"hello"}}));
        let sync = call("production_timeline", json!({"action":"sync_report","tolerance_s":0.04}));
        assert!(sync["issues"].is_array());

        let dir = tmpdir("prod");
        let plan = call("production_export", json!({"action":"plan",
            "output_path":dir.join("out.mp4").to_str().unwrap(),"width":1280,"height":720,"fps":24,
            "subtitle_path":dir.join("subs.srt").to_str().unwrap()}));
        assert_eq!(plan["ffmpeg_argv"][0], "ffmpeg");
        assert!(plan["subtitle_srt"].as_str().unwrap().contains("hello"));
        assert!((plan["expected_duration_s"].as_f64().unwrap() - 3.5).abs() < 0.01);
        let steps = call("production_export", json!({"action":"render_steps","production_id":pid,"frames_root":"frames"}));
        assert_eq!(steps["steps"].as_array().unwrap().len(), 2);

        // assets + licence strictness
        let unknown = call("production_assets", json!({"action":"add","asset":
            {"name":"mystery","kind":"model","category":"props","tags":["x"],"path":"m.glb","size_bytes":10,
             "license":{"name":"unknown","verified":false}}}));
        let verdict = call("production_assets", json!({"action":"license_check",
            "asset_id":unknown["asset_id"],"intended_use":"commercial"}));
        assert_eq!(verdict["allowed"], false, "unverified licence must fail commercial use");
        let cc0 = call("production_assets", json!({"action":"add","asset":
            {"name":"free-rock","kind":"model","category":"props","tags":["rock"],"path":"r.glb","size_bytes":10,
             "license":{"spdx":"CC0-1.0","verified":true,"author":"someone"}}}));
        let verdict2 = call("production_assets", json!({"action":"license_check",
            "asset_id":cc0["asset_id"],"intended_use":"commercial"}));
        assert_eq!(verdict2["allowed"], true);
        let found = call("production_assets", json!({"action":"search","query":{"text":"rock"}}));
        assert!(found["total"].as_u64().unwrap() >= 1);

        // agent: capabilities, limits, workflow fingerprint, jobs
        let caps = call("production_agent", json!({"action":"capabilities","module":"model_x"}));
        assert!(caps["count"].as_u64().unwrap() >= 2);
        let limits = call("production_agent", json!({"action":"check_limits","capability":"sim_op",
            "values":{"steps_per_call":99999}}));
        assert_eq!(limits["within_limits"], false);
        let wf = call("production_agent", json!({"action":"workflow_add","workflow":{
            "name":"render-shot","version":1,
            "params":[{"name":"shot","required":true,"description":"shot id"}],
            "steps":[{"capability":"production_export","params":{"label":"shot {{shot}}"}}]}}));
        call("production_agent", json!({"action":"workflow_validate","workflow_id":wf["workflow_id"]}));
        let run1 = call("production_agent", json!({"action":"workflow_instantiate",
            "workflow_id":wf["workflow_id"],"overrides":{"shot":"wide"}}));
        let run2 = call("production_agent", json!({"action":"workflow_instantiate",
            "workflow_id":wf["workflow_id"],"overrides":{"shot":"wide"}}));
        assert_eq!(run1["fingerprint"], run2["fingerprint"], "same inputs, same fingerprint");
        assert_eq!(run1["steps"][0]["params"]["label"], "shot wide");

        let job = call("production_agent", json!({"action":"job_submit","job":{"kind":"render","label":"f","total_units":10}}));
        let jid = job["job_id"].as_u64().unwrap();
        call("production_agent", json!({"action":"job_start","job_id":jid}));
        let prog = call("production_agent", json!({"action":"job_progress","job_id":jid,"done_units":5}));
        assert!((prog["progress"].as_f64().unwrap() - 0.5).abs() < 1e-9);
        let done = call("production_agent", json!({"action":"job_complete","job_id":jid,"message":"ok"}));
        assert_eq!(done["state"], "succeeded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn structured_errors_and_unknown_action() {
        let err = err_of("mesh_op", json!({"action":"explode"}));
        assert!(err.starts_with("ERR: {"), "{err}");
        assert!(err.contains("\"kind\":\"unknown_action\""), "{err}");
        let err = err_of("sim_op", json!({"action":"world_step","sim_id":999999999,"dt":0.016,"steps":999999}));
        assert!(err.contains("exceeds cap"), "{err}");
    }
}
