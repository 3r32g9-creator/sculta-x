//! SCULTA X Phase 4 — animation authoring/evaluation core.
//!
//! Pure `std`, CPU only, self-contained (no crate-internal imports), so it
//! can be unit-tested standalone:
//! `rustc --edition 2021 --test anim_x.rs`. The coordinator wires it into
//! `lib.rs`; this file modifies nothing else.
//!
//! What is implemented, for real (not stubs):
//! * [`FCurve`] — scalar F-curves: keyframes with constant / linear /
//!   cubic-Bezier interpolation (per-key left/right handles in the
//!   time/value plane), evaluation, numeric derivative, validation.
//! * [`Action`] — a named set of channel curves sampled into a [`Pose`]
//!   (channel name -> scalar, e.g. `"hip.pos.x"`, `"arm.L.rot.z"`).
//! * [`DopeSheet`] — channel/key overview plus move / scale (retime about
//!   a pivot) / delete / duplicate of keys selected by channel + range.
//! * [`GraphEditor`] — set key values/times/interpolation/handles,
//!   auto (Catmull-Rom-style) handles, value smoothing, handle flattening.
//! * [`LayerStack`] — animation layers: base / additive / override, each
//!   with weight, mute and explicit order (reorderable), blended over a
//!   rest pose.
//! * [`NlaTrack`] / [`NlaStrip`] — NLA strips over actions: start,
//!   timeline duration, clip offset, repeat count (fractional or
//!   infinite), time stretch (`speed`), blend-in/out crossfade envelope.
//! * [`PoseLibrary`] — save / restore / remove poses, pose blending,
//!   capture from an action, and mirroring (L/R channel swap + sign rules).
//! * Motion trails & onion skinning — sampled 3D positions/velocities and
//!   ghost poses at time offsets with decaying alpha.
//! * Temporal inspection — [`contact_sheet`] frame-selection metadata
//!   (even stride, optional keyframe inclusion, frame cap, grid columns).
//! * Numeric defect detection — position jumps, velocity spikes,
//!   approximate foot sliding, approximate sphere penetration, each tagged
//!   [`Evidence::Proven`] or [`Evidence::Heuristic`] (see below).
//!
//! Conventions and limits (explicit):
//! * Time is seconds (`f64`); values are unitless scalars. Rotation
//!   channels are plain scalars here — quaternion/slerp work stays in
//!   `rig.rs`; the coordinator maps channels onto bones/parts.
//! * Curves hold the first/last value outside their keyed range (no
//!   extrapolation modes). A key's `interp` shapes the segment *from*
//!   that key *to* the next. Bezier handles are offsets `(dt, dv)` from
//!   their key; during evaluation handle `dt` is clamped into the segment
//!   so the time axis stays monotonic and the solve is well-defined.
//! * Layer/NLA/pose blending is per-channel scalar lerp. Additive layers
//!   add `(sample - reference) * weight`; the reference defaults to the
//!   rest pose value (or 0 for channels absent from rest).
//! * Mirroring is a naming heuristic: `.L`<->`.R`, `_L`<->`_R`,
//!   `.left`<->`.right` swap, and sign flip for channels ending
//!   `.pos.x`, `.rot.y`, `.rot.z` (mirror across the YZ plane, Z-up).
//!   Rigs with other conventions must pass explicit flips
//!   ([`mirror_pose_with`]).
//! * Defect evidence: a position jump and sphere-sphere overlap depth are
//!   arithmetic facts *given the samples/spheres and the caller's
//!   threshold* ([`Evidence::Proven`]); that spheres approximate bodies,
//!   that a velocity spike is unintended, and that a low foot is in
//!   contact are inferences ([`Evidence::Heuristic`]). Foot sliding and
//!   sphere penetration are therefore reported as heuristic even though
//!   their magnitudes are computed exactly for the proxy geometry.
//! * No GUI, no file format, no rendering, no physics, no IK here.

use std::collections::BTreeMap;

/// A sampled pose: channel name -> scalar value.
pub type Pose = BTreeMap<String, f64>;

const EPS: f64 = 1e-9;

fn finite(v: f64, what: &str) -> Result<f64, String> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("{what} must be finite, got {v}"))
    }
}
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}
fn smoothstep(u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

// ------------------------------------------------------------------ F-curve

/// Interpolation of the segment from a key to the next key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Interp {
    /// Hold this key's value until the next key's time (stepped).
    Constant,
    #[default]
    Linear,
    /// Cubic Bezier in the (time, value) plane using this key's right
    /// handle and the next key's left handle.
    Bezier,
}

/// Which handle of a key an operation targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleSide {
    Left,
    Right,
}

/// One keyframe. Handles are `(dt, dv)` offsets from the key itself:
/// the right handle conventionally has `dt >= 0`, the left `dt <= 0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keyframe {
    pub time: f64,
    pub value: f64,
    pub interp: Interp,
    pub handle_left: (f64, f64),
    pub handle_right: (f64, f64),
}

impl Keyframe {
    pub fn new(time: f64, value: f64) -> Self {
        Self {
            time,
            value,
            interp: Interp::Linear,
            handle_left: (-1.0 / 3.0, 0.0),
            handle_right: (1.0 / 3.0, 0.0),
        }
    }
    pub fn with_interp(mut self, interp: Interp) -> Self {
        self.interp = interp;
        self
    }
    pub fn with_handles(mut self, left: (f64, f64), right: (f64, f64)) -> Self {
        self.handle_left = left;
        self.handle_right = right;
        self
    }
    fn validate(&self) -> Result<(), String> {
        finite(self.time, "key time")?;
        finite(self.value, "key value")?;
        finite(self.handle_left.0, "left handle dt")?;
        finite(self.handle_left.1, "left handle dv")?;
        finite(self.handle_right.0, "right handle dt")?;
        finite(self.handle_right.1, "right handle dv")?;
        Ok(())
    }
}

/// A scalar animation curve over one channel. Keys are kept sorted by
/// time; inserting at an existing time (within `1e-9`) replaces that key.
#[derive(Debug, Clone, PartialEq)]
pub struct FCurve {
    pub channel: String,
    keys: Vec<Keyframe>,
}

impl FCurve {
    pub fn new(channel: impl Into<String>) -> Self {
        Self { channel: channel.into(), keys: Vec::new() }
    }
    pub fn from_keys(channel: impl Into<String>, keys: Vec<Keyframe>) -> Result<Self, String> {
        let mut c = Self::new(channel);
        for k in keys {
            c.insert_key(k)?;
        }
        Ok(c)
    }
    pub fn keys(&self) -> &[Keyframe] {
        &self.keys
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
    pub fn duration(&self) -> f64 {
        match (self.keys.first(), self.keys.last()) {
            (Some(a), Some(b)) => (b.time - a.time).max(0.0),
            _ => 0.0,
        }
    }
    /// Insert (or replace at the same time) a key. Returns its index.
    pub fn insert_key(&mut self, key: Keyframe) -> Result<usize, String> {
        key.validate()?;
        if let Some(i) = self.keys.iter().position(|k| (k.time - key.time).abs() <= EPS) {
            self.keys[i] = key;
            return Ok(i);
        }
        let i = self.keys.partition_point(|k| k.time < key.time);
        self.keys.insert(i, key);
        Ok(i)
    }
    pub fn key_at(&self, time: f64) -> Option<&Keyframe> {
        self.keys.iter().find(|k| (k.time - time).abs() <= EPS)
    }
    pub fn remove_key(&mut self, time: f64) -> Option<Keyframe> {
        let i = self.keys.iter().position(|k| (k.time - time).abs() <= EPS)?;
        Some(self.keys.remove(i))
    }
    fn sort_dedupe(&mut self) {
        self.keys.sort_by(|a, b| a.time.partial_cmp(&b.time).unwrap_or(std::cmp::Ordering::Equal));
        // Later entries win on collision (moved/duplicated keys are
        // appended after retained ones by the dope-sheet operations).
        let mut out: Vec<Keyframe> = Vec::with_capacity(self.keys.len());
        for k in self.keys.drain(..) {
            if let Some(last) = out.last_mut() {
                if (last.time - k.time).abs() <= EPS {
                    *last = k;
                    continue;
                }
            }
            out.push(k);
        }
        self.keys = out;
    }

    /// Evaluate at time `t`. Empty curve -> `None`; outside the keyed
    /// range the end values hold.
    pub fn eval(&self, t: f64) -> Option<f64> {
        let first = self.keys.first()?;
        if t <= first.time {
            return Some(first.value);
        }
        let last = self.keys.last().expect("non-empty");
        if t >= last.time {
            return Some(last.value);
        }
        let i = self.keys.partition_point(|k| k.time <= t);
        let (a, b) = (&self.keys[i - 1], &self.keys[i]);
        let span = b.time - a.time;
        if span <= EPS {
            return Some(b.value);
        }
        let u = (t - a.time) / span;
        Some(match a.interp {
            Interp::Constant => a.value,
            Interp::Linear => lerp(a.value, b.value, u),
            Interp::Bezier => {
                // Control points in (time, value); clamp handle dt into
                // the segment so x(s) is monotonic non-decreasing.
                let p0 = (a.time, a.value);
                let p3 = (b.time, b.value);
                let p1 = (a.time + a.handle_right.0.clamp(0.0, span), a.value + a.handle_right.1);
                let p2 = (b.time + b.handle_left.0.clamp(-span, 0.0), b.value + b.handle_left.1);
                bezier_value_at_time(p0, p1, p2, p3, t)
            }
        })
    }
    /// Numeric derivative (central difference, one-sided at the ends of
    /// the keyed range via clamping). `None` on an empty curve.
    pub fn derivative(&self, t: f64) -> Option<f64> {
        self.keys.first()?;
        let h = 1e-5;
        let (a, b) = (self.eval(t - h)?, self.eval(t + h)?);
        Some((b - a) / (2.0 * h))
    }
    pub fn validate(&self) -> Result<(), String> {
        for k in &self.keys {
            k.validate().map_err(|e| format!("curve '{}': {e}", self.channel))?;
        }
        for w in self.keys.windows(2) {
            if w[1].time - w[0].time <= EPS {
                return Err(format!("curve '{}': duplicate/unsorted key times", self.channel));
            }
        }
        Ok(())
    }
}

/// Cubic Bezier y at the parameter s where x(s) = t (bisection; x is
/// monotonic because handle dt was clamped into the segment).
fn bezier_value_at_time(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    t: f64,
) -> f64 {
    let cubic = |a: f64, b: f64, c: f64, d: f64, s: f64| {
        let v = 1.0 - s;
        v * v * v * a + 3.0 * v * v * s * b + 3.0 * v * s * s * c + s * s * s * d
    };
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    for _ in 0..64 {
        let mid = 0.5 * (lo + hi);
        if cubic(p0.0, p1.0, p2.0, p3.0, mid) < t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    cubic(p0.1, p1.1, p2.1, p3.1, 0.5 * (lo + hi))
}

// ------------------------------------------------------------------ Action

/// A named set of channel curves (one animation clip's data).
#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub name: String,
    pub curves: Vec<FCurve>,
}

impl Action {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), curves: Vec::new() }
    }
    /// Add or replace the curve for its channel.
    pub fn add_curve(&mut self, curve: FCurve) {
        match self.curves.iter_mut().find(|c| c.channel == curve.channel) {
            Some(c) => *c = curve,
            None => self.curves.push(curve),
        }
    }
    pub fn curve(&self, channel: &str) -> Option<&FCurve> {
        self.curves.iter().find(|c| c.channel == channel)
    }
    pub fn curve_mut(&mut self, channel: &str) -> Option<&mut FCurve> {
        self.curves.iter_mut().find(|c| c.channel == channel)
    }
    pub fn channels(&self) -> Vec<&str> {
        self.curves.iter().map(|c| c.channel.as_str()).collect()
    }
    /// Latest key time across curves (0 when empty). Clip length for NLA.
    pub fn duration(&self) -> f64 {
        self.curves
            .iter()
            .filter_map(|c| c.keys().last().map(|k| k.time))
            .fold(0.0, f64::max)
    }
    /// Sample every non-empty curve at `t` into a pose.
    pub fn sample(&self, t: f64) -> Pose {
        let mut pose = Pose::new();
        for c in &self.curves {
            if let Some(v) = c.eval(t) {
                pose.insert(c.channel.clone(), v);
            }
        }
        pose
    }
    pub fn validate(&self) -> Result<(), String> {
        for c in &self.curves {
            c.validate()?;
        }
        Ok(())
    }
}

/// Per-channel lerp of two poses (union of channels; a channel missing
/// on one side blends from/to 0). `t` is clamped to `0..=1`.
pub fn pose_blend(a: &Pose, b: &Pose, t: f64) -> Pose {
    let t = t.clamp(0.0, 1.0);
    let mut out = Pose::new();
    for (k, v) in a {
        out.insert(k.clone(), lerp(*v, b.get(k).copied().unwrap_or(0.0), t));
    }
    for (k, v) in b {
        out.entry(k.clone()).or_insert_with(|| lerp(0.0, *v, t));
    }
    out
}

// -------------------------------------------------------------- Dope sheet

/// One channel row of a dope-sheet overview.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelSummary {
    pub channel: String,
    pub key_count: usize,
    pub first_time: Option<f64>,
    pub last_time: Option<f64>,
    pub key_times: Vec<f64>,
}

/// Dope-sheet editing over an [`Action`]. Selections are
/// `(channel, [t0, t1])`; `channel: None` means every channel.
/// Move/scale/duplicate collisions: the moved/duplicated key wins and
/// replaces a retained key at (nearly) the same time.
#[derive(Debug, Clone, PartialEq)]
pub struct DopeSheet {
    pub action: Action,
}

impl DopeSheet {
    pub fn new(action: Action) -> Self {
        Self { action }
    }
    pub fn channels(&self) -> Vec<ChannelSummary> {
        self.action
            .curves
            .iter()
            .map(|c| ChannelSummary {
                channel: c.channel.clone(),
                key_count: c.keys().len(),
                first_time: c.keys().first().map(|k| k.time),
                last_time: c.keys().last().map(|k| k.time),
                key_times: c.keys().iter().map(|k| k.time).collect(),
            })
            .collect()
    }
    /// All `(channel, time)` keys inside the range, sorted by time.
    pub fn keys_in_range(&self, channel: Option<&str>, t0: f64, t1: f64) -> Vec<(String, f64)> {
        let mut out = Vec::new();
        for c in &self.action.curves {
            if channel.is_some_and(|ch| ch != c.channel) {
                continue;
            }
            for k in c.keys() {
                if k.time >= t0 - EPS && k.time <= t1 + EPS {
                    out.push((c.channel.clone(), k.time));
                }
            }
        }
        out.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        out
    }
    fn edit_selected(
        &mut self,
        channel: Option<&str>,
        t0: f64,
        t1: f64,
        mut f: impl FnMut(&Keyframe) -> Option<Keyframe>,
    ) -> usize {
        let mut count = 0;
        for c in &mut self.action.curves {
            if channel.is_some_and(|ch| ch != c.channel) {
                continue;
            }
            let mut next: Vec<Keyframe> = Vec::with_capacity(c.keys.len());
            let mut edited: Vec<Keyframe> = Vec::new();
            for k in c.keys.drain(..) {
                if k.time >= t0 - EPS && k.time <= t1 + EPS {
                    count += 1;
                    if let Some(nk) = f(&k) {
                        edited.push(nk);
                    }
                } else {
                    next.push(k);
                }
            }
            next.extend(edited); // edited keys win collisions in sort_dedupe
            c.keys = next;
            c.sort_dedupe();
        }
        count
    }
    /// Shift selected keys by `dt` seconds. Returns keys moved.
    pub fn move_keys(&mut self, channel: Option<&str>, t0: f64, t1: f64, dt: f64) -> usize {
        self.edit_selected(channel, t0, t1, |k| {
            let mut nk = *k;
            nk.time += dt;
            Some(nk)
        })
    }
    /// Retime selected keys: `time' = pivot + (time - pivot) * factor`.
    /// `factor` must be positive (0.5 = twice as fast, 2 = half speed).
    pub fn scale_keys(
        &mut self,
        channel: Option<&str>,
        t0: f64,
        t1: f64,
        pivot: f64,
        factor: f64,
    ) -> Result<usize, String> {
        finite(factor, "scale factor")?;
        if factor <= 0.0 {
            return Err(format!("scale factor must be > 0, got {factor}"));
        }
        Ok(self.edit_selected(channel, t0, t1, |k| {
            let mut nk = *k;
            nk.time = pivot + (k.time - pivot) * factor;
            nk.handle_left.0 *= factor;
            nk.handle_right.0 *= factor;
            Some(nk)
        }))
    }
    /// Delete selected keys. Returns keys deleted.
    pub fn delete_keys(&mut self, channel: Option<&str>, t0: f64, t1: f64) -> usize {
        self.edit_selected(channel, t0, t1, |_| None)
    }
    /// Copy selected keys shifted by `dt`, keeping the originals.
    /// Returns keys duplicated. Copies win collisions.
    pub fn duplicate_keys(&mut self, channel: Option<&str>, t0: f64, t1: f64, dt: f64) -> usize {
        let mut count = 0;
        for c in &mut self.action.curves {
            if channel.is_some_and(|ch| ch != c.channel) {
                continue;
            }
            let copies: Vec<Keyframe> = c
                .keys
                .iter()
                .filter(|k| k.time >= t0 - EPS && k.time <= t1 + EPS)
                .map(|k| {
                    let mut nk = *k;
                    nk.time += dt;
                    nk
                })
                .collect();
            count += copies.len();
            c.keys.extend(copies);
            c.sort_dedupe();
        }
        count
    }
}

// ------------------------------------------------------------ Graph editor

/// Graph-editor operations over an [`Action`]'s curves: direct key /
/// handle editing and smoothing. Keys are addressed by channel + time.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphEditor {
    pub action: Action,
}

impl GraphEditor {
    pub fn new(action: Action) -> Self {
        Self { action }
    }
    fn key_mut(&mut self, channel: &str, time: f64) -> Result<&mut Keyframe, String> {
        let curve = self
            .action
            .curve_mut(channel)
            .ok_or_else(|| format!("no curve for channel '{channel}'"))?;
        curve
            .keys
            .iter_mut()
            .find(|k| (k.time - time).abs() <= EPS)
            .ok_or_else(|| format!("no key on '{channel}' at t={time}"))
    }
    pub fn set_key_value(&mut self, channel: &str, time: f64, value: f64) -> Result<(), String> {
        finite(value, "key value")?;
        self.key_mut(channel, time)?.value = value;
        Ok(())
    }
    /// Move a key in time (curve re-sorts; collision replaces the other key).
    pub fn set_key_time(&mut self, channel: &str, time: f64, new_time: f64) -> Result<(), String> {
        finite(new_time, "key time")?;
        let curve = self
            .action
            .curve_mut(channel)
            .ok_or_else(|| format!("no curve for channel '{channel}'"))?;
        let mut key = curve
            .remove_key(time)
            .ok_or_else(|| format!("no key on '{channel}' at t={time}"))?;
        key.time = new_time;
        curve.insert_key(key)?;
        Ok(())
    }
    pub fn set_interp(&mut self, channel: &str, time: f64, interp: Interp) -> Result<(), String> {
        self.key_mut(channel, time)?.interp = interp;
        Ok(())
    }
    /// Set one handle offset `(dt, dv)`; also switches the segment that
    /// handle shapes to Bezier (right handle: this key's segment; left
    /// handle: the previous key's segment).
    pub fn set_handle(
        &mut self,
        channel: &str,
        time: f64,
        side: HandleSide,
        handle: (f64, f64),
    ) -> Result<(), String> {
        finite(handle.0, "handle dt")?;
        finite(handle.1, "handle dv")?;
        let curve = self
            .action
            .curve_mut(channel)
            .ok_or_else(|| format!("no curve for channel '{channel}'"))?;
        let i = curve
            .keys
            .iter()
            .position(|k| (k.time - time).abs() <= EPS)
            .ok_or_else(|| format!("no key on '{channel}' at t={time}"))?;
        match side {
            HandleSide::Right => {
                curve.keys[i].handle_right = handle;
                curve.keys[i].interp = Interp::Bezier;
            }
            HandleSide::Left => {
                curve.keys[i].handle_left = handle;
                if i > 0 {
                    curve.keys[i - 1].interp = Interp::Bezier;
                }
            }
        }
        Ok(())
    }
    /// Flatten handles (zero dv) for keys in range: ease-in/out plateaus.
    pub fn flatten_handles(&mut self, channel: &str, t0: f64, t1: f64) -> Result<usize, String> {
        let curve = self
            .action
            .curve_mut(channel)
            .ok_or_else(|| format!("no curve for channel '{channel}'"))?;
        let mut n = 0;
        for k in &mut curve.keys {
            if k.time >= t0 - EPS && k.time <= t1 + EPS {
                k.handle_left.1 = 0.0;
                k.handle_right.1 = 0.0;
                n += 1;
            }
        }
        Ok(n)
    }
    /// Auto handles for the whole curve: slope from neighbours
    /// (Catmull-Rom style), handle dt = one third of each adjacent
    /// segment, clamped so values do not overshoot neighbour values.
    /// Sets every segment to Bezier. Returns keys processed.
    pub fn auto_handles(&mut self, channel: &str) -> Result<usize, String> {
        let curve = self
            .action
            .curve_mut(channel)
            .ok_or_else(|| format!("no curve for channel '{channel}'"))?;
        let n = curve.keys.len();
        if n < 2 {
            return Ok(n);
        }
        let orig = curve.keys.clone();
        for i in 0..n {
            let prev = &orig[i.saturating_sub(1)];
            let next = &orig[(i + 1).min(n - 1)];
            let span = (next.time - prev.time).max(EPS);
            let slope = (next.value - prev.value) / span;
            let k = &mut curve.keys[i];
            k.interp = Interp::Bezier;
            if i + 1 < n {
                let dt = (orig[i + 1].time - orig[i].time) / 3.0;
                let dv = (slope * dt)
                    .clamp((orig[i + 1].value - orig[i].value).min(0.0),
                           (orig[i + 1].value - orig[i].value).max(0.0));
                k.handle_right = (dt, dv);
            }
            if i > 0 {
                let dt = (orig[i].time - orig[i - 1].time) / 3.0;
                let dv = (slope * dt)
                    .clamp((orig[i].value - orig[i - 1].value).min(0.0),
                           (orig[i].value - orig[i - 1].value).max(0.0));
                k.handle_left = (-dt, -dv);
            }
        }
        Ok(n)
    }
    /// Laplacian smoothing of key *values* in range: each interior key
    /// moves toward the mean of its neighbours by `strength` (0..=1),
    /// repeated `iterations` times. Endpoints of the whole curve and
    /// keys outside the range are untouched (but serve as neighbours).
    /// Returns keys smoothed.
    pub fn smooth_values(
        &mut self,
        channel: &str,
        t0: f64,
        t1: f64,
        strength: f64,
        iterations: usize,
    ) -> Result<usize, String> {
        finite(strength, "smooth strength")?;
        let strength = strength.clamp(0.0, 1.0);
        let curve = self
            .action
            .curve_mut(channel)
            .ok_or_else(|| format!("no curve for channel '{channel}'"))?;
        let n = curve.keys.len();
        if n < 3 {
            return Ok(0);
        }
        let mut touched = 0;
        for _ in 0..iterations {
            let values: Vec<f64> = curve.keys.iter().map(|k| k.value).collect();
            touched = 0;
            for i in 1..n - 1 {
                let t = curve.keys[i].time;
                if t >= t0 - EPS && t <= t1 + EPS {
                    let mean = 0.5 * (values[i - 1] + values[i + 1]);
                    curve.keys[i].value = lerp(values[i], mean, strength);
                    touched += 1;
                }
            }
        }
        Ok(touched)
    }
}

// ------------------------------------------------------------------ Layers

/// How a layer combines with the accumulated result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayerMode {
    /// Foundation: fills channels no earlier layer has set
    /// (blended from rest by weight). Intended as the bottom layer.
    #[default]
    Base,
    /// Adds `(sample - reference) * weight` on top of the result.
    Additive,
    /// Blends the result toward the sample by weight, replacing at 1.
    Override,
}

/// One animation layer. `reference` is the additive zero pose; channels
/// absent from it fall back to the rest pose, then to 0.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimLayer {
    pub name: String,
    pub action: Action,
    pub mode: LayerMode,
    pub weight: f64,
    pub muted: bool,
    pub time_offset: f64,
    pub reference: Pose,
}

impl AnimLayer {
    pub fn new(name: impl Into<String>, action: Action, mode: LayerMode) -> Self {
        Self {
            name: name.into(),
            action,
            mode,
            weight: 1.0,
            muted: false,
            time_offset: 0.0,
            reference: Pose::new(),
        }
    }
    pub fn with_weight(mut self, weight: f64) -> Self {
        self.weight = weight.clamp(0.0, 1.0);
        self
    }
}

/// Ordered layer stack, evaluated bottom (index 0) to top.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LayerStack {
    pub layers: Vec<AnimLayer>,
}

impl LayerStack {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn push(&mut self, layer: AnimLayer) {
        self.layers.push(layer);
    }
    pub fn layer_mut(&mut self, name: &str) -> Option<&mut AnimLayer> {
        self.layers.iter_mut().find(|l| l.name == name)
    }
    pub fn set_muted(&mut self, name: &str, muted: bool) -> Result<(), String> {
        let l = self.layer_mut(name).ok_or_else(|| format!("no layer '{name}'"))?;
        l.muted = muted;
        Ok(())
    }
    pub fn set_weight(&mut self, name: &str, weight: f64) -> Result<(), String> {
        finite(weight, "layer weight")?;
        let l = self.layer_mut(name).ok_or_else(|| format!("no layer '{name}'"))?;
        l.weight = weight.clamp(0.0, 1.0);
        Ok(())
    }
    /// Move the layer at `from` to position `to` (both clamped-checked).
    pub fn move_layer(&mut self, from: usize, to: usize) -> Result<(), String> {
        if from >= self.layers.len() || to >= self.layers.len() {
            return Err(format!(
                "layer index out of range (from {from}, to {to}, len {})",
                self.layers.len()
            ));
        }
        let layer = self.layers.remove(from);
        self.layers.insert(to, layer);
        Ok(())
    }
    pub fn order(&self) -> Vec<&str> {
        self.layers.iter().map(|l| l.name.as_str()).collect()
    }
    /// Evaluate at `t` over `rest`. Muted layers and zero weights are
    /// skipped; rest channels no layer touched pass through unchanged.
    pub fn evaluate(&self, t: f64, rest: &Pose) -> Pose {
        let mut result = Pose::new();
        for layer in &self.layers {
            if layer.muted || layer.weight <= 0.0 {
                continue;
            }
            let w = layer.weight.clamp(0.0, 1.0);
            let sample = layer.action.sample(t + layer.time_offset);
            for (ch, v) in sample {
                let rest_v = rest.get(&ch).copied().unwrap_or(0.0);
                match layer.mode {
                    LayerMode::Base => {
                        result.entry(ch).or_insert_with(|| lerp(rest_v, v, w));
                    }
                    LayerMode::Override => {
                        let cur = result.get(&ch).copied().unwrap_or(rest_v);
                        result.insert(ch, lerp(cur, v, w));
                    }
                    LayerMode::Additive => {
                        let cur = result.get(&ch).copied().unwrap_or(rest_v);
                        let reference = layer.reference.get(&ch).copied().unwrap_or(rest_v);
                        result.insert(ch, cur + (v - reference) * w);
                    }
                }
            }
        }
        for (ch, v) in rest {
            result.entry(ch.clone()).or_insert(*v);
        }
        result
    }
}

// --------------------------------------------------------------------- NLA

/// One NLA strip: an action placed on the timeline.
///
/// * `start` / `duration`: placement and length on the timeline.
/// * `clip_start`: offset into the action where playback begins.
/// * `repeat`: how many times the action plays (`1.0` once, `2.5` two
///   and a half, `f64::INFINITY` loops for the whole strip duration).
///   Playback also stops at `start + duration`, whichever comes first;
///   past the content end the strip is inactive.
/// * `speed`: time stretch — `2.0` plays twice as fast (content takes
///   half the timeline), `0.5` half speed.
/// * `blend_in` / `blend_out`: crossfade ramp durations (smoothstep
///   influence envelope) at the strip's head/tail.
/// * `weight`, `muted`: overall influence scaling / disable.
#[derive(Debug, Clone, PartialEq)]
pub struct NlaStrip {
    pub name: String,
    pub action: Action,
    pub start: f64,
    pub duration: f64,
    pub clip_start: f64,
    pub repeat: f64,
    pub speed: f64,
    pub blend_in: f64,
    pub blend_out: f64,
    pub weight: f64,
    pub muted: bool,
}

impl NlaStrip {
    pub fn new(name: impl Into<String>, action: Action, start: f64) -> Self {
        let duration = action.duration();
        Self {
            name: name.into(),
            action,
            start,
            duration,
            clip_start: 0.0,
            repeat: 1.0,
            speed: 1.0,
            blend_in: 0.0,
            blend_out: 0.0,
            weight: 1.0,
            muted: false,
        }
    }
    pub fn validate(&self) -> Result<(), String> {
        finite(self.start, "strip start")?;
        finite(self.duration, "strip duration")?;
        finite(self.clip_start, "strip clip_start")?;
        finite(self.speed, "strip speed")?;
        if self.duration < 0.0 {
            return Err(format!("strip '{}': duration < 0", self.name));
        }
        if self.speed <= 0.0 {
            return Err(format!("strip '{}': speed must be > 0", self.name));
        }
        if !(self.repeat > 0.0) {
            return Err(format!("strip '{}': repeat must be > 0", self.name));
        }
        self.action.validate()
    }
    /// Timeline length of the repeated content (may exceed `duration`).
    pub fn content_duration(&self) -> f64 {
        if self.repeat.is_infinite() {
            f64::INFINITY
        } else {
            self.repeat * self.action.duration() / self.speed
        }
    }
    /// Effective end on the timeline.
    pub fn end(&self) -> f64 {
        self.start + self.duration.min(self.content_duration())
    }
    /// Action-local time at timeline `t`, or `None` when inactive.
    /// Wraps per repeat; the exact content end holds the last value.
    pub fn clip_time(&self, t: f64) -> Option<f64> {
        if self.muted {
            return None;
        }
        let local = t - self.start;
        if local < 0.0 || t > self.end() + EPS {
            return None;
        }
        let clip_dur = self.action.duration();
        if clip_dur <= EPS {
            return Some(self.clip_start);
        }
        let played = local * self.speed; // action-seconds consumed
        let total = self.repeat * clip_dur;
        if played >= total - EPS {
            // At/past the final repeat's end: hold the clip end value
            // (only reachable at the strip end; beyond it is inactive).
            return Some(self.clip_start + clip_dur);
        }
        Some(self.clip_start + played.rem_euclid(clip_dur))
    }
    /// Crossfade/weight influence in `0..=1` at timeline `t`
    /// (0 when inactive or muted).
    pub fn influence(&self, t: f64) -> f64 {
        if self.clip_time(t).is_none() {
            return 0.0;
        }
        let mut f = self.weight.clamp(0.0, 1.0);
        if self.blend_in > EPS {
            f *= smoothstep((t - self.start) / self.blend_in);
        }
        if self.blend_out > EPS {
            f *= smoothstep((self.end() - t) / self.blend_out);
        }
        f.clamp(0.0, 1.0)
    }
    pub fn sample(&self, t: f64) -> Option<Pose> {
        self.clip_time(t).map(|ct| self.action.sample(ct))
    }
}

/// An ordered NLA track. Strips apply in order: each strip blends the
/// accumulated pose toward its own sample by its influence, so a strip
/// with `blend_in` crossfades from whatever came before (previous strip
/// or rest). Non-overlapping strips simply take over where active.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NlaTrack {
    pub strips: Vec<NlaStrip>,
}

impl NlaTrack {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn add_strip(&mut self, strip: NlaStrip) -> Result<(), String> {
        strip.validate()?;
        self.strips.push(strip);
        Ok(())
    }
    pub fn evaluate(&self, t: f64, rest: &Pose) -> Pose {
        let mut result = rest.clone();
        for strip in &self.strips {
            let f = strip.influence(t);
            if f <= 0.0 {
                continue;
            }
            if let Some(pose) = strip.sample(t) {
                for (ch, v) in pose {
                    let cur = result.get(&ch).copied().unwrap_or(0.0);
                    result.insert(ch, lerp(cur, v, f));
                }
            }
        }
        result
    }
    /// Latest strip end on the timeline (0 when empty).
    pub fn end(&self) -> f64 {
        self.strips.iter().map(|s| s.end()).fold(0.0, f64::max)
    }
}

// ------------------------------------------------------------ Pose library

/// Mirrored channel name under the documented naming heuristic, or the
/// name itself when it carries no side marker.
pub fn mirrored_channel(channel: &str) -> String {
    for (a, b) in [(".L", ".R"), ("_L", "_R"), (".left", ".right"), ("_left", "_right")] {
        if let Some(stem) = channel.strip_suffix(a) {
            return format!("{stem}{b}");
        }
        if let Some(stem) = channel.strip_suffix(b) {
            return format!("{stem}{a}");
        }
        // Side marker mid-name, e.g. "arm.L.rot.z" -> "arm.R.rot.z".
        let mid_a = format!("{a}.");
        let mid_b = format!("{b}.");
        if let Some(i) = channel.find(&mid_a) {
            return format!("{}{}.{}", &channel[..i], b, &channel[i + mid_a.len()..]);
        }
        if let Some(i) = channel.find(&mid_b) {
            return format!("{}{}.{}", &channel[..i], a, &channel[i + mid_b.len()..]);
        }
    }
    channel.to_string()
}

fn auto_flip(channel: &str) -> bool {
    channel.ends_with(".pos.x") || channel.ends_with(".rot.y") || channel.ends_with(".rot.z")
}

/// Mirror a pose with explicit sign-flip channels (matched against the
/// *source* channel name). L/R renaming always applies.
pub fn mirror_pose_with(pose: &Pose, flip_channels: &[&str]) -> Pose {
    pose.iter()
        .map(|(ch, v)| {
            let value = if flip_channels.contains(&ch.as_str()) { -*v } else { *v };
            (mirrored_channel(ch), value)
        })
        .collect()
}

/// Mirror a pose with the automatic sign rules (`.pos.x`, `.rot.y`,
/// `.rot.z` negate; see module docs — a naming heuristic).
pub fn mirror_pose(pose: &Pose) -> Pose {
    pose.iter()
        .map(|(ch, v)| (mirrored_channel(ch), if auto_flip(ch) { -*v } else { *v }))
        .collect()
}

/// Named pose store with blending and mirroring.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PoseLibrary {
    poses: BTreeMap<String, Pose>,
}

impl PoseLibrary {
    pub fn new() -> Self {
        Self::default()
    }
    /// Save (overwrite) a pose. Returns true when it replaced one.
    pub fn save(&mut self, name: impl Into<String>, pose: Pose) -> bool {
        self.poses.insert(name.into(), pose).is_some()
    }
    /// Capture an action's pose at `t` under `name`.
    pub fn capture(&mut self, name: impl Into<String>, action: &Action, t: f64) -> bool {
        self.save(name, action.sample(t))
    }
    pub fn get(&self, name: &str) -> Option<&Pose> {
        self.poses.get(name)
    }
    /// Restore a copy of a saved pose.
    pub fn restore(&self, name: &str) -> Option<Pose> {
        self.poses.get(name).cloned()
    }
    pub fn remove(&mut self, name: &str) -> Option<Pose> {
        self.poses.remove(name)
    }
    pub fn names(&self) -> Vec<&str> {
        self.poses.keys().map(|s| s.as_str()).collect()
    }
    pub fn len(&self) -> usize {
        self.poses.len()
    }
    pub fn is_empty(&self) -> bool {
        self.poses.is_empty()
    }
    /// Blend two saved poses (`t` clamped). `None` if either is missing.
    pub fn blend(&self, a: &str, b: &str, t: f64) -> Option<Pose> {
        Some(pose_blend(self.poses.get(a)?, self.poses.get(b)?, t))
    }
    /// Blend a current pose toward a saved pose by `t`.
    pub fn apply_blend(&self, current: &Pose, name: &str, t: f64) -> Option<Pose> {
        Some(pose_blend(current, self.poses.get(name)?, t))
    }
    /// Mirrored copy of a saved pose (automatic sign rules).
    pub fn mirrored(&self, name: &str) -> Option<Pose> {
        self.poses.get(name).map(mirror_pose)
    }
}

// ------------------------------------------- Motion trails / onion skinning

/// One sampled point of a motion trail.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrailSample {
    pub time: f64,
    pub position: [f64; 3],
    /// Finite-difference velocity (units/second); zero for a lone sample.
    pub velocity: [f64; 3],
    pub speed: f64,
}

fn trail_from_positions(times: &[f64], positions: &[[f64; 3]]) -> Vec<TrailSample> {
    let n = times.len();
    (0..n)
        .map(|i| {
            let velocity = if n < 2 {
                [0.0; 3]
            } else if i == 0 {
                let dt = (times[1] - times[0]).max(EPS);
                std::array::from_fn(|a| (positions[1][a] - positions[0][a]) / dt)
            } else if i == n - 1 {
                let dt = (times[n - 1] - times[n - 2]).max(EPS);
                std::array::from_fn(|a| (positions[n - 1][a] - positions[n - 2][a]) / dt)
            } else {
                let dt = (times[i + 1] - times[i - 1]).max(EPS);
                std::array::from_fn(|a| (positions[i + 1][a] - positions[i - 1][a]) / dt)
            };
            let speed = velocity.iter().map(|v| v * v).sum::<f64>().sqrt();
            TrailSample { time: times[i], position: positions[i], velocity, speed }
        })
        .collect()
}

/// Motion trail from any position function (e.g. an FK joint lookup):
/// `steps + 1` evenly spaced samples over `[t0, t1]` inclusive.
pub fn motion_trail_fn(
    t0: f64,
    t1: f64,
    steps: usize,
    position: impl Fn(f64) -> [f64; 3],
) -> Result<Vec<TrailSample>, String> {
    finite(t0, "trail start")?;
    finite(t1, "trail end")?;
    if steps == 0 {
        return Err("trail steps must be >= 1".into());
    }
    let times: Vec<f64> = (0..=steps).map(|i| lerp(t0, t1, i as f64 / steps as f64)).collect();
    let positions: Vec<[f64; 3]> = times.iter().map(|&t| position(t)).collect();
    Ok(trail_from_positions(&times, &positions))
}

/// Motion trail of a 3-channel position (`channels` = x/y/z channel
/// names) from an action. Missing channels read as 0.
pub fn motion_trail(
    action: &Action,
    channels: [&str; 3],
    t0: f64,
    t1: f64,
    steps: usize,
) -> Result<Vec<TrailSample>, String> {
    motion_trail_fn(t0, t1, steps, |t| {
        let pose = action.sample(t);
        std::array::from_fn(|a| pose.get(channels[a]).copied().unwrap_or(0.0))
    })
}

/// One onion-skin ghost frame.
#[derive(Debug, Clone, PartialEq)]
pub struct OnionFrame {
    pub time: f64,
    /// Signed offset from the current time (negative = past).
    pub offset: f64,
    pub pose: Pose,
    /// Suggested ghost opacity: 1 at offset 0, decaying with |offset|
    /// relative to the largest requested offset (min 0.08 when nonzero).
    pub alpha: f64,
}

/// Onion skins of an action around time `t` at the given offsets
/// (seconds; e.g. `[-0.2, -0.1, 0.0, 0.1, 0.2]`), in input order.
pub fn onion_skin(action: &Action, t: f64, offsets: &[f64]) -> Vec<OnionFrame> {
    let max_off = offsets.iter().map(|o| o.abs()).fold(0.0, f64::max);
    offsets
        .iter()
        .map(|&offset| {
            let alpha = if offset == 0.0 {
                1.0
            } else if max_off <= EPS {
                0.5
            } else {
                (1.0 - 0.75 * offset.abs() / max_off).max(0.08)
            };
            OnionFrame { time: t + offset, offset, pose: action.sample(t + offset), alpha }
        })
        .collect()
}

/// Onion-skin positions of a 3-channel point (for trail-style ghosts).
pub fn onion_positions(
    action: &Action,
    channels: [&str; 3],
    t: f64,
    offsets: &[f64],
) -> Vec<(f64, [f64; 3], f64)> {
    onion_skin(action, t, offsets)
        .into_iter()
        .map(|f| {
            let pos = std::array::from_fn(|a| f.pose.get(channels[a]).copied().unwrap_or(0.0));
            (f.time, pos, f.alpha)
        })
        .collect()
}

// ------------------------------------------------------- Temporal inspection

/// Contact-sheet request: which frames of `[start, end]` at `fps` to
/// render for visual inspection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContactSheetSpec {
    pub start: f64,
    pub end: f64,
    pub fps: f64,
    /// Hard cap on selected frames (stride grows to respect it).
    pub max_frames: usize,
    /// Also include frames nearest to keyframe times (within range).
    pub include_keyframes: bool,
}

impl Default for ContactSheetSpec {
    fn default() -> Self {
        Self { start: 0.0, end: 1.0, fps: 24.0, max_frames: 24, include_keyframes: false }
    }
}

/// One selected contact-sheet cell.
#[derive(Debug, Clone, PartialEq)]
pub struct ContactFrame {
    pub index: usize,
    pub frame: i64,
    pub time: f64,
    pub label: String,
    /// True when this frame was pulled in by a keyframe, not the stride.
    pub from_keyframe: bool,
}

/// Contact-sheet metadata: selected frames plus a suggested grid.
#[derive(Debug, Clone, PartialEq)]
pub struct ContactSheet {
    pub frames: Vec<ContactFrame>,
    pub fps: f64,
    pub start: f64,
    pub end: f64,
    pub columns: usize,
    pub rows: usize,
}

/// Evenly spaced frame numbers in `[start, end]` at `fps`, stepping
/// `step_frames`, always including the first and last frame.
pub fn select_frames(start: f64, end: f64, fps: f64, step_frames: usize) -> Result<Vec<i64>, String> {
    finite(start, "start")?;
    finite(end, "end")?;
    finite(fps, "fps")?;
    if fps <= 0.0 {
        return Err(format!("fps must be > 0, got {fps}"));
    }
    if end < start {
        return Err(format!("end {end} < start {start}"));
    }
    let first = (start * fps).round() as i64;
    let last = (end * fps).round() as i64;
    let step = step_frames.max(1) as i64;
    let mut out: Vec<i64> = (first..=last).step_by(step as usize).collect();
    if out.last() != Some(&last) {
        out.push(last);
    }
    Ok(out)
}

/// Build contact-sheet metadata. Stride is chosen so the even selection
/// fits `max_frames`; keyframe frames (when requested and an action is
/// given) are merged in, and if the merge exceeds the cap the stride
/// frames are thinned first (keyframe frames and the ends are kept).
pub fn contact_sheet(action: Option<&Action>, spec: ContactSheetSpec) -> Result<ContactSheet, String> {
    if spec.max_frames == 0 {
        return Err("max_frames must be >= 1".into());
    }
    let all = select_frames(spec.start, spec.end, spec.fps, 1)?;
    let total = all.len();
    // Smallest stride whose selection (incl. forced last frame) fits.
    let mut stride = 1usize;
    while select_frames(spec.start, spec.end, spec.fps, stride)?.len() > spec.max_frames {
        stride += 1;
        if stride > total.max(1) {
            break;
        }
    }
    let mut chosen: Vec<(i64, bool)> =
        select_frames(spec.start, spec.end, spec.fps, stride)?.into_iter().map(|f| (f, false)).collect();
    if spec.include_keyframes {
        if let Some(action) = action {
            for curve in &action.curves {
                for k in curve.keys() {
                    if k.time >= spec.start - EPS && k.time <= spec.end + EPS {
                        let f = (k.time * spec.fps).round() as i64;
                        match chosen.iter_mut().find(|(cf, _)| *cf == f) {
                            Some(entry) => entry.1 = true,
                            None => chosen.push((f, true)),
                        }
                    }
                }
            }
            chosen.sort_by_key(|(f, _)| *f);
            // Thin stride frames (not ends, not keyframes) until it fits.
            while chosen.len() > spec.max_frames {
                let victim = (1..chosen.len().saturating_sub(1))
                    .find(|&i| !chosen[i].1);
                match victim {
                    Some(i) => {
                        chosen.remove(i);
                    }
                    None => break, // only keyframes/ends left; cap yields
                }
            }
        }
    }
    let frames: Vec<ContactFrame> = chosen
        .iter()
        .enumerate()
        .map(|(index, &(frame, from_keyframe))| {
            let time = frame as f64 / spec.fps;
            ContactFrame {
                index,
                frame,
                time,
                label: format!("f{frame} t={time:.3}s"),
                from_keyframe,
            }
        })
        .collect();
    let columns = (frames.len() as f64).sqrt().ceil().max(1.0) as usize;
    let rows = frames.len().div_ceil(columns.max(1));
    Ok(ContactSheet { frames, fps: spec.fps, start: spec.start, end: spec.end, columns, rows })
}

// --------------------------------------------------------- Defect detection

/// How solid a defect report is (see module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// Arithmetic fact given the input samples/geometry and threshold.
    Proven,
    /// Inference about intent/contact/body shape; needs human review.
    Heuristic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefectKind {
    PositionJump,
    VelocitySpike,
    FootSlide,
    SpherePenetration,
}

/// One detected defect. `magnitude` is in the natural unit of the kind:
/// jump distance, spike speed, slide distance, penetration depth.
#[derive(Debug, Clone, PartialEq)]
pub struct Defect {
    pub kind: DefectKind,
    pub subject: String,
    pub time: f64,
    pub magnitude: f64,
    pub evidence: Evidence,
    pub detail: String,
}

/// A sampled 3D path point (Z-up, matching the rest of sculta-core).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathSample {
    pub time: f64,
    pub position: [f64; 3],
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>().sqrt()
}
fn sorted_path(path: &[PathSample]) -> Vec<PathSample> {
    let mut p = path.to_vec();
    p.sort_by(|a, b| a.time.partial_cmp(&b.time).unwrap_or(std::cmp::Ordering::Equal));
    p
}

/// Position jumps: consecutive samples whose implied speed exceeds
/// `max_speed` (units/second). Proven relative to the samples and the
/// caller's threshold — whether that speed is wrong is the caller's call.
pub fn detect_position_jumps(path: &[PathSample], subject: &str, max_speed: f64) -> Vec<Defect> {
    let p = sorted_path(path);
    let mut out = Vec::new();
    for w in p.windows(2) {
        let dt = w[1].time - w[0].time;
        let d = dist(w[0].position, w[1].position);
        if dt <= EPS {
            if d > EPS {
                out.push(Defect {
                    kind: DefectKind::PositionJump,
                    subject: subject.to_string(),
                    time: w[1].time,
                    magnitude: d,
                    evidence: Evidence::Proven,
                    detail: format!("moved {d:.4} in zero time"),
                });
            }
            continue;
        }
        let speed = d / dt;
        if speed > max_speed {
            out.push(Defect {
                kind: DefectKind::PositionJump,
                subject: subject.to_string(),
                time: w[1].time,
                magnitude: d,
                evidence: Evidence::Proven,
                detail: format!("speed {speed:.3}/s over dt={dt:.4}s exceeds max {max_speed:.3}/s"),
            });
        }
    }
    out
}

/// Velocity spikes: segment speeds that are outliers against the path's
/// own median speed (`speed > median * ratio` and `speed > min_speed`).
/// Heuristic — a spike may be an intentional snap.
pub fn detect_velocity_spikes(
    path: &[PathSample],
    subject: &str,
    ratio: f64,
    min_speed: f64,
) -> Vec<Defect> {
    let p = sorted_path(path);
    let speeds: Vec<(f64, f64)> = p
        .windows(2)
        .filter_map(|w| {
            let dt = w[1].time - w[0].time;
            (dt > EPS).then(|| (w[1].time, dist(w[0].position, w[1].position) / dt))
        })
        .collect();
    if speeds.len() < 3 {
        return Vec::new();
    }
    let mut sorted: Vec<f64> = speeds.iter().map(|s| s.1).collect();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = sorted[sorted.len() / 2];
    speeds
        .iter()
        .filter(|(_, s)| *s > median * ratio && *s > min_speed)
        .map(|(t, s)| Defect {
            kind: DefectKind::VelocitySpike,
            subject: subject.to_string(),
            time: *t,
            magnitude: *s,
            evidence: Evidence::Heuristic,
            detail: format!("speed {s:.3}/s vs median {median:.3}/s (ratio {ratio:.2})"),
        })
        .collect()
}

/// Discontinuities baked into a curve: constant-interp segments whose
/// next key has a different value (an instantaneous jump at that key).
/// Proven from the curve data alone.
pub fn detect_curve_jumps(curve: &FCurve, min_jump: f64) -> Vec<Defect> {
    curve
        .keys()
        .windows(2)
        .filter(|w| w[0].interp == Interp::Constant)
        .filter_map(|w| {
            let d = (w[1].value - w[0].value).abs();
            (d > min_jump).then(|| Defect {
                kind: DefectKind::PositionJump,
                subject: curve.channel.clone(),
                time: w[1].time,
                magnitude: d,
                evidence: Evidence::Proven,
                detail: format!("constant segment jumps {} -> {} at t={}", w[0].value, w[1].value, w[1].time),
            })
        })
        .collect()
}

/// Approximate foot sliding: horizontal (XY) travel while the foot is at
/// ground level (`z <= ground_z + height_eps`, Z-up). Consecutive
/// grounded samples accumulate into one slide event; events shorter
/// than `min_slide` are ignored. Heuristic: contact is inferred from
/// height alone (no contact flags / IK / ground mesh).
pub fn detect_foot_slide(
    path: &[PathSample],
    subject: &str,
    ground_z: f64,
    height_eps: f64,
    min_slide: f64,
) -> Vec<Defect> {
    let p = sorted_path(path);
    let grounded = |s: &PathSample| s.position[2] <= ground_z + height_eps;
    let mut out = Vec::new();
    let mut slide = 0.0;
    let mut slide_start = 0.0;
    let mut in_slide = false;
    let flush = |out: &mut Vec<Defect>, slide: f64, start: f64| {
        if slide > min_slide {
            out.push(Defect {
                kind: DefectKind::FootSlide,
                subject: subject.to_string(),
                time: start,
                magnitude: slide,
                evidence: Evidence::Heuristic,
                detail: format!("foot travelled {slide:.4} horizontally at ground level from t={start:.3}"),
            });
        }
    };
    for w in p.windows(2) {
        if grounded(&w[0]) && grounded(&w[1]) {
            if !in_slide {
                in_slide = true;
                slide_start = w[0].time;
                slide = 0.0;
            }
            let dx = w[1].position[0] - w[0].position[0];
            let dy = w[1].position[1] - w[0].position[1];
            slide += (dx * dx + dy * dy).sqrt();
        } else if in_slide {
            flush(&mut out, slide, slide_start);
            in_slide = false;
        }
    }
    if in_slide {
        flush(&mut out, slide, slide_start);
    }
    out
}

/// A bounding-sphere proxy for a body part.
#[derive(Debug, Clone, PartialEq)]
pub struct Sphere {
    pub name: String,
    pub center: [f64; 3],
    pub radius: f64,
}

/// Approximate penetration between sphere proxies: pairs whose overlap
/// depth exceeds `min_depth`. Depth is exact for the spheres; that the
/// real bodies penetrate is heuristic (spheres over-approximate).
pub fn detect_sphere_penetration(spheres: &[Sphere], time: f64, min_depth: f64) -> Vec<Defect> {
    let mut out = Vec::new();
    for i in 0..spheres.len() {
        for j in i + 1..spheres.len() {
            let (a, b) = (&spheres[i], &spheres[j]);
            let depth = a.radius + b.radius - dist(a.center, b.center);
            if depth > min_depth {
                out.push(Defect {
                    kind: DefectKind::SpherePenetration,
                    subject: format!("{} vs {}", a.name, b.name),
                    time,
                    magnitude: depth,
                    evidence: Evidence::Heuristic,
                    detail: format!(
                        "sphere overlap depth {depth:.4} (r {} + {} , centre dist {:.4})",
                        a.radius,
                        b.radius,
                        dist(a.center, b.center)
                    ),
                });
            }
        }
    }
    out
}

// ------------------------------------------------------------------- Tests

#[cfg(test)]
mod tests {
    use super::*;

    fn curve(channel: &str, keys: &[(f64, f64)]) -> FCurve {
        FCurve::from_keys(channel, keys.iter().map(|&(t, v)| Keyframe::new(t, v)).collect()).unwrap()
    }
    fn action_x() -> Action {
        let mut a = Action::new("move");
        a.add_curve(curve("hip.pos.x", &[(0.0, 0.0), (2.0, 4.0)]));
        a
    }
    fn approx(a: f64, b: f64, eps: f64) {
        assert!((a - b).abs() <= eps, "expected {b}, got {a}");
    }

    #[test]
    fn fcurve_linear_hold_and_replace() {
        let mut c = curve("x", &[(1.0, 10.0), (3.0, 20.0)]);
        approx(c.eval(0.0).unwrap(), 10.0, 1e-12); // hold before
        approx(c.eval(2.0).unwrap(), 15.0, 1e-12);
        approx(c.eval(99.0).unwrap(), 20.0, 1e-12); // hold after
        approx(c.derivative(2.0).unwrap(), 5.0, 1e-4);
        // Insert unsorted + replace same time.
        c.insert_key(Keyframe::new(0.0, 0.0)).unwrap();
        c.insert_key(Keyframe::new(1.0, 11.0)).unwrap();
        assert_eq!(c.keys().len(), 3);
        approx(c.eval(1.0).unwrap(), 11.0, 1e-12);
        assert!(FCurve::new("empty").eval(0.0).is_none());
        assert!(c.insert_key(Keyframe::new(f64::NAN, 0.0)).is_err());
    }

    #[test]
    fn fcurve_constant_steps_at_next_key() {
        let c = FCurve::from_keys("x", vec![
            Keyframe::new(0.0, 1.0).with_interp(Interp::Constant),
            Keyframe::new(1.0, 5.0),
            Keyframe::new(2.0, 9.0),
        ])
        .unwrap();
        approx(c.eval(0.999).unwrap(), 1.0, 1e-12);
        approx(c.eval(1.0).unwrap(), 5.0, 1e-12);
        approx(c.eval(1.5).unwrap(), 7.0, 1e-12); // linear after
    }

    #[test]
    fn fcurve_bezier_handles_shape_ease() {
        // Symmetric ease-in-out: handles pull value low early, high late.
        let c = FCurve::from_keys("x", vec![
            Keyframe::new(0.0, 0.0)
                .with_interp(Interp::Bezier)
                .with_handles((-0.5, 0.0), (0.5, 0.0)),
            Keyframe::new(2.0, 2.0).with_handles((-0.5, 0.0), (0.5, 0.0)),
        ])
        .unwrap();
        approx(c.eval(0.0).unwrap(), 0.0, 1e-9);
        approx(c.eval(1.0).unwrap(), 1.0, 1e-9); // symmetry midpoint
        approx(c.eval(2.0).unwrap(), 2.0, 1e-9);
        assert!(c.eval(0.5).unwrap() < 0.5, "ease-in start: {}", c.eval(0.5).unwrap());
        assert!(c.eval(1.5).unwrap() > 1.5, "ease-out end: {}", c.eval(1.5).unwrap());
        // Monotonic over the segment.
        let mut prev = -1.0;
        for i in 0..=20 {
            let v = c.eval(i as f64 / 10.0).unwrap();
            assert!(v >= prev - 1e-12);
            prev = v;
        }
    }

    #[test]
    fn action_sample_and_duration() {
        let mut a = action_x();
        a.add_curve(curve("hip.pos.z", &[(0.0, 1.0), (1.0, 1.0)]));
        approx(a.duration(), 2.0, 1e-12);
        let pose = a.sample(1.0);
        approx(pose["hip.pos.x"], 2.0, 1e-12);
        approx(pose["hip.pos.z"], 1.0, 1e-12);
        assert_eq!(a.channels().len(), 2);
    }

    #[test]
    fn dope_sheet_overview_and_range() {
        let mut a = action_x();
        a.add_curve(curve("arm.L.rot.z", &[(0.5, 0.0), (1.5, 1.0)]));
        let ds = DopeSheet::new(a);
        let chans = ds.channels();
        assert_eq!(chans.len(), 2);
        assert_eq!(chans[0].key_count, 2);
        assert_eq!(chans[0].key_times, vec![0.0, 2.0]);
        let in_range = ds.keys_in_range(None, 0.4, 1.6);
        assert_eq!(in_range.len(), 2);
        assert_eq!(ds.keys_in_range(Some("hip.pos.x"), 0.0, 10.0).len(), 2);
    }

    #[test]
    fn dope_move_scale_delete_duplicate() {
        let mut ds = DopeSheet::new(action_x());
        assert_eq!(ds.move_keys(Some("hip.pos.x"), 1.5, 2.5, 1.0), 1);
        assert_eq!(ds.action.curve("hip.pos.x").unwrap().keys()[1].time, 3.0);
        // Scale about pivot 0 by 0.5: times 0,3 -> 0,1.5.
        assert_eq!(ds.scale_keys(None, 0.0, 10.0, 0.0, 0.5).unwrap(), 2);
        approx(ds.action.duration(), 1.5, 1e-12);
        assert!(ds.scale_keys(None, 0.0, 1.0, 0.0, 0.0).is_err());
        // Duplicate the first key +0.25, then delete the copy.
        assert_eq!(ds.duplicate_keys(None, 0.0, 0.0, 0.25), 1);
        assert_eq!(ds.action.curve("hip.pos.x").unwrap().keys().len(), 3);
        assert_eq!(ds.delete_keys(None, 0.2, 0.3), 1);
        assert_eq!(ds.action.curve("hip.pos.x").unwrap().keys().len(), 2);
        // Moving onto an existing key replaces it (moved key wins).
        assert_eq!(ds.move_keys(None, 1.5, 1.5, -1.5), 1);
        let keys = ds.action.curve("hip.pos.x").unwrap().keys();
        assert_eq!(keys.len(), 1);
        approx(keys[0].value, 4.0, 1e-12);
    }

    #[test]
    fn graph_editor_value_time_interp_handle() {
        let mut ge = GraphEditor::new(action_x());
        ge.set_key_value("hip.pos.x", 2.0, 8.0).unwrap();
        approx(ge.action.sample(1.0)["hip.pos.x"], 4.0, 1e-12);
        ge.set_key_time("hip.pos.x", 2.0, 4.0).unwrap();
        approx(ge.action.sample(2.0)["hip.pos.x"], 4.0, 1e-12);
        ge.set_interp("hip.pos.x", 0.0, Interp::Constant).unwrap();
        approx(ge.action.sample(2.0)["hip.pos.x"], 0.0, 1e-12);
        // Setting a right handle switches the segment to Bezier.
        ge.set_handle("hip.pos.x", 0.0, HandleSide::Right, (2.0, 0.0)).unwrap();
        let k = ge.action.curve("hip.pos.x").unwrap().keys()[0];
        assert_eq!(k.interp, Interp::Bezier);
        assert!(ge.action.sample(1.0)["hip.pos.x"] < 2.0); // slow start
        assert!(ge.set_key_value("nope", 0.0, 1.0).is_err());
        assert!(ge.set_key_value("hip.pos.x", 9.0, 1.0).is_err());
    }

    #[test]
    fn graph_auto_handles_and_flatten() {
        let mut a = Action::new("a");
        a.add_curve(curve("x", &[(0.0, 0.0), (1.0, 1.0), (2.0, 1.0), (3.0, 2.0)]));
        let mut ge = GraphEditor::new(a);
        assert_eq!(ge.auto_handles("x").unwrap(), 4);
        // Auto curve still passes through keys and stays in value range.
        for (t, v) in [(0.0, 0.0), (1.0, 1.0), (2.0, 1.0), (3.0, 2.0)] {
            approx(ge.action.sample(t)["x"], v, 1e-9);
        }
        for i in 0..=30 {
            let v = ge.action.sample(i as f64 / 10.0)["x"];
            assert!((-0.01..=2.01).contains(&v), "overshoot {v}");
        }
        assert_eq!(ge.flatten_handles("x", 0.0, 3.0).unwrap(), 4);
        assert!(ge.action.curve("x").unwrap().keys().iter().all(|k| k.handle_right.1 == 0.0));
    }

    #[test]
    fn graph_smooth_reduces_spike() {
        let mut a = Action::new("a");
        a.add_curve(curve("x", &[(0.0, 0.0), (1.0, 0.0), (2.0, 10.0), (3.0, 0.0), (4.0, 0.0)]));
        let mut ge = GraphEditor::new(a);
        assert_eq!(ge.smooth_values("x", 0.0, 4.0, 1.0, 1).unwrap(), 3);
        let keys = ge.action.curve("x").unwrap().keys();
        approx(keys[2].value, 0.0, 1e-12); // spike averaged away
        approx(keys[0].value, 0.0, 1e-12); // endpoint untouched
        approx(keys[4].value, 0.0, 1e-12);
    }

    #[test]
    fn layers_base_additive_override_mute_weight_order() {
        let rest: Pose = [("x".into(), 0.0), ("y".into(), 7.0)].into_iter().collect();
        let mut base = Action::new("base");
        base.add_curve(curve("x", &[(0.0, 10.0), (1.0, 10.0)]));
        let mut add = Action::new("add");
        add.add_curve(curve("x", &[(0.0, 3.0), (1.0, 3.0)]));
        let mut over = Action::new("over");
        over.add_curve(curve("x", &[(0.0, 100.0), (1.0, 100.0)]));

        let mut stack = LayerStack::new();
        stack.push(AnimLayer::new("base", base, LayerMode::Base));
        let mut add_layer = AnimLayer::new("add", add, LayerMode::Additive).with_weight(0.5);
        add_layer.reference.insert("x".into(), 1.0); // delta = 3-1 = 2, *0.5 = +1
        stack.push(add_layer);
        approx(stack.evaluate(0.0, &rest)["x"], 11.0, 1e-12);
        approx(stack.evaluate(0.0, &rest)["y"], 7.0, 1e-12); // rest passes through

        stack.push(AnimLayer::new("over", over, LayerMode::Override).with_weight(0.5));
        approx(stack.evaluate(0.0, &rest)["x"], 55.5, 1e-12); // lerp(11,100,.5)
        stack.set_muted("over", true).unwrap();
        approx(stack.evaluate(0.0, &rest)["x"], 11.0, 1e-12);
        stack.set_weight("add", 0.0).unwrap();
        approx(stack.evaluate(0.0, &rest)["x"], 10.0, 1e-12);

        // Reorder: override (unmuted, full) below base -> base only fills
        // unset channels, so x stays at the override value.
        stack.set_muted("over", false).unwrap();
        stack.set_weight("over", 1.0).unwrap();
        stack.move_layer(2, 0).unwrap();
        assert_eq!(stack.order(), vec!["over", "base", "add"]);
        approx(stack.evaluate(0.0, &rest)["x"], 100.0, 1e-12);
        assert!(stack.move_layer(0, 9).is_err());
        assert!(stack.set_muted("nope", true).is_err());
    }

    #[test]
    fn nla_strip_repeat_and_stretch() {
        let mut strip = NlaStrip::new("s", action_x(), 10.0); // clip 0..2, x 0->4
        strip.repeat = 3.0;
        strip.duration = 100.0;
        approx(strip.end(), 16.0, 1e-12); // 3 repeats * 2s
        approx(strip.clip_time(11.0).unwrap(), 1.0, 1e-12);
        approx(strip.clip_time(13.0).unwrap(), 1.0, 1e-12); // second repeat
        approx(strip.sample(13.0).unwrap()["hip.pos.x"], 2.0, 1e-12);
        assert!(strip.clip_time(9.0).is_none());
        assert!(strip.clip_time(17.0).is_none());
        // Time stretch: speed 2 halves content length.
        strip.speed = 2.0;
        approx(strip.end(), 13.0, 1e-12);
        approx(strip.clip_time(10.5).unwrap(), 1.0, 1e-12);
        // Fractional repeat ends mid-clip.
        strip.speed = 1.0;
        strip.repeat = 1.5;
        approx(strip.end(), 13.0, 1e-12);
        approx(strip.clip_time(12.5).unwrap(), 0.5, 1e-12);
        // Infinite repeat bounded by strip duration.
        strip.repeat = f64::INFINITY;
        strip.duration = 5.0;
        approx(strip.end(), 15.0, 1e-12);
        approx(strip.clip_time(14.5).unwrap(), 0.5, 1e-12);
    }

    #[test]
    fn nla_crossfade_blends_strips() {
        let rest: Pose = [("x".into(), 0.0)].into_iter().collect();
        let mk = |name: &str, v: f64, start: f64| {
            let mut a = Action::new(name);
            a.add_curve(curve("x", &[(0.0, v), (2.0, v)]));
            NlaStrip::new(name, a, start)
        };
        let mut track = NlaTrack::new();
        track.add_strip(mk("a", 0.0, 0.0)).unwrap();
        let mut b = mk("b", 10.0, 1.0);
        b.blend_in = 2.0; // crossfade 1..3 over strip a
        track.add_strip(b).unwrap();
        approx(track.evaluate(0.5, &rest)["x"], 0.0, 1e-12);
        // t=2: b influence smoothstep(0.5)=0.5 -> halfway 0->10.
        approx(track.evaluate(2.0, &rest)["x"], 5.0, 1e-12);
        approx(track.evaluate(3.0, &rest)["x"], 10.0, 1e-12);
        // Blend-out returns toward rest after the strip.
        let mut track2 = NlaTrack::new();
        let mut c = mk("c", 10.0, 0.0);
        c.blend_out = 1.0;
        track2.add_strip(c).unwrap();
        approx(track2.evaluate(1.5, &rest)["x"], 5.0, 1e-12);
        approx(track2.evaluate(5.0, &rest)["x"], 0.0, 1e-12); // inactive -> rest
    }

    #[test]
    fn pose_library_save_restore_blend_capture() {
        let mut lib = PoseLibrary::new();
        let p1: Pose = [("x".into(), 0.0)].into_iter().collect();
        assert!(!lib.save("stand", p1));
        assert!(lib.save("stand", [("x".into(), 2.0)].into_iter().collect()));
        lib.capture("mid", &action_x(), 1.0);
        approx(lib.restore("mid").unwrap()["hip.pos.x"], 2.0, 1e-12);
        let blended = lib.blend("stand", "mid", 0.5).unwrap();
        approx(blended["x"], 1.0, 1e-12);
        assert!(lib.blend("stand", "nope", 0.5).is_none());
        assert_eq!(lib.names(), vec!["mid", "stand"]);
        assert!(lib.remove("mid").is_some());
        assert_eq!(lib.len(), 1);
    }

    #[test]
    fn pose_mirror_swaps_sides_and_flips() {
        let pose: Pose = [
            ("arm.L.rot.z".into(), 0.5),
            ("arm.R.rot.z".into(), -0.2),
            ("hip.pos.x".into(), 1.0),
            ("hip.pos.z".into(), 2.0),
            ("head.rot.x".into(), 0.3),
        ]
        .into_iter()
        .collect();
        let m = mirror_pose(&pose);
        approx(m["arm.R.rot.z"], -0.5, 1e-12); // from L, rot.z flips
        approx(m["arm.L.rot.z"], 0.2, 1e-12); // from R, flipped
        approx(m["hip.pos.x"], -1.0, 1e-12);
        approx(m["hip.pos.z"], 2.0, 1e-12);
        approx(m["head.rot.x"], 0.3, 1e-12); // rot.x does not flip
        // Double mirror is identity.
        assert_eq!(mirror_pose(&m), pose);
        assert_eq!(mirrored_channel("leg_L"), "leg_R");
        assert_eq!(mirrored_channel("spine"), "spine");
        // Library mirror + explicit flips.
        let mut lib = PoseLibrary::new();
        lib.save("p", pose.clone());
        assert_eq!(lib.mirrored("p").unwrap(), m);
        let explicit = mirror_pose_with(&pose, &["head.rot.x"]);
        approx(explicit["head.rot.x"], -0.3, 1e-12);
        approx(explicit["hip.pos.x"], 1.0, 1e-12); // not in flip list
    }

    #[test]
    fn motion_trail_positions_and_velocity() {
        let mut a = Action::new("a");
        a.add_curve(curve("p.x", &[(0.0, 0.0), (2.0, 4.0)]));
        a.add_curve(curve("p.z", &[(0.0, 1.0), (2.0, 1.0)]));
        let trail = motion_trail(&a, ["p.x", "p.y", "p.z"], 0.0, 2.0, 4).unwrap();
        assert_eq!(trail.len(), 5);
        approx(trail[2].position[0], 2.0, 1e-12);
        approx(trail[2].position[2], 1.0, 1e-12);
        approx(trail[2].velocity[0], 2.0, 1e-9);
        approx(trail[2].speed, 2.0, 1e-9);
        assert!(motion_trail(&a, ["p.x", "p.y", "p.z"], 0.0, 2.0, 0).is_err());
        // Closure form (FK-style).
        let t2 = motion_trail_fn(0.0, 1.0, 2, |t| [t * t, 0.0, 0.0]).unwrap();
        approx(t2[1].position[0], 0.25, 1e-12);
        approx(t2[1].velocity[0], 1.0, 1e-9); // central diff of t^2 at .5
    }

    #[test]
    fn onion_skin_offsets_and_alpha() {
        let frames = onion_skin(&action_x(), 1.0, &[-1.0, -0.5, 0.0, 0.5, 1.0]);
        assert_eq!(frames.len(), 5);
        approx(frames[2].alpha, 1.0, 1e-12);
        approx(frames[2].pose["hip.pos.x"], 2.0, 1e-12);
        approx(frames[0].pose["hip.pos.x"], 0.0, 1e-12);
        approx(frames[4].pose["hip.pos.x"], 4.0, 1e-12);
        assert!(frames[0].alpha < frames[1].alpha && frames[1].alpha < 1.0);
        approx(frames[0].alpha, frames[4].alpha, 1e-12); // symmetric decay
        let pos = onion_positions(&action_x(), ["hip.pos.x", "y", "z"], 1.0, &[0.0]);
        approx(pos[0].1[0], 2.0, 1e-12);
    }

    #[test]
    fn contact_sheet_stride_cap_and_keyframes() {
        assert_eq!(select_frames(0.0, 1.0, 24.0, 6).unwrap(), vec![0, 6, 12, 18, 24]);
        assert!(select_frames(0.0, 1.0, 0.0, 1).is_err());
        let spec = ContactSheetSpec { start: 0.0, end: 4.0, fps: 24.0, max_frames: 9, ..Default::default() };
        let sheet = contact_sheet(None, spec).unwrap();
        assert!(sheet.frames.len() <= 9);
        assert_eq!(sheet.frames.first().unwrap().frame, 0);
        assert_eq!(sheet.frames.last().unwrap().frame, 96);
        assert_eq!(sheet.columns * sheet.rows >= sheet.frames.len(), true);
        // Keyframe inclusion pulls in the frame nearest a key at t=0.5.
        let mut a = Action::new("a");
        a.add_curve(curve("x", &[(0.5, 0.0), (4.0, 1.0)]));
        let spec2 = ContactSheetSpec { include_keyframes: true, max_frames: 24, ..spec };
        let sheet2 = contact_sheet(Some(&a), spec2).unwrap();
        assert!(sheet2.frames.len() <= 24);
        let kf: Vec<_> = sheet2.frames.iter().filter(|f| f.from_keyframe).collect();
        assert!(kf.iter().any(|f| f.frame == 12), "keyframe frame 12 present: {kf:?}");
        assert!(sheet2.frames.iter().all(|f| f.label.starts_with('f')));
    }

    fn path(points: &[(f64, [f64; 3])]) -> Vec<PathSample> {
        points.iter().map(|&(time, position)| PathSample { time, position }).collect()
    }

    #[test]
    fn defect_position_jump_proven() {
        let p = path(&[(0.0, [0.0, 0.0, 0.0]), (0.1, [0.1, 0.0, 0.0]), (0.2, [5.0, 0.0, 0.0])]);
        let d = detect_position_jumps(&p, "foot.L", 10.0);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].kind, DefectKind::PositionJump);
        assert_eq!(d[0].evidence, Evidence::Proven);
        approx(d[0].magnitude, 4.9, 1e-9);
        approx(d[0].time, 0.2, 1e-12);
        // Clean path: no defects. Zero-time teleport also caught.
        assert!(detect_position_jumps(&p[..2], "f", 10.0).is_empty());
        let teleport = path(&[(0.0, [0.0; 3]), (0.0, [1.0, 0.0, 0.0])]);
        assert_eq!(detect_position_jumps(&teleport, "f", 1e9).len(), 1);
    }

    #[test]
    fn defect_velocity_spike_heuristic() {
        // Steady 1 u/s, one segment at 20 u/s (below jump threshold used
        // elsewhere): spike detector flags it as heuristic.
        let mut pts: Vec<(f64, [f64; 3])> = (0..6).map(|i| (i as f64 * 0.1, [i as f64 * 0.1, 0.0, 0.0])).collect();
        pts.push((0.6, [2.5, 0.0, 0.0])); // 2.0 in 0.1s = 20/s
        pts.push((0.7, [2.6, 0.0, 0.0]));
        let d = detect_velocity_spikes(&path(&pts), "hand.R", 4.0, 2.0);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].evidence, Evidence::Heuristic);
        approx(d[0].magnitude, 20.0, 1e-9);
        // Uniform motion: none.
        let uniform = path(&[(0.0, [0.0; 3]), (1.0, [1.0, 0.0, 0.0]), (2.0, [2.0, 0.0, 0.0]), (3.0, [3.0, 0.0, 0.0])]);
        assert!(detect_velocity_spikes(&uniform, "h", 4.0, 0.5).is_empty());
    }

    #[test]
    fn defect_curve_jump_and_foot_slide() {
        let c = FCurve::from_keys("x", vec![
            Keyframe::new(0.0, 0.0).with_interp(Interp::Constant),
            Keyframe::new(1.0, 3.0),
        ])
        .unwrap();
        let d = detect_curve_jumps(&c, 0.5);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].evidence, Evidence::Proven);
        approx(d[0].magnitude, 3.0, 1e-12);

        // Foot planted z=0 sliding +x 0.3, then lifts: one slide event.
        let p = path(&[
            (0.0, [0.0, 0.0, 0.0]),
            (0.1, [0.1, 0.0, 0.0]),
            (0.2, [0.3, 0.0, 0.0]),
            (0.3, [0.5, 0.0, 0.4]), // airborne
            (0.4, [0.7, 0.0, 0.0]), // lands, stays
            (0.5, [0.7, 0.0, 0.0]),
        ]);
        let d = detect_foot_slide(&p, "foot.L", 0.0, 0.01, 0.05);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].kind, DefectKind::FootSlide);
        assert_eq!(d[0].evidence, Evidence::Heuristic);
        approx(d[0].magnitude, 0.3, 1e-9);
        // Planted foot that does not move: no slide.
        let planted = path(&[(0.0, [0.0; 3]), (1.0, [0.0; 3])]);
        assert!(detect_foot_slide(&planted, "f", 0.0, 0.01, 0.05).is_empty());
    }

    #[test]
    fn defect_sphere_penetration_approx() {
        let spheres = vec![
            Sphere { name: "hand.L".into(), center: [0.0, 0.0, 1.0], radius: 0.5 },
            Sphere { name: "torso".into(), center: [0.6, 0.0, 1.0], radius: 0.5 },
            Sphere { name: "head".into(), center: [0.0, 0.0, 3.0], radius: 0.3 },
        ];
        let d = detect_sphere_penetration(&spheres, 1.25, 0.0);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].subject, "hand.L vs torso");
        assert_eq!(d[0].evidence, Evidence::Heuristic);
        approx(d[0].magnitude, 0.4, 1e-9); // 0.5+0.5-0.6
        approx(d[0].time, 1.25, 1e-12);
        // Separated spheres: none; min_depth filters shallow overlap.
        assert!(detect_sphere_penetration(&spheres, 0.0, 0.5).is_empty());
    }

    #[test]
    fn end_to_end_layers_nla_pose_trail() {
        // Base walk cycle via NLA repeat + additive bob layer; capture a
        // pose, mirror it, and trail the hip — systems compose.
        let mut walk = Action::new("walk");
        walk.add_curve(curve("hip.pos.x", &[(0.0, 0.0), (1.0, 1.0)]));
        walk.add_curve(curve("arm.L.rot.z", &[(0.0, 0.4), (1.0, -0.4)]));
        let mut strip = NlaStrip::new("walk", walk.clone(), 0.0);
        strip.repeat = 4.0;
        strip.duration = 4.0;
        let mut track = NlaTrack::new();
        track.add_strip(strip).unwrap();
        let rest = Pose::new();
        approx(track.evaluate(2.5, &rest)["hip.pos.x"], 0.5, 1e-12);

        let mut lib = PoseLibrary::new();
        lib.capture("contact", &walk, 0.0);
        approx(lib.mirrored("contact").unwrap()["arm.R.rot.z"], -0.4, 1e-12);

        let trail = motion_trail(&walk, ["hip.pos.x", "y", "z"], 0.0, 1.0, 2).unwrap();
        approx(trail[2].position[0], 1.0, 1e-12);
        let sheet = contact_sheet(
            Some(&walk),
            ContactSheetSpec { start: 0.0, end: 1.0, fps: 24.0, max_frames: 5, include_keyframes: true },
        )
        .unwrap();
        assert!(sheet.frames.len() <= 5);
    }
}
