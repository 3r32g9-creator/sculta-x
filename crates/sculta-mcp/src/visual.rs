//! Visual-intelligence tools for `sculta-mcp` (fork addition, CPU-only):
//!
//! - `viewport_capture`  — one PNG returned as MCP image content (base64), never just a path.
//! - `multiview_capture` — one labelled contact-sheet PNG plus per-tile metadata.
//! - `visual_compare`    — pixel diff of two PNGs, or of two Sculta-Pipe states rendered alike.
//! - `engine_capabilities` — honest CPU/memory/GPU/feature report.
//!
//! Views `front|back|left|right|top|iso` use the renderer's named orthographic
//! views. `bottom` and `three-quarter` are NOT named views upstream; they are
//! rendered here through the fork's free-camera path (`render_camera_png_bytes`)
//! over the merged scene mesh, so they are real renders, not aliases. The
//! metadata says which path produced each image.

use crate::{opt_arg, opt_bool, opt_str, InlineImage, ToolOk};
use sculta_core::render::{
    preview_size, render_camera_png_bytes, render_view_png_with_options, Camera, PreviewFormat,
    PreviewOptions,
};
use sculta_core::Scene;
use sculta_lang::{eval_script, Dialect};
use serde_json::{json, Value};
use std::time::Instant;

pub(crate) const CAPTURE_VIEWS: [&str; 8] = [
    "front",
    "back",
    "left",
    "right",
    "top",
    "bottom",
    "three-quarter",
    "iso",
];

fn parse_view(raw: &str) -> Result<&'static str, String> {
    let v = raw.trim().to_ascii_lowercase().replace('_', "-");
    match v.as_str() {
        "front" | "f" => Ok("front"),
        "back" | "b" => Ok("back"),
        "left" | "l" => Ok("left"),
        "right" | "r" => Ok("right"),
        "top" | "t" => Ok("top"),
        "bottom" => Ok("bottom"),
        "three-quarter" | "threequarter" | "3/4" => Ok("three-quarter"),
        "iso" | "hero" => Ok("iso"),
        other => Err(format!(
            "ERR: 'view' must be one of {} (got '{other}')",
            CAPTURE_VIEWS.join(", ")
        )),
    }
}

/// Where the geometry comes from: the live session scene, or `code` evaluated
/// in an isolated throwaway scene (the live scene is left untouched).
enum Source<'a> {
    Current(&'a mut Scene),
    Isolated(Scene),
}

impl Source<'_> {
    fn scene(&mut self) -> &mut Scene {
        match self {
            Source::Current(s) => s,
            Source::Isolated(s) => s,
        }
    }
    fn label(&self) -> &'static str {
        match self {
            Source::Current(_) => "current_scene",
            Source::Isolated(_) => "code_isolated_scene",
        }
    }
}

fn resolve_source<'a>(scene: &'a mut Scene, code: Option<&str>) -> Result<Source<'a>, String> {
    match code {
        None => Ok(Source::Current(scene)),
        Some(code) => {
            let mut isolated = scene.fresh_with_same_cache();
            isolated.set_fs_import_roots(scene.fs_import_roots().to_vec());
            isolated.allow_fs_import = scene.allow_fs_import;
            isolated.strict_manifold = true;
            eval_script(&mut isolated, Dialect::Pipe, code)
                .map_err(|e| format!("ERR: eval of 'code' failed: {e}"))?;
            Ok(Source::Isolated(isolated))
        }
    }
}

struct CaptureArgs<'a> {
    part: Option<&'a str>,
    is_scene: bool,
    size: usize,
}

fn capture_args<'a>(args: &'a Value, default_size: f64) -> Result<CaptureArgs<'a>, String> {
    let part = opt_str(args, "part")?;
    let is_scene = opt_bool(args, "scene")?.unwrap_or(part.is_none());
    if part.is_some() && opt_bool(args, "scene")? == Some(true) {
        return Err("ERR: choose 'part' or 'scene=true', not both".into());
    }
    let size = opt_arg(args, "size", "an integer", |v| {
        v.as_f64().filter(|n| n.fract() == 0.0)
    })?
    .unwrap_or(default_size);
    if !(1.0..=u32::MAX as f64).contains(&size) {
        return Err(format!("ERR: 'size' must be a positive integer, got {size}"));
    }
    Ok(CaptureArgs {
        part,
        is_scene,
        size: preview_size(size as usize),
    })
}

/// Render one view to PNG bytes. Returns the bytes plus renderer metadata.
fn render_capture(
    scene: &Scene,
    part: Option<&str>,
    is_scene: bool,
    view: &str,
    size: usize,
) -> Result<(Vec<u8>, Value), String> {
    if scene.part_names().is_empty() {
        return Err(
            "ERR: scene is empty; run eval first or pass 'code' with Sculta-Pipe".into(),
        );
    }
    match view {
        "bottom" | "three-quarter" => render_camera_view(scene, part, is_scene, view, size),
        named => {
            let opts = PreviewOptions {
                hide_labels: true,
                ..PreviewOptions::default()
            };
            let bytes = if is_scene && part.is_none() {
                scene
                    .render_scene_preview(size, named, opts, PreviewFormat::Png)
                    .map_err(|e| format!("ERR: {e}"))?
            } else {
                let mesh = scene.mesh_view(part).map_err(|e| format!("ERR: {e}"))?;
                render_view_png_with_options(&mesh, size, named, opts)
                    .map_err(|e| format!("ERR: {e}"))?
            };
            Ok((
                bytes,
                json!({
                    "renderer": "named-orthographic-view",
                    "projection": "orthographic",
                    "labels": false,
                }),
            ))
        }
    }
}

/// `bottom` (orthographic, from below) and `three-quarter` (perspective,
/// front-right-above) via the fork's free camera over the merged mesh.
fn render_camera_view(
    scene: &Scene,
    part: Option<&str>,
    is_scene: bool,
    view: &str,
    size: usize,
) -> Result<(Vec<u8>, Value), String> {
    let mesh = if let Some(part) = part {
        scene.mesh_view(Some(part)).map_err(|e| format!("ERR: {e}"))?.into_owned()
    } else if is_scene {
        scene.scene_mesh_view().map_err(|e| format!("ERR: {e}"))?.into_owned()
    } else {
        scene.mesh_view(None).map_err(|e| format!("ERR: {e}"))?.into_owned()
    };
    let bb = mesh.aabb();
    if !bb.is_valid() || mesh.verts.is_empty() {
        return Err("ERR: nothing to capture (empty mesh)".into());
    }
    let center = [
        (bb.min.x + bb.max.x) / 2.0,
        (bb.min.y + bb.max.y) / 2.0,
        (bb.min.z + bb.max.z) / 2.0,
    ];
    let diag = ((bb.max.x - bb.min.x).powi(2)
        + (bb.max.y - bb.min.y).powi(2)
        + (bb.max.z - bb.min.z).powi(2))
    .sqrt()
    .max(1e-9);

    // Eye offset direction (unit) and up hint, in world axes where the named
    // front view looks along +Y (camera at -Y) and right view along -X.
    let (dir, up_hint): ([f64; 3], [f64; 3]) = if view == "bottom" {
        ([0.0, 0.0, -1.0], [0.0, 1.0, 0.0])
    } else {
        // Azimuth 35deg from front toward the right side, elevation 25deg.
        let az = 35.0_f64.to_radians();
        let el = 25.0_f64.to_radians();
        (
            [az.sin() * el.cos(), -az.cos() * el.cos(), el.sin()],
            [0.0, 0.0, 1.0],
        )
    };
    let forward = [-dir[0], -dir[1], -dir[2]];
    let right = norm(cross(forward, up_hint));
    let up = cross(right, forward);

    // Project the 8 bbox corners to fit the frame exactly (plus margin).
    let (mut half_w, mut half_h, mut half_depth) = (0.0_f64, 0.0_f64, 0.0_f64);
    for cx in [bb.min.x, bb.max.x] {
        for cy in [bb.min.y, bb.max.y] {
            for cz in [bb.min.z, bb.max.z] {
                let rel = [cx - center[0], cy - center[1], cz - center[2]];
                half_w = half_w.max(dot(rel, right).abs());
                half_h = half_h.max(dot(rel, up).abs());
                half_depth = half_depth.max(dot(rel, dir).abs());
            }
        }
    }
    let fit = half_w.max(half_h).max(1e-9);

    let (camera, meta) = if view == "bottom" {
        let ortho_height = 2.0 * fit * 1.08;
        let eye = add(center, scale(dir, diag));
        (
            Camera {
                eye,
                target: center,
                up,
                width: size,
                height: size,
                ortho_height: Some(ortho_height),
                fov_y_degrees: None,
            },
            json!({
                "renderer": "free-camera (fork render_camera_png_bytes, merged mesh)",
                "projection": "orthographic",
                "eye": eye, "target": center, "up": up,
                "ortho_height": ortho_height,
                "note": "bottom is not an upstream named view; camera below the part looking up (+Z), screen up = +Y, screen right = -X",
            }),
        )
    } else {
        let fov = 35.0_f64;
        let dist = fit / (fov.to_radians() / 2.0).tan() * 1.08 + half_depth;
        let eye = add(center, scale(dir, dist));
        (
            Camera {
                eye,
                target: center,
                up,
                width: size,
                height: size,
                ortho_height: None,
                fov_y_degrees: Some(fov),
            },
            json!({
                "renderer": "free-camera (fork render_camera_png_bytes, merged mesh)",
                "projection": "perspective",
                "eye": eye, "target": center, "up": up,
                "fov_y_degrees": fov,
                "azimuth_degrees_from_front": 35.0,
                "elevation_degrees": 25.0,
                "note": "three-quarter is not an upstream named view; perspective camera front-right-above, distinct from orthographic iso",
            }),
        )
    };
    let bytes = render_camera_png_bytes(&mesh, &camera).map_err(|e| format!("ERR: {e}"))?;
    Ok((bytes, meta))
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: [f64; 3]) -> [f64; 3] {
    let l = dot(a, a).sqrt().max(1e-12);
    [a[0] / l, a[1] / l, a[2] / l]
}
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn png_meta(bytes: &[u8]) -> Value {
    match crate::png_dimensions(bytes) {
        Some((w, h)) => json!({ "width": w, "height": h, "png_bytes": bytes.len() }),
        None => json!({ "png_bytes": bytes.len() }),
    }
}

pub(crate) fn viewport_capture(scene: &mut Scene, args: &Value) -> Result<ToolOk, String> {
    let view = parse_view(opt_str(args, "view")?.unwrap_or("iso"))?;
    let cap = capture_args(args, 512.0)?;
    let code = opt_str(args, "code")?;
    let mut source = resolve_source(scene, code)?;
    let source_label = source.label();
    let t0 = Instant::now();
    let (bytes, renderer) = {
        let s = source.scene();
        render_capture(s, cap.part, cap.is_scene, view, cap.size)?
    };
    let parts = source.scene().part_names();
    if matches!(source, Source::Current(_)) {
        source.scene().mark_rendered();
    }
    let mut meta = json!({
        "tool": "viewport_capture",
        "view": view,
        "source": source_label,
        "scope": if cap.part.is_some() { "part" } else if cap.is_scene { "scene" } else { "last_part" },
        "part": cap.part,
        "parts": parts,
        "requested_size": cap.size,
        "mime_type": "image/png",
        "render_ms": (t0.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0,
    });
    if let (Some(obj), Some(img)) = (meta.as_object_mut(), png_meta(&bytes).as_object()) {
        for (k, v) in img {
            obj.insert(k.clone(), v.clone());
        }
        obj.insert("camera".into(), renderer);
    }
    Ok(ToolOk::structured(
        meta,
        vec![InlineImage {
            format: PreviewFormat::Png,
            bytes,
        }],
    ))
}

pub(crate) fn multiview_capture(scene: &mut Scene, args: &Value) -> Result<ToolOk, String> {
    let cap = capture_args(args, 384.0)?;
    let tile = cap.size.min(1024);
    let views: Vec<&'static str> = match args.get("views") {
        None | Some(Value::Null) => CAPTURE_VIEWS.to_vec(),
        Some(Value::Array(items)) => {
            if items.is_empty() || items.len() > CAPTURE_VIEWS.len() {
                return Err(format!(
                    "ERR: 'views' must list 1..={} views",
                    CAPTURE_VIEWS.len()
                ));
            }
            let mut out: Vec<&'static str> = Vec::new();
            for item in items {
                let raw = item
                    .as_str()
                    .ok_or_else(|| "ERR: every entry in 'views' must be a string".to_string())?;
                let v = parse_view(raw)?;
                if !out.contains(&v) {
                    out.push(v);
                }
            }
            out
        }
        Some(_) => return Err("ERR: 'views' must be an array of view names".into()),
    };
    let code = opt_str(args, "code")?;
    let mut source = resolve_source(scene, code)?;
    let source_label = source.label();
    let t0 = Instant::now();
    let mut tiles: Vec<(&'static str, RgbaImage, Value)> = Vec::new();
    for view in &views {
        let (bytes, renderer) = {
            let s = source.scene();
            render_capture(s, cap.part, cap.is_scene, view, tile)?
        };
        let img = decode_png(&bytes).map_err(|e| format!("ERR: internal tile decode: {e}"))?;
        tiles.push((view, img, renderer));
    }
    let parts = source.scene().part_names();
    if matches!(source, Source::Current(_)) {
        source.scene().mark_rendered();
    }
    let (sheet, tile_meta) = contact_sheet(&tiles, tile);
    let bytes = encode_png_rgb(&sheet);
    let meta = json!({
        "tool": "multiview_capture",
        "source": source_label,
        "scope": if cap.part.is_some() { "part" } else if cap.is_scene { "scene" } else { "last_part" },
        "part": cap.part,
        "parts": parts,
        "views": views,
        "tile_size": tile,
        "width": sheet.width,
        "height": sheet.height,
        "png_bytes": bytes.len(),
        "mime_type": "image/png",
        "tiles": tile_meta,
        "render_ms": (t0.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0,
        "note": "one contact-sheet PNG; each tile is labelled in-image and located by tiles[] x/y/width/height",
    });
    Ok(ToolOk::structured(
        meta,
        vec![InlineImage {
            format: PreviewFormat::Png,
            bytes,
        }],
    ))
}

// ---------------------------------------------------------------------------
// visual_compare
// ---------------------------------------------------------------------------

pub(crate) fn visual_compare(scene: &mut Scene, args: &Value) -> Result<ToolOk, String> {
    let threshold = opt_arg(args, "threshold", "an integer 0..=255", |v| {
        v.as_f64().filter(|n| n.fract() == 0.0)
    })?
    .unwrap_or(0.0);
    if !(0.0..=255.0).contains(&threshold) {
        return Err(format!("ERR: 'threshold' must be in 0..=255, got {threshold}"));
    }
    let threshold = threshold as u32;
    let want_diff = opt_bool(args, "diff_image")?.unwrap_or(true);

    let a_b64 = opt_str(args, "a_png_base64")?;
    let b_b64 = opt_str(args, "b_png_base64")?;
    let code_a = opt_str(args, "code_a")?;
    let code_b = opt_str(args, "code_b")?;

    let (img_a, img_b, mode, extra) = match (a_b64, b_b64, code_a, code_b) {
        (Some(a), Some(b), None, None) => {
            let img_a = decode_png(&base64_decode(a)?).map_err(|e| format!("ERR: a_png_base64: {e}"))?;
            let img_b = decode_png(&base64_decode(b)?).map_err(|e| format!("ERR: b_png_base64: {e}"))?;
            (img_a, img_b, "png_base64", json!({}))
        }
        (None, None, Some(ca), Some(cb)) => {
            let view = parse_view(opt_str(args, "view")?.unwrap_or("iso"))?;
            let cap = capture_args(args, 512.0)?;
            let mut render = |code: &str| -> Result<RgbaImage, String> {
                let mut source = resolve_source(scene, Some(code))?;
                let (bytes, _) = {
                    let s = source.scene();
                    render_capture(s, cap.part, cap.is_scene, view, cap.size)?
                };
                decode_png(&bytes).map_err(|e| format!("ERR: internal render decode: {e}"))
            };
            let img_a = render(ca)?;
            let img_b = render(cb)?;
            (
                img_a,
                img_b,
                "sculta_pipe_states",
                json!({ "view": view, "size": cap.size, "part": cap.part,
                        "note": "both states rendered in isolated scenes at the same view/size; live scene untouched" }),
            )
        }
        _ => {
            return Err(
                "ERR: give exactly one pair: a_png_base64+b_png_base64, or code_a+code_b".into(),
            )
        }
    };

    let (meta, diff) = compare_images(&img_a, &img_b, threshold, want_diff);
    let mut meta = meta;
    if let Some(obj) = meta.as_object_mut() {
        obj.insert("tool".into(), json!("visual_compare"));
        obj.insert("mode".into(), json!(mode));
        if let Some(extra) = extra.as_object() {
            for (k, v) in extra {
                obj.insert(k.clone(), v.clone());
            }
        }
        obj.insert(
            "diff_image".into(),
            json!(if want_diff {
                "returned as image content: red = changed (brighter = larger diff), dim grey = unchanged"
            } else {
                "not requested"
            }),
        );
    }
    let images = match diff {
        Some(img) => vec![InlineImage {
            format: PreviewFormat::Png,
            bytes: encode_png_rgb(&img),
        }],
        None => Vec::new(),
    };
    Ok(ToolOk::structured(meta, images))
}

/// Pixel comparison over the union rectangle; pixels outside one image count
/// as transparent black, so a size change registers as change.
fn compare_images(
    a: &RgbaImage,
    b: &RgbaImage,
    threshold: u32,
    want_diff: bool,
) -> (Value, Option<RgbaImage>) {
    let w = a.width.max(b.width);
    let h = a.height.max(b.height);
    let total = (w as u64) * (h as u64);
    let mut changed: u64 = 0;
    let mut exact_diff: u64 = 0;
    let mut sum_abs = [0u64; 4];
    let mut sum_sq: u64 = 0;
    let mut max_abs: u32 = 0;
    let mut bbox: Option<[u32; 4]> = None; // min_x, min_y, max_x, max_y inclusive
    let mut diff = want_diff.then(|| RgbaImage::filled(w, h, [0, 0, 0, 255]));
    let px = |img: &RgbaImage, x: u32, y: u32| -> [u8; 4] {
        if x < img.width && y < img.height {
            let i = ((y * img.width + x) * 4) as usize;
            [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3]]
        } else {
            [0, 0, 0, 0]
        }
    };
    for y in 0..h {
        for x in 0..w {
            let pa = px(a, x, y);
            let pb = px(b, x, y);
            let mut pixel_max = 0u32;
            for c in 0..4 {
                let d = (pa[c] as i32 - pb[c] as i32).unsigned_abs();
                sum_abs[c] += d as u64;
                sum_sq += (d as u64) * (d as u64);
                pixel_max = pixel_max.max(d);
            }
            max_abs = max_abs.max(pixel_max);
            if pixel_max > 0 {
                exact_diff += 1;
            }
            let is_changed = pixel_max > threshold;
            if is_changed {
                changed += 1;
                match &mut bbox {
                    None => bbox = Some([x, y, x, y]),
                    Some(bb) => {
                        bb[0] = bb[0].min(x);
                        bb[1] = bb[1].min(y);
                        bb[2] = bb[2].max(x);
                        bb[3] = bb[3].max(y);
                    }
                }
            }
            if let Some(diff) = &mut diff {
                let i = ((y * w + x) * 4) as usize;
                if is_changed {
                    let red = 80 + (pixel_max * 175 / 255) as u8;
                    diff.rgba[i] = red;
                    diff.rgba[i + 1] = 24;
                    diff.rgba[i + 2] = 24;
                } else {
                    let lum = ((pa[0] as u32 + pa[1] as u32 + pa[2] as u32) / 12) as u8;
                    diff.rgba[i] = lum;
                    diff.rgba[i + 1] = lum;
                    diff.rgba[i + 2] = lum;
                }
                diff.rgba[i + 3] = 255;
            }
        }
    }
    let denom = total.max(1) as f64;
    let mean = |c: usize| (sum_abs[c] as f64 / denom * 1000.0).round() / 1000.0;
    let meta = json!({
        "a": { "width": a.width, "height": a.height },
        "b": { "width": b.width, "height": b.height },
        "same_dimensions": a.width == b.width && a.height == b.height,
        "compared_pixels": total,
        "threshold": threshold,
        "changed_pixels": changed,
        "changed_percent": (changed as f64 / denom * 100.0 * 1000.0).round() / 1000.0,
        "exact_diff_pixels": exact_diff,
        "identical_exact": a.width == b.width && a.height == b.height && exact_diff == 0,
        "mean_abs_diff": { "r": mean(0), "g": mean(1), "b": mean(2), "a": mean(3),
                           "rgb": ((mean(0) + mean(1) + mean(2)) / 3.0 * 1000.0).round() / 1000.0 },
        "max_abs_diff": max_abs,
        "rmse_rgba": ((sum_sq as f64 / (denom * 4.0)).sqrt() * 1000.0).round() / 1000.0,
        "changed_bbox": bbox.map(|bb| json!({
            "min_x": bb[0], "min_y": bb[1], "max_x": bb[2], "max_y": bb[3],
            "width": bb[2] - bb[0] + 1, "height": bb[3] - bb[1] + 1,
        })),
    });
    (meta, diff)
}

// ---------------------------------------------------------------------------
// engine_capabilities
// ---------------------------------------------------------------------------

fn proc_value(path: &str, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        (k.trim() == key).then(|| v.trim().to_string())
    })
}

fn proc_kb(path: &str, key: &str) -> Option<u64> {
    proc_value(path, key)?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()
        .map(|kb| kb * 1024)
}

pub(crate) fn engine_capabilities(scene: &Scene) -> Result<ToolOk, String> {
    let threads = std::thread::available_parallelism().map(|n| n.get()).ok();
    let cpu_model = proc_value("/proc/cpuinfo", "model name");
    let meta = json!({
        "tool": "engine_capabilities",
        "server": { "name": "sculta-mcp", "version": env!("CARGO_PKG_VERSION"),
                    "transport": "stdio JSON-RPC 2.0 (MCP)", "protocol_version": "2024-11-05",
                    "structured_content": "returned as structuredContent plus identical JSON text" },
        "cpu": {
            "arch": std::env::consts::ARCH,
            "os": std::env::consts::OS,
            "model": cpu_model,
            "logical_threads_available": threads,
            "note": "model/threads read live from /proc/cpuinfo and available_parallelism; model is null off Linux",
        },
        "memory": {
            "total_bytes": proc_kb("/proc/meminfo", "MemTotal"),
            "available_bytes": proc_kb("/proc/meminfo", "MemAvailable"),
            "process_rss_bytes": proc_kb("/proc/self/status", "VmRSS"),
            "note": "live /proc values on Linux; null where unavailable",
        },
        "gpu": {
            "used": "none",
            "renderer": "CPU software rasterizer (zero-GPU by design); host GPU presence is not probed and never used",
        },
        "tools": ["eval", "inspect", "tx", "export",
                  "viewport_capture", "multiview_capture", "visual_compare", "engine_capabilities"],
        "capture_views": {
            "front": "named orthographic", "back": "named orthographic",
            "left": "named orthographic", "right": "named orthographic",
            "top": "named orthographic", "iso": "named orthographic",
            "bottom": "free-camera orthographic from below (merged mesh; not an upstream named view)",
            "three-quarter": "free-camera perspective 35deg fov, azimuth 35deg, elevation 25deg (merged mesh; not an upstream named view)",
            "quad": "export/eval only (2x2 front/right/top/iso sheet)",
        },
        "preview": {
            "size_px": { "min": 128, "max": 2048, "default_capture": 512, "default_multiview_tile": 384,
                         "note": "square; requested sizes are clamped to 128..=2048 (multiview tile also capped at 1024)" },
            "formats": if PreviewFormat::JPEG_ENABLED { json!(["png", "jpeg"]) } else { json!(["png"]) },
            "modes_via_export": ["shaded", "section", "wire", "scale"],
            "capture_labels": "off (clean image); multiview tiles are labelled in-image",
        },
        "export_formats": ["glb", "step", "3mf", "stl", "obj", "svg", "blend (Blender bridge)", "png"],
        "visual_compare": {
            "inputs": "two base64 PNGs, or two Sculta-Pipe states rendered at one view/size",
            "png_decode": "8-bit non-interlaced gray/RGB/palette/gray+alpha/RGBA; 16-bit and Adam7 interlaced are rejected",
            "max_pixels_per_image": MAX_PIXELS,
        },
        "scene": { "parts": scene.part_names(), "revision": scene.revision() },
        "limits": [
            "No GPU, no ray tracing, no refraction: glass is alpha/transmission blending.",
            "bottom/three-quarter render the merged scene mesh, so translucent part sorting can differ from the named-view scene path.",
            "Animation (fork `sculta anim`) is CLI-only; it is not exposed over MCP.",
            "Capture returns PNG image content only; it writes no file. Use export for files.",
        ],
    });
    Ok(ToolOk::structured(meta, Vec::new()))
}

// ---------------------------------------------------------------------------
// Contact sheet + tiny label font
// ---------------------------------------------------------------------------

const GUTTER: u32 = 4;
const LABEL_H: u32 = 20;

fn contact_sheet(
    tiles: &[(&'static str, RgbaImage, Value)],
    tile: usize,
) -> (RgbaImage, Vec<Value>) {
    let n = tiles.len() as u32;
    let cols = match n {
        1 => 1,
        2 => 2,
        3..=4 => 2,
        _ => 4,
    };
    let rows = n.div_ceil(cols);
    let t = tile as u32;
    let width = cols * t + (cols + 1) * GUTTER;
    let height = rows * (t + LABEL_H) + (rows + 1) * GUTTER;
    let mut sheet = RgbaImage::filled(width, height, [28, 30, 36, 255]);
    let mut meta = Vec::new();
    for (i, (view, img, renderer)) in tiles.iter().enumerate() {
        let i = i as u32;
        let col = i % cols;
        let row = i / cols;
        let x = GUTTER + col * (t + GUTTER);
        let label_y = GUTTER + row * (t + LABEL_H + GUTTER);
        let y = label_y + LABEL_H;
        draw_label(&mut sheet, x + 4, label_y + 3, &view.to_ascii_uppercase());
        for ty in 0..t.min(img.height) {
            for tx in 0..t.min(img.width) {
                let si = ((ty * img.width + tx) * 4) as usize;
                let di = (((y + ty) * width + (x + tx)) * 4) as usize;
                sheet.rgba[di..di + 4].copy_from_slice(&img.rgba[si..si + 4]);
            }
        }
        meta.push(json!({
            "view": view, "x": x, "y": y, "width": t, "height": t,
            "label_y": label_y, "camera": renderer,
        }));
    }
    (sheet, meta)
}

/// 3x5 micro-font, scaled x2. Only the letters view names need.
fn glyph(c: char) -> Option<[&'static str; 5]> {
    Some(match c {
        'A' => [".#.", "#.#", "###", "#.#", "#.#"],
        'B' => ["##.", "#.#", "##.", "#.#", "##."],
        'C' => [".##", "#..", "#..", "#..", ".##"],
        'E' => ["###", "#..", "##.", "#..", "###"],
        'F' => ["###", "#..", "##.", "#..", "#.."],
        'G' => [".##", "#..", "#.#", "#.#", ".#."],
        'H' => ["#.#", "#.#", "###", "#.#", "#.#"],
        'I' => ["###", ".#.", ".#.", ".#.", "###"],
        'K' => ["#.#", "#.#", "##.", "#.#", "#.#"],
        'L' => ["#..", "#..", "#..", "#..", "###"],
        'M' => ["#.#", "###", "###", "#.#", "#.#"],
        'O' => [".#.", "#.#", "#.#", "#.#", ".#."],
        'P' => ["##.", "#.#", "##.", "#..", "#.."],
        'Q' => [".#.", "#.#", "#.#", "##.", ".##"],
        'R' => ["##.", "#.#", "##.", "#.#", "#.#"],
        'S' => [".##", "#..", ".#.", "..#", "##."],
        'T' => ["###", ".#.", ".#.", ".#.", ".#."],
        'U' => ["#.#", "#.#", "#.#", "#.#", "###"],
        '-' => ["...", "...", "###", "...", "..."],
        _ => return None,
    })
}

fn draw_label(img: &mut RgbaImage, x0: u32, y0: u32, text: &str) {
    let scale = 2u32;
    let mut cx = x0;
    for c in text.chars() {
        if let Some(rows) = glyph(c) {
            for (ry, row) in rows.iter().enumerate() {
                for (rx, cell) in row.chars().enumerate() {
                    if cell == '#' {
                        for dy in 0..scale {
                            for dx in 0..scale {
                                let x = cx + rx as u32 * scale + dx;
                                let y = y0 + ry as u32 * scale + dy;
                                if x < img.width && y < img.height {
                                    let i = ((y * img.width + x) * 4) as usize;
                                    img.rgba[i..i + 4].copy_from_slice(&[240, 242, 246, 255]);
                                }
                            }
                        }
                    }
                }
            }
        }
        cx += 4 * scale;
    }
}

// ---------------------------------------------------------------------------
// Minimal PNG codec (8-bit, non-interlaced) + DEFLATE, self-contained because
// sculta-core does not export its inflate/encoder. Encoder uses fixed-Huffman
// LZ77; decoder handles stored/fixed/dynamic blocks and all PNG filters.
// ---------------------------------------------------------------------------

const MAX_PIXELS: u64 = 25_000_000;

pub(crate) struct RgbaImage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
}

impl RgbaImage {
    fn filled(width: u32, height: u32, px: [u8; 4]) -> Self {
        let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
        for chunk in rgba.chunks_exact_mut(4) {
            chunk.copy_from_slice(&px);
        }
        Self { width, height, rgba }
    }

    pub(crate) fn filled_pub(width: u32, height: u32, px: [u8; 4]) -> Self {
        Self::filled(width, height, px)
    }

    pub(crate) fn set_pub(&mut self, x: u32, y: u32, px: [u8; 4]) {
        if x < self.width && y < self.height {
            let i = ((y * self.width + x) * 4) as usize;
            self.rgba[i..i + 4].copy_from_slice(&px);
        }
    }
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.len() > 40_000_000 {
        return Err("base64 input too large (>40M chars)".into());
    }
    let val = |b: u8| -> Result<u32, String> {
        match b {
            b'A'..=b'Z' => Ok((b - b'A') as u32),
            b'a'..=b'z' => Ok((b - b'a' + 26) as u32),
            b'0'..=b'9' => Ok((b - b'0' + 52) as u32),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("invalid base64 byte 0x{b:02x}")),
        }
    };
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.chunks(4) {
        if chunk.len() < 2 {
            return Err("truncated base64".into());
        }
        let pad = chunk.iter().filter(|&&b| b == b'=').count();
        let mut acc: u32 = 0;
        for (i, &b) in chunk.iter().enumerate() {
            acc <<= 6;
            if b != b'=' {
                acc |= val(b)?;
            } else if i < 2 {
                return Err("misplaced base64 padding".into());
            }
        }
        acc <<= 6 * (4 - chunk.len());
        out.push((acc >> 16) as u8);
        if pad < 2 && chunk.len() > 2 {
            out.push((acc >> 8) as u8);
        }
        if pad < 1 && chunk.len() > 3 {
            out.push(acc as u8);
        }
    }
    Ok(out)
}

pub(crate) fn decode_png(bytes: &[u8]) -> Result<RgbaImage, String> {
    if bytes.len() < 8 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("not a PNG (bad signature)".into());
    }
    let (mut width, mut height, mut bit_depth, mut color_type, mut interlace) = (0u32, 0u32, 0u8, 0u8, 0u8);
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    let mut pos = 8usize;
    let mut seen_ihdr = false;
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len).ok_or("PNG chunk overflow")?;
        if data_end + 4 > bytes.len() {
            return Err("truncated PNG chunk".into());
        }
        let data = &bytes[data_start..data_end];
        match kind {
            b"IHDR" => {
                if len != 13 {
                    return Err("bad IHDR length".into());
                }
                width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                bit_depth = data[8];
                color_type = data[9];
                interlace = data[12];
                seen_ihdr = true;
            }
            b"PLTE" => {
                palette = data.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
            }
            b"tRNS" => trns = data.to_vec(),
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        pos = data_end + 4;
    }
    if !seen_ihdr || width == 0 || height == 0 {
        return Err("PNG missing IHDR".into());
    }
    if (width as u64) * (height as u64) > MAX_PIXELS {
        return Err(format!("PNG {width}x{height} exceeds {MAX_PIXELS} pixel cap"));
    }
    if bit_depth != 8 {
        return Err(format!("only 8-bit PNGs are supported (got bit depth {bit_depth})"));
    }
    if interlace != 0 {
        return Err("interlaced (Adam7) PNGs are not supported".into());
    }
    let channels: usize = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        other => return Err(format!("unsupported PNG color type {other}")),
    };
    if idat.len() < 2 {
        return Err("PNG has no IDAT data".into());
    }
    // zlib wrapper: 2 header bytes, raw DEFLATE, 4 Adler-32 bytes.
    let stride = width as usize * channels;
    let expected = (stride + 1) * height as usize;
    let raw = inflate(&idat[2..idat.len().saturating_sub(4)], expected)?;
    if raw.len() < expected {
        return Err(format!("PNG pixel data truncated ({} of {expected} bytes)", raw.len()));
    }
    // Unfilter.
    let mut pixels = vec![0u8; stride * height as usize];
    for y in 0..height as usize {
        let filter = raw[y * (stride + 1)];
        let row = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        let (prev, cur) = pixels.split_at_mut(y * stride);
        let cur = &mut cur[..stride];
        let prev: &[u8] = if y == 0 { &[] } else { &prev[(y - 1) * stride..] };
        for x in 0..stride {
            let left = if x >= channels { cur[x - channels] } else { 0 };
            let up = if y == 0 { 0 } else { prev[x] };
            let up_left = if y == 0 || x < channels { 0 } else { prev[x - channels] };
            let recon = match filter {
                0 => row[x],
                1 => row[x].wrapping_add(left),
                2 => row[x].wrapping_add(up),
                3 => row[x].wrapping_add(((left as u16 + up as u16) / 2) as u8),
                4 => row[x].wrapping_add(paeth(left, up, up_left)),
                other => return Err(format!("unknown PNG filter {other}")),
            };
            cur[x] = recon;
        }
    }
    // Expand to RGBA.
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for i in 0..(width as usize * height as usize) {
        let src = &pixels[i * channels..(i + 1) * channels];
        let dst = &mut rgba[i * 4..i * 4 + 4];
        match color_type {
            0 => {
                dst[0] = src[0];
                dst[1] = src[0];
                dst[2] = src[0];
                dst[3] = if trns.len() >= 2 && src[0] == trns[1] { 0 } else { 255 };
            }
            2 => {
                dst[0..3].copy_from_slice(src);
                dst[3] = 255;
            }
            3 => {
                let idx = src[0] as usize;
                let rgb = palette.get(idx).ok_or("PNG palette index out of range")?;
                dst[0..3].copy_from_slice(rgb);
                dst[3] = trns.get(idx).copied().unwrap_or(255);
            }
            4 => {
                dst[0] = src[0];
                dst[1] = src[0];
                dst[2] = src[0];
                dst[3] = src[1];
            }
            _ => dst.copy_from_slice(src),
        }
    }
    Ok(RgbaImage { width, height, rgba })
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i32 + b as i32 - c as i32;
    let (pa, pb, pc) = ((p - a as i32).abs(), (p - b as i32).abs(), (p - c as i32).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize, // bit position
}

impl BitReader<'_> {
    fn bits(&mut self, n: u32) -> Result<u32, String> {
        let mut value = 0u32;
        for i in 0..n {
            let byte = self.pos / 8;
            if byte >= self.data.len() {
                return Err("deflate stream truncated".into());
            }
            let bit = (self.data[byte] >> (self.pos % 8)) & 1;
            value |= (bit as u32) << i;
            self.pos += 1;
        }
        Ok(value)
    }
    fn align_byte(&mut self) {
        self.pos = self.pos.div_ceil(8) * 8;
    }
}

/// Canonical Huffman decoder (counts + sorted symbols, puff-style).
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            if l > 15 {
                return Err("bad huffman code length".into());
            }
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let mut offsets = [0u16; 16];
        for i in 1..16 {
            offsets[i] = offsets[i - 1] + counts[i - 1];
        }
        let total: usize = counts.iter().map(|&c| c as usize).sum();
        let mut symbols = vec![0u16; total];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offsets[l as usize] as usize] = sym as u16;
                offsets[l as usize] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, String> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= br.bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("invalid huffman code in deflate stream".into())
    }
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn inflate(data: &[u8], max_output: usize) -> Result<Vec<u8>, String> {
    let mut br = BitReader { data, pos: 0 };
    let mut out: Vec<u8> = Vec::with_capacity(max_output.min(1 << 24));
    loop {
        let is_final = br.bits(1)? == 1;
        match br.bits(2)? {
            0 => {
                br.align_byte();
                let start = br.pos / 8;
                if start + 4 > data.len() {
                    return Err("stored deflate block truncated".into());
                }
                let len = u16::from_le_bytes([data[start], data[start + 1]]) as usize;
                let nlen = u16::from_le_bytes([data[start + 2], data[start + 3]]) as usize;
                if len != (!nlen & 0xffff) || start + 4 + len > data.len() {
                    return Err("bad stored deflate block".into());
                }
                out.extend_from_slice(&data[start + 4..start + 4 + len]);
                br.pos = (start + 4 + len) * 8;
            }
            block_type @ (1 | 2) => {
                let (lit, dist) = if block_type == 1 {
                    let mut lit_lengths = [8u8; 288];
                    lit_lengths[144..256].fill(9);
                    lit_lengths[256..280].fill(7);
                    (Huffman::new(&lit_lengths)?, Huffman::new(&[5u8; 30])?)
                } else {
                    let hlit = br.bits(5)? as usize + 257;
                    let hdist = br.bits(5)? as usize + 1;
                    let hclen = br.bits(4)? as usize + 4;
                    const ORDER: [usize; 19] = [
                        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                    ];
                    let mut code_lengths = [0u8; 19];
                    for &idx in ORDER.iter().take(hclen) {
                        code_lengths[idx] = br.bits(3)? as u8;
                    }
                    let code_huff = Huffman::new(&code_lengths)?;
                    let mut lengths = vec![0u8; hlit + hdist];
                    let mut i = 0;
                    while i < lengths.len() {
                        let sym = code_huff.decode(&mut br)?;
                        match sym {
                            0..=15 => {
                                lengths[i] = sym as u8;
                                i += 1;
                            }
                            16 => {
                                if i == 0 {
                                    return Err("deflate repeat with no previous length".into());
                                }
                                let prev = lengths[i - 1];
                                let repeat = 3 + br.bits(2)? as usize;
                                if i + repeat > lengths.len() {
                                    return Err("deflate length repeat overflow".into());
                                }
                                lengths[i..i + repeat].fill(prev);
                                i += repeat;
                            }
                            17 => {
                                let repeat = 3 + br.bits(3)? as usize;
                                if i + repeat > lengths.len() {
                                    return Err("deflate zero repeat overflow".into());
                                }
                                i += repeat;
                            }
                            18 => {
                                let repeat = 11 + br.bits(7)? as usize;
                                if i + repeat > lengths.len() {
                                    return Err("deflate zero repeat overflow".into());
                                }
                                i += repeat;
                            }
                            _ => return Err("bad deflate code-length symbol".into()),
                        }
                    }
                    (
                        Huffman::new(&lengths[..hlit])?,
                        Huffman::new(&lengths[hlit..])?,
                    )
                };
                loop {
                    let sym = lit.decode(&mut br)?;
                    match sym {
                        0..=255 => out.push(sym as u8),
                        256 => break,
                        257..=285 => {
                            let idx = (sym - 257) as usize;
                            if idx >= LENGTH_BASE.len() {
                                return Err("bad deflate length symbol".into());
                            }
                            let length =
                                LENGTH_BASE[idx] as usize + br.bits(LENGTH_EXTRA[idx])? as usize;
                            let dsym = dist.decode(&mut br)? as usize;
                            if dsym >= DIST_BASE.len() {
                                return Err("bad deflate distance symbol".into());
                            }
                            let distance =
                                DIST_BASE[dsym] as usize + br.bits(DIST_EXTRA[dsym])? as usize;
                            if distance > out.len() {
                                return Err("deflate distance too far back".into());
                            }
                            let from = out.len() - distance;
                            for k in 0..length {
                                let byte = out[from + k];
                                out.push(byte);
                            }
                        }
                        _ => return Err("bad deflate literal/length symbol".into()),
                    }
                    if out.len() > max_output {
                        return Err("inflated data exceeds expected size".into());
                    }
                }
            }
            _ => return Err("invalid deflate block type".into()),
        }
        if out.len() > max_output {
            return Err("inflated data exceeds expected size".into());
        }
        if is_final {
            break;
        }
    }
    Ok(out)
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for part in parts {
        for &byte in *part {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += byte as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

struct BitWriter {
    out: Vec<u8>,
    acc: u32,
    nbits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self { out: Vec::new(), acc: 0, nbits: 0 }
    }
    fn bits(&mut self, value: u32, n: u32) {
        self.acc |= value << self.nbits;
        self.nbits += n;
        while self.nbits >= 8 {
            self.out.push((self.acc & 0xff) as u8);
            self.acc >>= 8;
            self.nbits -= 8;
        }
    }
    /// Huffman codes are written most-significant-bit first.
    fn huff(&mut self, code: u32, n: u32) {
        self.bits(code.reverse_bits() >> (32 - n), n);
    }
    fn finish(mut self) -> Vec<u8> {
        if self.nbits > 0 {
            self.out.push((self.acc & 0xff) as u8);
        }
        self.out
    }
}

fn fixed_lit_code(sym: u16) -> (u32, u32) {
    match sym {
        0..=143 => (0x30 + sym as u32, 8),
        144..=255 => (0x190 + (sym as u32 - 144), 9),
        256..=279 => (sym as u32 - 256, 7),
        _ => (0xc0 + (sym as u32 - 280), 8),
    }
}

/// Fixed-Huffman DEFLATE with greedy hash-chain LZ77 (single stream, BFINAL=1).
fn deflate_fixed(data: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.bits(1, 1); // BFINAL
    bw.bits(1, 2); // BTYPE = fixed Huffman
    const HASH_BITS: u32 = 15;
    let mut head = vec![-1i64; 1 << HASH_BITS];
    let mut prev = vec![-1i64; data.len()];
    let hash = |i: usize| -> usize {
        let v = (data[i] as u32) << 16 | (data[i + 1] as u32) << 8 | data[i + 2] as u32;
        ((v.wrapping_mul(0x9e37_79b1)) >> (32 - HASH_BITS)) as usize
    };
    let mut i = 0usize;
    while i < data.len() {
        let (mut best_len, mut best_dist) = (0usize, 0usize);
        if i + 3 <= data.len() {
            let h = hash(i);
            let mut candidate = head[h];
            let mut tries = 0;
            while candidate >= 0 && tries < 8 {
                let c = candidate as usize;
                if i - c > 32768 {
                    break;
                }
                let max_len = (data.len() - i).min(258);
                let mut len = 0;
                while len < max_len && data[c + len] == data[i + len] {
                    len += 1;
                }
                if len >= 3 && len > best_len {
                    best_len = len;
                    best_dist = i - c;
                    if len >= 258 {
                        break;
                    }
                }
                candidate = prev[c];
                tries += 1;
            }
            prev[i] = head[h];
            head[h] = i as i64;
        }
        if best_len >= 3 {
            // Length symbol.
            let mut sym = 285u16;
            for idx in 0..29 {
                let next = if idx + 1 < 29 {
                    LENGTH_BASE[idx + 1] as usize
                } else {
                    259
                };
                if best_len < next {
                    sym = 257 + idx as u16;
                    break;
                }
            }
            if best_len == 258 {
                sym = 285;
            }
            let idx = (sym - 257) as usize;
            let (code, n) = fixed_lit_code(sym);
            bw.huff(code, n);
            if LENGTH_EXTRA[idx] > 0 {
                bw.bits((best_len - LENGTH_BASE[idx] as usize) as u32, LENGTH_EXTRA[idx]);
            }
            // Distance symbol (fixed 5-bit codes).
            let mut dsym = 29usize;
            for idx in 0..30 {
                let next = if idx + 1 < 30 {
                    DIST_BASE[idx + 1] as usize
                } else {
                    32769
                };
                if best_dist < next {
                    dsym = idx;
                    break;
                }
            }
            bw.huff(dsym as u32, 5);
            if DIST_EXTRA[dsym] > 0 {
                bw.bits((best_dist - DIST_BASE[dsym] as usize) as u32, DIST_EXTRA[dsym]);
            }
            // Index the skipped positions too, cheaply (every position).
            let end = i + best_len;
            let mut j = i + 1;
            while j + 3 <= data.len() && j < end {
                let h = hash(j);
                prev[j] = head[h];
                head[h] = j as i64;
                j += 1;
            }
            i = end;
        } else {
            let (code, n) = fixed_lit_code(data[i] as u16);
            bw.huff(code, n);
            i += 1;
        }
    }
    let (code, n) = fixed_lit_code(256);
    bw.huff(code, n);
    bw.finish()
}

/// Encode as an opaque RGB PNG, choosing None/Sub/Up per row by signed-byte cost.
pub(crate) fn encode_png_rgb(img: &RgbaImage) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let stride = w * 3;
    let mut raw = Vec::with_capacity((stride + 1) * h);
    let mut prev_row = vec![0u8; stride];
    for y in 0..h {
        let mut row = vec![0u8; stride];
        for x in 0..w {
            let src = (y * w + x) * 4;
            row[x * 3..x * 3 + 3].copy_from_slice(&img.rgba[src..src + 3]);
        }
        let cost = |bytes: &[u8]| -> u64 {
            bytes.iter().map(|&b| (b as i8).unsigned_abs() as u64).sum()
        };
        let sub: Vec<u8> = (0..stride)
            .map(|x| row[x].wrapping_sub(if x >= 3 { row[x - 3] } else { 0 }))
            .collect();
        let up: Vec<u8> = (0..stride).map(|x| row[x].wrapping_sub(prev_row[x])).collect();
        let (filter, filtered) = [(0u8, &row), (1, &sub), (2, &up)]
            .into_iter()
            .min_by_key(|(_, bytes)| cost(bytes))
            .unwrap_or((0, &row));
        raw.push(filter);
        raw.extend_from_slice(filtered);
        prev_row = row;
    }
    let mut zlib = vec![0x78u8, 0x01];
    zlib.extend_from_slice(&deflate_fixed(&raw));
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        png.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
    };
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&img.width.to_be_bytes());
    ihdr.extend_from_slice(&img.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB, deflate, adaptive filters, no interlace
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &zlib);
    chunk(b"IEND", &[]);
    png
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handle_tool_call;
    use serde_json::json;

    fn distinct_colors(img: &RgbaImage) -> usize {
        let mut seen = std::collections::HashSet::new();
        for px in img.rgba.chunks_exact(4) {
            seen.insert([px[0], px[1], px[2]]);
        }
        seen.len()
    }

    #[test]
    fn png_codec_roundtrips_and_base64_decodes() {
        let mut img = RgbaImage::filled(64, 48, [10, 20, 30, 255]);
        for y in 0..48u32 {
            for x in 0..64u32 {
                let i = ((y * 64 + x) * 4) as usize;
                img.rgba[i] = (x * 4) as u8;
                img.rgba[i + 1] = (y * 5) as u8;
                img.rgba[i + 2] = ((x + y) * 2) as u8;
            }
        }
        let png = encode_png_rgb(&img);
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
        let back = decode_png(&png).expect("decode own png");
        assert_eq!((back.width, back.height), (64, 48));
        assert_eq!(back.rgba, img.rgba);
        assert_eq!(base64_decode("aGVsbG8=").expect("b64"), b"hello");
        assert!(decode_png(b"not a png").is_err());
    }

    #[test]
    fn capture_all_views_are_real_nonblank_pngs() {
        let mut scene = Scene::new();
        // Asymmetric scene so bottom/three-quarter cannot be aliases of top/iso.
        let code = "base = box(4, 3, 0.5)\npeg = cyl(0.4, 1.6, at=(1.4, 0.9, 0.8))";
        let mut pngs = Vec::new();
        for view in CAPTURE_VIEWS {
            let r = handle_tool_call(
                &mut scene,
                "viewport_capture",
                &json!({ "code": code, "view": view, "size": 256 }),
            );
            assert!(!r.is_error, "{view}: {}", r.text);
            assert_eq!(r.images.len(), 1, "{view}");
            let img = decode_png(&r.images[0].bytes).expect("capture decodes");
            assert_eq!((img.width, img.height), (256, 256), "{view}");
            assert!(distinct_colors(&img) > 20, "{view} looks blank");
            let meta: Value = serde_json::from_str(&r.text).expect("metadata json");
            assert_eq!(meta["view"], view);
            assert_eq!(meta["source"], "code_isolated_scene");
            pngs.push(r.images[0].bytes.clone());
        }
        // Bottom and three-quarter must differ from top and iso respectively.
        assert_ne!(pngs[5], pngs[4], "bottom must not equal top");
        assert_ne!(pngs[6], pngs[7], "three-quarter must not equal iso");
        // Isolated code must not leak into the live scene.
        assert!(scene.part_names().is_empty());
        // Empty live scene is an honest error, not a blank image.
        let r = handle_tool_call(&mut scene, "viewport_capture", &json!({ "view": "front" }));
        assert!(r.is_error && r.text.contains("empty"), "{}", r.text);
    }

    #[test]
    fn multiview_sheet_and_compare_and_capabilities() {
        let mut scene = Scene::new();
        let code = "a = box(3, 2, 1)";
        let r = handle_tool_call(
            &mut scene,
            "multiview_capture",
            &json!({ "code": code, "size": 128 }),
        );
        assert!(!r.is_error, "{}", r.text);
        let meta: Value = serde_json::from_str(&r.text).expect("meta");
        assert_eq!(meta["views"].as_array().map(Vec::len), Some(8));
        assert_eq!(meta["tiles"].as_array().map(Vec::len), Some(8));
        let sheet = decode_png(&r.images[0].bytes).expect("sheet decodes");
        assert_eq!(sheet.width, 4 * 128 + 5 * GUTTER);
        assert_eq!(sheet.height, 2 * (128 + LABEL_H) + 3 * GUTTER);
        assert_eq!(meta["width"], sheet.width);

        let same = handle_tool_call(
            &mut scene,
            "visual_compare",
            &json!({ "code_a": code, "code_b": code, "view": "iso", "size": 128 }),
        );
        assert!(!same.is_error, "{}", same.text);
        let meta: Value = serde_json::from_str(&same.text).expect("meta");
        assert_eq!(meta["identical_exact"], true);
        assert_eq!(meta["changed_pixels"], 0);
        assert_eq!(same.images.len(), 1, "diff image returned");

        let diff = handle_tool_call(
            &mut scene,
            "visual_compare",
            &json!({ "code_a": "a = box(3, 2, 1)", "code_b": "a = box(3, 2, 2)", "view": "front", "size": 128 }),
        );
        assert!(!diff.is_error, "{}", diff.text);
        let meta: Value = serde_json::from_str(&diff.text).expect("meta");
        assert_eq!(meta["identical_exact"], false);
        assert!(meta["changed_pixels"].as_u64().unwrap_or(0) > 0);
        assert!(meta["changed_bbox"].is_object());

        let caps = handle_tool_call(&mut scene, "engine_capabilities", &json!({}));
        assert!(!caps.is_error, "{}", caps.text);
        let meta: Value = serde_json::from_str(&caps.text).expect("meta");
        assert_eq!(meta["gpu"]["used"], "none");
        assert!(meta["cpu"]["logical_threads_available"].as_u64().unwrap_or(0) >= 1);
    }
}
