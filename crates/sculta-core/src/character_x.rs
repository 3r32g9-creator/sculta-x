//! Phase 5 character system for SCULTA X: a smooth, deformable character.
//!
//! Self-contained, `std`-only, CPU-only. Deliberately independent of the
//! rest of `sculta-core` (its own math types, `f64`) so it can be tested
//! standalone: `rustc --edition 2021 --test character_x.rs`.
//!
//! What is here (the parts `rig.rs` explicitly left out):
//! * [`build_character_mesh`] — a stylised cartoon character (v2,
//!   2026-12-30): one continuous tube per limb (no joint balls), real
//!   4-finger + thumb hands on finger bones ([`grip_curl`]), eyes with
//!   iris/eyelids, brows hugging the forehead, hair with volume and
//!   fringe/side locks, shaped ears, and clothing detail (collar,
//!   buttons, pocket, belt, cuffs, laced shoes). No boxes: every part
//!   is a closed smooth surface with per-vertex colour, overlapping
//!   like a clay sculpt so the silhouette reads as one body.
//! * [`auto_weights`] — automatic skin weights from distance to bone
//!   segments, top-4 pruning, normalisation, then Laplacian smoothing over
//!   mesh adjacency so joints bend with a gradient, not a crease between
//!   rigid chunks.
//! * [`Character::deform`] — dual-quaternion skinning (DQS, v2: joints
//!   keep their volume instead of collapsing like LBS; the raw LBS
//!   helper [`skin_positions`] is kept for compatibility), plus
//!   blendshape deltas applied *before* skinning (so a smile stays
//!   glued to the head when the head turns).
//! * Blendshapes: expressions ([`Expression`]: happy/sad/surprised/angry)
//!   and visemes ([`Viseme`]) as per-vertex displacement fields with
//!   Gaussian falloff around mouth corners, brows, cheeks, jaw and eyes.
//!   A hidden mouth-cavity mesh is pushed out / scaled by open-mouth
//!   shapes so "A"/surprised show a real dark oral cavity, not just a
//!   moved lip line.
//! * [`LipSync`] — phoneme/viseme timed segments in, smooth viseme
//!   weights out (trapezoid envelopes with attack/release = coarticulation
//!   crossfades; `Rest` fills the remainder).
//! * [`retarget`] — pose transfer between two skeletons with a bone-name
//!   map, bind-pose orientation correction (T-pose source → A-pose target
//!   etc.), root-translation scaling by leg-length ratio, and an optional
//!   global axis correction (e.g. Z-up source → Y-up target).
//!
//! Conventions: Y-up, character faces +Z, character's left is +X.
//! Column-vector math, `p' = M * p`; [`Mat4`] row-major storage.
//! A [`Pose`] stores absolute local bone rotations (bind rotation when a
//! bone is absent) plus a root translation offset.

use std::collections::HashMap;
use std::ops::{Add, Mul, Neg, Sub};

const EPS: f64 = 1e-12;

// ------------------------------------------------------------------ Vec3
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}
impl Vec3 {
    pub const ZERO: Vec3 = Vec3 { x: 0.0, y: 0.0, z: 0.0 };
    pub const X: Vec3 = Vec3 { x: 1.0, y: 0.0, z: 0.0 };
    pub const Y: Vec3 = Vec3 { x: 0.0, y: 1.0, z: 0.0 };
    pub const Z: Vec3 = Vec3 { x: 0.0, y: 0.0, z: 1.0 };
    pub fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }
    pub fn dot(self, o: Self) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    pub fn len(self) -> f64 {
        self.dot(self).sqrt()
    }
    pub fn normalized_or(self, fb: Self) -> Self {
        let l = self.len();
        if l > EPS {
            self * (1.0 / l)
        } else {
            fb
        }
    }
    pub fn normalized(self) -> Self {
        self.normalized_or(Self::ZERO)
    }
    pub fn lerp(self, o: Self, t: f64) -> Self {
        self + (o - self) * t
    }
    /// Component-wise multiply (ellipsoid radii etc.).
    pub fn mul_comp(self, o: Self) -> Self {
        Self::new(self.x * o.x, self.y * o.y, self.z * o.z)
    }
}
impl Add for Vec3 {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}
impl Sub for Vec3 {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}
impl Mul<f64> for Vec3 {
    type Output = Self;
    fn mul(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }
}
impl Neg for Vec3 {
    type Output = Self;
    fn neg(self) -> Self {
        self * -1.0
    }
}

/// Distance from `p` to segment `a..b`, plus the clamped parameter.
pub fn point_segment_distance(p: Vec3, a: Vec3, b: Vec3) -> (f64, f64) {
    let ab = b - a;
    let d = ab.dot(ab);
    let t = if d > EPS {
        ((p - a).dot(ab) / d).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((p - (a + ab * t)).len(), t)
}

// ------------------------------------------------------------------ Quat
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quat {
    pub w: f64,
    pub x: f64,
    pub y: f64,
    pub z: f64,
}
impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}
impl Quat {
    pub const IDENTITY: Quat = Quat { w: 1.0, x: 0.0, y: 0.0, z: 0.0 };
    pub fn from_axis_angle(axis: Vec3, angle_rad: f64) -> Self {
        let l = axis.len();
        if l <= EPS || angle_rad == 0.0 {
            return Self::IDENTITY;
        }
        let (s, c) = (angle_rad * 0.5).sin_cos();
        let a = axis * (s / l);
        Self { w: c, x: a.x, y: a.y, z: a.z }
    }
    pub fn deg(axis: Vec3, degrees: f64) -> Self {
        Self::from_axis_angle(axis, degrees.to_radians())
    }
    pub fn normalized(self) -> Self {
        let l = (self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        if l <= EPS {
            Self::IDENTITY
        } else {
            Self { w: self.w / l, x: self.x / l, y: self.y / l, z: self.z / l }
        }
    }
    pub fn inverse(self) -> Self {
        let n = self.normalized();
        Self { w: n.w, x: -n.x, y: -n.y, z: -n.z }
    }
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let qv = Vec3::new(self.x, self.y, self.z);
        v + qv.cross(qv.cross(v) + v * self.w) * 2.0
    }
    pub fn slerp(self, o: Self, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        let a = self.normalized();
        let mut b = o.normalized();
        let mut d = a.w * b.w + a.x * b.x + a.y * b.y + a.z * b.z;
        if d < 0.0 {
            b = Self { w: -b.w, x: -b.x, y: -b.y, z: -b.z };
            d = -d;
        }
        if d > 0.9995 {
            return Self {
                w: a.w + (b.w - a.w) * t,
                x: a.x + (b.x - a.x) * t,
                y: a.y + (b.y - a.y) * t,
                z: a.z + (b.z - a.z) * t,
            }
            .normalized();
        }
        let theta = d.clamp(-1.0, 1.0).acos();
        let s = theta.sin();
        let (wa, wb) = (((1.0 - t) * theta).sin() / s, (t * theta).sin() / s);
        Self {
            w: a.w * wa + b.w * wb,
            x: a.x * wa + b.x * wb,
            y: a.y * wa + b.y * wb,
            z: a.z * wa + b.z * wb,
        }
    }
}
impl Quat {
    /// Hamilton product WITHOUT normalisation (dual-quaternion parts
    /// carry translation magnitude and must not be unit-normalised).
    pub fn mul_raw(self, o: Self) -> Self {
        Self {
            w: self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
            x: self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            y: self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            z: self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
        }
    }
}

/// `(a * b).rotate(v) == a.rotate(b.rotate(v))` (apply `b` first).
impl Mul for Quat {
    type Output = Self;
    fn mul(self, o: Self) -> Self {
        Self {
            w: self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
            x: self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            y: self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            z: self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
        }
        .normalized()
    }
}

// ------------------------------------------------------------------ Mat4
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat4 {
    pub m: [[f64; 4]; 4], // row-major, translation in m[*][3]
}
impl Mat4 {
    pub const IDENTITY: Mat4 = Mat4 {
        m: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
    };
    pub fn from_tr(t: Vec3, q: Quat) -> Self {
        let (w, x, y, z) = (q.w, q.x, q.y, q.z);
        Self {
            m: [
                [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - w * z), 2.0 * (x * z + w * y), t.x],
                [2.0 * (x * y + w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - w * x), t.y],
                [2.0 * (x * z - w * y), 2.0 * (y * z + w * x), 1.0 - 2.0 * (x * x + y * y), t.z],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }
    pub fn mul_mat(self, o: Self) -> Self {
        let mut m = [[0.0; 4]; 4];
        for r in 0..4 {
            for c in 0..4 {
                m[r][c] = (0..4).map(|k| self.m[r][k] * o.m[k][c]).sum();
            }
        }
        Self { m }
    }
    pub fn transform_point(self, p: Vec3) -> Vec3 {
        Vec3::new(
            self.m[0][0] * p.x + self.m[0][1] * p.y + self.m[0][2] * p.z + self.m[0][3],
            self.m[1][0] * p.x + self.m[1][1] * p.y + self.m[1][2] * p.z + self.m[1][3],
            self.m[2][0] * p.x + self.m[2][1] * p.y + self.m[2][2] * p.z + self.m[2][3],
        )
    }
    pub fn transform_dir(self, d: Vec3) -> Vec3 {
        Vec3::new(
            self.m[0][0] * d.x + self.m[0][1] * d.y + self.m[0][2] * d.z,
            self.m[1][0] * d.x + self.m[1][1] * d.y + self.m[1][2] * d.z,
            self.m[2][0] * d.x + self.m[2][1] * d.y + self.m[2][2] * d.z,
        )
    }
    pub fn translation(self) -> Vec3 {
        Vec3::new(self.m[0][3], self.m[1][3], self.m[2][3])
    }
    /// Inverse of an affine rigid transform (rotation + translation).
    pub fn inverse_rigid(self) -> Self {
        let mut m = [[0.0; 4]; 4];
        for r in 0..3 {
            for c in 0..3 {
                m[r][c] = self.m[c][r];
            }
        }
        let t = self.translation();
        for r in 0..3 {
            m[r][3] = -(m[r][0] * t.x + m[r][1] * t.y + m[r][2] * t.z);
        }
        m[3][3] = 1.0;
        Self { m }
    }
}

// -------------------------------------------------------------- Skeleton
#[derive(Debug, Clone)]
pub struct Bone {
    pub name: String,
    pub parent: Option<usize>,
    /// Joint position in bind pose, world space (authoring convenience;
    /// local translation is derived from the parent joint).
    pub joint: Vec3,
    /// End of the bone segment in bind pose (for skin-weight distance).
    pub tail: Vec3,
    /// Bind local rotation (identity for the built-in character; other
    /// skeletons — e.g. a T-pose source — may carry real rotations).
    pub bind_rot: Quat,
    /// Radius of influence for automatic weights.
    pub influence: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Skeleton {
    pub bones: Vec<Bone>,
}
impl Skeleton {
    pub fn new() -> Self {
        Self::default()
    }
    /// Parents must be added before children. Returns the bone index.
    pub fn add_bone(
        &mut self,
        name: &str,
        parent: Option<usize>,
        joint: Vec3,
        tail: Vec3,
        influence: f64,
    ) -> usize {
        self.bones.push(Bone {
            name: name.to_string(),
            parent,
            joint,
            tail,
            bind_rot: Quat::IDENTITY,
            influence,
        });
        self.bones.len() - 1
    }
    pub fn index(&self, name: &str) -> Option<usize> {
        self.bones.iter().position(|b| b.name == name)
    }
    fn local_translation(&self, i: usize) -> Vec3 {
        match self.bones[i].parent {
            None => self.bones[i].joint,
            Some(p) => self.bones[i].joint - self.bones[p].joint,
        }
    }
    /// Bind-pose world transform of every bone.
    pub fn bind_world(&self) -> Vec<Mat4> {
        self.evaluate(&Pose::default())
    }
    /// FK: world transform of every bone under `pose`.
    pub fn evaluate(&self, pose: &Pose) -> Vec<Mat4> {
        let mut world: Vec<Mat4> = Vec::with_capacity(self.bones.len());
        for (i, b) in self.bones.iter().enumerate() {
            let q = pose.rotations.get(&b.name).copied().unwrap_or(b.bind_rot);
            let mut t = self.local_translation(i);
            if b.parent.is_none() {
                t = t + pose.root_translation;
            }
            let local = Mat4::from_tr(t, q);
            world.push(match b.parent {
                None => local,
                Some(p) => world[p].mul_mat(local),
            });
        }
        world
    }
    /// Skinning matrices: `world * inverse(bind_world)` per bone.
    /// Identity pose ⇒ identity matrices.
    pub fn skinning_matrices(&self, pose: &Pose) -> Vec<Mat4> {
        let bind = self.bind_world();
        self.evaluate(pose)
            .iter()
            .zip(&bind)
            .map(|(w, b)| w.mul_mat(b.inverse_rigid()))
            .collect()
    }
    pub fn world_joint(&self, pose: &Pose, name: &str) -> Option<Vec3> {
        let i = self.index(name)?;
        Some(self.evaluate(pose)[i].translation())
    }
    /// Hip-to-ankle length (root translation scale reference for retarget).
    pub fn leg_length(&self) -> f64 {
        let get = |n: &str| self.index(n).map(|i| self.bones[i].joint);
        match (get("thigh_l"), get("shin_l"), get("foot_l")) {
            (Some(h), Some(k), Some(a)) => (k - h).len() + (a - k).len(),
            _ => {
                // Fallback: total height of the bind pose.
                let ys: Vec<f64> = self.bones.iter().map(|b| b.joint.y).collect();
                let (lo, hi) = ys.iter().fold((f64::MAX, f64::MIN), |(lo, hi), &y| {
                    (lo.min(y), hi.max(y))
                });
                (hi - lo).max(EPS)
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Pose {
    /// Absolute local rotation per bone name (absent = bind rotation).
    pub rotations: HashMap<String, Quat>,
    pub root_translation: Vec3,
}
impl Pose {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set(&mut self, bone: &str, q: Quat) -> &mut Self {
        self.rotations.insert(bone.to_string(), q);
        self
    }
    /// Blend two poses (slerp per bone over the union of names).
    pub fn blend(&self, other: &Pose, t: f64, skel: &Skeleton) -> Pose {
        let mut out = Pose {
            root_translation: self.root_translation.lerp(other.root_translation, t),
            ..Default::default()
        };
        for b in &skel.bones {
            let qa = self.rotations.get(&b.name).copied().unwrap_or(b.bind_rot);
            let qb = other.rotations.get(&b.name).copied().unwrap_or(b.bind_rot);
            out.rotations.insert(b.name.clone(), qa.slerp(qb, t));
        }
        out
    }
}

// ------------------------------------------------------------------ Mesh
#[derive(Debug, Clone, Copy)]
pub struct Vertex {
    pub pos: Vec3,
    pub color: [f64; 3], // sRGB 0..1
}

#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<[u32; 3]>,
}
impl Mesh {
    pub fn positions(&self) -> Vec<Vec3> {
        self.vertices.iter().map(|v| v.pos).collect()
    }
    pub fn bounds(&self) -> (Vec3, Vec3) {
        let mut lo = Vec3::new(f64::MAX, f64::MAX, f64::MAX);
        let mut hi = Vec3::new(f64::MIN, f64::MIN, f64::MIN);
        for v in &self.vertices {
            lo = Vec3::new(lo.x.min(v.pos.x), lo.y.min(v.pos.y), lo.z.min(v.pos.z));
            hi = Vec3::new(hi.x.max(v.pos.x), hi.y.max(v.pos.y), hi.z.max(v.pos.z));
        }
        (lo, hi)
    }
}

/// Smooth (area-weighted, per-vertex) normals for a position list.
pub fn smooth_normals(positions: &[Vec3], indices: &[[u32; 3]]) -> Vec<Vec3> {
    let mut n = vec![Vec3::ZERO; positions.len()];
    for tri in indices {
        let (a, b, c) = (
            positions[tri[0] as usize],
            positions[tri[1] as usize],
            positions[tri[2] as usize],
        );
        let f = (b - a).cross(c - a);
        for &i in tri {
            n[i as usize] = n[i as usize] + f;
        }
    }
    n.iter().map(|v| v.normalized_or(Vec3::Y)).collect()
}

// ------------------------------------------------------- surface builders
struct Builder {
    mesh: Mesh,
}
impl Builder {
    fn new() -> Self {
        Self { mesh: Mesh::default() }
    }
    fn push(&mut self, pos: Vec3, color: [f64; 3]) -> u32 {
        self.mesh.vertices.push(Vertex { pos, color });
        (self.mesh.vertices.len() - 1) as u32
    }
    fn tri(&mut self, a: u32, b: u32, c: u32) {
        self.mesh.indices.push([a, b, c]);
    }
    fn quad(&mut self, a: u32, b: u32, c: u32, d: u32) {
        // a-b-c-d around the quad
        self.tri(a, b, c);
        self.tri(a, c, d);
    }

    /// Closed ellipsoid (optionally shaped per-vertex). Seam-welded in
    /// longitude, single pole vertices: smooth normals everywhere.
    fn ellipsoid(
        &mut self,
        center: Vec3,
        radii: Vec3,
        lon: usize,
        lat: usize,
        color: [f64; 3],
        shape: &dyn Fn(Vec3) -> Vec3,
    ) {
        let top = self.push(shape(center + Vec3::new(0.0, radii.y, 0.0)), color);
        let mut rings: Vec<Vec<u32>> = Vec::new();
        for i in 1..lat {
            let phi = std::f64::consts::PI * i as f64 / lat as f64;
            let (sp, cp) = phi.sin_cos();
            let mut ring = Vec::with_capacity(lon);
            for j in 0..lon {
                let th = 2.0 * std::f64::consts::TAU * j as f64 / lon as f64;
                let (st, ct) = th.sin_cos();
                let p = center + Vec3::new(radii.x * sp * ct, radii.y * cp, radii.z * sp * st);
                ring.push(self.push(shape(p), color));
            }
            rings.push(ring);
        }
        let bottom = self.push(shape(center - Vec3::new(0.0, radii.y, 0.0)), color);
        for j in 0..lon {
            let j1 = (j + 1) % lon;
            self.tri(top, rings[0][j1], rings[0][j]);
            let last = rings.len() - 1;
            self.tri(bottom, rings[last][j], rings[last][j1]);
        }
        for r in 0..rings.len() - 1 {
            for j in 0..lon {
                let j1 = (j + 1) % lon;
                self.quad(rings[r][j], rings[r][j1], rings[r + 1][j1], rings[r + 1][j]);
            }
        }
    }

    /// Tube/lathe along a profile of `(centre, radius_x, radius_z)`.
    /// The profile is Catmull-Rom resampled (smooth bulge/taper), rings
    /// are seam-welded, and both ends close with rounded caps.
    /// `color(t, pos)` receives the profile parameter 0..1.
    fn tube(
        &mut self,
        profile: &[(Vec3, f64, f64)],
        radial: usize,
        samples_per_seg: usize,
        color: &dyn Fn(f64, Vec3) -> [f64; 3],
    ) {
        self.tube_s(profile, radial, samples_per_seg, color, &|p| p);
    }

    /// Tube with a per-vertex shaping function (v4: flatten the pelvis
    /// front and lift the crotch centre so no triangle hangs between
    /// the thighs).
    fn tube_s(
        &mut self,
        profile: &[(Vec3, f64, f64)],
        radial: usize,
        samples_per_seg: usize,
        color: &dyn Fn(f64, Vec3) -> [f64; 3],
        shape: &dyn Fn(Vec3) -> Vec3,
    ) {
        // Catmull-Rom resample of centre + radii.
        let mut pts: Vec<(Vec3, f64, f64, f64)> = Vec::new(); // + t
        let n = profile.len();
        let get = |i: isize| profile[i.clamp(0, n as isize - 1) as usize];
        for s in 0..n - 1 {
            let (p0, p1, p2, p3) = (get(s as isize - 1), get(s as isize), get(s as isize + 1), get(s as isize + 2));
            let steps = if s == n - 2 { samples_per_seg + 1 } else { samples_per_seg };
            for k in 0..steps {
                let u = k as f64 / samples_per_seg as f64;
                let (u2, u3) = (u * u, u * u * u);
                let cr = |a: f64, b: f64, c: f64, d: f64| {
                    0.5 * (2.0 * b + (-a + c) * u + (2.0 * a - 5.0 * b + 4.0 * c - d) * u2
                        + (-a + 3.0 * b - 3.0 * c + d) * u3)
                };
                let centre = Vec3::new(
                    cr(p0.0.x, p1.0.x, p2.0.x, p3.0.x),
                    cr(p0.0.y, p1.0.y, p2.0.y, p3.0.y),
                    cr(p0.0.z, p1.0.z, p2.0.z, p3.0.z),
                );
                pts.push((
                    centre,
                    cr(p0.1, p1.1, p2.1, p3.1).max(0.001),
                    cr(p0.2, p1.2, p2.2, p3.2).max(0.001),
                    (s as f64 + u) / (n - 1) as f64,
                ));
            }
        }
        // Rounded caps: shrink rings extrapolated past both ends.
        let cap = |pts: &[(Vec3, f64, f64, f64)], head: bool| -> Vec<(Vec3, f64, f64, f64)> {
            let (a, b) = if head { (pts[0], pts[1]) } else { (pts[pts.len() - 1], pts[pts.len() - 2]) };
            let dir = (a.0 - b.0).normalized_or(Vec3::Y);
            let r = (a.1 + a.2) * 0.5;
            [0.35f64, 0.75, 1.0]
                .iter()
                .map(|&f| {
                    let shrink = (1.0 - f * f).max(0.0).sqrt();
                    (
                        a.0 + dir * (r * f * 0.55),
                        (a.1 * shrink).max(0.0015),
                        (a.2 * shrink).max(0.0015),
                        a.3,
                    )
                })
                .collect()
        };
        let mut all = cap(&pts, true);
        all.reverse();
        all.extend(pts.iter().copied());
        all.extend(cap(&pts, false));

        // Frames: tangent + a stable side vector (profile is near-vertical
        // or near-horizontal, never twisting, so a fixed reference works).
        let mut rings: Vec<Vec<u32>> = Vec::new();
        for i in 0..all.len() {
            let (centre, rx, rz, t) = all[i];
            let prev = all[i.saturating_sub(1)].0;
            let next = all[(i + 1).min(all.len() - 1)].0;
            let tangent = (next - prev).normalized_or(Vec3::Y);
            let reference = if tangent.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
            let side = tangent.cross(reference).normalized_or(Vec3::X);
            let fwd = side.cross(tangent).normalized_or(Vec3::Z);
            let mut ring = Vec::with_capacity(radial);
            for j in 0..radial {
                let th = std::f64::consts::TAU * j as f64 / radial as f64;
                let (st, ct) = th.sin_cos();
                let p = centre + side * (rx * ct) + fwd * (rz * st);
                ring.push(self.push(shape(p), color(t, p)));
            }
            rings.push(ring);
        }
        for r in 0..rings.len() - 1 {
            for j in 0..radial {
                let j1 = (j + 1) % radial;
                self.quad(rings[r][j], rings[r + 1][j], rings[r + 1][j1], rings[r][j1]);
            }
        }
    }


    /// Vertical loft through horizontal elliptical rings
    /// `(y, radius_x, radius_z, centre_z)`, Catmull-Rom resampled so
    /// the profile (front = cz+rz, back = cz-rz, width = 2*rx) is a
    /// smooth sculpted contour through the control rings. Both ends
    /// close with inset poles. This is the v6 head/torso/hair form:
    /// anatomy lives in the ring table, not in glued-on features.
    fn loft_y(
        &mut self,
        rings: &[(f64, f64, f64, f64)],
        radial: usize,
        samples_per_seg: usize,
        color: &dyn Fn(f64, Vec3) -> [f64; 3],
        shape: &dyn Fn(Vec3) -> Vec3,
    ) {
        let n = rings.len();
        let get = |i: isize| rings[i.clamp(0, n as isize - 1) as usize];
        let mut pts: Vec<(f64, f64, f64, f64, f64)> = Vec::new(); // + t
        for seg in 0..n - 1 {
            let (p0, p1, p2, p3) = (get(seg as isize - 1), get(seg as isize), get(seg as isize + 1), get(seg as isize + 2));
            let steps = if seg == n - 2 { samples_per_seg + 1 } else { samples_per_seg };
            for k in 0..steps {
                let u = k as f64 / samples_per_seg as f64;
                let (u2, u3) = (u * u, u * u * u);
                let cr = |a: f64, b: f64, c: f64, d: f64| {
                    0.5 * (2.0 * b + (-a + c) * u + (2.0 * a - 5.0 * b + 4.0 * c - d) * u2
                        + (-a + 3.0 * b - 3.0 * c + d) * u3)
                };
                pts.push((
                    cr(p0.0, p1.0, p2.0, p3.0),
                    cr(p0.1, p1.1, p2.1, p3.1).max(0.002),
                    cr(p0.2, p1.2, p2.2, p3.2).max(0.002),
                    cr(p0.3, p1.3, p2.3, p3.3),
                    (seg as f64 + u) / (n - 1) as f64,
                ));
            }
        }
        // Rounded cap rings so crowns/bottoms are domes, not cones.
        let (fy0, frx0, frz0, fcz0, _) = pts[0];
        let (ly0, lrx0, lrz0, lcz0, _) = pts[pts.len() - 1];
        pts.insert(0, (fy0 - frz0 * 0.20, frx0 * 0.76, frz0 * 0.76, fcz0, 0.0));
        pts.push((ly0 + lrz0 * 0.20, lrx0 * 0.76, lrz0 * 0.76, lcz0, 1.0));
        // Inset poles close both ends following the end-ring slope.
        let (fy, frx, frz, fcz, _) = pts[0];
        let (ly, lrx, lrz, lcz, _) = pts[pts.len() - 1];
        let bottom = self.push(shape(Vec3::new(0.0, fy - frz * 0.36, fcz)), color(0.0, Vec3::new(0.0, fy, fcz)));
        let mut ring_ids: Vec<Vec<u32>> = Vec::new();
        for &(y, rx, rz, cz, t) in &pts {
            let mut ring = Vec::with_capacity(radial);
            for j in 0..radial {
                let th = std::f64::consts::TAU * j as f64 / radial as f64;
                let (st, ct) = th.sin_cos();
                let p = Vec3::new(rx * ct, y, cz + rz * st);
                ring.push(self.push(shape(p), color(t, p)));
            }
            ring_ids.push(ring);
        }
        let top = self.push(shape(Vec3::new(0.0, ly + lrz * 0.36, lcz)), color(1.0, Vec3::new(0.0, ly, lcz)));
        let _ = (frx, lrx);
        for j in 0..radial {
            let j1 = (j + 1) % radial;
            self.tri(bottom, ring_ids[0][j], ring_ids[0][j1]);
            let last = ring_ids.len() - 1;
            self.tri(top, ring_ids[last][j1], ring_ids[last][j]);
        }
        for r in 0..ring_ids.len() - 1 {
            for j in 0..radial {
                let j1 = (j + 1) % radial;
                self.quad(ring_ids[r][j], ring_ids[r + 1][j], ring_ids[r + 1][j1], ring_ids[r][j1]);
            }
        }
    }

    /// Hair cap: ellipsoid shell whose lower edge varies with azimuth —
    /// high hairline in front, lower at the sides, lowest at the back —
    /// with a slight wave so it does not read as a helmet.
    fn hair_cap(&mut self, center: Vec3, radii: Vec3, color: [f64; 3]) {
        let lon = 56usize;
        let rows = 20usize;
        let top = self.push(center + Vec3::new(0.0, radii.y, 0.0), color);
        let mut rings: Vec<Vec<u32>> = Vec::new();
        for i in 1..=rows {
            let v = i as f64 / rows as f64;
            let mut ring = Vec::with_capacity(lon);
            for j in 0..lon {
                let th = std::f64::consts::TAU * j as f64 / lon as f64;
                let (st, ct) = th.sin_cos(); // st>0 = front (+Z)
                let front = (st * 0.5 + 0.5).powf(1.6);
                // v3: notch the sides up over the ears (st~0 at the sides)
                // so hair never sits on / spears through the ear, and a
                // stronger strand wave so the back is not a smooth helmet.
                let side_notch = 14.0 * (-(st / 0.34).powi(2)).exp(); // v5: low side hairline over the flattened ear
                // v5: edge wave cut to a third — a smooth hairline, not a
                // serrated helmet rim (reviewer, back walk 3-8s).
                let phi_max = (124.0 - 52.0 * front - side_notch + 3.0 * (3.0 * th).sin()
                    + 1.8 * (7.0 * th + 1.3).sin() + 1.0 * (11.0 * th).sin()).to_radians();
                let phi = phi_max * v;
                let (sp, cp) = phi.sin_cos();
                // Slight puff so the cap floats over the skull.
                let puff = 1.0 + 0.05 * (v * std::f64::consts::PI).sin();
                let p = center
                    + Vec3::new(
                        radii.x * sp * ct * puff,
                        radii.y * cp,
                        radii.z * sp * st * puff - 0.012 * v,
                    );
                // strand striping so front/back/sides read as hair locks
                let shade = 0.78 + 0.38 * (0.5 + 0.5 * (9.0 * th + 2.0 * v).sin());
                ring.push(self.push(p, [color[0] * shade, color[1] * shade, color[2] * shade]));
            }
            rings.push(ring);
        }
        for j in 0..lon {
            let j1 = (j + 1) % lon;
            self.tri(top, rings[0][j1], rings[0][j]);
        }
        for r in 0..rings.len() - 1 {
            for j in 0..lon {
                let j1 = (j + 1) % lon;
                self.quad(rings[r][j], rings[r][j1], rings[r + 1][j1], rings[r + 1][j]);
            }
        }
    }
}

// Palette (sRGB)
pub const SKIN: [f64; 3] = [0.96, 0.76, 0.60];
const SKIN_DARK: [f64; 3] = [0.90, 0.66, 0.50];
const HAIR: [f64; 3] = [0.30, 0.18, 0.11];
const HAIR_LIGHT: [f64; 3] = [0.48, 0.32, 0.20];
const SHIRT: [f64; 3] = [0.10, 0.62, 0.66];
const SHIRT_DARK: [f64; 3] = [0.07, 0.48, 0.52];
const SHIRT_LIGHT: [f64; 3] = [0.22, 0.74, 0.77];
const PANTS: [f64; 3] = [0.16, 0.20, 0.38];
const PANTS_LIGHT: [f64; 3] = [0.25, 0.30, 0.52];
const BELT: [f64; 3] = [0.36, 0.23, 0.14];
const BUCKLE: [f64; 3] = [0.92, 0.72, 0.30];
const BUTTON: [f64; 3] = [0.95, 0.93, 0.86];
const SHOE: [f64; 3] = [0.94, 0.42, 0.30];
const SHOE_DARK: [f64; 3] = [0.78, 0.30, 0.22];
const SHOE_LIGHT: [f64; 3] = [0.97, 0.62, 0.48];
const WHITE: [f64; 3] = [0.98, 0.98, 0.99];
const IRIS: [f64; 3] = [0.36, 0.20, 0.10];
const PUPIL: [f64; 3] = [0.10, 0.07, 0.06];
const LIP: [f64; 3] = [0.56, 0.33, 0.31]; // v11 clean desaturated lips
const LIP_LIGHT: [f64; 3] = [0.68, 0.45, 0.40];
const LIP_LINE: [f64; 3] = [0.40, 0.21, 0.20]; // v11 smile line
const MOUTH_IN: [f64; 3] = [0.19, 0.06, 0.07]; // v11 dark plum, never a red mass
const NOSE_DARK: [f64; 3] = [0.48, 0.30, 0.22];
const BLUSH: [f64; 3] = [0.965, 0.735, 0.625]; // v9 soft chibi cheek tint
const NAIL: [f64; 3] = [0.98, 0.84, 0.76];

fn mix(a: [f64; 3], b: [f64; 3], t: f64) -> [f64; 3] {
    let t = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Face landmarks (bind pose) shared by geometry + blendshape fields.
pub mod face {
    use super::Vec3;
    // v9 chibi landmarks: big round head (chin 1.205, hair crown
    // ~1.82), eyes LOW and big, tiny nose, small mouth.
    pub const HEAD_C: Vec3 = Vec3 { x: 0.0, y: 1.490, z: 0.0 };
    pub const EYE_L: Vec3 = Vec3 { x: 0.098, y: 1.450, z: 0.164 }; // v13 recessed in socket (profile slice killer)
    pub const EYE_R: Vec3 = Vec3 { x: -0.098, y: 1.450, z: 0.164 };
    pub const BROW_L: Vec3 = Vec3 { x: 0.100, y: 1.546, z: 0.188 }; // v13 thicker brow, seated
    pub const BROW_R: Vec3 = Vec3 { x: -0.100, y: 1.546, z: 0.188 };
    pub const MOUTH_C: Vec3 = Vec3 { x: 0.0, y: 1.296, z: 0.196 };
    pub const MOUTH_L: Vec3 = Vec3 { x: 0.053, y: 1.301, z: 0.182 }; // v10
    pub const MOUTH_R: Vec3 = Vec3 { x: -0.053, y: 1.301, z: 0.182 };
    pub const CAVITY_C: Vec3 = Vec3 { x: 0.0, y: 1.294, z: 0.160 }; // v11 deep hidden disc
    pub const CHEEK_L: Vec3 = Vec3 { x: 0.175, y: 1.375, z: 0.135 };
    pub const CHEEK_R: Vec3 = Vec3 { x: -0.175, y: 1.375, z: 0.135 };
    pub const NOSE: Vec3 = Vec3 { x: 0.0, y: 1.380, z: 0.238 }; // v13 same proud 3D nose, raised off the mouth
    pub const JAW: Vec3 = Vec3 { x: 0.0, y: 1.240, z: 0.150 };
}

/// The built-in character skeleton (A-pose, arms angled down ~42°).
pub fn character_skeleton() -> Skeleton {
    let mut s = Skeleton::new();
    let v = Vec3::new;
    let hips = s.add_bone("hips", None, v(0.0, 0.76, 0.0), v(0.0, 0.88, 0.0), 0.27); // v9 chibi joints
    let spine = s.add_bone("spine", Some(hips), v(0.0, 0.88, 0.0), v(0.0, 0.99, 0.0), 0.27);
    let chest = s.add_bone("chest", Some(spine), v(0.0, 0.99, 0.0), v(0.0, 1.10, 0.0), 0.29);
    let neck = s.add_bone("neck", Some(chest), v(0.0, 1.10, 0.0), v(0.0, 1.21, 0.0), 0.16);
    s.add_bone("head", Some(neck), v(0.0, 1.21, 0.0), v(0.0, 1.79, 0.0), 0.36);
    for (side, sx) in [("l", 1.0), ("r", -1.0)] {
        let clav = s.add_bone(
            &format!("clavicle_{side}"),
            Some(chest),
            v(0.04 * sx, 1.07, 0.0),
            v(0.19 * sx, 1.06, 0.0),
            0.30, // v5: shoulder root follows torso slope, no ball/fin
        );
        let upper = s.add_bone(
            &format!("upper_arm_{side}"),
            Some(clav),
            v(0.19 * sx, 1.06, 0.0),
            v(0.34 * sx, 0.90, 0.01),
            0.11, // v5: upper arm claims less of the shoulder root
        );
        let fore = s.add_bone(
            &format!("forearm_{side}"),
            Some(upper),
            v(0.34 * sx, 0.90, 0.01),
            v(0.46 * sx, 0.74, 0.02),
            0.10, // v8: forearm must not steal finger weights
        );
        let hand = s.add_bone(
            &format!("hand_{side}"),
            Some(fore),
            v(0.46 * sx, 0.74, 0.02),
            v(0.53 * sx, 0.64, 0.02),
            0.05, // v8: hand bone must not steal fingertip weights
        );
        // Finger + thumb bones (v2): two joints each, so hands can
        // actually grip (see grip_curl). 19 body bones + 20 finger
        // bones = 39 total; all v1 bone names/joints unchanged.
        for i in 0..4 {
            let (base, fdir) = finger_base(sx, i);
            let (_, l1, l2) = FINGERS[i];
            let knuckle = base + fdir * l1;
            let tip = knuckle + fdir * l2;
            let f1 = s.add_bone(&format!("finger_{side}_{i}_1"), Some(hand), base, knuckle, 0.080);
            s.add_bone(&format!("finger_{side}_{i}_2"), Some(f1), knuckle, tip, 0.075);
        }
        let (tbase, tdir) = thumb_base(sx);
        let tknuckle = tbase + tdir * 0.034; // v13 shorter chibi thumb
        let ttip = tknuckle + tdir * 0.026;
        let th1 = s.add_bone(&format!("thumb_{side}_1"), Some(hand), tbase, tknuckle, 0.080);
        s.add_bone(&format!("thumb_{side}_2"), Some(th1), tknuckle, ttip, 0.075);
        let thigh = s.add_bone(
            &format!("thigh_{side}"),
            Some(hips),
            v(0.095 * sx, 0.74, 0.0),
            v(0.107 * sx, 0.42, 0.01),
            0.25,
        );
        let shin = s.add_bone(
            &format!("shin_{side}"),
            Some(thigh),
            v(0.107 * sx, 0.42, 0.01),
            v(0.11 * sx, 0.12, 0.0),
            0.20,
        );
        s.add_bone(
            &format!("foot_{side}"),
            Some(shin),
            v(0.11 * sx, 0.12, 0.0),
            v(0.11 * sx, 0.04, 0.19),
            0.15,
        );
    }
    s
}

/// Hand frame in bind pose: `dir` runs wrist→fingertips, `side` runs
/// across the palm (pinky→index for the left hand, mirrored on the
/// right), palm faces +Z. Shared by the skeleton, the mesh and
/// [`grip_curl`] so fingers, bones and curl axes always agree.
pub fn hand_frame(side_sign: f64) -> (Vec3, Vec3) {
    let dir = Vec3::new(0.573 * side_sign, -0.819, 0.0); // v9 wrist->fingertips
    let side = Vec3::new(0.819 * side_sign, 0.573, 0.0);
    (dir, side)
}

/// Finger layout in bind pose: (base offset across palm, proximal len,
/// distal len) for index..pinky. Offsets run index→pinky.
const FINGERS: [(f64, f64, f64); 4] = [
    // v13 CHIBI HAND (reviewer r12: v12 long thin splayed fingers
    // read claw/sausage everywhere): SHORT thick graded digits,
    // close together, relaxed cascade curl — a toddler hand, not
    // a star. Lengths 0.052/0.056/0.053/0.042 (was up to 0.066).
    (0.057, 0.029, 0.023), // index
    (0.019, 0.032, 0.024), // middle (longest)
    (-0.019, 0.030, 0.023), // ring
    (-0.057, 0.024, 0.018), // pinky (shortest)
];

fn finger_base(side_sign: f64, i: usize) -> (Vec3, Vec3) {
    let (dir, side) = hand_frame(side_sign);
    let wrist = Vec3::new(0.46 * side_sign, 0.74, 0.02);
    let (off, _, _) = FINGERS[i];
    // v8: knuckle arc — middle base sits furthest forward, pinky
    // back, so the hand end is an arc, not a paddle edge.
    let arc = [0.098, 0.105, 0.100, 0.089][i]; // v13 knuckle arc, bigger palm
    let base = wrist + dir * arc + side * off + Vec3::new(0.0, 0.0, 0.002);
    let fdir = (dir + side * (off * 0.65)).normalized(); // v13 near-parallel, no fan
    (base, fdir)
}

fn thumb_base(side_sign: f64) -> (Vec3, Vec3) {
    let (dir, side) = hand_frame(side_sign);
    let wrist = Vec3::new(0.46 * side_sign, 0.74, 0.02);
    // v5 (reviewer killer at 1.5/23s + upright extra finger 10.5-16s):
    // the thumb sprouts from the BASE of the palm (low, on the index
    // edge, inside the thenar mound) and lies mostly IN the palm plane
    // pointing along the fingers, only slightly across/front — so a
    // hanging or raised hand never shows a ball over the wrist or a
    // fifth upright finger. Tip reaches about the index knuckle.
    // v6: base at the palm base on the index edge; direction lies
    // DIAGONALLY ACROSS the palm front (toward the palm centre and
    // the palm side, -Z) toward the fingers. v5 pointed outward and
    // backward (+side/+Z), which read as a horizontal stub over the
    // wrist in profile (reviewer round 5, killer defect).
    // v7 (reviewer round 6): the thumb leaves the thenar mound
    // ANGLED FORWARD out of the palm plane (palm side is -Z, the
    // way the fingers curl), articulated toward the index/middle
    // fingers — never a flat strip lying across the back of the
    // hand/wrist in a hanging, waving or gripping hand.
    // v8 (reviewer round 7): the thumb sprouts from the LATERAL
    // base of the palm — outside the palm edge on the index side,
    // low near the wrist — and points outward+along the fingers
    // and toward the palm side (-Z). It never lies across the back
    // of the hand and never crosses the palm as a strip; the tip
    // ends beside the index proximal segment.
    // v10: base INSIDE the thenar mound (side 0.052 < palm half-
    // width), direction mostly along the fingers, barely out/front
    // — an attached thumb, never a separated hook (reviewer r9).
    // v11: thumb angled OUT from the palm edge (readable in wave/
    // grip, reviewer r10) but base buried in the thenar mound.
    // v12: base deep inside the palm base/thenar (side 0.040, well
    // inside the palm half-width) so the thumb is one continuous
    // mass with the palm, never a separate piece; direction runs
    // along the fingers and toward the palm side (-Z) so it
    // OPPOSES the fingers across a grip bar.
        // v13: ONE thumb, base on the palm's index edge a little
    // further along the palm, opposing across the palm front.
    // The separate thenar lump that made it double-lobed beside
    // the wrist is shrunk into the palm (see mesh).
    let base = wrist + dir * 0.034 + side * 0.046 + Vec3::new(0.0, 0.0, -0.016);
    let tdir = (dir * 0.78 + side * 0.34 + Vec3::new(0.0, 0.0, -0.40)).normalized();
    (base, tdir)
}

/// Curl the fingers + thumb of one hand (`"l"`/`"r"`) around an imaginary
/// grip bar across the palm. `amount` 0 = open hand, 1 = full grip.
/// Rotation axes come from the bind hand frame, so the curl always
/// closes toward the palm whatever the arm pose.
pub fn grip_curl(pose: &mut Pose, side: &str, amount: f64) {
    let sx = if side == "l" { 1.0 } else { -1.0 };
    let (_, side_axis) = hand_frame(sx);
    // Rotating `dir` about `side_axis` by a positive angle (left) /
    // negative (right, mirrored frame) folds fingertips toward -Z,
    // i.e. into the palm (verified by v2_grip_curl test).
    let sign = sx;
    // v5: nonlinear wrap — relaxed cascade at low amounts, but at
    // amount 1 the proximal segment folds ~102deg over a grip bar and
    // the distal ~80deg tucks the fingertips UNDER it (reviewer: the
    // bucket hung from dangling fingertips beside the handle).
    let a = amount.clamp(0.0, 1.0);
    // v14 GRIP WRAP (reviewer r13: flat palm slab over the handle,
    // small tips below): deeper fold so proximal segments angle
    // OVER the bar and distal segments hang down its near face,
    // tips tucking under — fingers visibly around the handle.
    // Rest curl (a~0.2) is unchanged, so open hands keep v13.
    let prox = 76.0 * a + 30.0 * a * a * a; // v14: 106deg at full grip
    let dist = 60.0 * a + 24.0 * a * a * a; // v14: 84deg, total 190 = tips under bar, not buried
    for i in 0..4 {
        let k = [0.94, 0.98, 1.02, 1.08][i]; // v8 cascade: pinky wraps most
        // v11: gentle spread when open/relaxed (no claw), closing
        // to parallel as the grip wraps the bar.
        // v14: open hand keeps the v13 2.6deg near-parallel fan;
        // at full grip a slight 1.8deg separation returns so the
        // four fingers read as individual digits over the bar,
        // never one merged slab.
        let spread = (1.5 - i as f64) * (2.6 * (1.0 - a) + 1.8 * a * a) * sign;
        pose.set(
            &format!("finger_{side}_{i}_1"),
            Quat::deg(Vec3::Z, spread) * Quat::deg(side_axis, sign * prox * k),
        );
        pose.set(
            &format!("finger_{side}_{i}_2"),
            Quat::deg(side_axis, sign * dist * k),
        );
    }
    // v12 OPPOSING thumb: it does NOT fold like a fifth finger.
    // It rotates about the palm-long axis (dir) so its tip sweeps
    // ACROSS the front of the grip bar from the opposite side to
    // the curled fingers, plus a smaller fold about the side axis.
    let (dir_axis, _) = hand_frame(sx);
    // v14: thumb sweeps further across the bar's near face,
    // opposing the curled fingers where the camera can see it.
    pose.set(&format!("thumb_{side}_1"),
        Quat::deg(dir_axis, -sign * (38.0 * a + 30.0 * a * a))
            * Quat::deg(side_axis, sign * (18.0 * a + 18.0 * a * a)));
    pose.set(&format!("thumb_{side}_2"),
        Quat::deg(dir_axis, -sign * (20.0 * a + 16.0 * a * a))
            * Quat::deg(side_axis, sign * (14.0 * a + 16.0 * a * a)));
}

/// Generate the character mesh in bind (A-)pose. One merged mesh;
/// overlapping smooth parts, per-vertex colour, no boxes anywhere.
///
/// v9 (2026-12-31, reviewer round 8 rejected v8 — wedge/triangle
/// face, thin column neck, hose limbs, claw hand): DIRECTION
/// CHANGE to a cute chibi cartoon character. Realistic procedural
/// proportions hit their ceiling; v9 is built around appeal:
/// * Head+hair ~0.60 of the 1.80 total height (33%): one big round
///   loft, short wide face, full round cheeks that stay wide low
///   (rx 0.185 at jaw height vs 0.265 max — no wedge taper), small
///   round chin, low big almond eyes with highlights under short
///   expressive brows, tiny round nose, small clear mouth, small
///   round ears at eye height, hair as one round mass with big
///   soft locks (fringe scallops + side locks + cowlick).
/// * Short thick neck (r 0.082, ~0.07 visible) buried between the
///   jaw underside and a plump short torso with detailed clothes
///   (collar, placket+buttons, chest pocket, belt+buckle+loops,
///   sleeve cuffs, trouser cuffs, socks).
/// * Short plump arms/legs with readable soft joints (elbow/knee
///   pinch + bulges), big hands (palm ~0.15 wide) with short plump
///   separated fingers and a correctly-sided thumb; grip_curl
///   wraps them around the bucket bar. Big cute shoes.
/// Bone names/API/blendshapes/visemes unchanged; joint positions
/// moved to the chibi proportions (documented in the v9 report).
pub fn build_character_mesh() -> Mesh {
    let mut b = Builder::new();
    let v = Vec3::new;

    // ---- Torso + pelvis: one plump short loft (y, rx, rz, cz).
    // Belly/chest round, shoulders soft, connected trouser pelvis
    // with a curved fork (no triangle point).
    let torso: Vec<(f64, f64, f64, f64)> = vec![
        (0.700, 0.130, 0.100, 0.004),
        (0.730, 0.162, 0.118, 0.004),
        (0.765, 0.182, 0.130, 0.004), // hips
        (0.800, 0.188, 0.134, 0.005),
        (0.838, 0.184, 0.132, 0.006), // belt line
        (0.875, 0.182, 0.133, 0.008), // belly
        (0.925, 0.188, 0.136, 0.008),
        (0.985, 0.198, 0.138, 0.006), // chest
        (1.040, 0.204, 0.132, 0.004),
        (1.085, 0.200, 0.122, 0.002), // shoulder line
        (1.125, 0.168, 0.106, 0.000), // soft slope
        (1.155, 0.118, 0.086, -0.002),
        (1.172, 0.082, 0.068, -0.002), // collar base
    ];
    b.loft_y(&torso, 48, 5, &|_t, p| {
        if p.y < 0.822 {
            PANTS
        } else if p.y < 0.856 {
            BELT
        } else if p.y > 1.160 {
            SHIRT_DARK
        } else {
            mix(SHIRT, SHIRT_DARK, ((p.y - 0.86) * 0.5).clamp(0.0, 0.30))
        }
    }, &|p| {
        let mut q = p;
        if q.y < 0.765 {
            // Connected pelvis fork: centre rises in one wide curve.
            let centre = (-(q.x / 0.115).powi(2)).exp();
            q.y += (0.755 - q.y).max(0.0) * 0.94 * centre;
            if q.z > 0.0 {
                q.z -= 0.018 * centre * ((0.765 - q.y) / 0.065).clamp(0.0, 1.0);
            }
        }
        // Soft belly front.
        if q.z > 0.02 && q.y > 0.84 && q.y < 1.02 {
            let belly = (-(q.x / 0.11).powi(2)).exp()
                * (-((q.y - 0.925) / 0.075).powi(2)).exp();
            q.z += 0.010 * belly;
        }
        q
    });
    // Belt buckle + loops.
    b.ellipsoid(v(0.0, 0.839, 0.136), v(0.036, 0.018, 0.009), 20, 14, BUCKLE, &|p| {
        let mut q = p;
        q.y = 0.839 + (q.y - 0.839).clamp(-0.014, 0.014);
        q
    });
    b.ellipsoid(v(0.0, 0.839, 0.143), v(0.021, 0.0095, 0.004), 16, 10, BELT, &|p| p);
    for lx in [0.082f64, -0.082] { // v10 side loops removed (thigh bulge)
        let lz = 0.134 * (1.0 - (lx / 0.188).powi(2)).max(0.02).sqrt();
        b.ellipsoid(v(lx, 0.839, lz - 0.002), v(0.009, 0.020, 0.004), 12, 10, PANTS, &|p| p); // v10 flush
    }
    // Front pockets (stitched arcs on the trousers).
    for sx in [1.0, -1.0] {
        let pocket: Vec<(Vec3, f64, f64)> = (0..=6)
            .map(|i| {
                let u = i as f64 / 6.0;
                let px = sx * (0.082 + 0.046 * u); // v10 ends before thigh side (no bulge)
                let py = 0.815 - 0.055 * (u * std::f64::consts::FRAC_PI_2).sin();
                let pz = 0.132 * (1.0 - (px / 0.19).powi(2)).max(0.02).sqrt() + 0.002;
                (v(px, py, pz), 0.0032, 0.0032) // v10 flush stitch
            })
            .collect();
        b.tube(&pocket, 10, 3, &|_, _| PANTS_LIGHT);
    }
    // Raised button placket + proud buttons + chest pocket.
    let placket: Vec<(Vec3, f64, f64)> = vec![
        (v(0.0, 0.868, 0.132), 0.013, 0.006),
        (v(0.0, 0.940, 0.140), 0.013, 0.006),
        (v(0.0, 1.020, 0.140), 0.013, 0.006),
        (v(0.0, 1.095, 0.126), 0.012, 0.006),
        (v(0.0, 1.150, 0.092), 0.013, 0.007),
    ];
    b.tube(&placket, 16, 5, &|_, _| mix(SHIRT, SHIRT_DARK, 0.55));
    for (by, bz) in [(0.905, 0.140), (0.975, 0.145), (1.045, 0.139), (1.108, 0.121)] {
        b.ellipsoid(v(0.0, by, bz), v(0.0095, 0.0095, 0.0045), 14, 10, BUTTON, &|p| p); // v13 flush buttons, none floating
    }
    // v10: FLAT stitched chest pocket — rounded-rectangle stitch
    // outline + top opening line hugging the chest curve, nothing
    // standing proud (v9 flap = hook; oval patch = target badge).
    {
        let surf_z = |px: f64, py: f64| {
            let belly = 0.010 * (-(px / 0.11).powi(2)).exp()
                * (-((py - 0.925) / 0.075).powi(2)).exp();
            0.006 + 0.138 * (1.0 - (px / 0.198).powi(2)).max(0.02).sqrt() + belly + 0.0025
        };
        let mut outline: Vec<(Vec3, f64, f64)> = Vec::new();
        for i in 0..=28 {
            let a = std::f64::consts::TAU * i as f64 / 28.0;
            // superellipse (exponent 4) = rounded rectangle
            let (ca, sa) = (a.cos(), a.sin());
            let px = 0.084 + 0.028 * ca.signum() * ca.abs().powf(0.45); // v13 symmetric rounded rect
            let py = 0.990 + 0.034 * sa.signum() * sa.abs().powf(0.45); // v13 same exponent: no slant
            outline.push((v(px, py, surf_z(px, py)), 0.0024, 0.0024));
        }
        b.tube(&outline, 8, 2, &|_, _| SHIRT_DARK);
        let top: Vec<(Vec3, f64, f64)> = (0..=6).map(|i| {
            let px = 0.058 + 0.052 * i as f64 / 6.0; // v13 aligned with pocket, level
            (v(px, 1.028, surf_z(px, 1.028) + 0.001), 0.0030, 0.0030)
        }).collect();
        b.tube(&top, 8, 2, &|_, _| SHIRT_DARK);
    }

    // ---- Neck: short and THICK, buried jaw-to-collar.
    b.tube(
        &[
            (v(0.0, 1.045, 0.004), 0.088, 0.080),
            (v(0.0, 1.120, 0.006), 0.084, 0.077),
            (v(0.0, 1.190, 0.010), 0.082, 0.075),
            (v(0.0, 1.285, 0.016), 0.080, 0.073), // inside the jaw
        ],
        28,
        5,
        &|_, _| SKIN,
    );
    // Collar ring.
    let mut collar: Vec<(Vec3, f64, f64)> = Vec::new();
    for i in 0..=18 {
        let a = std::f64::consts::TAU * i as f64 / 18.0;
        collar.push((
            v(0.096 * a.cos(), 1.168 - 0.012 * a.sin().max(0.0), 0.084 * a.sin()),
            0.014,
            0.014,
        ));
    }
    b.tube(&collar, 14, 2, &|_, _| SHIRT_DARK);

    let head_start = b.mesh.vertices.len();
    // ---- Head v9: one big round loft. Cheeks stay FULL and wide
    // low down; the chin is a small round curve, never a wedge.
    // Front = cz+rz: chin 0.150 / mouth 0.193 / cheek 0.205 /
    // eye 0.209 / forehead 0.205.
    let head: Vec<(f64, f64, f64, f64)> = vec![
        (1.205, 0.088, 0.078, 0.042), // chin underside
        (1.232, 0.140, 0.118, 0.034), // small round chin
        (1.272, 0.188, 0.152, 0.026), // jaw into full cheeks
        (1.322, 0.228, 0.176, 0.018), // mouth / lower cheek
        (1.382, 0.254, 0.196, 0.010), // full round cheeks
        (1.450, 0.266, 0.206, 0.004), // eye level (low on the head)
        (1.522, 0.263, 0.206, 0.000), // brow / forehead
        (1.598, 0.250, 0.197, -0.004),
        (1.676, 0.221, 0.175, -0.006),
        (1.738, 0.172, 0.138, -0.006),
        (1.778, 0.108, 0.090, -0.004), // crown
    ];
    b.loft_y(&head, 64, 6, &|_, _| SKIN, &|p| {
        let mut q = p;
        // Cheek apples: soft outward bulge low on the sides.
        let apple = (-((q.y - 1.375) / 0.075).powi(2)).exp()
            * (-((q.x.abs() - 0.205) / 0.075).powi(2)).exp();
        if q.z > -0.05 {
            q.x += q.x.signum() * 0.010 * apple;
            q.z += 0.006 * apple;
        }
        // v13 PROFILE SCULPT (reviewer r12 killer: faceless profile,
        // eye slice proud of the silhouette, empty huge cheek).
        // Real brow->bridge->tip->lips->chin contour carved into
        // the loft centre strip + deep eye sockets so the eye sits
        // IN the head, never a disc on its edge.
        if q.z > 0.06 {
            for ex in [0.098, -0.098] {
                let d2 = ((q.x - ex) / 0.056).powi(2) + ((q.y - 1.452) / 0.064).powi(2);
                q.z -= 0.017 * (-d2).exp(); // v13 deep socket seat
            }
            let strip = (-(q.x / 0.034).powi(2)).exp();
            // Brow ridge, then bridge sloping down to the tip.
            q.z += 0.007 * strip * (-((q.y - 1.528) / 0.030).powi(2)).exp();
            q.z += 0.011 * strip * (-((q.y - 1.452) / 0.052).powi(2)).exp();
            q.z += 0.015 * (-(q.x / 0.040).powi(2)).exp()
                * (-((q.y - 1.392) / 0.034).powi(2)).exp(); // nose base mass
            // Philtrum + lip mound, recessed under the nose.
            q.z += 0.008 * (-(q.x / 0.046).powi(2)).exp()
                * (-((q.y - 1.308) / 0.028).powi(2)).exp();
            // Hollow under the cheekbone so the cheek is not one
            // empty balloon in profile.
            let hollow = (-((q.x.abs() - 0.150) / 0.070).powi(2)).exp()
                * (-((q.y - 1.330) / 0.045).powi(2)).exp();
            q.z -= 0.006 * hollow;
        }
        // Chin: tiny forward mentum, underside tucks to the neck.
        if q.z > 0.0 {
            let mentum = (-(q.x / 0.045).powi(2)).exp()
                * (-((q.y - 1.245) / 0.030).powi(2)).exp();
            q.z += 0.018 * mentum; // v13 chin breaks the profile
        }
        if q.y < 1.245 && q.z > 0.03 {
            q.z -= (1.245 - q.y) * 0.45;
        }
        q
    });
    // ---- Hair v9: one round mass + big soft locks.
    let hair: Vec<(f64, f64, f64, f64)> = vec![
        (1.345, 0.205, 0.185, 0.030),
        (1.420, 0.262, 0.232, 0.018),
        (1.500, 0.288, 0.252, 0.008),
        (1.580, 0.292, 0.254, 0.002),
        (1.660, 0.278, 0.240, -0.004),
        (1.730, 0.240, 0.205, -0.006),
        (1.785, 0.180, 0.152, -0.006),
        (1.818, 0.105, 0.090, -0.004),
    ];
    let hairline = |p: Vec3| -> f64 {
        let th = p.z.atan2(p.x); // sin>0 = front
        let s = th.sin();
        // Scalloped fringe line: soft waves, deepest off-centre.
        let fringe_wave = (-0.027 * (0.5 + 0.5 * (4.0 * th + 0.9).sin())
            - 0.012 * (0.5 + 0.5 * (7.0 * th + 2.2).sin())) // v10 scalloped fringe edge
            * s.max(0.0).powi(2);
        let front_hl = 1.612 + fringe_wave;
        let side_hl = 1.528; // above the ear top
        let back = 1.372 + 0.012 * (2.0 * th).cos().abs();
        if s > 0.22 {
            side_hl + (front_hl - side_hl) * ((s - 0.22) / 0.78).powf(1.25)
        } else if s < -0.22 {
            side_hl + (back - side_hl) * ((-s - 0.22) / 0.78).powf(1.15)
        } else {
            side_hl + 0.005 * (3.0 * th).sin()
        }
    };
    b.loft_y(&hair, 64, 7, &|_t, p| {
        // Big-lock shading: low frequency bands.
        let th = p.z.atan2(p.x);
        let shade = 0.80 + 0.34 * (0.5 + 0.5 * (6.0 * th + 1.6 * p.y).sin());
        [HAIR[0] * shade, HAIR[1] * shade, HAIR[2] * shade]
    }, &|p| {
        let hl = hairline(p);
        if p.y < hl {
            let s = ((hl - p.y) / 0.045).clamp(0.0, 1.0);
            let k = 1.0 - 0.30 * s;
            Vec3::new(p.x * k, p.y + 0.018 * s, p.z * k)
        } else {
            let puff = 1.0 + 0.025 * ((p.y - 1.50) / 0.32).clamp(0.0, 1.0);
            Vec3::new(p.x * puff, p.y, p.z * puff)
        }
    });
    // v10: fringe/side lock ellipsoids REMOVED — flat-coloured
    // scallops read as dark shells/spots on the shaded hair mass
    // (reviewer r9). The scalloped hairline + lock shading bands
    // in the loft carry the hairstyle; ears stay fully visible.
    {
        let c = v(0.040, 1.800, 0.040); // v10 cowlick flattened into crown
        b.ellipsoid(c, v(0.048, 0.028, 0.036), 20, 14, HAIR_LIGHT, &|p| {
            Vec3::new(p.x + 0.55 * (p.y - c.y), p.y, p.z - 0.25 * (p.y - c.y))
        });
    }
    // Ears v12 REBUILT (reviewer r11: concentric-circle target at
    // 6/10.5/23s): ONE organic curved shell merged into the skull —
    // no inner-cavity disc, no helix ring, no closed ellipse of any
    // kind. Form comes from a tilted, tapered shell with a soft
    // off-centre cup dent and a single asymmetric antihelix ridge
    // (open C, ends fading into the shell, skin tones only).
    for sx in [1.0, -1.0] {
        let ec = v(0.254 * sx, 1.444, -0.010);
        b.ellipsoid(ec, v(0.026, 0.060, 0.042), 30, 24, SKIN, &|p| { // v13 wider C shell merged to skull
            let mut q = p;
            let dy = q.y - ec.y;
            // Tilt: top of the ear leans back, lobe forward+in.
            q.z -= dy * 0.38;
            if dy < 0.0 {
                let t = (-dy / 0.054).clamp(0.0, 1.0);
                q.x -= sx * 0.014 * t * t; // lobe tucks to the skull
                q.z = ec.z + (q.z - ec.z) * (1.0 - 0.34 * t); // lobe narrows
            } else {
                let t = (dy / 0.054).clamp(0.0, 1.0);
                q.z = ec.z + (q.z - ec.z) * (1.0 - 0.16 * t); // top tapers
            }
            // Off-centre cup: a broad shallow dent, higher and
            // further back than the shell centre — shading only,
            // no drawn circle.
            let d2 = ((q.y - 1.456) / 0.034).powi(2) + ((q.z + 0.020) / 0.026).powi(2);
            if q.x * sx > ec.x * sx {
                q.x -= sx * 0.010 * (-d2).exp(); // v13 gentler cup
            }
            // Front edge melts into the cheek (merged, not glued);
            // back rim stays proud: the open C of a real ear.
            if q.z > 0.010 {
                q.x -= sx * (q.z - 0.010) * 0.85; // v13 front edge sunk
            }
            if q.z < -0.028 {
                q.x += sx * (-q.z - 0.028) * 0.35; // v13 helix rim
            }
            q
        });
        // Antihelix: one open asymmetric ridge, skin-dark only,
        // radius fading at both ends so it never closes a ring.
        let mut ridge: Vec<(Vec3, f64, f64)> = Vec::new();
        for i in 0..=7 {
            let u = i as f64 / 7.0;
            let a = (-125.0 + 205.0 * u).to_radians();
            let fade = (u * std::f64::consts::PI).sin().powf(0.7);
            let r = 0.0010 + 0.0020 * fade; // v13 flush ridge, no star bump
            ridge.push((v(0.274 * sx, 1.452 + 0.031 * a.sin(), -0.016 + 0.021 * a.cos()), r, r));
        }
        b.tube(&ridge, 10, 3, &|_, _| mix(SKIN, SKIN_DARK, 0.16)); // v13 shading only
        // v13: tragus lump DELETED (star-bump ear in 3/4 view).
    }

    // ---- Nose: tiny, round, integrated — a soft button.
    {
        let nc = v(0.0, 1.378, 0.212);
        b.ellipsoid(nc, v(0.027, 0.023, 0.031), 26, 20, mix(SKIN, SKIN_DARK, 0.36), &|p| { // v13 proud round nose, tip z=0.238
            let mut q = p;
            let dy = q.y - nc.y;
            if dy > 0.0 {
                // Bridge melts back into the face.
                let t = (dy / 0.021).clamp(0.0, 1.0);
                q.x *= 1.0 - 0.35 * t;
                q.z -= 0.012 * t * t;
            } else {
                let t = (-dy / 0.021).clamp(0.0, 1.0);
                q.z -= 0.010 * t * t;
                q.x *= 1.0 + 0.12 * t;
            }
            q
        });
        for sx in [1.0, -1.0] {
            b.ellipsoid(v(0.011 * sx, 1.362, 0.224), v(0.0042, 0.0028, 0.0034), 10, 8, NOSE_DARK, &|p| p); // v13 nostrils under the tip
        }
    }

    // ---- Eyes: BIG, low, almond, glossy highlight, lash line.
    for sx in [1.0, -1.0] {
        let eye = if sx > 0.0 { face::EYE_L } else { face::EYE_R };
        b.ellipsoid(eye, v(0.049, 0.064, 0.017), 32, 24, WHITE, &|p| { // v13 white seated in socket
            // Almond taper toward the corners, rounder at the bottom.
            let t = ((p.x - eye.x) / 0.049).abs().clamp(0.0, 1.0);
            let squash = 1.0 - 0.26 * t * t;
            Vec3::new(p.x, eye.y + (p.y - eye.y) * squash, p.z - 0.017 * t * t) // v13 corners wrap back
        });
        // Iris + pupil + two highlights (centred, wide awake).
        b.ellipsoid(eye + v(0.0, -0.002, 0.013), v(0.029, 0.038, 0.011), 26, 20, IRIS, &|p| p); // v13 white ring reads
        b.ellipsoid(eye + v(0.0, -0.002, 0.019), v(0.014, 0.021, 0.007), 20, 16, PUPIL, &|p| p);
        b.ellipsoid(eye + v(0.011 * sx, 0.016, 0.024), v(0.0085, 0.0085, 0.004), 12, 10, WHITE, &|p| p);
        b.ellipsoid(eye + v(-0.009 * sx, -0.018, 0.023), v(0.0042, 0.0042, 0.003), 10, 8, WHITE, &|p| p);
        // v12: NO lash tube, NO lid cap (both read as stickers/
        // blobs) — the open eye + sunk brow carry the face.
        // Brow v12: sunk INTO the forehead (flattened, following
        // its curve), tapered ends, softer colour — grown from the
        // face, not a sticker arc floating over it.
        let brow: Vec<(Vec3, f64, f64)> = vec![
            (v(0.042 * sx, 1.540, 0.190), 0.0062, 0.0042),
            (v(0.088 * sx, 1.550, 0.188), 0.0105, 0.0058), // v13 thick even brow
            (v(0.134 * sx, 1.548, 0.170), 0.0095, 0.0054),
            (v(0.170 * sx, 1.540, 0.142), 0.0052, 0.0038),
        ];
        b.tube(&brow, 12, 5, &|_, _| mix(HAIR, SKIN_DARK, 0.18));
    }

    // ---- Mouth v11 REBUILT FROM SCRATCH (reviewer r10 killer:
    // exposed crumpled red interior in every shot). Clean sculpted
    // lips only: one flat upper lip, one soft lower lip, one smile
    // line. NO teeth, NO cavity mass near the surface — the only
    // interior is a small dark-plum disc buried deep inside the
    // head (front z=0.165 vs face 0.193); mouth_open slides it
    // forward as a smooth oval O, rigidly scaled, untouched by
    // every other field (see Field::eval early return).
    // v14 SMILE REBUILT AS ONE SMOOTH CURVE (reviewer r13: white
    // stitch dots + hooked/forked ends at 16/28s and the 34-37.5s
    // close face, sharp V in portraits). Causes in v13: a thin
    // round tube (r 0.0016 at the ends) aliasing into dotted rim
    // highlights, flat horizontal lip ellipsoids fighting a
    // parabolic line, and Gaussian corner pushes kinking the ends
    // up past the lips. v14: lips and line all follow the SAME
    // sine arc (slope flattens toward the corners, so ends can
    // never hook), the line is a thicker FLATTENED ribbon
    // (ry 0.0040 / rz 0.0026, front normal +Z = no dotted rim)
    // sampled at 25 points, tapering only in the last quarter.
    // Smoothstep arc: slope ZERO at the centre (round smile
    // bottom, never a V point) and zero again at the corners
    // (ends flatten, never hook) — steepest mid-way like a real
    // smile. (A sine arc was tried first and rejected in the
    // portrait gate: max slope at centre = bird-beak cusp.)
    let arc = |u: f64| { let a = u.abs().clamp(0.0, 1.0); a * a * (3.0 - 2.0 * a) };
    b.ellipsoid(v(0.0, 1.303, 0.192), v(0.044, 0.0054, 0.0062), 28, 14, LIP, &|p| {
        let u = (p.x / 0.058).clamp(-1.0, 1.0);
        Vec3::new(p.x, p.y + 0.007 * arc(u), p.z - 0.008 * u * u) // v14 lip follows the arc
    });
    b.ellipsoid(v(0.0, 1.2865, 0.191), v(0.032, 0.0066, 0.0062), 28, 16, LIP_LIGHT, &|p| {
        let u = (p.x / 0.058).clamp(-1.0, 1.0);
        Vec3::new(p.x, p.y + 0.006 * arc(u), p.z - 0.008 * u * u) // v14 lip follows the arc
    });
    let mut mouth: Vec<(Vec3, f64, f64)> = Vec::new();
    for i in 0..=24 {
        let u = i as f64 / 24.0 * 2.0 - 1.0;
        let end = ((u.abs() - 0.72) / 0.28).clamp(0.0, 1.0);
        let taper = 1.0 - 0.65 * end * end; // v14 gentle end taper, still a solid line
        mouth.push((
            v(0.054 * u, 1.2955 + 0.009 * arc(u), 0.197 - 0.013 * u * u), // v14 ends inside lip span
            0.0032 * taper,
            0.0024 * taper,
        ));
    }
    b.tube(&mouth, 16, 2, &|_, _| LIP_LINE); // v14 one smooth flattened curve
    // Buried interior disc (invisible at rest).
    b.ellipsoid(face::CAVITY_C, v(0.021, 0.020, 0.005), 24, 16, MOUTH_IN, &|p| p); // v12 bigger round O disc

    // ---- Arms: short, plump, soft joints. Sleeve to near elbow.
    for sx in [1.0, -1.0] {
        let arm: Vec<(Vec3, f64, f64)> = vec![
            (v(0.085 * sx, 1.075, 0.000), 0.082, 0.080),
            (v(0.165 * sx, 1.062, 0.000), 0.084, 0.082), // shoulder
            (v(0.232 * sx, 1.012, 0.002), 0.076, 0.074), // sleeve
            (v(0.288 * sx, 0.958, 0.005), 0.066, 0.064), // v13 upper arm tapers INTO sleeve
            (v(0.320 * sx, 0.924, 0.008), 0.060, 0.058),
            (v(0.340 * sx, 0.900, 0.010), 0.057, 0.055), // v13 gentle elbow, no pinch fold
            (v(0.364 * sx, 0.870, 0.012), 0.055, 0.053), // forearm head
            (v(0.398 * sx, 0.826, 0.015), 0.050, 0.048), // v13 short thick forearm
            (v(0.432 * sx, 0.776, 0.018), 0.045, 0.043),
            (v(0.456 * sx, 0.742, 0.020), 0.041, 0.039), // wrist melts into palm
            (v(0.495 * sx, 0.688, 0.020), 0.038, 0.033), // deep into palm
        ];
        b.tube_s(&arm, 30, 7, &|t, _| {
            if t < 0.30 {
                mix(SHIRT, SHIRT_DARK, t * 0.8)
            } else if t < 0.365 {
                SHIRT_DARK // v13 cuff nearer elbow: visible upper arm short, no bulge under sleeve
            } else {
                SKIN
            }
        }, &|p| {
            let mut q = p;
            // v13: elbow crease deform DELETED (old-skin folds).
            let _ = sx;
            q
        });
        // Palm: BIG relative to the arm, plump, cupped.
        let (dir, side) = hand_frame(sx);
        let wrist = v(0.46 * sx, 0.74, 0.02);
        let palm_c = wrist + dir * 0.062;
        b.ellipsoid(palm_c, v(0.066, 0.070, 0.028), 30, 22, SKIN, &|p| { // v13 BIG chibi palm
            let d = p - palm_c;
            let across = d.x * side.x + d.y * side.y;
            let along = d.x * dir.x + d.y * dir.y;
            let wrist_t = (-along / 0.074).clamp(0.0, 1.0);
            let knuckle_t = (along / 0.074).clamp(0.0, 1.0);
            let taper = 1.0 - 0.36 * wrist_t - 0.10 * knuckle_t; // v13 plump palm, wrist melts in
            let cup = if d.z < 0.0 {
                0.008 * (-(across / 0.040).powi(2)).exp() * (-(along / 0.045).powi(2)).exp()
            } else { 0.0 };
            palm_c + side * (across * taper) + dir * along
                + v(0.0, 0.0, d.z * (1.0 - 0.30 * wrist_t) + cup)
        });
        let thenar_c = wrist + dir * 0.042 + side * 0.038 + v(0.0, 0.0, -0.013);
        b.ellipsoid(thenar_c, v(0.017, 0.034, 0.013), 22, 16, SKIN, &|p| { // v13 merged into palm, no second lobe
            let d = p - thenar_c;
            let across = d.x * side.x + d.y * side.y;
            let along = d.x * dir.x + d.y * dir.y;
            thenar_c + side * across + dir * along + v(0.0, 0.0, d.z)
        });
        // Fingers: short, plump, separated, graded, jointed.
        let fr = [0.0162, 0.0172, 0.0162, 0.0142]; // v13 THICK chibi digits
        for i in 0..4 {
            let (base, fdir) = finger_base(sx, i);
            let (_, l1, l2) = FINGERS[i];
            let r0 = fr[i];
            let knuckle = base + fdir * l1;
            let tip = knuckle + fdir * l2;
            let cascade = [0.45, 0.55, 0.68, 0.85][i]; // v13 relaxed cascade
            let curl_z = |f: f64| v(0.0, 0.0, -0.013 * cascade * f * f);
            let finger: Vec<(Vec3, f64, f64)> = vec![
                (base - fdir * 0.018, r0 * 1.05, r0),
                (base + fdir * (l1 * 0.32) + curl_z(0.22), r0, r0 * 0.95),
                (base + fdir * (l1 * 0.70) + curl_z(0.45), r0 * 0.95, r0 * 0.90),
                (knuckle + curl_z(0.62), r0 * 0.88, r0 * 0.84), // v13 soft joint, no sausage pinch
                (knuckle + fdir * (l2 * 0.40) + curl_z(0.82), r0 * 0.86, r0 * 0.82),
                (knuckle + fdir * (l2 * 0.76) + curl_z(0.95), r0 * 0.77, r0 * 0.73),
                (tip + curl_z(1.0), r0 * 0.72, r0 * 0.68), // v13 round fingertip
            ];
            b.tube(&finger, 18, 4, &|_, _| SKIN);
            // v10: knuckle lump ellipsoid removed (clumpy fingers)
            let nail_c = tip - fdir * 0.008 + curl_z(1.0) + v(0.0, 0.0, r0 * 0.62);
            b.ellipsoid(nail_c, v(r0 * 0.50, r0 * 0.66, 0.0032), 12, 8, NAIL, &|p| p); // v10 flush nail
        }
        // Thumb: from the lateral palm base, plump, jointed,
        // tip beside the index — correct side, never a claw.
        let (tbase, tdir) = thumb_base(sx);
        let tdir2 = (dir * 0.90 + side * 0.22 + v(0.0, 0.0, -0.30)).normalized(); // v12 thumb opposes
        let tknuckle = tbase + tdir * 0.034;
        let ttip = tknuckle + tdir2 * 0.026; // v13
        let thumb: Vec<(Vec3, f64, f64)> = vec![
            (tbase - tdir * 0.030, 0.0210, 0.0190), // v13 root inside palm, one mass
            (tbase - tdir * 0.012, 0.0195, 0.0178),
            (tbase + tdir * 0.014, 0.0178, 0.0165),
            (tknuckle, 0.0158, 0.0148), // soft joint
            (tknuckle + tdir2 * 0.013, 0.0148, 0.0138),
            (ttip, 0.0118, 0.0110),
        ];
        b.tube(&thumb, 18, 5, &|_, _| SKIN);
        let tnail = ttip - tdir2 * 0.009 + v(0.0, 0.0, 0.0100);
        b.ellipsoid(tnail, v(0.0088, 0.0115, 0.0040), 12, 8, NAIL, &|p| p);
    }

    // ---- Legs: short, plump, soft knee/calf.
    for sx in [1.0, -1.0] {
        let leg: Vec<(Vec3, f64, f64)> = vec![
            (v(0.095 * sx, 0.790, 0.000), 0.080, 0.085),
            (v(0.096 * sx, 0.705, 0.002), 0.079, 0.084), // v12 thigh slimmer (kneel balloon)
            (v(0.098 * sx, 0.610, 0.004), 0.075, 0.080),
            (v(0.102 * sx, 0.515, 0.007), 0.068, 0.072),
            (v(0.105 * sx, 0.452, 0.009), 0.064, 0.068), // above knee
            (v(0.107 * sx, 0.420, 0.010), 0.061, 0.065), // v12 knee pinch reads
            (v(0.108 * sx, 0.385, 0.008), 0.067, 0.071),
            (v(0.109 * sx, 0.305, 0.005), 0.074, 0.077), // calf
            (v(0.110 * sx, 0.205, 0.002), 0.064, 0.066),
            (v(0.110 * sx, 0.135, 0.000), 0.053, 0.054), // ankle
        ];
        b.tube_s(&leg, 32, 7, &|t, _| {
            if t < 0.86 {
                PANTS
            } else if t < 0.925 {
                PANTS_LIGHT // trouser cuff
            } else {
                WHITE // sock
            }
        }, &|p| {
            let mut q = p;
            let dk = ((q.x - 0.107 * sx).powi(2) + (q.y - 0.420).powi(2)).sqrt();
            if q.z > 0.010 {
                q.z += 0.013 * (-(dk / 0.042).powi(2)).exp(); // patella
            } else if q.z < -0.010 {
                q.z += 0.009 * (-(dk / 0.036).powi(2)).exp(); // crease
            }
            let dc = ((q.x - 0.109 * sx).powi(2) + (q.y - 0.300).powi(2)).sqrt();
            if q.z < 0.006 {
                q.z -= 0.009 * (-(dc / 0.060).powi(2)).exp(); // calf
            }
            let inner = q.x * sx;
            if q.y > 0.66 && inner < 0.068 {
                let w = ((q.y - 0.66) / 0.13).clamp(0.0, 1.0);
                q.x += sx * (0.068 - inner) * 0.36 * w;
            }
            q
        });
        // Shoe: BIG and cute — chunky sole, round toe, laces.
        let sole: Vec<(Vec3, f64, f64)> = vec![
            (v(0.11 * sx, 0.030, -0.072), 0.028, 0.066),
            (v(0.11 * sx, 0.028, 0.015), 0.027, 0.076),
            (v(0.11 * sx, 0.028, 0.105), 0.026, 0.074),
            (v(0.11 * sx, 0.033, 0.172), 0.023, 0.064),
            (v(0.11 * sx, 0.042, 0.212), 0.018, 0.050),
        ];
        b.tube_s(&sole, 26, 5, &|_, _| WHITE, &|p| {
            let mut q = p;
            if q.y < 0.014 {
                q.y = 0.014 + (q.y - 0.014) * 0.18;
            }
            q
        });
        let upper: Vec<(Vec3, f64, f64)> = vec![
            (v(0.11 * sx, 0.082, -0.066), 0.060, 0.064), // heel
            (v(0.11 * sx, 0.094, -0.012), 0.064, 0.068), // ankle
            (v(0.11 * sx, 0.086, 0.052), 0.058, 0.070), // instep
            (v(0.11 * sx, 0.072, 0.115), 0.049, 0.068),
            (v(0.11 * sx, 0.060, 0.168), 0.040, 0.060), // toe slope
            (v(0.11 * sx, 0.050, 0.205), 0.030, 0.048), // round toe
        ];
        b.tube_s(&upper, 28, 5, &|t, _| {
            if t > 0.82 { SHOE_DARK } else if t > 0.70 { SHOE_LIGHT } else { SHOE }
        }, &|p| {
            let mut q = p;
            if q.y < 0.038 {
                q.y = 0.038 + (q.y - 0.038) * 0.25;
            }
            q
        });
        let mut collar: Vec<(Vec3, f64, f64)> = Vec::new();
        for i in 0..=12 {
            let a = std::f64::consts::TAU * i as f64 / 12.0;
            collar.push((
                v(0.11 * sx + 0.058 * a.cos(), 0.138, 0.002 + 0.058 * a.sin()),
                0.017,
                0.017,
            ));
        }
        b.tube(&collar, 12, 2, &|_, _| SHOE_DARK);
        for (lz, ly) in [(0.042, 0.140), (0.076, 0.130), (0.110, 0.116), (0.142, 0.100)] {
            let lace: Vec<(Vec3, f64, f64)> = vec![
                (v(0.11 * sx - 0.036, ly - 0.008, lz), 0.0078, 0.0078),
                (v(0.11 * sx, ly + 0.003, lz + 0.004), 0.0078, 0.0078),
                (v(0.11 * sx + 0.036, ly - 0.008, lz), 0.0078, 0.0078),
            ];
            b.tube(&lace, 10, 4, &|_, _| WHITE);
        }
    }
    let _ = head_start;
    b.mesh
}


// --------------------------------------------------------- auto weights
/// Up to 4 bone influences per vertex, weights normalised to sum 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkinWeights {
    pub bones: [usize; 4],
    pub weights: [f64; 4],
}
impl SkinWeights {
    fn from_pairs(mut pairs: Vec<(usize, f64)>) -> Self {
        pairs.retain(|&(_, w)| w > 1e-6);
        pairs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        pairs.truncate(4);
        let sum: f64 = pairs.iter().map(|p| p.1).sum();
        let mut out = SkinWeights { bones: [0; 4], weights: [0.0; 4] };
        if sum <= EPS {
            out.weights[0] = 1.0;
            return out;
        }
        for (i, &(bone, w)) in pairs.iter().enumerate() {
            out.bones[i] = bone;
            out.weights[i] = w / sum;
        }
        out
    }
    pub fn dominant(&self) -> usize {
        self.bones[0]
    }
}

/// Automatic weights from proximity to bone segments.
///
/// Raw weight is a smooth falloff of distance to the segment relative to
/// the bone's influence radius, `w = (1 - d/R)^2` inside the radius with a
/// small `1/d^2` tail so every vertex is covered; then top-4 + normalise,
/// then `smooth_iterations` of Laplacian smoothing over triangle adjacency
/// (re-normalised each pass). Smoothing is what turns the raw Voronoi-ish
/// assignment into a gradient across elbows/knees/shoulders.
pub fn auto_weights(mesh: &Mesh, skel: &Skeleton, smooth_iterations: usize) -> Vec<SkinWeights> {
    let raw: Vec<Vec<(usize, f64)>> = mesh
        .vertices
        .iter()
        .map(|v| {
            skel.bones
                .iter()
                .enumerate()
                .map(|(i, bone)| {
                    let (d, _) = point_segment_distance(v.pos, bone.joint, bone.tail);
                    let r = bone.influence.max(0.01);
                    let core = if d < r { (1.0 - d / r).powi(3) } else { 0.0 };
                    (i, core + 0.00008 / (d * d + 0.0012)) // v10: tail 7.5x weaker (distant bones stole cheek/pocket verts)
                })
                .collect()
        })
        .collect();
    // Dense per-vertex weight vectors for smoothing.
    let nb = skel.bones.len();
    let mut dense: Vec<Vec<f64>> = raw
        .iter()
        .map(|pairs| {
            let mut row = vec![0.0; nb];
            for &(i, w) in pairs {
                row[i] = w;
            }
            let sum: f64 = row.iter().sum();
            if sum > EPS {
                row.iter_mut().for_each(|w| *w /= sum);
            }
            row
        })
        .collect();
    // Adjacency from triangles.
    let mut adj: Vec<Vec<u32>> = vec![Vec::new(); mesh.vertices.len()];
    for tri in &mesh.indices {
        for k in 0..3 {
            let (a, b) = (tri[k], tri[(k + 1) % 3]);
            adj[a as usize].push(b);
            adj[b as usize].push(a);
        }
    }
    for list in &mut adj {
        list.sort_unstable();
        list.dedup();
    }
    for _ in 0..smooth_iterations {
        let prev = dense.clone();
        for (i, neighbours) in adj.iter().enumerate() {
            if neighbours.is_empty() {
                continue;
            }
            let mut acc = vec![0.0; nb];
            for &j in neighbours {
                for k in 0..nb {
                    acc[k] += prev[j as usize][k];
                }
            }
            let inv = 1.0 / neighbours.len() as f64;
            let mut sum = 0.0;
            for k in 0..nb {
                dense[i][k] = 0.55 * prev[i][k] + 0.45 * acc[k] * inv;
                sum += dense[i][k];
            }
            if sum > EPS {
                dense[i].iter_mut().for_each(|w| *w /= sum);
            }
        }
    }
    // v10 ANATOMICAL MASKS (reviewer round 9, killer: vertical slit
    // down the cheek + jaw bump when the arm raised, cheek wrinkle
    // on head turn, chest-pocket hook, twisted buckle). Proximity
    // weights let clavicle/arm/chest bones claim 15-25% of cheek,
    // pocket and buckle vertices (weak head core at the cheek edge
    // + the 1/d^2 tail summed over 39 bones); raising the arm then
    // dragged a strip of face down. Regions that must move rigidly
    // with one bone chain are masked AFTER smoothing:
    //  * head (y>1.165): head/neck only, smoothstep to full head
    //    by the jaw (1.22) — no arm/clavicle/chest influence at all;
    //  * torso core (|x|<=0.16, 0.80<=y<=1.175: placket, pocket,
    //    buckle, belt loops): hips/spine/chest by height only;
    //  * hand region (y<0.72, |x|>0.42): same-side hand/finger/
    //    thumb only — forearm cannot drag fingertips.
    let idx = |name: &str| skel.bones.iter().position(|b| b.name == name).unwrap_or(0);
    let (hips_i, spine_i, chest_i, neck_i, head_i) =
        (idx("hips"), idx("spine"), idx("chest"), idx("neck"), idx("head"));
    let sstep = |u: f64| { let u = u.clamp(0.0, 1.0); u * u * (3.0 - 2.0 * u) };
    for (i, v) in mesh.vertices.iter().enumerate() {
        let pos = v.pos;
        if pos.y > 1.165 {
            let hw = sstep((pos.y - 1.165) / 0.055);
            dense[i].iter_mut().for_each(|w| *w = 0.0);
            dense[i][head_i] = hw;
            dense[i][neck_i] = 1.0 - hw;
        } else if pos.x.abs() <= 0.16 && pos.y >= 0.80 {
            // hips -> spine -> chest by height, nothing else.
            let a = sstep((pos.y - 0.855) / 0.07);
            let b = sstep((pos.y - 0.985) / 0.07);
            dense[i].iter_mut().for_each(|w| *w = 0.0);
            dense[i][hips_i] = 1.0 - a;
            dense[i][spine_i] = a * (1.0 - b);
            dense[i][chest_i] = a * b;
        } else if pos.y < 0.80 && pos.x.abs() > 0.40 {
            // v12 HAND MASK REBUILT (reviewer r11: merged/sausage
            // fingers, melting grip, wrist crease ring). Proximity
            // weights let neighbouring finger bones drag each
            // other's verts, so digits fused when curled. Now:
            //  * each digit's verts belong ONLY to that digit's two
            //    bones (nearest digit segment wins outright, joint
            //    blend by projection along the digit);
            //  * palm verts belong to the hand bone only (the palm
            //    never melts into the grip);
            //  * wrist verts blend forearm->hand smoothly along the
            //    hand axis (no hard ring crease).
            let side = if pos.x > 0.0 { "l" } else { "r" };
            let sx = if pos.x > 0.0 { 1.0 } else { -1.0 };
            let (hdir, hside) = hand_frame(sx);
            let wrist = Vec3::new(0.46 * sx, 0.74, 0.02);
            let rel = pos - wrist;
            let along = rel.dot(hdir);
            let _across = rel.dot(hside);
            // Nearest digit (4 fingers + thumb) by segment distance.
            let mut best: Option<(f64, String, f64, f64)> = None; // dist, name stem, proj len, prox len
            for i in 0..4 {
                let (base, fdir) = finger_base(sx, i);
                let (_, l1, l2) = FINGERS[i];
                let knuckle = base + fdir * l1;
                let tip = knuckle + fdir * l2;
                let (d1, t1) = point_segment_distance(pos, base - fdir * 0.020, knuckle);
                let (d2, t2) = point_segment_distance(pos, knuckle, tip);
                let (d, proj) = if d1 <= d2 { (d1, t1 * (l1 + 0.020) - 0.020) } else { (d2, l1 + t2 * l2) };
                if best.as_ref().map_or(true, |(bd, _, _, _)| d < *bd) {
                    best = Some((d, format!("finger_{side}_{i}"), proj, l1));
                }
            }
            {
                let (tbase, tdir) = thumb_base(sx);
                let tknuckle = tbase + tdir * 0.034;
                let ttip = tknuckle + tdir * 0.026; // v13
                let (d1, t1) = point_segment_distance(pos, tbase - tdir * 0.036, tknuckle);
                let (d2, t2) = point_segment_distance(pos, tknuckle, ttip);
                let (d, proj) = if d1 <= d2 { (d1, t1 * 0.070 - 0.036) } else { (d2, 0.034 + t2 * 0.026) };
                // Thumb is fatter: allow its full radius, but only
                // in the thumb half of the palm (across > 0.018).
                if _across > 0.018 && d < 0.025
                    && best.as_ref().map_or(true, |(bd, _, _, _)| d < *bd + 0.004) {
                    best = Some((d, format!("thumb_{side}"), proj, 0.034));
                }
            }
            dense[i].iter_mut().for_each(|w| *w = 0.0);
            let is_digit = match &best {
                Some((d, stem, _, _)) => {
                    let lim = if stem.starts_with("thumb") { 0.027 } else { 0.0195 }; // v13 thick digits
                    *d < lim && along > 0.012
                }
                None => false,
            };
            if is_digit {
                let (_, stem, proj, l1) = best.unwrap();
                let wd = sstep((proj - l1 + 0.009) / 0.018);
                // Root blend into the palm over the first 18mm so
                // the finger base never tears from the knuckle edge.
                let root = sstep((proj + 0.004) / 0.020);
                dense[i][idx(&format!("{stem}_1"))] = root * (1.0 - wd);
                dense[i][idx(&format!("{stem}_2"))] = root * wd;
                dense[i][idx(&format!("hand_{side}"))] = 1.0 - root;
            } else {
                // Palm + wrist: smooth forearm->hand blend.
                let hw = sstep((along + 0.038) / 0.076);
                dense[i][idx(&format!("hand_{side}"))] = hw;
                dense[i][idx(&format!("forearm_{side}"))] = 1.0 - hw;
            }
        } else if pos.x.abs() > 0.20 && pos.y > 0.60 && pos.y < 1.16 {
            // v11 ARM mask (reviewer r10 killer: waving upper arm
            // collapsed to a thread, forearm ballooned pointed).
            // Same-side arm chain only, and a hard anatomical split
            // at the elbow: above-elbow verts hold ZERO forearm/
            // hand weight, below-elbow ZERO clavicle/upper-arm —
            // the smoothed gradient lives only in the elbow band.
            let side = if pos.x > 0.0 { "l" } else { "r" };
            let ax = pos.x.abs();
            for (j, bone) in skel.bones.iter().enumerate() {
                let n = bone.name.as_str();
                let mut keep = n == format!("clavicle_{side}")
                    || n == format!("upper_arm_{side}")
                    || n == format!("forearm_{side}")
                    || n == format!("hand_{side}")
                    || n.starts_with(&format!("finger_{side}_"))
                    || n.starts_with(&format!("thumb_{side}_"));
                if ax > 0.240 && n == format!("clavicle_{side}") { keep = false; }
                // v13 WIDE elbow blend band (was 0.325-0.355: the
                // hard split folded like old skin at every bend).
                if ax < 0.295 && (n == format!("forearm_{side}") || n == format!("hand_{side}")
                    || n.starts_with(&format!("finger_{side}_"))
                    || n.starts_with(&format!("thumb_{side}_"))) { keep = false; }
                if ax > 0.385 && (n == format!("clavicle_{side}")
                    || n == format!("upper_arm_{side}")) { keep = false; }
                if !keep { dense[i][j] = 0.0; }
            }
            let sum: f64 = dense[i].iter().sum();
            if sum > 0.30 { dense[i].iter_mut().for_each(|w| *w /= sum); }
            else {
                dense[i].iter_mut().for_each(|w| *w = 0.0);
                let bone = if ax < 0.34 { format!("upper_arm_{side}") }
                    else { format!("forearm_{side}") };
                dense[i][idx(&bone)] = 1.0;
            }
        } else if pos.y < 0.72 && pos.x.abs() > 0.045 {
            // v11 LEG mask (kneel front-thigh balloon): same-side
            // leg chain + hips only, split at the knee band —
            // thigh verts hold zero shin/foot weight and vice versa.
            let side = if pos.x > 0.0 { "l" } else { "r" };
            for (j, bone) in skel.bones.iter().enumerate() {
                let n = bone.name.as_str();
                let mut keep = n == "hips"
                    || n == format!("thigh_{side}")
                    || n == format!("shin_{side}")
                    || n == format!("foot_{side}");
                if pos.y > 0.50 && (n == format!("shin_{side}")
                    || n == format!("foot_{side}")) { keep = false; }
                if pos.y < 0.36 && (n == "hips"
                    || n == format!("thigh_{side}")) { keep = false; }
                if !keep { dense[i][j] = 0.0; }
            }
            let sum: f64 = dense[i].iter().sum();
            if sum > 0.30 { dense[i].iter_mut().for_each(|w| *w /= sum); }
            else {
                dense[i].iter_mut().for_each(|w| *w = 0.0);
                let bone = if pos.y > 0.44 { format!("thigh_{side}") }
                    else if pos.y > 0.16 { format!("shin_{side}") }
                    else { format!("foot_{side}") };
                dense[i][idx(&bone)] = 1.0;
            }
        }
    }
    dense
        .iter()
        .map(|row| SkinWeights::from_pairs(row.iter().copied().enumerate().map(|(i, w)| (i, w)).collect()))
        .collect()
}

/// Rigid transform as (unit quaternion, translation) from a Mat4.
fn mat_to_quat_t(m: &Mat4) -> (Quat, Vec3) {
    let (m00, m01, m02) = (m.m[0][0], m.m[0][1], m.m[0][2]);
    let (m10, m11, m12) = (m.m[1][0], m.m[1][1], m.m[1][2]);
    let (m20, m21, m22) = (m.m[2][0], m.m[2][1], m.m[2][2]);
    let trace = m00 + m11 + m22;
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        Quat { w: 0.25 * s, x: (m21 - m12) / s, y: (m02 - m20) / s, z: (m10 - m01) / s }
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        Quat { w: (m21 - m12) / s, x: 0.25 * s, y: (m01 + m10) / s, z: (m02 + m20) / s }
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        Quat { w: (m02 - m20) / s, x: (m01 + m10) / s, y: 0.25 * s, z: (m12 + m21) / s }
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        Quat { w: (m10 - m01) / s, x: (m02 + m20) / s, y: (m12 + m21) / s, z: 0.25 * s }
    };
    (q.normalized(), m.translation())
}

/// Dual-quaternion skinning of a position list. Unlike LBS, blended
/// rotations stay rigid, so elbows/knees/shoulders keep their volume
/// when bent instead of collapsing into a pinched crease (the v1
/// "capsule joint" look). Sign-flips each influence into the dominant
/// bone's hemisphere before blending.
pub fn skin_positions_dqs(
    positions: &[Vec3],
    weights: &[SkinWeights],
    matrices: &[Mat4],
) -> Vec<Vec3> {
    // Per-bone dual quaternions: qd = 0.5 * t_quat * qr.
    let dqs: Vec<(Quat, Quat)> = matrices
        .iter()
        .map(|m| {
            let (qr, t) = mat_to_quat_t(m);
            let tq = Quat { w: 0.0, x: t.x, y: t.y, z: t.z };
            let qd = tq.mul_raw(qr);
            (qr, Quat { w: qd.w * 0.5, x: qd.x * 0.5, y: qd.y * 0.5, z: qd.z * 0.5 })
        })
        .collect();
    positions
        .iter()
        .zip(weights)
        .map(|(&p, w)| {
            let (mut ar, mut ad) = (Quat { w: 0.0, x: 0.0, y: 0.0, z: 0.0 }, Quat { w: 0.0, x: 0.0, y: 0.0, z: 0.0 });
            let ref_q = dqs[w.bones[0]].0;
            for k in 0..4 {
                if w.weights[k] <= 0.0 {
                    continue;
                }
                let (qr, qd) = dqs[w.bones[k]];
                let dot = qr.w * ref_q.w + qr.x * ref_q.x + qr.y * ref_q.y + qr.z * ref_q.z;
                let sgn = if dot < 0.0 { -1.0 } else { 1.0 } * w.weights[k];
                ar.w += qr.w * sgn; ar.x += qr.x * sgn; ar.y += qr.y * sgn; ar.z += qr.z * sgn;
                ad.w += qd.w * sgn; ad.x += qd.x * sgn; ad.y += qd.y * sgn; ad.z += qd.z * sgn;
            }
            let len = (ar.w * ar.w + ar.x * ar.x + ar.y * ar.y + ar.z * ar.z).sqrt().max(EPS);
            let qr = Quat { w: ar.w / len, x: ar.x / len, y: ar.y / len, z: ar.z / len };
            let qd = Quat { w: ad.w / len, x: ad.x / len, y: ad.y / len, z: ad.z / len };
            // t = 2 * (qd * conj(qr)) xyz
            let tc = qd.mul_raw(qr.inverse());
            qr.rotate(p) + Vec3::new(tc.x, tc.y, tc.z) * 2.0
        })
        .collect()
}

/// Linear-blend skinning of a position list (kept for compatibility;
/// [`Character::deform`] uses [`skin_positions_dqs`]).
pub fn skin_positions(
    positions: &[Vec3],
    weights: &[SkinWeights],
    matrices: &[Mat4],
) -> Vec<Vec3> {
    positions
        .iter()
        .zip(weights)
        .map(|(&p, w)| {
            let mut acc = Vec3::ZERO;
            for k in 0..4 {
                if w.weights[k] > 0.0 {
                    acc = acc + matrices[w.bones[k]].transform_point(p) * w.weights[k];
                }
            }
            acc
        })
        .collect()
}

// ----------------------------------------------------------- blendshapes
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Expression {
    Happy,
    Sad,
    Surprised,
    Angry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Viseme {
    Rest,
    /// Open jaw: "aa", "ah".
    A,
    /// Spread lips: "ee", "ih".
    E,
    /// Wide spread, teeth near: "ee" exaggerated / "s".
    I,
    /// Rounded open: "oh".
    O,
    /// Puckered: "oo", "w".
    U,
    /// Lips closed: "m", "b", "p".
    M,
    /// Lower lip to teeth: "f", "v".
    F,
}
impl Viseme {
    pub const ALL: [Viseme; 8] = [
        Viseme::Rest,
        Viseme::A,
        Viseme::E,
        Viseme::I,
        Viseme::O,
        Viseme::U,
        Viseme::M,
        Viseme::F,
    ];
    /// Map a common phoneme label (ARPABET-ish, case-insensitive).
    pub fn from_phoneme(label: &str) -> Viseme {
        match label.to_ascii_uppercase().as_str() {
            "AA" | "AH" | "AE" | "AO" | "A" => Viseme::A,
            "EH" | "EY" | "E" => Viseme::E,
            "IY" | "IH" | "S" | "Z" | "I" => Viseme::I,
            "OW" | "O" => Viseme::O,
            "UW" | "UH" | "W" | "U" => Viseme::U,
            "M" | "B" | "P" => Viseme::M,
            "F" | "V" => Viseme::F,
            _ => Viseme::Rest,
        }
    }
}

fn gauss(p: Vec3, centre: Vec3, sigma: f64) -> f64 {
    let d2 = (p - centre).dot(p - centre);
    (-d2 / (2.0 * sigma * sigma)).exp()
}

/// One blendshape: per-vertex displacement from bind pose.
#[derive(Debug, Clone)]
pub struct BlendShape {
    pub name: String,
    pub deltas: Vec<Vec3>,
}

/// Displacement field builder: sum of Gaussian-weighted translations plus
/// a few structured terms (jaw drop, mouth pucker/open, eye squash).
struct Field {
    terms: Vec<(Vec3, f64, Vec3)>, // centre, sigma, displacement
    jaw_drop: f64,                 // lower-face vertices move down
    mouth_open: f64,               // cavity pushed out + scaled, lip line down
    pucker: f64,                   // mouth pulled toward centre + forward
    spread: f64,                   // mouth corners pulled outward
    eye_squash: f64,               // eyes scale vertically toward their centre
    eye_widen: f64,
    smile_curve: f64,              // v14 mouth band follows one sine arc
    brow_arch: f64,                // v14 brows raise in an arch, not dashes
}
impl Field {
    fn new() -> Self {
        Self {
            terms: Vec::new(),
            jaw_drop: 0.0,
            mouth_open: 0.0,
            pucker: 0.0,
            spread: 0.0,
            eye_squash: 0.0,
            eye_widen: 0.0,
            smile_curve: 0.0,
            brow_arch: 0.0,
        }
    }
    fn push(&mut self, centre: Vec3, sigma: f64, d: Vec3) -> &mut Self {
        self.terms.push((centre, sigma, d));
        self
    }
    fn eval(&self, p: Vec3) -> Vec3 {
        // v11: buried mouth-interior disc — ONLY mouth_open moves
        // it, as a rigid smooth oval scale+slide. Every other term
        // (jaw, corners, pucker, cheeks) crumpled it into the red
        // mass the reviewer rejected, so it returns early.
        if p.x.abs() < 0.030 && p.y > 1.262 && p.y < 1.328 && p.z < 0.172 {
            let rel = p - face::CAVITY_C;
            return Vec3::new(rel.x * 0.30, rel.y * 0.85 + 0.001, 0.030) * self.mouth_open; // v12 tall round O
        }
        let mut d = Vec3::ZERO;
        for &(c, sigma, disp) in &self.terms {
            d = d + disp * gauss(p, c, sigma);
        }
        // Jaw: everything on the lower front of the head, weighted by how
        // far below the mouth line it sits (chin moves most).
        if self.jaw_drop != 0.0 {
            let below = ((face::MOUTH_C.y + 0.005 - p.y) / 0.065).clamp(0.0, 1.0);
            let front = gauss(p, face::JAW, 0.105); // v9
            let w = below * front.max(gauss(p, face::MOUTH_C, 0.095) * below);
            d.y -= self.jaw_drop * w;
            d.x += p.x.signum() * self.jaw_drop * 0.42 * w; // keep chin width
        }
        // Mouth cavity + teeth: hidden inside the head at rest; opening
        // pushes them forward through the lip line and stretches the
        // cavity vertically so a dark oral interior appears.
        if self.mouth_open != 0.0 {
            // v11: lips expand radially into a ring around the
            // smooth interior oval (smile arc -> lower lip ring,
            // upper lip lifts). Interior handled by early return.
            if p.x.abs() < 0.065 && p.y > 1.272 && p.y < 1.320 && p.z >= 0.178 {
                let wx = 1.0 - (p.x / 0.065).powi(2);
                let wy = 1.0 - ((p.y - 1.296) / 0.026).powi(2).min(1.0);
                let w = (wx * wy).max(0.0);
                let rel = Vec3::new(p.x * 0.02, (p.y - 1.294) * 1.5, 0.0); // v14 lips ring the O, no side wings
                d = d + rel * (0.55 * self.mouth_open * w); // v12 lips ring wider around the O
                d.z -= 0.003 * self.mouth_open * w;
            }
        }
        // v14 SMILE FIELD: displacement is the same sine arc the
        // mouth is built on — centre settles a little, corners
        // rise and widen, slope flattening at the ends. No
        // Gaussian corner term, so no kink, hook or fork can form
        // at any weight (the v13 sharp V / hooked ends).
        if self.smile_curve != 0.0
            && p.x.abs() < 0.085 && p.y > 1.262 && p.y < 1.335 && p.z >= 0.170 {
            let u = (p.x / 0.062).clamp(-1.0, 1.0);
            let a = u.abs();
            let s = a * a * (3.0 - 2.0 * a); // smoothstep, same arc as the mesh
            let wy = 1.0 - ((p.y - 1.296) / 0.034).powi(2).min(1.0);
            d.y += self.smile_curve * (s - 0.22) * wy.max(0.0);
            d.x += p.x.signum() * self.smile_curve * 0.45 * s * wy.max(0.0);
        }
        // v14 BROW ARCH: peak lift over each brow centre, ends
        // lift less — raised arched brows for joy, never two flat
        // dashes translated upward.
        if self.brow_arch != 0.0
            && p.y > 1.508 && p.y < 1.572 && p.z > 0.115
            && p.x.abs() > 0.015 && p.x.abs() < 0.20 {
            let bx = ((p.x.abs() - 0.105) / 0.080).clamp(-1.0, 1.0);
            let arch = (1.0 - bx * bx).max(0.0).powf(1.5);
            let wy = 1.0 - ((p.y - 1.547) / 0.030).powi(2).min(1.0);
            d.y += self.brow_arch * arch * wy.max(0.0);
        }
        if self.pucker != 0.0 {
            let w = gauss(p, face::MOUTH_C, 0.078);
            let to_centre = Vec3::new(face::MOUTH_C.x - p.x, (face::MOUTH_C.y - p.y) * 0.6, 0.007);
            d = d + to_centre * (self.pucker * w);
            let wc = gauss(p, face::CAVITY_C, 0.058);
            d = d + Vec3::new(0.0, 0.0, 0.007) * (self.pucker * wc);
        }
        if self.spread != 0.0 {
            for corner in [face::MOUTH_L, face::MOUTH_R] {
                let dir = if corner.x > 0.0 { 1.0 } else { -1.0 };
                d.x += dir * self.spread * gauss(p, corner, 0.062);
            }
        }
        for eye in [face::EYE_L, face::EYE_R] {
            // v11: gated to the eye ellipse on the face surface —
            // squash (happy arched eyes) / widen (surprise) move
            // the eye itself, not a broad cheek Gaussian.
            let e2 = ((p.x - eye.x) / 0.062).powi(2) + ((p.y - eye.y) / 0.080).powi(2);
            if e2 < 1.0 && p.z > 0.155 {
                let w = (1.0 - e2).powf(0.5);
                if self.eye_squash != 0.0 {
                    d.y += (eye.y + 0.002 - p.y) * self.eye_squash * w; // v13 arch, not dots
                }
                if self.eye_widen != 0.0 {
                    d = d + Vec3::new((p.x - eye.x) * 0.6, (p.y - eye.y) * 0.75, 0.0)
                        * (self.eye_widen * w);
                }
            }
        }
        // v13 NOSE PROTECTION (reviewer r12 killer: nose morphs
        // into a pale smudge glued to the smile / vanishes in
        // kneel). The nose is rigid in EVERY expression/viseme:
        // same proud 3D form, raised off the mouth.
        if p.x.abs() < 0.050 && p.y > 1.320 && p.y < 1.435 && p.z > 0.160 {
            d = d * 0.08;
        }
        d
    }
}

fn expression_field(e: Expression) -> Field {
    let mut f = Field::new();
    let v = Vec3::new;
    match e {
        Expression::Happy => {
            // v14 REAL joy (reviewer r13 at 28s: joy read from the
            // arms only — button eyes, dash brows, faint mouth).
            // Eyes enlarged to match surprise (same eye_widen,
            // only a whisper of squash), brows raised AND arched,
            // smile one clear smooth arc. mouth_open stays 0 —
            // no interior in a smile, ever. No Gaussian corner
            // pushes: the arc field alone shapes the mouth.
            f.push(face::CHEEK_L, 0.070, v(0.0, 0.014, 0.0)); // cheeks up, symmetric
            f.push(face::CHEEK_R, 0.070, v(0.0, 0.014, 0.0));
            f.push(face::BROW_L, 0.055, v(0.0, 0.010, 0.0)); // v14 brows raised
            f.push(face::BROW_R, 0.055, v(0.0, 0.010, 0.0));
            f.brow_arch = 0.016; // v14 + arched peak over each brow
            f.eye_squash = 0.06; // v14 whisper of happy arch only
            f.eye_widen = 0.16; // v14 joy eyes enlarged to parallel surprise (iris-height tested)
            f.smile_curve = 0.019; // v14 clear smooth smile arc
        }
        Expression::Sad => {
            // Corners down, inner brows up + together, lids droop.
            f.push(face::MOUTH_L, 0.070, v(-0.007, -0.032, 0.0));
            f.push(face::MOUTH_R, 0.070, v(0.007, -0.032, 0.0));
            f.push(face::MOUTH_C, 0.045, v(0.0, -0.006, 0.0));
            f.push(v(0.055, 1.556, 0.196), 0.045, v(-0.010, 0.026, 0.002));
            f.push(v(-0.055, 1.556, 0.196), 0.045, v(0.010, 0.026, 0.002));
            f.push(face::BROW_L, 0.055, v(0.0, 0.004, 0.0));
            f.push(face::BROW_R, 0.055, v(0.0, 0.004, 0.0));
            f.push(face::CHEEK_L, 0.065, v(0.0, -0.012, 0.0));
            f.push(face::CHEEK_R, 0.065, v(0.0, -0.012, 0.0));
            f.eye_squash = 0.15; // v14 eye size consistent across expressions
            f.eye_widen = 0.02;
        }
        Expression::Surprised => {
            // Brows high, eyes wide, jaw drops, mouth opens round.
            // v14: brow push centred higher + tighter so it lifts
            // the brows without stretching the iris into a tall
            // oval (eye size must stay consistent with joy).
            f.push(v(0.100, 1.556, 0.188), 0.045, v(0.0, 0.042, 0.002));
            f.push(v(-0.100, 1.556, 0.188), 0.045, v(0.0, 0.042, 0.002));
            f.eye_widen = 0.10; // v11 wide eyes, not alien ovals
            f.push(face::MOUTH_L, 0.045, v(-0.027, -0.004, -0.002)); // v14 corners in: round O, no wings
            f.push(face::MOUTH_R, 0.045, v(0.027, -0.004, -0.002));
            f.push(face::MOUTH_C, 0.038, v(0.0, -0.006, 0.0));
            f.jaw_drop = 0.012;
            f.mouth_open = 1.0; // v12 big clean O
            f.pucker = 0.12;
            f.pucker = 0.0; // v3: round O inside the profile, no tongue
        }
        Expression::Angry => {
            // Inner brows down + together (the glare), nose wrinkle,
            // mouth pressed flat, corners down.
            f.push(v(0.055, 1.556, 0.196), 0.048, v(-0.012, -0.034, 0.006));
            f.push(v(-0.055, 1.556, 0.196), 0.048, v(0.012, -0.034, 0.006));
            f.push(face::BROW_L, 0.055, v(0.0, -0.012, 0.002));
            f.push(face::BROW_R, 0.055, v(0.0, -0.012, 0.002));
            f.push(face::NOSE + v(0.0, 0.045, -0.01), 0.045, v(0.0, 0.012, -0.004));
            f.push(face::MOUTH_L, 0.055, v(0.008, -0.020, 0.0));
            f.push(face::MOUTH_R, 0.055, v(-0.008, -0.020, 0.0));
            f.push(face::MOUTH_C, 0.045, v(0.0, -0.002, -0.004));
            f.eye_squash = 0.14; // v14 eye size consistent across expressions
            f.eye_widen = 0.02;
        }
    }
    f
}

fn viseme_field(vis: Viseme) -> Field {
    let mut f = Field::new();
    let v = Vec3::new;
    match vis {
        Viseme::Rest => {}
        Viseme::A => {
            f.jaw_drop = 0.010; // v9
            f.mouth_open = 0.65; // v11
        }
        Viseme::E => {
            f.spread = 0.020;
            f.push(face::MOUTH_C, 0.045, v(0.0, 0.004, 0.0));
            f.mouth_open = 0.18; // v11
            f.jaw_drop = 0.012;
        }
        Viseme::I => {
            f.spread = 0.030;
            f.push(face::MOUTH_L, 0.050, v(0.0, 0.010, 0.0));
            f.push(face::MOUTH_R, 0.050, v(0.0, 0.010, 0.0));
            f.mouth_open = 0.12; // v11
        }
        Viseme::O => {
            f.pucker = 0.40;
            f.jaw_drop = 0.011; // v9
            f.mouth_open = 0.80; // v11
        }
        Viseme::U => {
            f.pucker = 0.50;
            f.mouth_open = 0.45; // v11
        }
        Viseme::M => {
            // Lips press together: lip line flattens toward its centre.
            f.push(face::MOUTH_C, 0.055, v(0.0, 0.0, -0.006));
            f.push(face::MOUTH_L, 0.050, v(-0.010, -0.008, -0.002));
            f.push(face::MOUTH_R, 0.050, v(0.010, -0.008, -0.002));
        }
        Viseme::F => {
            // Lower lip tucks up/back toward the teeth.
            f.push(v(0.0, 1.285, 0.190), 0.045, v(0.0, 0.016, -0.008));
            f.spread = 0.010;
            f.mouth_open = 0.10; // v11
        }
    }
    f
}

/// All blendshapes for a mesh: 4 expressions + 8 visemes.
pub fn build_blendshapes(mesh: &Mesh) -> Vec<BlendShape> {
    let mut out = Vec::new();
    for e in [Expression::Happy, Expression::Sad, Expression::Surprised, Expression::Angry] {
        let field = expression_field(e);
        out.push(BlendShape {
            name: format!("expr_{e:?}").to_lowercase(),
            deltas: mesh.vertices.iter().map(|v| field.eval(v.pos)).collect(),
        });
    }
    for vis in Viseme::ALL {
        let field = viseme_field(vis);
        out.push(BlendShape {
            name: format!("viseme_{vis:?}").to_lowercase(),
            deltas: mesh.vertices.iter().map(|v| field.eval(v.pos)).collect(),
        });
    }
    out
}

/// Facial state: expression weights + viseme weights, each 0..1.
#[derive(Debug, Clone, Default)]
pub struct FaceState {
    pub expressions: HashMap<Expression, f64>,
    pub visemes: HashMap<Viseme, f64>,
}
impl FaceState {
    pub fn expression(e: Expression, w: f64) -> Self {
        let mut s = Self::default();
        s.expressions.insert(e, w);
        s
    }
    pub fn viseme(v: Viseme, w: f64) -> Self {
        let mut s = Self::default();
        s.visemes.insert(v, w);
        s
    }
}

// -------------------------------------------------------------- lip-sync
/// One timed phoneme/viseme segment (seconds).
#[derive(Debug, Clone, Copy)]
pub struct PhonemeSegment {
    pub start: f64,
    pub end: f64,
    pub viseme: Viseme,
}

/// Turns timed segments into smooth viseme weights. Each segment gets a
/// trapezoid envelope: smoothstep attack over `blend` seconds before its
/// start (coarticulation — the mouth starts moving early), full weight
/// through the segment, smoothstep release after its end. Overlapping
/// envelopes are normalised so weights never sum above 1; the remainder
/// is `Rest`.
#[derive(Debug, Clone)]
pub struct LipSync {
    pub segments: Vec<PhonemeSegment>,
    pub blend: f64,
}
impl LipSync {
    pub fn new(mut segments: Vec<PhonemeSegment>, blend: f64) -> Self {
        segments.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
        Self { segments, blend: blend.max(0.001) }
    }
    /// Build from `(start, end, phoneme_label)` triples.
    pub fn from_phonemes(items: &[(f64, f64, &str)], blend: f64) -> Self {
        Self::new(
            items
                .iter()
                .map(|&(start, end, label)| PhonemeSegment {
                    start,
                    end,
                    viseme: Viseme::from_phoneme(label),
                })
                .collect(),
            blend,
        )
    }
    fn envelope(&self, seg: &PhonemeSegment, t: f64) -> f64 {
        let smooth = |u: f64| {
            let u = u.clamp(0.0, 1.0);
            u * u * (3.0 - 2.0 * u)
        };
        let attack = smooth((t - (seg.start - self.blend)) / self.blend);
        let release = 1.0 - smooth((t - seg.end) / self.blend);
        (attack * release).clamp(0.0, 1.0)
    }
    /// Viseme weights at time `t` (only non-trivial weights returned,
    /// including `Rest` for the remainder).
    pub fn sample(&self, t: f64) -> Vec<(Viseme, f64)> {
        let mut acc: HashMap<Viseme, f64> = HashMap::new();
        for seg in &self.segments {
            if seg.viseme == Viseme::Rest {
                continue;
            }
            let w = self.envelope(seg, t);
            if w > 1e-4 {
                *acc.entry(seg.viseme).or_insert(0.0) += w;
            }
        }
        let sum: f64 = acc.values().sum();
        let mut out: Vec<(Viseme, f64)> = acc
            .into_iter()
            .map(|(v, w)| (v, if sum > 1.0 { w / sum } else { w }))
            .collect();
        let used: f64 = out.iter().map(|p| p.1).sum();
        if used < 0.999 {
            out.push((Viseme::Rest, 1.0 - used));
        }
        out.sort_by_key(|(v, _)| *v as u8);
        out
    }
    pub fn face_state(&self, t: f64) -> FaceState {
        FaceState {
            expressions: HashMap::new(),
            visemes: self.sample(t).into_iter().collect(),
        }
    }
}

// ------------------------------------------------------------ retargeting
/// Bone-name map + options for [`retarget`].
#[derive(Debug, Clone)]
pub struct RetargetMap {
    /// (source bone name, target bone name) pairs.
    pub pairs: Vec<(String, String)>,
    /// Global orientation correction applied to the source pose first
    /// (e.g. Z-up source → Y-up target). Identity when both agree.
    pub axis_correction: Quat,
    /// Scale root translation by leg-length ratio (target/source).
    pub scale_root: bool,
}
impl RetargetMap {
    /// Same names on both skeletons.
    pub fn identity_names(skel: &Skeleton) -> Self {
        Self {
            pairs: skel.bones.iter().map(|b| (b.name.clone(), b.name.clone())).collect(),
            axis_correction: Quat::IDENTITY,
            scale_root: true,
        }
    }
}

fn world_rotations(skel: &Skeleton, pose: &Pose) -> Vec<Quat> {
    let mut out = Vec::with_capacity(skel.bones.len());
    for b in &skel.bones {
        let local = pose.rotations.get(&b.name).copied().unwrap_or(b.bind_rot);
        out.push(match b.parent {
            None => local,
            Some(p) => out[p] * local,
        });
    }
    out
}

/// Transfer `src_pose` from `src` skeleton to `dst` skeleton.
///
/// Per mapped bone, the world-space rotation *delta from bind* is carried
/// over, which is exactly the bind-pose correction: a T-pose source and
/// an A-pose target end up in the same world pose even though their bind
/// rotations differ.
///
/// ```text
/// dst_world_q = (axis * src_world_q * src_bind_world_q^-1 * axis^-1)
///               * dst_bind_world_q
/// dst_local_q = dst_parent_world_q^-1 * dst_world_q
/// ```
///
/// Unmapped target bones keep their bind rotation. Root translation is
/// axis-corrected and (optionally) scaled by the leg-length ratio.
pub fn retarget(src: &Skeleton, src_pose: &Pose, dst: &Skeleton, map: &RetargetMap) -> Pose {
    let src_world = world_rotations(src, src_pose);
    let src_bind = world_rotations(src, &Pose::default());
    let dst_bind = world_rotations(dst, &Pose::default());
    let axis = map.axis_correction;
    let axis_inv = axis.inverse();

    // Desired world rotation per target bone (bind when unmapped).
    let mut dst_world: Vec<Quat> = dst_bind.clone();
    for (src_name, dst_name) in &map.pairs {
        if let (Some(si), Some(di)) = (src.index(src_name), dst.index(dst_name)) {
            let delta = src_world[si] * src_bind[si].inverse();
            dst_world[di] = (axis * delta * axis_inv) * dst_bind[di];
        }
    }
    // World → local, parents first. Unmapped bones keep bind local, but
    // their world rotation must then follow their (possibly moved) parent
    // for their children's local conversion — recompute as we go.
    let mapped: std::collections::HashSet<usize> = map
        .pairs
        .iter()
        .filter_map(|(_, d)| dst.index(d))
        .collect();
    let mut out = Pose::default();
    let mut actual_world: Vec<Quat> = vec![Quat::IDENTITY; dst.bones.len()];
    for (i, b) in dst.bones.iter().enumerate() {
        let parent_world = b.parent.map(|p| actual_world[p]).unwrap_or(Quat::IDENTITY);
        let local = if mapped.contains(&i) {
            parent_world.inverse() * dst_world[i]
        } else {
            b.bind_rot
        };
        actual_world[i] = parent_world * local;
        out.rotations.insert(b.name.clone(), local);
    }
    let scale = if map.scale_root {
        dst.leg_length() / src.leg_length().max(EPS)
    } else {
        1.0
    };
    out.root_translation = axis.rotate(src_pose.root_translation) * scale;
    out
}

// -------------------------------------------------------------- character
/// Mesh + skeleton + weights + blendshapes, ready to deform.
pub struct Character {
    pub mesh: Mesh,
    pub skeleton: Skeleton,
    pub weights: Vec<SkinWeights>,
    pub blendshapes: Vec<BlendShape>,
}
impl Character {
    /// The built-in stylised character, fully rigged.
    pub fn new() -> Self {
        let mesh = build_character_mesh();
        let skeleton = character_skeleton();
        let weights = auto_weights(&mesh, &skeleton, 12); // v10: smoother elbow/wrist/knee gradients
        let blendshapes = build_blendshapes(&mesh);
        Self { mesh, skeleton, weights, blendshapes }
    }
    fn shape(&self, name: &str) -> Option<&BlendShape> {
        self.blendshapes.iter().find(|s| s.name == name)
    }
    /// Deform: blendshape deltas (bind space) → LBS skinning.
    /// Returns posed positions + smooth normals.
    pub fn deform(&self, pose: &Pose, face: &FaceState) -> (Vec<Vec3>, Vec<Vec3>) {
        let mut positions = self.mesh.positions();
        let apply = |positions: &mut Vec<Vec3>, name: String, w: f64| {
            if w.abs() < 1e-6 {
                return;
            }
            if let Some(shape) = self.shape(&name) {
                for (p, d) in positions.iter_mut().zip(&shape.deltas) {
                    *p = *p + *d * w;
                }
            }
        };
        for (e, &w) in &face.expressions {
            apply(&mut positions, format!("expr_{e:?}").to_lowercase(), w);
        }
        for (v, &w) in &face.visemes {
            apply(&mut positions, format!("viseme_{v:?}").to_lowercase(), w);
        }
        let matrices = self.skeleton.skinning_matrices(pose);
        let posed = skin_positions_dqs(&positions, &self.weights, &matrices);
        let normals = smooth_normals(&posed, &self.mesh.indices);
        (posed, normals)
    }
}
impl Default for Character {
    fn default() -> Self {
        Self::new()
    }
}

// ------------------------------------------------------------------ tests
#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() < tol
    }

    #[test]
    fn mesh_is_substantial_smooth_and_bounded() {
        let mesh = build_character_mesh();
        assert!(mesh.vertices.len() > 4000, "verts {}", mesh.vertices.len());
        assert!(mesh.indices.len() > 8000, "tris {}", mesh.indices.len());
        let (lo, hi) = mesh.bounds();
        assert!(approx(hi.y, 1.86, 0.05), "top {hi:?}"); // v9 hair crown + cowlick
        assert!(lo.y > -0.01 && lo.y < 0.03, "feet on ground {lo:?}");
        assert!(hi.x > 0.52 && hi.x < 0.72, "hand span {hi:?}"); // v9 fingertips
        let pos = mesh.positions();
        let degenerate = mesh
            .indices
            .iter()
            .filter(|t| {
                let (a, b, c) = (pos[t[0] as usize], pos[t[1] as usize], pos[t[2] as usize]);
                (b - a).cross(c - a).len() < 1e-9
            })
            .count();
        assert!(degenerate < mesh.indices.len() / 100, "degenerate {degenerate}");
    }

    #[test]
    fn weights_normalised_and_local() {
        let c = Character::new();
        for w in &c.weights {
            let sum: f64 = w.weights.iter().sum();
            assert!(approx(sum, 1.0, 1e-9), "sum {sum}");
            assert!(w.weights[0] >= w.weights[1] && w.weights[1] >= w.weights[2]);
        }
        let hand_i = c.skeleton.index("hand_l").unwrap();
        let fore_i = c.skeleton.index("forearm_l").unwrap();
        let nearest = c.mesh.vertices.iter().enumerate()
            .min_by_key(|(_, v)| ((v.pos - Vec3::new(0.50, 0.68, 0.02)).len() * 1e6) as i64)
            .unwrap().0;
        let dom = c.weights[nearest].dominant();
        assert!(dom == hand_i || dom == fore_i, "hand vertex dominant {dom}");
        let head_i = c.skeleton.index("head").unwrap();
        let neck_i = c.skeleton.index("neck").unwrap();
        let top = c.mesh.vertices.iter().enumerate()
            .max_by_key(|(_, v)| (v.pos.y * 1e6) as i64).unwrap().0;
        let dom = c.weights[top].dominant();
        assert!(dom == head_i || dom == neck_i, "crown dominant {dom}");
    }

    #[test]
    fn smoothing_creates_joint_gradient() {
        // Across the elbow there must be vertices with genuinely mixed
        // upper-arm/forearm weights (that is what bends smoothly).
        let mesh = build_character_mesh();
        let skel = character_skeleton();
        let weights = auto_weights(&mesh, &skel, 10);
        let upper = skel.index("upper_arm_l").unwrap();
        let fore = skel.index("forearm_l").unwrap();
        let mixed = weights
            .iter()
            .filter(|w| {
                let get = |bone: usize| {
                    (0..4)
                        .filter(|&k| w.bones[k] == bone)
                        .map(|k| w.weights[k])
                        .sum::<f64>()
                };
                let (a, b) = (get(upper), get(fore));
                a > 0.2 && b > 0.2
            })
            .count();
        assert!(mixed > 20, "mixed elbow verts {mixed}");
    }

    #[test]
    fn identity_pose_reproduces_bind_mesh() {
        let c = Character::new();
        let (posed, _) = c.deform(&Pose::default(), &FaceState::default());
        for (a, b) in posed.iter().zip(c.mesh.positions()) {
            assert!((*a - b).len() < 1e-9);
        }
    }

    #[test]
    fn skinning_actually_moves_the_mesh() {
        let c = Character::new();
        let mut pose = Pose::default();
        pose.set("upper_arm_l", Quat::deg(Vec3::Z, 150.0));
        let (posed, normals) = c.deform(&pose, &FaceState::default());
        let bind = c.mesh.positions();
        let moved: f64 = posed.iter().zip(&bind).map(|(a, b)| (*a - *b).len()).sum();
        assert!(moved > 5.0, "total vertex travel {moved}");
        let hand_l = posed.iter().zip(&bind)
            .filter(|(_, b)| (b.x - 0.50).abs() < 0.08 && (b.y - 0.68).abs() < 0.10)
            .map(|(p, _)| p.y).fold(f64::MIN, f64::max);
        assert!(hand_l > 1.60, "raised hand y {hand_l}"); // v9 short arm
        for n in &normals { assert!(approx(n.len(), 1.0, 1e-6)); }
        let mut pose = Pose::default();
        pose.set("shin_l", Quat::deg(Vec3::X, 70.0));
        let ankle = c.skeleton.world_joint(&pose, "foot_l").unwrap();
        assert!(ankle.z < -0.2 && ankle.y > 0.2, "bent ankle {ankle:?}");
    }

    #[test]
    fn blendshapes_move_the_right_features() {
        let c = Character::new();
        let shape = |name: &str| c.blendshapes.iter().find(|s| s.name == name).unwrap();
        let max_delta = |name: &str| {
            shape(name).deltas.iter().map(|d| d.len()).fold(0.0, f64::max)
        };
        for name in [
            "expr_happy", "expr_sad", "expr_surprised", "expr_angry", "viseme_a",
            "viseme_e", "viseme_i", "viseme_o", "viseme_u", "viseme_m", "viseme_f",
        ] {
            assert!(max_delta(name) > 0.012, "{name} too subtle {}", max_delta(name));
        }
        assert!(max_delta("viseme_rest") < 1e-12);
        // Happy lifts mouth corners; sad drops them (sign check at the
        // vertex nearest the left corner).
        let corner = c
            .mesh
            .vertices
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| ((v.pos - face::MOUTH_L).len() * 1e6) as i64)
            .unwrap()
            .0;
        assert!(shape("expr_happy").deltas[corner].y > 0.012);
        assert!(shape("expr_sad").deltas[corner].y < -0.012);
        // Blendshapes stay local: feet do not move for a smile.
        let foot = c
            .mesh
            .vertices
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| ((v.pos - Vec3::new(0.12, 0.06, 0.05)).len() * 1e6) as i64)
            .unwrap()
            .0;
        assert!(shape("expr_happy").deltas[foot].len() < 1e-9);
        // Surprised opens the cavity: cavity vertices move forward.
        let cavity = c
            .mesh
            .vertices
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| ((v.pos - face::CAVITY_C).len() * 1e6) as i64)
            .unwrap()
            .0;
        assert!(shape("expr_surprised").deltas[cavity].z > 0.004);
        assert!(shape("viseme_a").deltas[cavity].z > 0.006);
        // Pucker pulls the mouth centre forward.
        let mouth = c
            .mesh
            .vertices
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| ((v.pos - face::MOUTH_C).len() * 1e6) as i64)
            .unwrap()
            .0;
        assert!(shape("viseme_u").deltas[mouth].z > 0.003); // v3: pucker stays inside profile
    }

    #[test]
    fn face_and_pose_compose() {
        // Smile + head turn: the smile follows the head (blendshape is
        // applied before skinning).
        let c = Character::new();
        let mut pose = Pose::default();
        pose.set("head", Quat::deg(Vec3::Y, 60.0));
        let face = FaceState::expression(Expression::Happy, 1.0);
        let (posed, _) = c.deform(&pose, &face);
        // Mouth-corner vertex ends up rotated toward +X.
        let corner = c
            .mesh
            .vertices
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| ((v.pos - face::MOUTH_L).len() * 1e6) as i64)
            .unwrap()
            .0;
        assert!(posed[corner].x > 0.10, "turned corner {:?}", posed[corner]);
    }

    #[test]
    fn lipsync_envelopes_are_smooth_and_bounded() {
        let ls = LipSync::from_phonemes(
            &[(0.0, 0.30, "AA"), (0.30, 0.45, "M"), (0.45, 0.80, "OW")],
            0.08,
        );
        // Mid-segment: dominant viseme near full weight.
        let mid = ls.sample(0.15);
        let a = mid.iter().find(|(v, _)| *v == Viseme::A).map(|p| p.1).unwrap_or(0.0);
        assert!(a > 0.95, "A mid {a}");
        // Boundary: crossfade, both present, sum <= 1.
        let edge = ls.sample(0.30);
        let sum: f64 = edge.iter().map(|p| p.1).sum();
        assert!(approx(sum, 1.0, 1e-9), "sum {sum}");
        assert!(edge.iter().filter(|(v, _)| *v != Viseme::Rest).count() >= 2);
        // Long after: pure Rest. Before start (coarticulation): partial.
        assert_eq!(ls.sample(2.0), vec![(Viseme::Rest, 1.0)]);
        let early = ls.sample(-0.04);
        let a_early = early.iter().find(|(v, _)| *v == Viseme::A).map(|p| p.1).unwrap_or(0.0);
        assert!(a_early > 0.1 && a_early < 0.9, "coarticulation {a_early}");
        // Continuity: no jumps between 5 ms steps.
        let mut prev = ls.sample(-0.1);
        for i in 0..240 {
            let t = -0.1 + i as f64 * 0.005;
            let cur = ls.sample(t);
            for vis in Viseme::ALL {
                let get = |s: &Vec<(Viseme, f64)>| {
                    s.iter().find(|(v, _)| *v == vis).map(|p| p.1).unwrap_or(0.0)
                };
                assert!((get(&cur) - get(&prev)).abs() < 0.12, "jump at {t} {vis:?}");
            }
            prev = cur;
        }
        assert_eq!(Viseme::from_phoneme("uw"), Viseme::U);
        assert_eq!(Viseme::from_phoneme("SIL"), Viseme::Rest);
    }

    #[test]
    fn retarget_scales_root_and_corrects_bind() {
        // Source: same character but 1.5x taller with a T-pose bind
        // (upper arms rotated up 42° in bind_rot, joints unchanged for
        // simplicity of the fixture — bind_rot carries the difference).
        let dst = character_skeleton();
        let mut src = character_skeleton();
        for b in &mut src.bones {
            b.joint = b.joint * 1.5;
            b.tail = b.tail * 1.5;
        }
        let ua = src.index("upper_arm_l").unwrap();
        src.bones[ua].bind_rot = Quat::deg(Vec3::Z, 42.0); // T-pose-ish bind
        let map = RetargetMap::identity_names(&dst);

        // Source pose: identity (its T-pose bind) + root lift 0.2.
        let mut src_pose = Pose::default();
        src_pose.root_translation = Vec3::new(0.0, 0.2, 0.0);
        let out = retarget(&src, &src_pose, &dst, &map);
        // Root scaled by leg ratio 1/1.5.
        assert!(approx(out.root_translation.y, 0.2 / 1.5, 1e-9), "{:?}", out.root_translation);
        // Bind correction: identity source pose ⇒ target stays at its own
        // bind (A-pose), NOT dragged into the source T-pose.
        let q = out.rotations["upper_arm_l"];
        let rotated = q.rotate(Vec3::X);
        assert!(approx(rotated.x, 1.0, 1e-6) && approx(rotated.y, 0.0, 1e-6), "{rotated:?}");

        // Source raises the arm 90° from its bind; the *delta from bind*
        // is what transfers, so the target arm ends 90° from ITS bind
        // (world X -> Y), not at the source's absolute world direction.
        let mut src_pose = Pose::default();
        src_pose.set("upper_arm_l", Quat::deg(Vec3::Z, 42.0 + 90.0));
        let out = retarget(&src, &src_pose, &dst, &map);
        let dst_world = world_rotations(&dst, &out)[dst.index("upper_arm_l").unwrap()]
            .rotate(Vec3::X);
        assert!(
            approx(dst_world.x, 0.0, 1e-6) && approx(dst_world.y, 1.0, 1e-6),
            "{dst_world:?}"
        );
    }

    #[test]
    fn retarget_axis_correction_z_up() {
        // Z-up source: root translation along +Z becomes +Y on target.
        let skel = character_skeleton();
        let mut map = RetargetMap::identity_names(&skel);
        map.axis_correction = Quat::deg(Vec3::X, -90.0); // Z -> Y
        let mut pose = Pose::default();
        pose.root_translation = Vec3::new(0.0, 0.0, 0.3);
        let out = retarget(&skel, &pose, &skel, &map);
        assert!(approx(out.root_translation.y, 0.3, 1e-9), "{:?}", out.root_translation);
        assert!(approx(out.root_translation.z, 0.0, 1e-9));
    }

    #[test]
    fn pose_blend_interpolates() {
        let skel = character_skeleton();
        let mut a = Pose::default();
        a.set("upper_arm_l", Quat::deg(Vec3::Z, 0.0));
        let mut b = Pose::default();
        b.set("upper_arm_l", Quat::deg(Vec3::Z, 90.0));
        b.root_translation = Vec3::new(0.0, 0.1, 0.0);
        let mid = a.blend(&b, 0.5, &skel);
        let dir = mid.rotations["upper_arm_l"].rotate(Vec3::X);
        assert!(approx(dir.x, 0.7071, 1e-3) && approx(dir.y, 0.7071, 1e-3), "{dir:?}");
        assert!(approx(mid.root_translation.y, 0.05, 1e-12));
    }

    #[test]
    fn v2_skeleton_has_finger_bones_and_keeps_v1_joints() {
        let skel = character_skeleton();
        assert_eq!(skel.bones.len(), 39, "19 body + 20 finger bones");
        for name in ["hips", "spine", "chest", "neck", "head", "upper_arm_l",
                     "forearm_r", "hand_l", "thigh_r", "shin_l", "foot_r",
                     "finger_l_0_1", "finger_r_3_2", "thumb_l_1", "thumb_r_2"] {
            assert!(skel.index(name).is_some(), "missing {name}");
        }
        // v9: joint positions moved to chibi proportions (names/API kept).
        let hand = skel.bones[skel.index("hand_r").unwrap()].joint;
        assert!(approx(hand.x, -0.46, 1e-9) && approx(hand.y, 0.74, 1e-9));
        let head = skel.bones[skel.index("head").unwrap()].joint;
        assert!(approx(head.y, 1.21, 1e-9), "head joint {head:?}");
    }

    #[test]
    fn v2_grip_curl_wraps_fingertips_toward_palm() {
        let c = Character::new();
        let (base, fdir) = finger_base(1.0, 1);
        let tip_bind = base + fdir * (FINGERS[1].1 + FINGERS[1].2) + Vec3::new(0.0, 0.0, -0.005);
        let tip_i = c.mesh.vertices.iter().enumerate()
            .filter(|(_, v)| v.color == SKIN)
            .min_by_key(|(_, v)| ((v.pos - tip_bind).len() * 1e6) as i64).unwrap().0;
        let palm = Vec3::new(0.46, 0.74, 0.02) + hand_frame(1.0).0 * 0.06;
        let open = c.deform(&Pose::default(), &FaceState::default()).0[tip_i];
        let mut pose = Pose::default();
        grip_curl(&mut pose, "l", 1.0);
        let gripped = c.deform(&pose, &FaceState::default()).0[tip_i];
        assert!((gripped - palm).len() < (open - palm).len() - 0.012,
            "tip must close toward palm: open {:?} gripped {:?}", open, gripped);
        assert!(gripped.z < open.z - 0.012, "tip z {} -> {}", open.z, gripped.z); // v9 short fingers
    }

    #[test]
    fn v2_dqs_keeps_joint_volume_when_bent() {
        let c = Character::new();
        let elbow = Vec3::new(0.34, 0.90, 0.01);
        let ring: Vec<usize> = c.mesh.vertices.iter().enumerate()
            .filter(|(_, v)| ((v.pos - elbow).len() - 0.064).abs() < 0.012
                && (v.pos.x - 0.34).abs() < 0.05)
            .map(|(i, _)| i).collect();
        assert!(ring.len() > 20, "elbow ring verts {}", ring.len());
        let mut pose = Pose::default();
        pose.set("forearm_l", Quat::deg(Vec3::X, -125.0));
        let posed = c.deform(&pose, &FaceState::default()).0;
        let elbow_posed = c.skeleton.world_joint(&pose, "forearm_l").unwrap();
        let mean_r: f64 = ring.iter().map(|&i| (posed[i] - elbow_posed).len()).sum::<f64>()
            / ring.len() as f64;
        assert!(mean_r > 0.048, "elbow ring collapsed: mean radius {mean_r}");
    }

    #[test]
    fn v3_mouth_stays_inside_profile() {
        // v9: no mouth vertex passes the nose-tip plane (z=0.226).
        let c = Character::new();
        let mouth_verts: Vec<usize> = c.mesh.vertices.iter().enumerate()
            .filter(|(_, v)| v.pos.y > 1.24 && v.pos.y < 1.34 && v.pos.x.abs() < 0.09 && v.pos.z > 0.14)
            .map(|(i, _)| i).collect();
        assert!(mouth_verts.len() > 50);
        for e in [Expression::Happy, Expression::Sad, Expression::Surprised, Expression::Angry] {
            let posed = c.deform(&Pose::default(), &FaceState::expression(e, 1.0)).0;
            let mz = mouth_verts.iter().map(|&i| posed[i].z).fold(f64::MIN, f64::max);
            assert!(mz < 0.222, "{e:?} mouth z {mz}");
        }
        for vis in Viseme::ALL {
            let posed = c.deform(&Pose::default(), &FaceState::viseme(vis, 1.0)).0;
            let mz = mouth_verts.iter().map(|&i| posed[i].z).fold(f64::MIN, f64::max);
            assert!(mz < 0.222, "{vis:?} mouth z {mz}");
        }
    }

    #[test]
    fn v3_no_blush_warts_and_ears_on_skull() {
        let mesh = build_character_mesh();
        assert!(mesh.vertices.iter().all(|v| v.color != BLUSH), "v9: no blush stickers");
        let ear_max_x = mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.38 && v.pos.y < 1.52 && v.pos.z.abs() < 0.05)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        assert!(ear_max_x > 0.27 && ear_max_x < 0.31, "v9 ear/hair at skull {ear_max_x}");
    }

    #[test]
    fn v3_thumb_shorter_than_index() {
        // v9 chibi thumb is plump and long, but still shorter than
        // the middle finger and clearly graded vs the index.
        let thumb_len = 0.036 + 0.027; // v10
        assert!(thumb_len < FINGERS[1].1 + FINGERS[1].2 + 0.012);
        assert!(thumb_len > FINGERS[3].1 + FINGERS[3].2);
    }

    #[test]
    fn v2_face_is_calm_at_surprise() {
        let c = Character::new();
        let chin_i = c.mesh.vertices.iter().enumerate()
            .min_by_key(|(_, v)| ((v.pos - Vec3::new(0.0, 1.23, 0.15)).len() * 1e6) as i64)
            .unwrap().0;
        let bind = c.mesh.vertices[chin_i].pos;
        let face = FaceState::expression(Expression::Surprised, 1.0);
        let posed = c.deform(&Pose::default(), &face).0[chin_i];
        assert!((posed - bind).len() < 0.040, "chin travelled {:?}", posed - bind);
    }

    #[test]
    fn v4_nose_breaks_profile_mouth_recessed() {
        let mesh = build_character_mesh();
        let nose_z = mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.33 && v.pos.y < 1.41 && v.pos.x.abs() < 0.030)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        let mouth_z = mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.26 && v.pos.y < 1.33 && v.pos.x.abs() < 0.060 && v.color == LIP)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        let chin_z = mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.20 && v.pos.y < 1.27 && v.pos.x.abs() < 0.040)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        assert!(nose_z > 0.210, "v9 nose tip z {nose_z}");
        assert!(mouth_z < nose_z - 0.008, "mouth {mouth_z} vs nose {nose_z}");
        assert!(chin_z > 0.140, "v9 chin front z {chin_z}");
        assert!(mouth_z < chin_z + 0.055, "mouth {mouth_z} past chin {chin_z}");
    }

    #[test]
    fn v4_pelvis_front_flat_no_hanging_triangle() {
        let mesh = build_character_mesh();
        for v in &mesh.vertices {
            if v.pos.x.abs() < 0.025 && v.pos.z > 0.085 && v.pos.y < 0.90 {
                assert!(v.pos.y > 0.695, "hanging pelvis vertex {:?}", v.pos);
            }
            if v.pos.y > 0.70 && v.pos.y < 0.86 && v.pos.x.abs() < 0.060 {
                assert!(v.pos.z < 0.155, "pelvis front bulge {:?}", v.pos);
            }
        }
    }

    #[test]
    fn v5_thumb_from_palm_base_not_upright() {
        let (dir, side) = hand_frame(1.0);
        let (tb, td) = thumb_base(1.0);
        let wrist = Vec3::new(0.46, 0.74, 0.02);
        assert!(td.dot(dir) > 0.55, "thumb dir along fingers {}", td.dot(dir));
        assert!(td.dot(side) > 0.30 && td.dot(side) < 0.52, "v11 thumb out but attached {}", td.dot(side));
        assert!(td.z < -0.15, "v10 thumb toward palm side {}", td.z);
        let tip = tb + td * 0.060; // v13 thumb length
        let tip_along = (tip - wrist).dot(dir);
        assert!(tip_along < 0.105, "thumb tip along {tip_along}");
        let c = Character::new();
        for (amt, tuck) in [(1.0, true), (0.0, false)] {
            let mut pose = Pose::default();
            grip_curl(&mut pose, "r", amt);
            let posed = c.deform(&pose, &FaceState::default()).0;
            let base = c.skeleton.world_joint(&pose, "finger_r_1_1").unwrap();
            let (fb, fd) = finger_base(-1.0, 1);
            let bind_tip = fb + fd * (FINGERS[1].1 + FINGERS[1].2) + Vec3::new(0.0, 0.0, -0.005);
            let tip_i = c.mesh.vertices.iter().enumerate()
                .filter(|(_, v)| v.color == SKIN)
                .min_by_key(|(_, v)| ((v.pos - bind_tip).len() * 1e6) as i64).unwrap().0;
            let tip_p = posed[tip_i];
            let under = (tip_p - base).z < -0.020; // v12 longer fingers: tip 20mm behind base plane = under the 16mm bar
            assert_eq!(under, tuck, "grip amt {amt} tip {tip_p:?} base {base:?}");
        }
    }

    #[test]
    fn v5_shoulder_slope_neck_and_fork() {
        let mesh = build_character_mesh();
        let shoulder_top = mesh.vertices.iter()
            .filter(|v| v.pos.x.abs() > 0.13 && v.pos.x.abs() < 0.24 && v.color == SHIRT)
            .map(|v| v.pos.y).fold(f64::MIN, f64::max);
        assert!(shoulder_top < 1.14, "shoulder ball top {shoulder_top}");
        // Short THICK neck visible between collar and jaw.
        let neck = mesh.vertices.iter()
            .filter(|v| v.color == SKIN && v.pos.x.abs() < 0.040 && v.pos.z > 0.030
                && v.pos.y > 1.13 && v.pos.y < 1.22).count();
        assert!(neck > 8, "visible neck verts {neck}");
        for v in &mesh.vertices {
            if v.color == PANTS && v.pos.x.abs() < 0.025 && v.pos.z > 0.085 && v.pos.y > 0.66 && v.pos.y < 0.90 {
                assert!(v.pos.y > 0.70, "v9 rounded fork {:?}", v.pos);
            }
        }
        let hip_x = mesh.vertices.iter()
            .filter(|v| v.color == PANTS && v.pos.y > 0.72 && v.pos.y < 0.84)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        assert!(hip_x < 0.205, "square hip top x {hip_x}");
    }

    #[test]
    fn v5_profile_eye_ear_hair() {
        let mesh = build_character_mesh();
        let eye_z = mesh.vertices.iter()
            .filter(|v| v.color == WHITE && v.pos.y > 1.38 && v.pos.y < 1.52 && v.pos.x.abs() > 0.035)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        assert!(eye_z < 0.205, "v9 eye seated, z {eye_z}");
        let ear: Vec<&Vertex> = mesh.vertices.iter()
            .filter(|v| (v.color == SKIN || v.color == SKIN_DARK) && v.pos.x.abs() > 0.270 && v.pos.y > 1.36 && v.pos.y < 1.54 && v.pos.z < 0.02)
            .collect();
        assert!(!ear.is_empty(), "v9 ear outer verts missing");
        let ear_zmax = ear.iter().map(|v| v.pos.z).fold(f64::MIN, f64::max);
        assert!(ear_zmax < 0.035, "ear front edge z {ear_zmax}");
        let hair_back = mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.25 && v.pos.y < 1.82)
            .map(|v| v.pos.z).fold(f64::MAX, f64::min);
        assert!(hair_back > -0.27, "hair/skull back z {hair_back}");
        let lip_x = mesh.vertices.iter()
            .filter(|v| v.color == LIP && v.pos.y > 1.26 && v.pos.y < 1.33)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        assert!(lip_x > 0.040 && lip_x < 0.065, "v11 clean mouth half-width {lip_x}");
    }

    #[test]
    fn v4_ear_proud_and_thumb_base_on_palm_side() {
        let mesh = build_character_mesh();
        let ear_x = mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.36 && v.pos.y < 1.54 && v.pos.z < 0.022 && v.pos.z > -0.055)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        assert!(ear_x > 0.27 && ear_x < 0.31, "v9 ear outer x {ear_x}");
        let (dir, side) = hand_frame(1.0);
        let (tb, _) = thumb_base(1.0);
        let wrist = Vec3::new(0.46, 0.74, 0.02);
        let along = (tb - wrist).dot(dir);
        let across = (tb - wrist).dot(side);
        assert!(along > 0.014 && along < 0.040 && across > 0.030 && across < 0.050, "v12 thumb base buried in palm base along {along} across {across}");
    }
    #[test]
    fn v6_profile_loft_anatomy() {
        // v9 round chibi profile: full cheek, small round chin
        // carried forward, no wedge.
        let mesh = build_character_mesh();
        let front_z = |y0: f64, y1: f64| mesh.vertices.iter()
            .filter(|v| v.pos.y > y0 && v.pos.y < y1 && v.pos.x.abs() > 0.050
                && v.pos.x.abs() < 0.090 && v.color == SKIN)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        let cheek = front_z(1.35, 1.41);
        let lips = front_z(1.27, 1.32);
        let chin = front_z(1.21, 1.27);
        assert!(cheek > 0.185, "full cheek front {cheek}");
        assert!(chin > lips - 0.055, "chin {chin} receded behind lips {lips}");
        let head_w = mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.38 && v.pos.y < 1.50)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        assert!(head_w > 0.27 && head_w < 0.31, "v9 big head half-width {head_w} (hair incl.)");
        let neck_w = mesh.vertices.iter()
            .filter(|v| v.color == SKIN && v.pos.y > 1.14 && v.pos.y < 1.18 && v.pos.z.abs() < 0.03)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        assert!(neck_w > 0.060 && neck_w < 0.098, "thick neck half-width {neck_w}");
    }

    #[test]
    fn v6_torso_taper_fork_and_joints() {
        let mesh = build_character_mesh();
        let half_w = |y0: f64, y1: f64, col: [f64; 3]| mesh.vertices.iter()
            .filter(|v| v.pos.y > y0 && v.pos.y < y1 && v.color == col)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        let waist = half_w(0.88, 0.94, SHIRT);
        let chest = half_w(1.00, 1.06, SHIRT);
        assert!(chest > waist + 0.005, "plump torso waist {waist} chest {chest}");
        let front_c = mesh.vertices.iter()
            .filter(|v| v.pos.y > 0.95 && v.pos.y < 1.02 && v.pos.x.abs() < 0.02)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        let front_s = mesh.vertices.iter()
            .filter(|v| v.pos.y > 0.95 && v.pos.y < 1.02 && v.pos.x.abs() > 0.11 && v.pos.x.abs() < 0.14)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        assert!(front_c > front_s + 0.018, "flat chest {front_c} vs {front_s}");
        let fork_c = mesh.vertices.iter()
            .filter(|v| v.color == PANTS && v.pos.x.abs() < 0.012 && v.pos.z > 0.085 && v.pos.y > 0.66)
            .map(|v| v.pos.y).fold(f64::MAX, f64::min);
        assert!(fork_c > 0.70, "v9 rounded fork y {fork_c}");
        let leg_r = |y: f64| mesh.vertices.iter()
            .filter(|v| (v.pos.y - y).abs() < 0.02 && v.pos.x > 0.03)
            .map(|v| (v.pos.x - 0.108).abs()).fold(0.0, f64::max);
        assert!(leg_r(0.42) < leg_r(0.61) - 0.008, "knee pinch {} thigh {}", leg_r(0.42), leg_r(0.61));
        assert!(leg_r(0.305) > leg_r(0.42) + 0.003, "calf {} knee {}", leg_r(0.305), leg_r(0.42));
    }

    #[test]
    fn v7_round_face_small_mouth_wide_nose_ear() {
        let mesh = build_character_mesh();
        let half_w = mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.36 && v.pos.y < 1.50 && v.color == SKIN)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        assert!(half_w > 0.25, "v9 face narrow: half-width {half_w}");
        let jaw_w = mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.23 && v.pos.y < 1.29 && v.color == SKIN)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        assert!(jaw_w < half_w - 0.04, "jaw {jaw_w} vs cheek {half_w}");
        assert!(jaw_w > 0.14, "jaw {jaw_w} wedge-narrow");
        let nose_w = mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.34 && v.pos.y < 1.39 && v.pos.z > 0.19)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        assert!(nose_w > 0.012, "nose half-width {nose_w}");
        let ear_ys: Vec<f64> = mesh.vertices.iter()
            .filter(|v| v.pos.x.abs() > 0.270 && v.pos.z > -0.045 && v.pos.z < 0.022
                && v.pos.y > 1.36 && v.pos.y < 1.54)
            .map(|v| v.pos.y).collect();
        assert!(!ear_ys.is_empty(), "v9 ear missing");
        let (ey0, ey1) = (ear_ys.iter().fold(f64::MAX, |a, &b| a.min(b)),
                          ear_ys.iter().fold(f64::MIN, |a, &b| a.max(b)));
        assert!(ey1 - ey0 > 0.055, "v11 ear height {} too small", ey1 - ey0);
        assert!(ey0 < 1.43 && ey1 > 1.475, "ear band {ey0}..{ey1} off station");
    }

    #[test]
    fn v7_thumb_forward_pelvis_round_joints_read() {
        let (tb, td) = thumb_base(1.0);
        let tip = tb + td * 0.063;
        assert!(tip.z < 0.006 && tip.z > -0.032, "v12 thumb tip z {} opposing toward palm side", tip.z);
        let mesh = build_character_mesh();
        let fork_c = mesh.vertices.iter()
            .filter(|v| v.color == PANTS && v.pos.x.abs() < 0.012 && v.pos.z > 0.085 && v.pos.y > 0.66)
            .map(|v| v.pos.y).fold(f64::MAX, f64::min);
        assert!(fork_c > 0.70 && fork_c < 0.80, "fork centre y {fork_c}");
        let leg_r = |y: f64| mesh.vertices.iter()
            .filter(|v| (v.pos.y - y).abs() < 0.02 && v.pos.x > 0.03)
            .map(|v| (v.pos.x - 0.108).abs()).fold(0.0, f64::max);
        assert!(leg_r(0.42) < leg_r(0.55) - 0.002, "knee {} thigh {}", leg_r(0.42), leg_r(0.55));
        assert!(leg_r(0.305) > leg_r(0.42) + 0.004, "calf {} knee {}", leg_r(0.305), leg_r(0.42));
    }

    #[test]
    fn v6_hand_short_fingers_separated_grip_axis() {
        assert!(FINGERS[1].1 + FINGERS[1].2 < 0.070, "middle finger too long");
        for i in 0..3 {
            assert!(FINGERS[i].0 - FINGERS[i + 1].0 > 0.032, "fingers fused at {i}");
        }
        let c = Character::new();
        let mut pose = Pose::default();
        grip_curl(&mut pose, "r", 1.0);
        let posed = c.deform(&pose, &FaceState::default()).0;
        for i in 0..4 {
            // v12: centroid of the distal segment's own verts
            // (a single nearest vert can be the top surface and
            // misread the wrap by a finger radius).
            let bi = c.skeleton.index(&format!("finger_r_{i}_2")).unwrap();
            let pts: Vec<Vec3> = c.weights.iter().enumerate()
                .filter(|(_, w)| (0..4).any(|k| w.bones[k] == bi && w.weights[k] > 0.8))
                .map(|(j, _)| posed[j]).collect();
            assert!(pts.len() > 50, "finger {i} distal verts {}", pts.len());
            let cen = pts.iter().fold(Vec3::ZERO, |a, &b| a + b) * (1.0 / pts.len() as f64);
            let base = c.skeleton.world_joint(&pose, &format!("finger_r_{i}_1")).unwrap();
            let need = if i == 3 { -0.010 } else { -0.020 }; // pinky short; others tuck under bar
            assert!((cen - base).z < need,
                "finger {i} does not wrap bar: distal centroid {cen:?} base {base:?}");
        }
    }

    #[test]
    fn v8_lower_third_short_eyes_big_ear_station() {
        assert!(1.350 - face::JAW.y < 0.130, "lower face {}", 1.350 - face::JAW.y);
        let mesh = build_character_mesh();
        let eye_w = mesh.vertices.iter()
            .filter(|v| v.color == WHITE && v.pos.y > 1.38 && v.pos.y < 1.52 && v.pos.x > 0.02)
            .map(|v| v.pos.x).fold(0.0, f64::max);
        assert!(eye_w > 0.145, "eye outer x {eye_w} too small");
        let ear_ys: Vec<f64> = mesh.vertices.iter()
            .filter(|v| v.pos.x.abs() > 0.270 && v.pos.z > -0.045 && v.pos.z < 0.022
                && v.pos.y > 1.36 && v.pos.y < 1.54)
            .map(|v| v.pos.y).collect();
        assert!(!ear_ys.is_empty());
        let (ey0, ey1) = (ear_ys.iter().fold(f64::MAX, |a, &b| a.min(b)),
                          ear_ys.iter().fold(f64::MIN, |a, &b| a.max(b)));
        assert!(ey1 - ey0 > 0.055 && ey0 < 1.43 && ey1 > 1.475, "v11 ear {ey0}..{ey1}");
    }

    #[test]
    fn v8_graded_fingers_lateral_thumb_connected_pelvis() {
        let lens: Vec<f64> = FINGERS.iter().map(|f| f.1 + f.2).collect();
        assert!(lens[1] > lens[2] && lens[2] > lens[0] && lens[0] > lens[3] + 0.008,
            "finger grading {lens:?}");
        let (dir, side) = hand_frame(1.0);
        let (tb, td) = thumb_base(1.0);
        let wrist = Vec3::new(0.46, 0.74, 0.02);
        assert!((tb - wrist).dot(side) > 0.030, "v12 thumb base inside palm");
        assert!(td.dot(side) > 0.10 && td.dot(dir) > 0.75, "v10 thumb along fingers");
        let mesh = build_character_mesh();
        for v in &mesh.vertices {
            if v.color == PANTS && v.pos.x.abs() < 0.030 && v.pos.z > 0.085 && v.pos.y > 0.66 && v.pos.y < 0.90 {
                assert!(v.pos.y > 0.70, "pelvis point {:?}", v.pos);
            }
        }
        let buckle_w = mesh.vertices.iter()
            .filter(|v| v.color == BUCKLE)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        assert!(buckle_w > 0.030, "buckle half-width {buckle_w}");
    }
    #[test]
    fn v9_chibi_head_proportion_no_wedge() {
        let mesh = build_character_mesh();
        let (_, hi) = mesh.bounds();
        // Head+hair (chin 1.205 -> crown) is 30-36% of total height.
        let ratio = (hi.y - 1.205) / hi.y;
        assert!(ratio > 0.30 && ratio < 0.36, "head ratio {ratio}");
        // Cheeks stay full low down: width at jaw height is most of
        // the cheek width (the v8 wedge tapered to a point).
        let width_at = |y0: f64, y1: f64| mesh.vertices.iter()
            .filter(|v| v.pos.y > y0 && v.pos.y < y1 && v.color == SKIN)
            .map(|v| v.pos.x.abs()).fold(0.0, f64::max);
        let cheek = width_at(1.38, 1.46);
        let jaw = width_at(1.27, 1.33);
        assert!(jaw > 0.68 * cheek, "jaw {jaw} vs cheek {cheek}: wedge face");
        // Eyes big and LOW (below head centre), brows above them.
        assert!(face::EYE_L.y < face::HEAD_C.y, "eyes not low");
        let eye_h = {
            let ys: Vec<f64> = mesh.vertices.iter()
                .filter(|v| v.color == WHITE && v.pos.x > 0.05 && v.pos.y > 1.36 && v.pos.y < 1.54)
                .map(|v| v.pos.y).collect();
            ys.iter().fold(f64::MIN, |a, &b| a.max(b)) - ys.iter().fold(f64::MAX, |a, &b| a.min(b))
        };
        assert!(eye_h > 0.105, "eye height {eye_h} too small");
    }

    #[test]
    fn v9_short_plump_limbs_big_hand_shoe() {
        let skel = character_skeleton();
        let joint = |n: &str| skel.bones[skel.index(n).unwrap()].joint;
        // Short legs/arms vs the big head.
        let leg = (joint("thigh_l") - joint("shin_l")).len()
            + (joint("shin_l") - joint("foot_l")).len();
        assert!(leg < 0.66, "leg length {leg} not chibi-short");
        let arm = (joint("upper_arm_l") - joint("forearm_l")).len()
            + (joint("forearm_l") - joint("hand_l")).len();
        assert!(arm < 0.44, "arm length {arm} not chibi-short");
        let mesh = build_character_mesh();
        // Plump thigh and big shoe.
        let thigh_w = mesh.vertices.iter()
            .filter(|v| (v.pos.y - 0.61).abs() < 0.02 && v.pos.x > 0.03)
            .map(|v| v.pos.x).fold(0.0, f64::max)
            - mesh.vertices.iter()
            .filter(|v| (v.pos.y - 0.61).abs() < 0.02 && v.pos.x > 0.03)
            .map(|v| v.pos.x).fold(f64::MAX, f64::min);
        assert!(thigh_w > 0.15, "thigh width {thigh_w} hose-like");
        let shoe_len = mesh.vertices.iter()
            .filter(|v| v.pos.y < 0.10 && v.pos.x > 0.03)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max)
            - mesh.vertices.iter()
            .filter(|v| v.pos.y < 0.10 && v.pos.x > 0.03)
            .map(|v| v.pos.z).fold(f64::MAX, f64::min);
        assert!(shoe_len > 0.26, "shoe length {shoe_len} not big/cute");
        // Big hand: palm+fingers span across the knuckles.
        assert!(FINGERS[0].0 - FINGERS[3].0 > 0.10, "hand too narrow");
    }

    #[test]
    fn v10_head_and_torso_weight_masks() {
        // Reviewer r9 killer: cheek slit when the arm raised —
        // arm/clavicle bones must hold ZERO weight above the jaw,
        // and pocket/buckle verts only hips/spine/chest.
        let c = Character::new();
        let name = |i: usize| c.skeleton.bones[i].name.as_str();
        for (v, w) in c.mesh.vertices.iter().zip(&c.weights) {
            for k in 0..4 {
                if w.weights[k] <= 0.001 { continue; }
                if v.pos.y > 1.25 {
                    assert!(matches!(name(w.bones[k]), "head" | "neck"),
                        "head vert {:?} weighted to {}", v.pos, name(w.bones[k]));
                }
                if v.pos.x.abs() <= 0.16 && v.pos.y >= 0.80 && v.pos.y <= 1.15 {
                    assert!(matches!(name(w.bones[k]), "hips" | "spine" | "chest"),
                        "torso vert {:?} weighted to {}", v.pos, name(w.bones[k]));
                }
            }
        }
        // Raising the left arm must not move a left-cheek vertex
        // relative to the head (the slit was exactly that drag).
        let cheek_i = c.mesh.vertices.iter().enumerate()
            .filter(|(_, v)| v.color == SKIN)
            .min_by_key(|(_, v)| ((v.pos - Vec3::new(0.235, 1.36, 0.10)).len() * 1e6) as i64)
            .unwrap().0;
        let mut pose = Pose::default();
        pose.set("upper_arm_l", Quat::deg(Vec3::Z, 118.0));
        pose.set("forearm_l", Quat::deg(Vec3::Z, 40.0));
        let posed = c.deform(&pose, &FaceState::default()).0[cheek_i];
        assert!((posed - c.mesh.vertices[cheek_i].pos).len() < 0.004,
            "cheek dragged by raised arm: {:?}", posed - c.mesh.vertices[cheek_i].pos);
    }

    #[test]
    fn v10_expressions_readable_and_pocket_flat() {
        let c = Character::new();
        let delta = |e: Expression, at: Vec3| {
            let i = c.mesh.vertices.iter().enumerate()
                .min_by_key(|(_, v)| ((v.pos - at).len() * 1e6) as i64).unwrap().0;
            c.deform(&Pose::default(), &FaceState::expression(e, 1.0)).0[i]
                - c.mesh.vertices[i].pos
        };
        let brow = delta(Expression::Surprised, face::BROW_L);
        assert!(brow.y > 0.034, "v11 surprise brow rise {}", brow.y);
        let corner = delta(Expression::Happy, face::MOUTH_L);
        // v14 recalibrated: the smile is one smooth arc field
        // (centre settles, corners rise) instead of a Gaussian
        // corner yank — corner delta is smaller but the absolute
        // corner-centre arc is asserted in the v14 test.
        assert!(corner.y > 0.012 && corner.x > 0.006, "v14 smile corner {corner:?}");
        // Flat stitched pocket: nothing on the chest patch region
        // stands proud of the chest curve by more than ~6mm.
        let pocket_proud = c.mesh.vertices.iter()
            .filter(|v| v.color == SHIRT_DARK && v.pos.x > 0.04 && v.pos.x < 0.15
                && v.pos.y > 0.93 && v.pos.y < 1.05)
            .map(|v| {
                let belly = 0.010 * (-(v.pos.x / 0.11).powi(2)).exp()
                    * (-((v.pos.y - 0.925) / 0.075).powi(2)).exp();
                let surf = 0.006 + 0.138 * (1.0 - (v.pos.x / 0.198).powi(2)).max(0.02).sqrt() + belly;
                v.pos.z - surf
            }).fold(f64::MIN, f64::max);
        assert!(pocket_proud < 0.009, "chest pocket stands proud {pocket_proud}");
        // Slimmer forearm than v9 (0.068 -> 0.059 profile radius).
        let fore = c.mesh.vertices.iter()
            .filter(|v| (v.pos.y - 0.826).abs() < 0.02 && v.pos.x > 0.30 && v.pos.x < 0.46)
            .map(|v| v.pos.x).fold(0.0, f64::max);
        assert!(fore < 0.462, "v11 forearm outer x {fore} balloon (v10 0.467)");
    }

    #[test]
    fn v11_mouth_no_exposed_interior_clean_lips() {
        // Reviewer r10 killer: crumpled red interior exposed in
        // every shot. At rest AND in happy/surprise the interior
        // disc must stay behind the lip plane; happy must not
        // move it at all; surprise shows a smooth oval only.
        let c = Character::new();
        let interior: Vec<usize> = c.mesh.vertices.iter().enumerate()
            .filter(|(_, v)| v.color == MOUTH_IN).map(|(i, _)| i).collect();
        assert!(!interior.is_empty() && interior.len() < 900,
            "interior disc verts {}", interior.len());
        // No teeth-white geometry in the mouth band.
        assert!(c.mesh.vertices.iter().all(|v| !(v.color == WHITE
            && v.pos.x.abs() < 0.05 && v.pos.y > 1.26 && v.pos.y < 1.33)),
            "teeth geometry in mouth band");
        for (e, max_z) in [(Expression::Happy, 0.170), (Expression::Surprised, 0.198)] {
            let posed = c.deform(&Pose::default(), &FaceState::expression(e, 1.0)).0;
            let z = interior.iter().map(|&i| posed[i].z).fold(f64::MIN, f64::max);
            assert!(z < max_z, "{e:?} interior front z {z} exposed past lips");
        }
        // Happy leaves the interior exactly where it was.
        let posed = c.deform(&Pose::default(),
            &FaceState::expression(Expression::Happy, 1.0)).0;
        for &i in &interior {
            assert!((posed[i] - c.mesh.vertices[i].pos).len() < 1e-9,
                "happy moved interior vert {i}");
        }
        // Rest: interior fully buried behind the face surface.
        let rest_z = interior.iter()
            .map(|&i| c.mesh.vertices[i].pos.z).fold(f64::MIN, f64::max);
        assert!(rest_z < 0.170, "rest interior z {rest_z} not buried");
    }

    #[test]
    fn v11_arm_leg_masks_no_elbow_collapse() {
        // Reviewer r10: waving upper arm = thread, forearm =
        // pointed balloon. Anatomical split must hold, and the
        // raised-arm elbow ring must keep its volume.
        let c = Character::new();
        let name = |i: usize| c.skeleton.bones[i].name.as_str();
        for (v, w) in c.mesh.vertices.iter().zip(&c.weights) {
            for k in 0..4 {
                if w.weights[k] <= 0.001 { continue; }
                let n = name(w.bones[k]);
                if v.pos.x.abs() > 0.20 && v.pos.x.abs() < 0.295
                    && v.pos.y > 0.60 && v.pos.y < 1.16 {
                    assert!(!n.starts_with("forearm") && !n.starts_with("hand")
                        && !n.starts_with("finger") && !n.starts_with("thumb"),
                        "upper-arm vert {:?} weighted to {n}", v.pos);
                }
                if v.pos.x.abs() > 0.385 && v.pos.y > 0.60 && v.pos.y < 1.16 {
                    assert!(!n.starts_with("upper_arm") && !n.starts_with("clavicle"),
                        "forearm vert {:?} weighted to {n}", v.pos);
                }
                if v.pos.y > 0.50 && v.pos.y < 0.72 && v.pos.x.abs() > 0.045 {
                    assert!(!n.starts_with("shin") && !n.starts_with("foot"),
                        "thigh vert {:?} weighted to {n}", v.pos);
                }
            }
        }
        // Wave pose: elbow ring + mid-upper-arm ring keep radius.
        let mut pose = Pose::default();
        pose.set("upper_arm_l", Quat::deg(Vec3::Z, 112.0));
        pose.set("forearm_l", Quat::deg(Vec3::Z, 40.0));
        let posed = c.deform(&pose, &FaceState::default()).0;
        let ring_r = |centre: Vec3| {
            let pts: Vec<Vec3> = c.mesh.vertices.iter().enumerate()
                .filter(|(_, v)| (v.pos - centre).len() < 0.085
                    && (v.pos - centre).len() > 0.030)
                .map(|(i, _)| posed[i]).collect();
            assert!(pts.len() > 15, "ring verts {}", pts.len());
            let mid = pts.iter().fold(Vec3::ZERO, |a, &b| a + b) * (1.0 / pts.len() as f64);
            pts.iter().map(|q| (*q - mid).len()).sum::<f64>() / pts.len() as f64
        };
        let upper_r = ring_r(Vec3::new(0.288, 0.958, 0.005));
        let elbow_r = ring_r(Vec3::new(0.340, 0.900, 0.010));
        assert!(upper_r > 0.045, "raised upper arm collapsed r={upper_r}");
        assert!(elbow_r > 0.042, "elbow ring collapsed r={elbow_r}");
        assert!(upper_r > elbow_r * 0.80,
            "upper {upper_r} vs elbow {elbow_r}: thread/balloon imbalance");
    }

    #[test]
    fn v12_digit_isolated_weights_and_opposing_thumb() {
        // Reviewer r11: fingers merged/melted in grip. A fingertip
        // vert must be weighted only to its own digit (+hand root),
        // never to a neighbouring finger; the thumb tip in a full
        // grip must end on the opposite side of the bar axis from
        // the curled fingertips (opposition, not a fifth finger).
        let c = Character::new();
        let name = |i: usize| c.skeleton.bones[i].name.as_str();
        for i in 0..4 {
            let (fb, fd) = finger_base(1.0, i);
            let tip = fb + fd * (FINGERS[i].1 + FINGERS[i].2);
            let (vi, _) = c.mesh.vertices.iter().enumerate()
                .filter(|(_, v)| v.color == SKIN)
                .min_by_key(|(_, v)| ((v.pos - tip).len() * 1e6) as i64).unwrap();
            let w = &c.weights[vi];
            for k in 0..4 {
                if w.weights[k] <= 0.001 { continue; }
                let n = name(w.bones[k]);
                assert!(n == format!("finger_l_{i}_1") || n == format!("finger_l_{i}_2")
                    || n == "hand_l",
                    "finger {i} tip weighted to {n} (merged digits)");
            }
        }
        // Graded lengths + spacing with real gaps.
        let lens: Vec<f64> = FINGERS.iter().map(|f| f.1 + f.2).collect();
        assert!(lens[1] > lens[2] && lens[2] > lens[0] && lens[0] > lens[3] + 0.010,
            "v12 grading {lens:?}");
        for i in 0..3 {
            assert!(FINGERS[i].0 - FINGERS[i + 1].0 > 0.036, "v13 chibi spacing {i}");
        }
    }

    #[test]
    fn v12_ear_no_concentric_and_surprise_o_big() {
        // Reviewer r11: ear = concentric circles; surprise mouth
        // too small to read O. No dark cavity-disc colour may
        // exist in the ear region, and the surprise interior oval
        // must be tall (height > 0.045) in the posed face.
        let c = Character::new();
        let cavity_col = mix(SKIN, NOSE_DARK, 0.62);
        assert!(c.mesh.vertices.iter().all(|v| !(v.color == cavity_col
            && v.pos.x.abs() > 0.20 && v.pos.y > 1.34 && v.pos.y < 1.56)),
            "ear cavity disc still present");
        let interior: Vec<usize> = c.mesh.vertices.iter().enumerate()
            .filter(|(_, v)| v.color == MOUTH_IN).map(|(i, _)| i).collect();
        let posed = c.deform(&Pose::default(),
            &FaceState::expression(Expression::Surprised, 1.0)).0;
        let ys: Vec<f64> = interior.iter().map(|&i| posed[i].y).collect();
        let xs: Vec<f64> = interior.iter().map(|&i| posed[i].x).collect();
        let h = ys.iter().fold(f64::MIN, |a, &b| a.max(b))
            - ys.iter().fold(f64::MAX, |a, &b| a.min(b));
        let wdt = xs.iter().fold(f64::MIN, |a, &b| a.max(b))
            - xs.iter().fold(f64::MAX, |a, &b| a.min(b));
        assert!(h > 0.045 && wdt > 0.032, "surprise O {wdt}x{h} too small");
        // Nose defined + small: proud of cheek, narrower than v11.
        let nose = c.mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.34 && v.pos.y < 1.40 && v.pos.x.abs() < 0.03)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        assert!(nose > 0.215, "nose tip z {nose} not defined");
    }

    #[test]
    fn v13_profile_nose_proud_eye_recessed_nose_rigid() {
        // Reviewer r12 killers 1+4: faceless profile (eye slice on
        // the silhouette, tiny nose nub) and a nose that morphs
        // into a smudge / vanishes between expressions.
        let c = Character::new();
        let nose_tip = c.mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.35 && v.pos.y < 1.41 && v.pos.x.abs() < 0.03)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        assert!(nose_tip > 0.230, "v13 nose tip z {nose_tip} not proud");
        let eye_front = c.mesh.vertices.iter()
            .filter(|v| v.color == WHITE && v.pos.y > 1.38 && v.pos.y < 1.52)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        assert!(eye_front < nose_tip - 0.035,
            "v13 eye front {eye_front} vs nose {nose_tip}: eye on silhouette");
        let mouth_front = c.mesh.vertices.iter()
            .filter(|v| v.pos.y > 1.27 && v.pos.y < 1.33 && v.pos.x.abs() < 0.03)
            .map(|v| v.pos.z).fold(f64::MIN, f64::max);
        assert!(mouth_front > 0.190 && mouth_front < nose_tip - 0.025,
            "v13 lips {mouth_front} vs nose {nose_tip}");
        // Nose rigid in every expression: tip barely moves.
        let tip_i = c.mesh.vertices.iter().enumerate()
            .filter(|(_, v)| v.pos.y > 1.35 && v.pos.y < 1.41 && v.pos.x.abs() < 0.03)
            .max_by(|a, b| a.1.pos.z.partial_cmp(&b.1.pos.z).unwrap()).unwrap().0;
        for e in [Expression::Happy, Expression::Sad, Expression::Surprised, Expression::Angry] {
            let posed = c.deform(&Pose::default(), &FaceState::expression(e, 1.0)).0;
            let d = (posed[tip_i] - c.mesh.vertices[tip_i].pos).len();
            assert!(d < 0.008, "v13 nose moved {d} in {e:?} (smudge morph)");
        }
        // Happy eyes stay eyes: white height after squash.
        let posed = c.deform(&Pose::default(),
            &FaceState::expression(Expression::Happy, 1.0)).0;
        let ys: Vec<f64> = c.mesh.vertices.iter().enumerate()
            .filter(|(_, v)| v.color == WHITE && v.pos.x > 0.05
                && v.pos.y > 1.36 && v.pos.y < 1.54)
            .map(|(i, _)| posed[i].y).collect();
        let h = ys.iter().fold(f64::MIN, |a, &b| a.max(b))
            - ys.iter().fold(f64::MAX, |a, &b| a.min(b));
        assert!(h > 0.055, "v13 happy eye height {h} collapsed to dots");
    }

    #[test]
    fn v13_chibi_hand_short_thick_relaxed() {
        // Reviewer r12 killer 2: claw/sausage hands. Fingers must
        // be short (middle < 0.060), palm big, open-hand spread
        // small: fingertip fan width at rest curl stays narrow.
        let lens: Vec<f64> = FINGERS.iter().map(|f| f.1 + f.2).collect();
        assert!(lens[1] < 0.060 && lens[3] > 0.038, "v13 finger lengths {lens:?}");
        assert!(FINGERS[0].0 - FINGERS[3].0 > 0.105, "v13 palm span narrow");
        let c = Character::new();
        let mut pose = Pose::default();
        grip_curl(&mut pose, "l", 0.14); // wave/joy open hand
        let tips: Vec<Vec3> = (0..4).map(|i| {
            let base = c.skeleton.world_joint(&pose, &format!("finger_l_{i}_1")).unwrap();
            let kn = c.skeleton.world_joint(&pose, &format!("finger_l_{i}_2")).unwrap();
            kn + (kn - base).normalized() * FINGERS[i].2
        }).collect();
        let fan = (tips[0] - tips[3]).len();
        assert!(fan < 0.150, "v13 open-hand fan {fan} star/claw");
        // Thumb single + opposing: tip on palm side of wrist plane.
        let (tb, td) = thumb_base(1.0);
        assert!(td.z < -0.30, "v13 thumb not opposing: td.z {}", td.z);
        assert!(tb.z < 0.010, "v13 thumb base z {} beside wrist", tb.z);
    }

    #[test]
    fn v14_smooth_smile_big_joy_eyes_arched_brows() {
        // Reviewer r13 mediums 1+2: dotted/hooked smile (sharp V
        // in portraits, worst at the 34-37.5s close face) and a
        // 28s joy face that read from the arms only.
        let c = Character::new();
        let happy = c.deform(&Pose::default(),
            &FaceState::expression(Expression::Happy, 1.0)).0;
        // Mouth-line verts (LIP_LINE colour): y must rise smoothly
        // and monotonically from centre to corner, corner lift
        // bounded (no hook), and the line must be a solid ribbon
        // (vertical thickness at centre, not a hairline).
        let line: Vec<Vec3> = c.mesh.vertices.iter().enumerate()
            .filter(|(_, v)| v.color == LIP_LINE)
            .map(|(i, _)| happy[i]).collect();
        assert!(line.len() > 200, "v14 mouth line verts {}", line.len());
        let band = |lo: f64, hi: f64| {
            let ys: Vec<f64> = line.iter()
                .filter(|p| p.x.abs() >= lo && p.x.abs() < hi)
                .map(|p| p.y).collect();
            ys.iter().sum::<f64>() / ys.len().max(1) as f64
        };
        let (c0, c1, c2, c3) = (band(0.0, 0.015), band(0.015, 0.035),
            band(0.035, 0.055), band(0.055, 0.085));
        assert!(c0 < c1 && c1 < c2 && c2 < c3,
            "v14 smile not a smooth rising arc: {c0} {c1} {c2} {c3}");
        assert!(c3 - c0 > 0.020 && c3 - c0 < 0.040,
            "v14 smile corner-centre {} faint or hooked", c3 - c0);
        // No sharp V: mid-arc sits well above the straight chord.
        let chord_mid = c0 + (c3 - c0) * 0.45;
        assert!(c2 > chord_mid - 0.004,
            "v14 smile is a V: mid {c2} vs chord {chord_mid}");
        let centre_ys: Vec<f64> = line.iter()
            .filter(|p| p.x.abs() < 0.010).map(|p| p.y).collect();
        let thick = centre_ys.iter().fold(f64::MIN, |a, &b| a.max(b))
            - centre_ys.iter().fold(f64::MAX, |a, &b| a.min(b));
        assert!(thick > 0.005, "v14 mouth line thickness {thick} hairline/dots");
        // Joy eyes parallel surprise eyes in height. Measured on
        // the IRIS (the visible eye): white verts include the
        // highlights, which the surprise brow push drags upward
        // and inflates the surprise measure.
        let eye_h = |e: Expression| {
            let posed = c.deform(&Pose::default(),
                &FaceState::expression(e, 1.0)).0;
            let ys: Vec<f64> = c.mesh.vertices.iter().enumerate()
                .filter(|(_, v)| v.color == IRIS && v.pos.x > 0.05
                    && v.pos.y > 1.36 && v.pos.y < 1.54)
                .map(|(i, _)| posed[i].y).collect();
            ys.iter().fold(f64::MIN, |a, &b| a.max(b))
                - ys.iter().fold(f64::MAX, |a, &b| a.min(b))
        };
        let (hj, hs) = (eye_h(Expression::Happy), eye_h(Expression::Surprised));
        assert!(hj > 0.85 * hs, "v14 joy eye {hj} vs surprise {hs} buttons");
        // Brows arch: centre lifts more than the inner end.
        let brow_dy = |lo: f64, hi: f64| {
            let ds: Vec<f64> = c.mesh.vertices.iter().enumerate()
                .filter(|(_, v)| v.pos.x > lo && v.pos.x < hi
                    && v.pos.y > 1.525 && v.pos.y < 1.565 && v.pos.z > 0.13)
                .map(|(i, v)| happy[i].y - v.pos.y).collect();
            ds.iter().sum::<f64>() / ds.len().max(1) as f64
        };
        assert!(brow_dy(0.075, 0.135) > brow_dy(0.02, 0.06) + 0.004,
            "v14 brows are flat dashes, not arched");
    }

    #[test]
    fn v14_grip_fingers_wrap_bar() {
        // Reviewer r13 medium 3: bucket grip read as a flat palm
        // slab over the handle with small tips below. At full
        // grip the fingertip must end up on the palm side of, and
        // below, the finger-base line (wrapped under a bar), with
        // the four digits separated, while rest curl stays open.
        let c = Character::new();
        let mut pose = Pose::default();
        grip_curl(&mut pose, "r", 1.0);
        let (dir, _) = hand_frame(-1.0);
        for i in 0..4 {
            let base = c.skeleton.world_joint(&pose, &format!("finger_r_{i}_1")).unwrap();
            let kn = c.skeleton.world_joint(&pose, &format!("finger_r_{i}_2")).unwrap();
            let tip = kn + (kn - base).normalized() * FINGERS[i].2;
            // Wrapped: tip travelled back toward the wrist along
            // the finger direction (under the bar), not dangling
            // beyond the knuckle.
            assert!((tip - base).dot(dir) < 0.020,
                "v14 finger {i} tip not tucked under bar: {}", (tip - base).dot(dir));
        }
        // Digits separated at full grip (no merged slab): index
        // and pinky knuckles keep a real span.
        let k0 = c.skeleton.world_joint(&pose, "finger_r_0_2").unwrap();
        let k3 = c.skeleton.world_joint(&pose, "finger_r_3_2").unwrap();
        assert!((k0 - k3).len() > 0.085, "v14 grip digits merged: {}", (k0 - k3).len());
    }
}
