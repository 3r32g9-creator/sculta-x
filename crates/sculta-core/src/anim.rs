//! Fork addition: keyframe animation for Sculta scenes.
//!
//! An animation is a JSON document (see `examples/anim/` in the fork and
//! `FORK-CHANGES.md`) describing, over a timeline in seconds:
//!
//! * per-part keyframe tracks — position, Euler rotation, axis-angle
//!   rotation, scale, colour, alpha, emissive colour/strength, metallic,
//!   roughness and transmission — each channel interpolated independently
//!   with the easing named on the key being approached;
//! * procedural modifiers layered on top of the keys (spin, orbit, bob,
//!   sway, pulse, rising particles) for continuous motion;
//! * a free camera, either explicit eye/target keys or smooth
//!   orbit/dolly/pan keys (azimuth/elevation/radius/target/fov);
//! * a cinematic [`RenderStyle`] plus style keys that animate the
//!   three-point lighting, background gradient and exposure.
//!
//! [`build_frame_mesh`] evaluates one instant into a single merged
//! [`PolyMesh`] ready for [`crate::render::render_camera_styled_png_bytes`].
//! Geometry is evaluated once by the caller; only transforms and material
//! overrides are applied per frame, so frame cost is the render itself.

use crate::math::Vec3;
use crate::mesh::PolyMesh;
use crate::render::{Camera, RenderStyle};
use serde::Deserialize;
use std::collections::BTreeMap;

/// Evaluate an easing curve at `u` in `0.0..=1.0`.
///
/// Names: `linear`, `ease_in`, `ease_out`, `ease_in_out` (quadratic),
/// `cubic_in`, `cubic_out`, `cubic_in_out`, `quart_in_out`, `sine_in_out`,
/// `back_in`, `back_out`, `back_in_out`, `elastic_out`, `bounce_out`,
/// and `steps(n)`.
pub fn easing(name: &str, u: f64) -> Result<f64, String> {
    let u = u.clamp(0.0, 1.0);
    let v = match name {
        "linear" => u,
        "ease_in" => u * u,
        "ease_out" => 1.0 - (1.0 - u) * (1.0 - u),
        "ease_in_out" => {
            if u < 0.5 { 2.0 * u * u } else { 1.0 - (-2.0 * u + 2.0).powi(2) / 2.0 }
        }
        "cubic_in" => u * u * u,
        "cubic_out" => 1.0 - (1.0 - u).powi(3),
        "cubic_in_out" => {
            if u < 0.5 { 4.0 * u * u * u } else { 1.0 - (-2.0 * u + 2.0).powi(3) / 2.0 }
        }
        "quart_in_out" => {
            if u < 0.5 { 8.0 * u.powi(4) } else { 1.0 - (-2.0 * u + 2.0).powi(4) / 2.0 }
        }
        "sine_in_out" => -(std::f64::consts::PI * u).cos() * 0.5 + 0.5,
        "back_in" => {
            let c = 1.70158;
            (c + 1.0) * u * u * u - c * u * u
        }
        "back_out" => {
            let c = 1.70158;
            1.0 + (c + 1.0) * (u - 1.0).powi(3) + c * (u - 1.0).powi(2)
        }
        "back_in_out" => {
            let c = 1.70158 * 1.525;
            if u < 0.5 {
                ((2.0 * u).powi(2) * ((c + 1.0) * 2.0 * u - c)) / 2.0
            } else {
                ((2.0 * u - 2.0).powi(2) * ((c + 1.0) * (2.0 * u - 2.0) + c) + 2.0) / 2.0
            }
        }
        "elastic_out" => {
            if u == 0.0 || u == 1.0 {
                u
            } else {
                let c = std::f64::consts::TAU / 3.0;
                (-10.0 * u).exp2() * ((u * 10.0 - 0.75) * c).sin() + 1.0
            }
        }
        "bounce_out" => {
            let (n, d) = (7.5625, 2.75);
            if u < 1.0 / d {
                n * u * u
            } else if u < 2.0 / d {
                n * (u - 1.5 / d).powi(2) + 0.75
            } else if u < 2.5 / d {
                n * (u - 2.25 / d).powi(2) + 0.9375
            } else {
                n * (u - 2.625 / d).powi(2) + 0.984_375
            }
        }
        other => {
            if let Some(n) = other
                .strip_prefix("steps(")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|&n| n >= 1)
            {
                (u * f64::from(n)).floor() / f64::from(n)
            } else {
                return Err(format!("unknown easing '{other}'"));
            }
        }
    };
    Ok(v)
}

fn lerp_f64(a: f64, b: f64, u: f64) -> f64 {
    a + (b - a) * u
}
fn lerp3(a: [f64; 3], b: [f64; 3], u: f64) -> [f64; 3] {
    std::array::from_fn(|i| lerp_f64(a[i], b[i], u))
}
fn lerp3f(a: [f32; 3], b: [f32; 3], u: f64) -> [f32; 3] {
    std::array::from_fn(|i| (f64::from(a[i]) + (f64::from(b[i]) - f64::from(a[i])) * u) as f32)
}

/// Sample one channel: the keys that define it, interpolated with the easing
/// named on the destination key. Holds the first/last value outside the range.
fn sample_channel<K, T: Copy>(
    keys: &[K],
    t: f64,
    time: impl Fn(&K) -> f64,
    ease: impl Fn(&K) -> Option<&str>,
    get: impl Fn(&K) -> Option<T>,
    lerp: impl Fn(T, T, f64) -> T,
) -> Option<T> {
    let defined: Vec<(f64, Option<&str>, T)> = keys
        .iter()
        .filter_map(|k| get(k).map(|v| (time(k), ease(k), v)))
        .collect();
    let first = defined.first()?;
    if t <= first.0 {
        return Some(first.2);
    }
    let last = defined.last().expect("non-empty");
    if t >= last.0 {
        return Some(last.2);
    }
    let seg = defined.windows(2).find(|w| t >= w[0].0 && t <= w[1].0)?;
    let (t0, _, a) = seg[0];
    let (t1, ease_name, b) = seg[1];
    let u = if t1 > t0 { (t - t0) / (t1 - t0) } else { 1.0 };
    let e = easing(ease_name.unwrap_or("linear"), u).unwrap_or(u);
    Some(lerp(a, b, e))
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(untagged)]
pub enum ScaleValue {
    One(f64),
    Three([f64; 3]),
}
impl ScaleValue {
    fn to3(self) -> [f64; 3] {
        match self {
            Self::One(s) => [s, s, s],
            Self::Three(s) => s,
        }
    }
}

/// One part keyframe. Every channel is optional; channels interpolate
/// independently between the keys that define them. `ease` names the curve
/// used while approaching this key.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartKey {
    pub t: f64,
    #[serde(default)]
    pub ease: Option<String>,
    #[serde(default)]
    pub pos: Option<[f64; 3]>,
    /// Euler rotation in degrees, applied X then Y then Z about the pivot.
    #[serde(default)]
    pub rot: Option<[f64; 3]>,
    /// `[axis_x, axis_y, axis_z, degrees]` rotation about the pivot.
    #[serde(default)]
    pub rot_axis: Option<[f64; 4]>,
    #[serde(default)]
    pub scale: Option<ScaleValue>,
    /// Display-sRGB base colour override, `0.0..=1.0`.
    #[serde(default)]
    pub color: Option<[f32; 3]>,
    #[serde(default)]
    pub alpha: Option<f32>,
    #[serde(default)]
    pub emissive: Option<[f32; 3]>,
    #[serde(default)]
    pub emissive_strength: Option<f32>,
    #[serde(default)]
    pub metallic: Option<f32>,
    #[serde(default)]
    pub roughness: Option<f32>,
    #[serde(default)]
    pub transmission: Option<f32>,
}

/// Continuous procedural motion layered over a part's keyframes.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Modifier {
    /// Constant rotation about an axis through the pivot, degrees/second.
    Spin {
        axis: [f64; 3],
        speed: f64,
        #[serde(default)]
        phase: f64,
    },
    /// Place the part origin on a (tilted) circular orbit. Geometry should be
    /// centred on the origin for the orbit to read as intended.
    Orbit {
        center: [f64; 3],
        radius: f64,
        speed: f64,
        #[serde(default)]
        phase: f64,
        #[serde(default)]
        tilt_deg: f64,
        #[serde(default)]
        bob_amp: f64,
        #[serde(default)]
        bob_freq: f64,
    },
    /// Sinusoidal translation along an axis.
    Bob {
        axis: [f64; 3],
        amp: f64,
        freq: f64,
        #[serde(default)]
        phase: f64,
    },
    /// Alias of `bob`, for readability in sway-style tracks.
    Sway {
        axis: [f64; 3],
        amp: f64,
        freq: f64,
        #[serde(default)]
        phase: f64,
    },
    /// Sinusoidal uniform scale pulse.
    Pulse {
        amp: f64,
        freq: f64,
        #[serde(default)]
        phase: f64,
    },
    /// Looping rise over `height` at `speed` units/second, fading alpha in
    /// and out over each cycle, with lateral sway.
    Rise {
        height: f64,
        speed: f64,
        #[serde(default)]
        phase: f64,
        #[serde(default)]
        sway: f64,
    },
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartTrack {
    /// Rotation/scale centre in scene coordinates (default: origin).
    #[serde(default)]
    pub pivot: Option<[f64; 3]>,
    #[serde(default)]
    pub keys: Vec<PartKey>,
    #[serde(default)]
    pub modifiers: Vec<Modifier>,
}

/// Static style values; every field optional, resolved over
/// [`RenderStyle::default`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StyleDef {
    #[serde(default)]
    pub bg_top: Option<[f32; 3]>,
    #[serde(default)]
    pub bg_bottom: Option<[f32; 3]>,
    #[serde(default)]
    pub vignette: Option<f32>,
    #[serde(default)]
    pub bloom: Option<f32>,
    #[serde(default)]
    pub bloom_threshold: Option<f32>,
    #[serde(default)]
    pub exposure: Option<f32>,
    #[serde(default)]
    pub key_color: Option<[f32; 3]>,
    #[serde(default)]
    pub key_intensity: Option<f32>,
    #[serde(default)]
    pub fill_color: Option<[f32; 3]>,
    #[serde(default)]
    pub fill_intensity: Option<f32>,
    #[serde(default)]
    pub rim_color: Option<[f32; 3]>,
    #[serde(default)]
    pub rim_intensity: Option<f32>,
    #[serde(default)]
    pub env_color: Option<[f32; 3]>,
    #[serde(default)]
    pub env_intensity: Option<f32>,
    #[serde(default)]
    pub edge_color: Option<[f32; 3]>,
    #[serde(default)]
    pub show_edges: Option<bool>,
    #[serde(default)]
    pub ground_z: Option<f64>,
    #[serde(default)]
    pub ground_shadow: Option<f32>,
}

impl StyleDef {
    fn resolve(&self) -> RenderStyle {
        let d = RenderStyle::default();
        RenderStyle {
            bg_top: self.bg_top.unwrap_or(d.bg_top),
            bg_bottom: self.bg_bottom.unwrap_or(d.bg_bottom),
            vignette: self.vignette.unwrap_or(d.vignette),
            bloom: self.bloom.unwrap_or(d.bloom),
            bloom_threshold: self.bloom_threshold.unwrap_or(d.bloom_threshold),
            exposure: self.exposure.unwrap_or(d.exposure),
            key_color: self.key_color.unwrap_or(d.key_color),
            key_intensity: self.key_intensity.unwrap_or(d.key_intensity),
            fill_color: self.fill_color.unwrap_or(d.fill_color),
            fill_intensity: self.fill_intensity.unwrap_or(d.fill_intensity),
            rim_color: self.rim_color.unwrap_or(d.rim_color),
            rim_intensity: self.rim_intensity.unwrap_or(d.rim_intensity),
            env_color: self.env_color.unwrap_or(d.env_color),
            env_intensity: self.env_intensity.unwrap_or(d.env_intensity),
            edge_color: self.edge_color.unwrap_or(d.edge_color),
            show_edges: self.show_edges.unwrap_or(d.show_edges),
            ground_z: self.ground_z.or(d.ground_z),
            ground_shadow: self.ground_shadow.unwrap_or(d.ground_shadow),
        }
    }
}

/// Animated lighting/background/exposure key (same channel rules as parts).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StyleKey {
    pub t: f64,
    #[serde(default)]
    pub ease: Option<String>,
    #[serde(default)]
    pub bg_top: Option<[f32; 3]>,
    #[serde(default)]
    pub bg_bottom: Option<[f32; 3]>,
    #[serde(default)]
    pub exposure: Option<f32>,
    #[serde(default)]
    pub key_color: Option<[f32; 3]>,
    #[serde(default)]
    pub key_intensity: Option<f32>,
    #[serde(default)]
    pub fill_color: Option<[f32; 3]>,
    #[serde(default)]
    pub fill_intensity: Option<f32>,
    #[serde(default)]
    pub rim_color: Option<[f32; 3]>,
    #[serde(default)]
    pub rim_intensity: Option<f32>,
    #[serde(default)]
    pub env_color: Option<[f32; 3]>,
    #[serde(default)]
    pub env_intensity: Option<f32>,
    #[serde(default)]
    pub bloom: Option<f32>,
    #[serde(default)]
    pub vignette: Option<f32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraKey {
    pub t: f64,
    #[serde(default)]
    pub ease: Option<String>,
    #[serde(default)]
    pub eye: Option<[f64; 3]>,
    #[serde(default)]
    pub target: Option<[f64; 3]>,
    #[serde(default)]
    pub up: Option<[f64; 3]>,
    #[serde(default)]
    pub fov: Option<f64>,
}

/// Smooth orbit/dolly/pan camera key: spherical position around `target`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrbitKey {
    pub t: f64,
    #[serde(default)]
    pub ease: Option<String>,
    #[serde(default)]
    pub azimuth: Option<f64>,
    #[serde(default)]
    pub elevation: Option<f64>,
    #[serde(default)]
    pub radius: Option<f64>,
    #[serde(default)]
    pub target: Option<[f64; 3]>,
    #[serde(default)]
    pub fov: Option<f64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraTrack {
    #[serde(default)]
    pub keys: Vec<CameraKey>,
    #[serde(default)]
    pub orbit_keys: Vec<OrbitKey>,
}

/// A complete animation document.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnimFile {
    #[serde(default = "default_fps")]
    pub fps: f64,
    pub duration: f64,
    #[serde(default = "default_width")]
    pub width: usize,
    #[serde(default = "default_height")]
    pub height: usize,
    /// Sculta-Pipe scene file, relative to the animation file (CLI-resolved).
    #[serde(default)]
    pub scene: Option<String>,
    #[serde(default)]
    pub style: StyleDef,
    #[serde(default)]
    pub style_keys: Vec<StyleKey>,
    #[serde(default)]
    pub camera: CameraTrack,
    #[serde(default)]
    pub parts: BTreeMap<String, PartTrack>,
}
fn default_fps() -> f64 {
    24.0
}
fn default_width() -> usize {
    1080
}
fn default_height() -> usize {
    1920
}

impl AnimFile {
    pub fn frame_count(&self) -> usize {
        (self.duration * self.fps).round().max(1.0) as usize
    }

    /// Reject documents that cannot produce a sane frame sequence.
    pub fn validate(&self) -> Result<(), String> {
        if !self.fps.is_finite() || self.fps <= 0.0 || self.fps > 240.0 {
            return Err(format!("fps must be in (0, 240], got {}", self.fps));
        }
        if !self.duration.is_finite() || self.duration <= 0.0 {
            return Err(format!("duration must be positive, got {}", self.duration));
        }
        if self.frame_count() > 36_000 {
            return Err(format!("{} frames exceeds the 36000 frame cap", self.frame_count()));
        }
        if !(16..=2048).contains(&self.width) || !(16..=2048).contains(&self.height) {
            return Err(format!("width/height must be in 16..=2048, got {}x{}", self.width, self.height));
        }
        if self.camera.keys.is_empty() && self.camera.orbit_keys.is_empty() {
            return Err("camera needs keys or orbit_keys".into());
        }
        let check_eases = |names: Vec<Option<&str>>| -> Result<(), String> {
            for n in names.into_iter().flatten() {
                easing(n, 0.5)?;
            }
            Ok(())
        };
        check_eases(self.camera.keys.iter().map(|k| k.ease.as_deref()).collect())?;
        check_eases(self.camera.orbit_keys.iter().map(|k| k.ease.as_deref()).collect())?;
        check_eases(self.style_keys.iter().map(|k| k.ease.as_deref()).collect())?;
        for (name, track) in &self.parts {
            check_eases(track.keys.iter().map(|k| k.ease.as_deref()).collect())
                .map_err(|e| format!("part '{name}': {e}"))?;
            for k in &track.keys {
                if !k.t.is_finite() || k.t < 0.0 {
                    return Err(format!("part '{name}': key time {} is invalid", k.t));
                }
            }
        }
        Ok(())
    }

    /// Camera at time `t` for a `width`x`height` frame.
    pub fn sample_camera(&self, t: f64, width: usize, height: usize) -> Camera {
        if !self.camera.orbit_keys.is_empty() {
            let keys = &self.camera.orbit_keys;
            let ch = |get: fn(&OrbitKey) -> Option<f64>, dflt: f64| {
                sample_channel(keys, t, |k| k.t, |k| k.ease.as_deref(), get, lerp_f64)
                    .unwrap_or(dflt)
            };
            let az = ch(|k| k.azimuth, 0.0).to_radians();
            let el = ch(|k| k.elevation, 20.0).to_radians();
            let radius = ch(|k| k.radius, 10.0).max(0.01);
            let fov = ch(|k| k.fov, 40.0);
            let target = sample_channel(
                keys, t, |k| k.t, |k| k.ease.as_deref(), |k| k.target, lerp3,
            )
            .unwrap_or([0.0, 0.0, 0.0]);
            let eye = [
                target[0] + radius * el.cos() * az.cos(),
                target[1] + radius * el.cos() * az.sin(),
                target[2] + radius * el.sin(),
            ];
            let up = if el.cos().abs() < 0.05 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
            Camera { eye, target, up, width, height, ortho_height: None, fov_y_degrees: Some(fov) }
        } else {
            let keys = &self.camera.keys;
            let eye = sample_channel(keys, t, |k| k.t, |k| k.ease.as_deref(), |k| k.eye, lerp3)
                .unwrap_or([8.0, -8.0, 6.0]);
            let target =
                sample_channel(keys, t, |k| k.t, |k| k.ease.as_deref(), |k| k.target, lerp3)
                    .unwrap_or([0.0, 0.0, 0.0]);
            let up = sample_channel(keys, t, |k| k.t, |k| k.ease.as_deref(), |k| k.up, lerp3)
                .unwrap_or([0.0, 0.0, 1.0]);
            let fov = sample_channel(keys, t, |k| k.t, |k| k.ease.as_deref(), |k| k.fov, lerp_f64)
                .unwrap_or(40.0);
            Camera { eye, target, up, width, height, ortho_height: None, fov_y_degrees: Some(fov) }
        }
    }

    /// Render style at time `t` (static style with animated channels applied).
    pub fn sample_style(&self, t: f64) -> RenderStyle {
        let mut st = self.style.resolve();
        let keys = &self.style_keys;
        if keys.is_empty() {
            return st;
        }
        macro_rules! ch3 {
            ($field:ident) => {
                if let Some(v) = sample_channel(
                    keys, t, |k| k.t, |k| k.ease.as_deref(), |k| k.$field, lerp3f,
                ) {
                    st.$field = v;
                }
            };
        }
        macro_rules! ch1 {
            ($field:ident) => {
                if let Some(v) = sample_channel(
                    keys,
                    t,
                    |k| k.t,
                    |k| k.ease.as_deref(),
                    |k| k.$field.map(f64::from),
                    lerp_f64,
                ) {
                    st.$field = v as f32;
                }
            };
        }
        ch3!(bg_top);
        ch3!(bg_bottom);
        ch3!(key_color);
        ch3!(fill_color);
        ch3!(rim_color);
        ch3!(env_color);
        ch1!(exposure);
        ch1!(key_intensity);
        ch1!(fill_intensity);
        ch1!(rim_intensity);
        ch1!(env_intensity);
        ch1!(bloom);
        ch1!(vignette);
        st
    }
}

struct SampledPart {
    pos: [f64; 3],
    rot: [f64; 3],
    axis_rots: Vec<([f64; 3], f64)>,
    scale: [f64; 3],
    color: Option<[f32; 3]>,
    alpha: Option<f32>,
    alpha_factor: f32,
    emissive: Option<[f32; 3]>,
    emissive_strength: Option<f32>,
    metallic: Option<f32>,
    roughness: Option<f32>,
    transmission: Option<f32>,
}

fn sample_part(track: &PartTrack, t: f64) -> SampledPart {
    let keys = &track.keys;
    let ch3 = |get: fn(&PartKey) -> Option<[f64; 3]>| {
        sample_channel(keys, t, |k| k.t, |k| k.ease.as_deref(), get, lerp3)
    };
    let ch1 = |get: fn(&PartKey) -> Option<f32>| {
        sample_channel(keys, t, |k| k.t, |k| k.ease.as_deref(), |k| get(k).map(f64::from), lerp_f64)
            .map(|v| v as f32)
    };
    let mut pos = ch3(|k| k.pos).unwrap_or([0.0; 3]);
    let rot = ch3(|k| k.rot).unwrap_or([0.0; 3]);
    let mut axis_rots: Vec<([f64; 3], f64)> = Vec::new();
    if let Some(ra) = sample_channel(
        keys,
        t,
        |k| k.t,
        |k| k.ease.as_deref(),
        |k| k.rot_axis,
        |a, b, u| std::array::from_fn(|i| lerp_f64(a[i], b[i], u)),
    ) {
        axis_rots.push(([ra[0], ra[1], ra[2]], ra[3]));
    }
    let mut scale = sample_channel(
        keys,
        t,
        |k| k.t,
        |k| k.ease.as_deref(),
        |k| k.scale.map(ScaleValue::to3),
        lerp3,
    )
    .unwrap_or([1.0; 3]);
    let mut alpha_factor = 1.0f32;
    for m in &track.modifiers {
        match *m {
            Modifier::Spin { axis, speed, phase } => {
                axis_rots.push((axis, phase + speed * t));
            }
            Modifier::Orbit { center, radius, speed, phase, tilt_deg, bob_amp, bob_freq } => {
                let a = (phase + speed * t).to_radians();
                let bob = bob_amp * (std::f64::consts::TAU * bob_freq * t + phase.to_radians()).sin();
                let (x, y, z) = (radius * a.cos(), radius * a.sin(), bob);
                let tilt = tilt_deg.to_radians();
                pos[0] += center[0] + x;
                pos[1] += center[1] + y * tilt.cos() - z * tilt.sin();
                pos[2] += center[2] + y * tilt.sin() + z * tilt.cos();
            }
            Modifier::Bob { axis, amp, freq, phase }
            | Modifier::Sway { axis, amp, freq, phase } => {
                let n = Vec3::from_array(axis).normalized();
                let d = amp * (std::f64::consts::TAU * freq * t + phase).sin();
                pos[0] += n.x * d;
                pos[1] += n.y * d;
                pos[2] += n.z * d;
            }
            Modifier::Pulse { amp, freq, phase } => {
                let f = 1.0 + amp * (std::f64::consts::TAU * freq * t + phase).sin();
                scale = scale.map(|s| s * f);
            }
            Modifier::Rise { height, speed, phase, sway } => {
                if height > 0.0 {
                    let frac = (phase + t * speed / height).rem_euclid(1.0);
                    pos[2] += frac * height;
                    pos[0] += sway * (std::f64::consts::TAU * (frac * 2.0 + phase)).sin();
                    alpha_factor *= (std::f64::consts::PI * frac).sin().max(0.0).sqrt() as f32;
                }
            }
        }
    }
    SampledPart {
        pos,
        rot,
        axis_rots,
        scale,
        color: sample_channel(keys, t, |k| k.t, |k| k.ease.as_deref(), |k| k.color, lerp3f),
        alpha: ch1(|k| k.alpha),
        alpha_factor,
        emissive: sample_channel(keys, t, |k| k.t, |k| k.ease.as_deref(), |k| k.emissive, lerp3f),
        emissive_strength: ch1(|k| k.emissive_strength),
        metallic: ch1(|k| k.metallic),
        roughness: ch1(|k| k.roughness),
        transmission: ch1(|k| k.transmission),
    }
}

fn rotate_axis(p: Vec3, axis: [f64; 3], deg: f64) -> Vec3 {
    let a = Vec3::from_array(axis);
    if a.len_sq() < 1e-18 || deg == 0.0 {
        return p;
    }
    let a = a.normalized();
    let th = deg.to_radians();
    // Rodrigues' rotation formula.
    p * th.cos() + a.cross(p) * th.sin() + a * (a.dot(p) * (1.0 - th.cos()))
}

/// Apply one part's sampled transform and material overrides to a clone.
fn apply_part(mesh: &PolyMesh, track: Option<&PartTrack>, t: f64) -> PolyMesh {
    let Some(track) = track else {
        return mesh.clone();
    };
    let s = sample_part(track, t);
    let pivot = Vec3::from_array(track.pivot.unwrap_or([0.0; 3]));
    let mut out = mesh.clone();
    for v in &mut out.verts {
        let mut q = *v - pivot;
        q = Vec3::new(q.x * s.scale[0], q.y * s.scale[1], q.z * s.scale[2]);
        q = rotate_axis(q, [1.0, 0.0, 0.0], s.rot[0]);
        q = rotate_axis(q, [0.0, 1.0, 0.0], s.rot[1]);
        q = rotate_axis(q, [0.0, 0.0, 1.0], s.rot[2]);
        for (axis, deg) in &s.axis_rots {
            q = rotate_axis(q, *axis, *deg);
        }
        *v = q + pivot + Vec3::from_array(s.pos);
    }
    let material_touched = s.color.is_some()
        || s.alpha.is_some()
        || s.alpha_factor < 0.999
        || s.emissive.is_some()
        || s.emissive_strength.is_some()
        || s.metallic.is_some()
        || s.roughness.is_some()
        || s.transmission.is_some();
    if material_touched {
        if out.materials.is_empty() {
            out.materials.push(crate::mesh::Material::default());
            for f in &mut out.faces {
                f.mat_id = 0;
            }
        }
        for mat in &mut out.materials {
            if let Some(c) = s.color {
                mat.color[0] = c[0].clamp(0.0, 1.0);
                mat.color[1] = c[1].clamp(0.0, 1.0);
                mat.color[2] = c[2].clamp(0.0, 1.0);
            }
            if let Some(a) = s.alpha {
                mat.color[3] = (a * s.alpha_factor).clamp(0.0, 1.0);
            } else if s.alpha_factor < 0.999 {
                mat.color[3] = (mat.color[3] * s.alpha_factor).clamp(0.0, 1.0);
            }
            if let Some(e) = s.emissive {
                mat.emissive = e.map(|c| c.clamp(0.0, 1.0));
            }
            if let Some(v) = s.emissive_strength {
                mat.emissive_strength = v.max(0.0);
            }
            if let Some(v) = s.metallic {
                mat.metallic = v.clamp(0.0, 1.0);
            }
            if let Some(v) = s.roughness {
                mat.roughness = v.clamp(0.0, 1.0);
            }
            if let Some(v) = s.transmission {
                mat.transmission = v.clamp(0.0, 1.0);
            }
        }
    }
    out
}

/// Evaluate the whole scene at time `t` into one merged mesh. Parts without a
/// track are included unanimated; a track naming an unknown part is an error.
pub fn build_frame_mesh(
    parts: &BTreeMap<String, PolyMesh>,
    anim: &AnimFile,
    t: f64,
) -> Result<PolyMesh, String> {
    for name in anim.parts.keys() {
        if !parts.contains_key(name) {
            return Err(format!(
                "animation track names unknown part '{name}' (scene parts: {})",
                parts.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    let mut merged = PolyMesh::new();
    for (name, mesh) in parts {
        let posed = apply_part(mesh, anim.parts.get(name), t);
        merged.append_mesh(&posed);
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_endpoints_and_overshoot() {
        for name in [
            "linear", "ease_in", "ease_out", "ease_in_out", "cubic_in_out", "sine_in_out",
            "elastic_out", "bounce_out",
        ] {
            assert!(easing(name, 0.0).unwrap().abs() < 1e-9, "{name} start");
            assert!((easing(name, 1.0).unwrap() - 1.0).abs() < 1e-9, "{name} end");
        }
        // back_out overshoots past 1 mid-curve; elastic oscillates around it.
        assert!(easing("back_out", 0.7).unwrap() > 1.0);
        assert!(easing("nope", 0.5).is_err());
        assert_eq!(easing("steps(4)", 0.3).unwrap(), 0.25);
    }

    #[test]
    fn channels_interpolate_independently_with_destination_ease() {
        let track: PartTrack = serde_json::from_value(serde_json::json!({
            "keys": [
                {"t": 0.0, "pos": [0,0,0], "alpha": 0.0},
                {"t": 2.0, "ease": "linear", "pos": [4,0,0]},
                {"t": 4.0, "ease": "ease_in", "alpha": 1.0}
            ]
        }))
        .unwrap();
        let s = sample_part(&track, 1.0);
        assert_eq!(s.pos, [2.0, 0.0, 0.0]);
        // alpha eases in over 0..4: at t=2, u=0.5 -> 0.25.
        assert!((sample_part(&track, 2.0).alpha.unwrap() - 0.25).abs() < 1e-6);
        // pos holds after its last key.
        assert_eq!(sample_part(&track, 3.0).pos, [4.0, 0.0, 0.0]);
    }

    #[test]
    fn orbit_and_spin_modifiers_move_the_part() {
        let track: PartTrack = serde_json::from_value(serde_json::json!({
            "modifiers": [
                {"type": "orbit", "center": [0,0,2], "radius": 3, "speed": 90, "phase": 0},
                {"type": "spin", "axis": [0,0,1], "speed": 45}
            ]
        }))
        .unwrap();
        let s = sample_part(&track, 1.0);
        assert!(s.pos[0].abs() < 1e-9 && (s.pos[1] - 3.0).abs() < 1e-9 && (s.pos[2] - 2.0).abs() < 1e-9);
        assert_eq!(s.axis_rots.len(), 1);
        assert!((s.axis_rots[0].1 - 45.0).abs() < 1e-9);
    }

    #[test]
    fn camera_orbit_and_style_keys_sample() {
        let anim: AnimFile = serde_json::from_value(serde_json::json!({
            "duration": 4,
            "style": {"bg_top": [0,0,0], "ground_z": 0.0, "ground_shadow": 0.5},
            "style_keys": [
                {"t": 0, "exposure": 1.0},
                {"t": 4, "ease": "linear", "exposure": 2.0}
            ],
            "camera": {"orbit_keys": [
                {"t": 0, "azimuth": 0, "elevation": 0, "radius": 10, "target": [0,0,1], "fov": 40},
                {"t": 4, "ease": "linear", "azimuth": 90}
            ]}
        }))
        .unwrap();
        anim.validate().unwrap();
        assert_eq!(anim.frame_count(), 96);
        let cam = anim.sample_camera(2.0, 1080, 1920);
        // Azimuth 45 degrees at radius 10 around (0,0,1).
        assert!((cam.eye[0] - 7.071).abs() < 0.01 && (cam.eye[1] - 7.071).abs() < 0.01);
        assert!((anim.sample_style(2.0).exposure - 1.5).abs() < 1e-6);
        assert_eq!(anim.sample_style(0.0).ground_z, Some(0.0));
    }

    #[test]
    fn transform_rotates_about_pivot_and_overrides_material() {
        let mut mesh = PolyMesh::new();
        mesh.add_vert(Vec3::new(1.0, 0.0, 0.0));
        mesh.add_vert(Vec3::new(2.0, 0.0, 0.0));
        mesh.add_vert(Vec3::new(1.0, 1.0, 0.0));
        mesh.add_face(vec![0, 1, 2], 0, None);
        let track: PartTrack = serde_json::from_value(serde_json::json!({
            "pivot": [1,0,0],
            "keys": [{"t": 0, "rot": [0,0,90], "alpha": 0.5, "color": [1,0,0]}]
        }))
        .unwrap();
        let out = apply_part(&mesh, Some(&track), 0.0);
        // (2,0,0) rotated 90 degrees about pivot (1,0,0) -> (1,1,0).
        assert!((out.verts[1].x - 1.0).abs() < 1e-9 && (out.verts[1].y - 1.0).abs() < 1e-9);
        assert_eq!(out.materials[0].color, [1.0, 0.0, 0.0, 0.5]);
    }
}
