//! Fork addition: `sculta anim` — render a keyframed animation document
//! (see `sculta_core::anim`) to a numbered PNG sequence.
//!
//! ```text
//! sculta anim [--out DIR] [--scene FILE] [--fps N] [--duration S]
//!             [--width PX] [--height PX] [--aa] [--jobs N]
//!             [--start-frame N] [--frames N] anim.json
//! ```
//!
//! The scene script is evaluated once; each frame applies part transforms and
//! material overrides, samples the camera/lighting tracks, and renders with
//! the cinematic style. Frames render in parallel across `--jobs` threads.

use sculta_core::anim::{build_frame_mesh, AnimFile};
use sculta_core::render::render_camera_styled_png_bytes;
use sculta_core::{PolyMesh, Scene};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

pub const USAGE: &str = "sculta anim [--out DIR] [--scene FILE] [--fps N] [--duration S] \
[--width PX] [--height PX] [--aa] [--jobs N] [--start-frame N] [--frames N] anim.json";

struct Opts {
    out_dir: PathBuf,
    scene_override: Option<PathBuf>,
    fps: Option<f64>,
    duration: Option<f64>,
    width: Option<usize>,
    height: Option<usize>,
    aa: bool,
    jobs: usize,
    start_frame: usize,
    frames: Option<usize>,
    input: PathBuf,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut opts = Opts {
        out_dir: PathBuf::from("frames"),
        scene_override: None,
        fps: None,
        duration: None,
        width: None,
        height: None,
        aa: false,
        jobs: std::thread::available_parallelism().map_or(1, |n| n.get()),
        start_frame: 0,
        frames: None,
        input: PathBuf::new(),
    };
    let mut i = 0;
    let mut input: Option<PathBuf> = None;
    while i < args.len() {
        let arg = args[i].as_str();
        let mut value = |name: &str| -> Result<String, String> {
            i += 1;
            args.get(i).cloned().ok_or_else(|| format!("{name} requires a value"))
        };
        match arg {
            "--out" | "-o" => opts.out_dir = PathBuf::from(value("--out")?),
            "--scene" => opts.scene_override = Some(PathBuf::from(value("--scene")?)),
            "--fps" => {
                opts.fps = Some(value("--fps")?.parse().map_err(|_| "--fps must be a number")?)
            }
            "--duration" => {
                opts.duration =
                    Some(value("--duration")?.parse().map_err(|_| "--duration must be a number")?)
            }
            "--width" => {
                opts.width =
                    Some(value("--width")?.parse().map_err(|_| "--width must be an integer")?)
            }
            "--height" => {
                opts.height =
                    Some(value("--height")?.parse().map_err(|_| "--height must be an integer")?)
            }
            "--jobs" => {
                opts.jobs =
                    value("--jobs")?.parse().map_err(|_| "--jobs must be a positive integer")?
            }
            "--start-frame" => {
                opts.start_frame = value("--start-frame")?
                    .parse()
                    .map_err(|_| "--start-frame must be an integer")?
            }
            "--frames" => {
                opts.frames =
                    Some(value("--frames")?.parse().map_err(|_| "--frames must be an integer")?)
            }
            "--aa" => opts.aa = true,
            other if other.starts_with('-') && other != "-" => {
                return Err(format!("unknown option '{other}' for `sculta anim`. Usage: {USAGE}"));
            }
            other => {
                if input.replace(PathBuf::from(other)).is_some() {
                    return Err(format!("unexpected extra input '{other}'. Usage: {USAGE}"));
                }
            }
        }
        i += 1;
    }
    opts.input = input.ok_or_else(|| format!("missing anim.json. Usage: {USAGE}"))?;
    if opts.jobs == 0 {
        return Err("--jobs must be at least 1".into());
    }
    Ok(opts)
}

/// Run the `anim` subcommand. Returns a process exit code.
pub fn run(args: &[String]) -> i32 {
    match run_inner(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("ERR: {e}");
            1
        }
    }
}

fn run_inner(args: &[String]) -> Result<(), String> {
    let opts = parse(args)?;
    let raw = std::fs::read(&opts.input)
        .map_err(|e| format!("read {}: {e}", opts.input.display()))?;
    let mut anim: AnimFile = serde_json::from_slice(&raw)
        .map_err(|e| format!("{}: {e}", opts.input.display()))?;
    if let Some(v) = opts.fps {
        anim.fps = v;
    }
    if let Some(v) = opts.duration {
        anim.duration = v;
    }
    if let Some(v) = opts.width {
        anim.width = v;
    }
    if let Some(v) = opts.height {
        anim.height = v;
    }
    anim.validate()?;

    let base_dir = opts
        .input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let scene_path = match (&opts.scene_override, &anim.scene) {
        (Some(p), _) => p.clone(),
        (None, Some(rel)) => base_dir.join(rel),
        (None, None) => {
            return Err("animation has no \"scene\" file; pass --scene FILE".into());
        }
    };
    let src = std::fs::read_to_string(&scene_path)
        .map_err(|e| format!("read {}: {e}", scene_path.display()))?;
    let mut scene = Scene::new();
    sculta_lang::eval_script(&mut scene, sculta_lang::Dialect::Pipe, &src)
        .map_err(|e| format!("scene {}: {e}", scene_path.display()))?;
    let mut parts: BTreeMap<String, PolyMesh> = BTreeMap::new();
    for name in scene.part_names() {
        let mesh = scene.get_part(&name).map_err(|e| e.to_string())?;
        parts.insert(name, (**mesh).clone());
    }
    if parts.is_empty() {
        return Err(format!("scene {} produced no named parts", scene_path.display()));
    }
    // Fail fast on unknown track names before rendering anything.
    build_frame_mesh(&parts, &anim, 0.0)?;
    let face_count: usize = parts.values().map(|m| m.faces.len()).sum();

    let total = anim.frame_count();
    let start = opts.start_frame.min(total);
    let count = opts.frames.unwrap_or(total - start).min(total - start);
    if count == 0 {
        return Err(format!("no frames to render (start {start} of {total})"));
    }
    std::fs::create_dir_all(&opts.out_dir)
        .map_err(|e| format!("create {}: {e}", opts.out_dir.display()))?;

    println!(
        "anim: {} parts, {} faces, {}x{} @ {}fps, frames {}..{} of {} ({}s), jobs={}, aa={}",
        parts.len(),
        face_count,
        anim.width,
        anim.height,
        anim.fps,
        start,
        start + count,
        total,
        anim.duration,
        opts.jobs,
        opts.aa,
    );
    let t0 = Instant::now();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let jobs = opts.jobs.min(count).max(1);
    let results: Vec<Result<(), String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..jobs)
            .map(|_| {
                scope.spawn(|| -> Result<(), String> {
                    loop {
                        let k = next.fetch_add(1, Ordering::Relaxed);
                        if k >= count {
                            return Ok(());
                        }
                        let frame = start + k;
                        let t = frame as f64 / anim.fps;
                        let mesh = build_frame_mesh(&parts, &anim, t)?;
                        let camera = anim.sample_camera(t, anim.width, anim.height);
                        let style = anim.sample_style(t);
                        let png =
                            render_camera_styled_png_bytes(&mesh, &camera, Some(style), opts.aa)?;
                        let path = opts.out_dir.join(format!("frame_{frame:04}.png"));
                        std::fs::write(&path, png)
                            .map_err(|e| format!("write {}: {e}", path.display()))?;
                        let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                        if d % 48 == 0 || d == count {
                            println!(
                                "  {d}/{count} frames ({:.1}s elapsed)",
                                t0.elapsed().as_secs_f64()
                            );
                        }
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err("render thread panicked".into())))
            .collect()
    });
    for r in results {
        r?;
    }
    let secs = t0.elapsed().as_secs_f64();
    println!(
        "anim done: {count} frames in {secs:.2}s ({:.1} ms/frame wall, {:.2} frames/s) -> {}",
        secs * 1000.0 / count as f64,
        count as f64 / secs,
        opts.out_dir.display(),
    );
    Ok(())
}
