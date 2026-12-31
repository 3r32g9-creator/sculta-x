//! Skeletal rigging for Sculta: skeleton hierarchy, forward kinematics,
//! linear-blend skinning, analytic two-bone IK, pose blending and a simple
//! per-bone rotation clip.
//!
//! Pure `std`, no dependencies, CPU only. This module is deliberately
//! self-contained (its own [`Vec3`]/[`Quat`]/[`Mat4`], `f64` throughout to
//! match the rest of `sculta-core`) so it can be unit-tested standalone:
//! `rustc --edition 2021 --test rig.rs`.
//!
//! Conventions:
//! * Column-vector math: `p' = M * p`. [`Mat4`] is stored row-major
//!   (`m[row][col]`), translation in `m[0][3], m[1][3], m[2][3]`.
//! * Quaternion composition `(a * b).rotate(v) == a.rotate(b.rotate(v))`
//!   (apply `b` first, then `a`), matching matrix multiplication order.
//! * A bone's *rest* transform is its local transform relative to its
//!   parent in bind pose. Parents must be added before children.
//! * A [`Pose`] stores per-bone *deltas* on top of rest: the evaluated
//!   local transform is `translation = rest.t + pose.t`,
//!   `rotation = rest.r * pose.r`, `scale = rest.s * pose.s`.
//!   The identity pose therefore reproduces the rest pose exactly, and
//!   skinning matrices at identity pose are identity matrices.
//! * Clip keys likewise store rotation deltas (and optional translation
//!   offsets) relative to rest.
//!
//! Explicit non-goals (not implemented): facial rigs / blendshapes,
//! retargeting between skeletons, constraints other than two-bone IK,
//! dual-quaternion skinning, and any file-format import/export.

use std::ops::{Add, Mul, Neg, Sub};

/// Stable bone identifier, chosen by the caller and unique per skeleton.
pub type BoneId = u32;

const EPS: f64 = 1e-12;

// ---------------------------------------------------------------- Vec3

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3 { x: 0.0, y: 0.0, z: 0.0 };
    pub const ONE: Vec3 = Vec3 { x: 1.0, y: 1.0, z: 1.0 };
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
    pub fn len_sq(self) -> f64 {
        self.dot(self)
    }
    pub fn len(self) -> f64 {
        self.len_sq().sqrt()
    }
    /// Unit vector, or `fallback` when `self` is (near-)zero.
    pub fn normalized_or(self, fallback: Self) -> Self {
        let l = self.len();
        if l > EPS {
            self * (1.0 / l)
        } else {
            fallback
        }
    }
    pub fn normalized(self) -> Self {
        self.normalized_or(Self::ZERO)
    }
    pub fn lerp(self, o: Self, t: f64) -> Self {
        self + (o - self) * t
    }
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
    /// Any unit vector perpendicular to this (assumed non-zero) vector.
    fn any_perpendicular(self) -> Self {
        let a = self.normalized_or(Self::X);
        let seed = if a.x.abs() < 0.9 { Self::X } else { Self::Y };
        a.cross(seed).normalized_or(Self::Z)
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

// ---------------------------------------------------------------- Quat

/// Unit quaternion, `w + x i + y j + z k`. Constructors normalize;
/// arithmetic keeps results normalized where it matters ([`Quat::slerp`],
/// [`Quat::rotate`] assumes unit length).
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

    pub fn new(w: f64, x: f64, y: f64, z: f64) -> Self {
        Self { w, x, y, z }.normalized()
    }
    /// Rotation of `angle_rad` about `axis` (right-hand rule).
    /// A zero axis yields identity.
    pub fn from_axis_angle(axis: Vec3, angle_rad: f64) -> Self {
        let l = axis.len();
        if l <= EPS || angle_rad == 0.0 {
            return Self::IDENTITY;
        }
        let (s, c) = (angle_rad * 0.5).sin_cos();
        let a = axis * (s / l);
        Self { w: c, x: a.x, y: a.y, z: a.z }
    }
    pub fn normalized(self) -> Self {
        let l = (self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        if l <= EPS {
            Self::IDENTITY
        } else {
            Self { w: self.w / l, x: self.x / l, y: self.y / l, z: self.z / l }
        }
    }
    pub fn conjugate(self) -> Self {
        Self { w: self.w, x: -self.x, y: -self.y, z: -self.z }
    }
    /// Inverse rotation (conjugate of the normalized quaternion).
    pub fn inverse(self) -> Self {
        self.normalized().conjugate()
    }
    pub fn dot(self, o: Self) -> f64 {
        self.w * o.w + self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let qv = Vec3::new(self.x, self.y, self.z);
        v + qv.cross(qv.cross(v) + v * self.w) * 2.0
    }
    /// Shortest-path spherical interpolation; `t` is clamped to `0..=1`.
    pub fn slerp(self, o: Self, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mut b = o.normalized();
        let a = self.normalized();
        let mut d = a.dot(b);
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
        let sin_theta = theta.sin();
        let wa = ((1.0 - t) * theta).sin() / sin_theta;
        let wb = (t * theta).sin() / sin_theta;
        Self {
            w: a.w * wa + b.w * wb,
            x: a.x * wa + b.x * wb,
            y: a.y * wa + b.y * wb,
            z: a.z * wa + b.z * wb,
        }
    }
    /// Smallest rotation taking direction `from` to direction `to`
    /// (inputs need not be unit; zero input yields identity).
    pub fn rotation_from_to(from: Vec3, to: Vec3) -> Self {
        let (f, t) = (from.len(), to.len());
        if f <= EPS || t <= EPS {
            return Self::IDENTITY;
        }
        let (f, t) = (from * (1.0 / f), to * (1.0 / t));
        let d = f.dot(t);
        if d < -1.0 + 1e-9 {
            return Self::from_axis_angle(f.any_perpendicular(), std::f64::consts::PI);
        }
        let axis = f.cross(t);
        Self::new(1.0 + d, axis.x, axis.y, axis.z)
    }
    pub fn is_finite(self) -> bool {
        self.w.is_finite() && self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

/// Composition: `(a * b).rotate(v) == a.rotate(b.rotate(v))`.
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

// ---------------------------------------------------------------- Mat4

/// 4x4 matrix, row-major storage, column-vector convention (`M * p`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat4 {
    pub m: [[f64; 4]; 4],
}

impl Default for Mat4 {
    fn default() -> Self {
        Self::IDENTITY
    }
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

    pub fn from_translation(t: Vec3) -> Self {
        let mut r = Self::IDENTITY;
        r.m[0][3] = t.x;
        r.m[1][3] = t.y;
        r.m[2][3] = t.z;
        r
    }
    pub fn from_quat(q: Quat) -> Self {
        Self::from_trs(Vec3::ZERO, q, Vec3::ONE)
    }
    /// `T * R * S`: scale first, then rotation, then translation.
    pub fn from_trs(t: Vec3, q: Quat, s: Vec3) -> Self {
        let q = q.normalized();
        let (w, x, y, z) = (q.w, q.x, q.y, q.z);
        let r = [
            [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - w * z), 2.0 * (x * z + w * y)],
            [2.0 * (x * y + w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - w * x)],
            [2.0 * (x * z - w * y), 2.0 * (y * z + w * x), 1.0 - 2.0 * (x * x + y * y)],
        ];
        let sc = [s.x, s.y, s.z];
        let mut m = [[0.0; 4]; 4];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] = r[i][j] * sc[j];
            }
        }
        m[0][3] = t.x;
        m[1][3] = t.y;
        m[2][3] = t.z;
        m[3][3] = 1.0;
        Self { m }
    }
    /// Matrix product: `(a * b).transform_point(p) == a.transform_point(b.transform_point(p))`.
    pub fn mul_mat(self, o: Self) -> Self {
        let mut m = [[0.0; 4]; 4];
        for i in 0..4 {
            for j in 0..4 {
                m[i][j] = (0..4).map(|k| self.m[i][k] * o.m[k][j]).sum();
            }
        }
        Self { m }
    }
    pub fn transform_point(self, p: Vec3) -> Vec3 {
        let m = &self.m;
        let w = m[3][0] * p.x + m[3][1] * p.y + m[3][2] * p.z + m[3][3];
        let r = Vec3::new(
            m[0][0] * p.x + m[0][1] * p.y + m[0][2] * p.z + m[0][3],
            m[1][0] * p.x + m[1][1] * p.y + m[1][2] * p.z + m[1][3],
            m[2][0] * p.x + m[2][1] * p.y + m[2][2] * p.z + m[2][3],
        );
        if w != 0.0 && w != 1.0 {
            r * (1.0 / w)
        } else {
            r
        }
    }
    /// Direction transform (no translation).
    pub fn transform_dir(self, d: Vec3) -> Vec3 {
        let m = &self.m;
        Vec3::new(
            m[0][0] * d.x + m[0][1] * d.y + m[0][2] * d.z,
            m[1][0] * d.x + m[1][1] * d.y + m[1][2] * d.z,
            m[2][0] * d.x + m[2][1] * d.y + m[2][2] * d.z,
        )
    }
    pub fn translation(self) -> Vec3 {
        Vec3::new(self.m[0][3], self.m[1][3], self.m[2][3])
    }
    /// General inverse (Gauss-Jordan, partial pivoting); `None` if singular.
    pub fn inverse(self) -> Option<Self> {
        let mut a = [[0.0; 8]; 4];
        for i in 0..4 {
            a[i][..4].copy_from_slice(&self.m[i]);
            a[i][4 + i] = 1.0;
        }
        for col in 0..4 {
            let pivot = (col..4).max_by(|&r1, &r2| {
                a[r1][col].abs().partial_cmp(&a[r2][col].abs()).unwrap_or(std::cmp::Ordering::Equal)
            })?;
            if a[pivot][col].abs() <= EPS {
                return None;
            }
            a.swap(col, pivot);
            let d = a[col][col];
            for v in &mut a[col] {
                *v /= d;
            }
            for row in 0..4 {
                if row != col {
                    let f = a[row][col];
                    if f != 0.0 {
                        for k in 0..8 {
                            let sub = f * a[col][k];
                            a[row][k] -= sub;
                        }
                    }
                }
            }
        }
        let mut m = [[0.0; 4]; 4];
        for i in 0..4 {
            m[i].copy_from_slice(&a[i][4..]);
        }
        Some(Self { m })
    }
}

impl Mul for Mat4 {
    type Output = Self;
    fn mul(self, o: Self) -> Self {
        self.mul_mat(o)
    }
}

// ---------------------------------------------------------------- Transform

/// Local transform. As a rest transform it is absolute (relative to the
/// parent bone); inside a [`Pose`] it is a delta on top of rest, where
/// identity means "stay at rest".
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Transform = Transform {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };
    pub fn from_translation(t: Vec3) -> Self {
        Self { translation: t, ..Self::IDENTITY }
    }
    pub fn from_rotation(q: Quat) -> Self {
        Self { rotation: q, ..Self::IDENTITY }
    }
    pub fn to_mat4(self) -> Mat4 {
        Mat4::from_trs(self.translation, self.rotation, self.scale)
    }
    /// Blend: translation/scale lerp, rotation slerp. `t` clamped.
    pub fn blend(a: Self, b: Self, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self {
            translation: a.translation.lerp(b.translation, t),
            rotation: a.rotation.slerp(b.rotation, t),
            scale: a.scale.lerp(b.scale, t),
        }
    }
    fn is_finite(self) -> bool {
        self.translation.is_finite() && self.rotation.is_finite() && self.scale.is_finite()
    }
    /// Evaluated local transform of `rest` with pose delta `delta` applied.
    fn apply_delta(rest: Self, delta: Self) -> Self {
        Self {
            translation: rest.translation + delta.translation,
            rotation: rest.rotation * delta.rotation,
            scale: Vec3::new(
                rest.scale.x * delta.scale.x,
                rest.scale.y * delta.scale.y,
                rest.scale.z * delta.scale.z,
            ),
        }
    }
}

// ---------------------------------------------------------------- Skeleton

#[derive(Debug, Clone, PartialEq)]
pub struct Bone {
    pub id: BoneId,
    pub name: String,
    pub parent: Option<BoneId>,
    /// Local rest (bind-pose) transform relative to the parent bone.
    pub rest: Transform,
    /// World matrix in rest pose.
    pub rest_world: Mat4,
    /// Inverse of `rest_world`; skinning matrix = posed world * this.
    pub inverse_bind: Mat4,
}

#[derive(Debug, Clone, Default)]
pub struct Skeleton {
    bones: Vec<Bone>,
}

impl Skeleton {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.bones.len()
    }
    pub fn is_empty(&self) -> bool {
        self.bones.is_empty()
    }
    pub fn bones(&self) -> &[Bone] {
        &self.bones
    }
    pub fn bone(&self, id: BoneId) -> Option<&Bone> {
        self.bones.iter().find(|b| b.id == id)
    }
    fn index_of(&self, id: BoneId) -> Option<usize> {
        self.bones.iter().position(|b| b.id == id)
    }

    /// Add a bone. `id` must be unused; `parent` (if any) must already
    /// exist, which also makes cycles impossible. The rest transform must
    /// be finite and invertible (non-zero scale).
    pub fn add_bone(
        &mut self,
        id: BoneId,
        name: impl Into<String>,
        parent: Option<BoneId>,
        rest: Transform,
    ) -> Result<BoneId, String> {
        if self.bone(id).is_some() {
            return Err(format!("duplicate bone id {id}"));
        }
        if !rest.is_finite() {
            return Err(format!("bone {id}: rest transform is not finite"));
        }
        let parent_world = match parent {
            None => Mat4::IDENTITY,
            Some(p) => self
                .bone(p)
                .ok_or_else(|| format!("bone {id}: parent {p} does not exist (add parents first)"))?
                .rest_world,
        };
        let rest_world = parent_world * rest.to_mat4();
        let inverse_bind = rest_world
            .inverse()
            .ok_or_else(|| format!("bone {id}: rest transform is singular (zero scale?)"))?;
        self.bones.push(Bone {
            id,
            name: name.into(),
            parent,
            rest,
            rest_world,
            inverse_bind,
        });
        Ok(id)
    }

    /// Forward kinematics: world matrix per bone, in insertion order.
    /// Bones missing from `pose` stay at rest.
    pub fn evaluate_fk(&self, pose: &Pose) -> Vec<(BoneId, Mat4)> {
        let mut world: Vec<Mat4> = Vec::with_capacity(self.bones.len());
        let mut out = Vec::with_capacity(self.bones.len());
        for bone in &self.bones {
            let local = Transform::apply_delta(bone.rest, pose.get(bone.id)).to_mat4();
            let w = match bone.parent {
                None => local,
                // Parent was added first, so its world matrix exists.
                Some(p) => world[self.index_of(p).expect("parent added before child")] * local,
            };
            world.push(w);
            out.push((bone.id, w));
        }
        out
    }

    pub fn world_position(&self, pose: &Pose, id: BoneId) -> Option<Vec3> {
        self.evaluate_fk(pose)
            .into_iter()
            .find(|(b, _)| *b == id)
            .map(|(_, m)| m.translation())
    }

    /// Per-bone skinning matrices (`posed_world * inverse_bind`), in
    /// insertion order. All identity at the identity (rest) pose.
    pub fn skinning_matrices(&self, pose: &Pose) -> Vec<(BoneId, Mat4)> {
        self.evaluate_fk(pose)
            .into_iter()
            .zip(&self.bones)
            .map(|((id, world), bone)| (id, world * bone.inverse_bind))
            .collect()
    }

    /// Convenience: FK + linear-blend skinning of `positions` in one call.
    pub fn skin_vertices(
        &self,
        pose: &Pose,
        positions: &[Vec3],
        weights: &[VertexWeights],
    ) -> Result<Vec<Vec3>, String> {
        skin_vertices(positions, weights, &self.skinning_matrices(pose))
    }

    /// Solve two-bone IK for the chain `root -> mid -> end` (direct
    /// parentage required) and write the resulting rotation deltas into
    /// `pose`. Bone lengths come from the current FK positions; assumes
    /// unit bone scale. The root/mid rotations are the smallest rotations
    /// aligning the segments to the solution (twist is not preserved
    /// beyond that). Returns the geometric solution.
    pub fn apply_two_bone_ik(
        &self,
        pose: &mut Pose,
        root: BoneId,
        mid: BoneId,
        end: BoneId,
        target: Vec3,
        pole: Vec3,
        limits: IkLimits,
    ) -> Result<IkSolution, String> {
        let (rb, mb, eb) = match (self.bone(root), self.bone(mid), self.bone(end)) {
            (Some(r), Some(m), Some(e)) => (r, m, e),
            _ => return Err("IK chain names an unknown bone".into()),
        };
        if mb.parent != Some(root) || eb.parent != Some(mid) {
            return Err("IK chain must be root -> mid -> end direct parentage".into());
        }
        // Current world positions and rotations (rotation chain ignores
        // scale; see doc comment).
        let fk = self.evaluate_fk(pose);
        let pos_of = |id: BoneId| {
            fk.iter().find(|(b, _)| *b == id).map(|(_, m)| m.translation()).expect("known bone")
        };
        let mut world_rot: Vec<Quat> = Vec::with_capacity(self.bones.len());
        for bone in &self.bones {
            let local = Transform::apply_delta(bone.rest, pose.get(bone.id)).rotation;
            let w = match bone.parent {
                None => local,
                Some(p) => world_rot[self.index_of(p).expect("parent first")] * local,
            };
            world_rot.push(w);
        }
        let rot_of = |id: BoneId| world_rot[self.index_of(id).expect("known bone")];
        let parent_rot_of = |bone: &Bone| bone.parent.map(rot_of).unwrap_or(Quat::IDENTITY);

        let (root_pos, mid_pos, end_pos) = (pos_of(root), pos_of(mid), pos_of(end));
        let (l1, l2) = ((mid_pos - root_pos).len(), (end_pos - mid_pos).len());
        let sol = solve_two_bone_ik(root_pos, l1, l2, target, pole, limits);

        // Root: smallest rotation moving the first segment onto the solution.
        let delta_root = Quat::rotation_from_to(mid_pos - root_pos, sol.mid - root_pos);
        let new_root_world = delta_root * rot_of(root);
        let root_local = parent_rot_of(rb).inverse() * new_root_world;
        pose.set_rotation(root, rb.rest.rotation.inverse() * root_local);

        // Mid: after the root move, align the second segment.
        let mid_world_after_root = delta_root * rot_of(mid);
        let end_dir_after_root = delta_root.rotate(end_pos - mid_pos);
        let delta_mid = Quat::rotation_from_to(end_dir_after_root, sol.end - sol.mid);
        let new_mid_world = delta_mid * mid_world_after_root;
        let mid_local = new_root_world.inverse() * new_mid_world;
        pose.set_rotation(mid, mb.rest.rotation.inverse() * mid_local);
        Ok(sol)
    }
}

// ---------------------------------------------------------------- Pose

/// Per-bone transform deltas on top of rest (see module docs). Bones not
/// present stay at rest; the empty pose is the rest pose.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pose {
    entries: Vec<(BoneId, Transform)>,
}

impl Pose {
    pub fn identity() -> Self {
        Self::default()
    }
    pub fn from_rotations(rotations: impl IntoIterator<Item = (BoneId, Quat)>) -> Self {
        let mut p = Self::identity();
        for (id, q) in rotations {
            p.set_rotation(id, q);
        }
        p
    }
    pub fn get(&self, id: BoneId) -> Transform {
        self.entries
            .iter()
            .find(|(b, _)| *b == id)
            .map(|(_, t)| *t)
            .unwrap_or(Transform::IDENTITY)
    }
    pub fn set(&mut self, id: BoneId, t: Transform) {
        match self.entries.iter_mut().find(|(b, _)| *b == id) {
            Some(e) => e.1 = t,
            None => self.entries.push((id, t)),
        }
    }
    pub fn set_rotation(&mut self, id: BoneId, q: Quat) {
        let mut t = self.get(id);
        t.rotation = q.normalized();
        self.set(id, t);
    }
    pub fn set_translation(&mut self, id: BoneId, v: Vec3) {
        let mut t = self.get(id);
        t.translation = v;
        self.set(id, t);
    }
    pub fn bone_ids(&self) -> impl Iterator<Item = BoneId> + '_ {
        self.entries.iter().map(|(b, _)| *b)
    }
    /// Blend two poses (union of bones; a bone missing on one side blends
    /// from/to rest). `t = 0` gives `self`, `t = 1` gives `other`.
    pub fn blend(&self, other: &Pose, t: f64) -> Pose {
        let mut ids: Vec<BoneId> = self.bone_ids().collect();
        for id in other.bone_ids() {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let mut out = Pose::identity();
        for id in ids {
            out.set(id, Transform::blend(self.get(id), other.get(id), t));
        }
        out
    }
}

// ---------------------------------------------------------------- Skinning

/// Up to four bone influences for one vertex. Weights need not be
/// normalized on input; skinning normalizes (negative weights clamp to 0).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VertexWeights {
    pub bones: [BoneId; 4],
    pub weights: [f64; 4],
}

impl VertexWeights {
    pub fn single(bone: BoneId) -> Self {
        Self { bones: [bone, bone, bone, bone], weights: [1.0, 0.0, 0.0, 0.0] }
    }
    pub fn new(influences: &[(BoneId, f64)]) -> Self {
        let mut bones = [0; 4];
        let mut weights = [0.0; 4];
        for (i, (b, w)) in influences.iter().take(4).enumerate() {
            bones[i] = *b;
            weights[i] = *w;
        }
        if let Some((b, _)) = influences.first() {
            for slot in bones.iter_mut().skip(influences.len().min(4)) {
                *slot = *b;
            }
        }
        Self { bones, weights }
    }
    /// Weights with negatives clamped to 0, scaled to sum to 1.
    /// All-zero (or all-negative) input stays all-zero.
    pub fn normalized_weights(&self) -> [f64; 4] {
        let clamped = self.weights.map(|w| if w.is_finite() { w.max(0.0) } else { 0.0 });
        let sum: f64 = clamped.iter().sum();
        if sum <= EPS {
            [0.0; 4]
        } else {
            clamped.map(|w| w / sum)
        }
    }
}

/// Linear-blend skinning of vertex positions. A vertex whose weights sum
/// to zero is passed through unchanged. Errors on length mismatch or a
/// positively-weighted bone missing from `skin_matrices`.
pub fn skin_vertices(
    positions: &[Vec3],
    weights: &[VertexWeights],
    skin_matrices: &[(BoneId, Mat4)],
) -> Result<Vec<Vec3>, String> {
    if positions.len() != weights.len() {
        return Err(format!(
            "positions ({}) and weights ({}) length mismatch",
            positions.len(),
            weights.len()
        ));
    }
    let mat_of = |id: BoneId| skin_matrices.iter().find(|(b, _)| *b == id).map(|(_, m)| *m);
    let mut out = Vec::with_capacity(positions.len());
    for (p, vw) in positions.iter().zip(weights) {
        let w = vw.normalized_weights();
        if w.iter().all(|&x| x == 0.0) {
            out.push(*p);
            continue;
        }
        let mut acc = Vec3::ZERO;
        for i in 0..4 {
            if w[i] > 0.0 {
                let m = mat_of(vw.bones[i])
                    .ok_or_else(|| format!("vertex weights reference unknown bone {}", vw.bones[i]))?;
                acc = acc + m.transform_point(*p) * w[i];
            }
        }
        out.push(acc);
    }
    Ok(out)
}

/// Linear-blend skinning of normals (direction transform, renormalized).
/// Same weight rules as [`skin_vertices`]; zero-weight normals pass through.
pub fn skin_normals(
    normals: &[Vec3],
    weights: &[VertexWeights],
    skin_matrices: &[(BoneId, Mat4)],
) -> Result<Vec<Vec3>, String> {
    if normals.len() != weights.len() {
        return Err(format!(
            "normals ({}) and weights ({}) length mismatch",
            normals.len(),
            weights.len()
        ));
    }
    let mat_of = |id: BoneId| skin_matrices.iter().find(|(b, _)| *b == id).map(|(_, m)| *m);
    let mut out = Vec::with_capacity(normals.len());
    for (n, vw) in normals.iter().zip(weights) {
        let w = vw.normalized_weights();
        if w.iter().all(|&x| x == 0.0) {
            out.push(*n);
            continue;
        }
        let mut acc = Vec3::ZERO;
        for i in 0..4 {
            if w[i] > 0.0 {
                let m = mat_of(vw.bones[i])
                    .ok_or_else(|| format!("vertex weights reference unknown bone {}", vw.bones[i]))?;
                acc = acc + m.transform_dir(*n) * w[i];
            }
        }
        out.push(acc.normalized_or(*n));
    }
    Ok(out)
}

// ---------------------------------------------------------------- Two-bone IK

/// Bend-angle limits for two-bone IK. Bend is `0` when the chain is fully
/// straight and `PI` when fully folded back on itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IkLimits {
    pub min_bend_rad: f64,
    pub max_bend_rad: f64,
}

impl Default for IkLimits {
    fn default() -> Self {
        Self { min_bend_rad: 0.0, max_bend_rad: std::f64::consts::PI }
    }
}

impl IkLimits {
    pub fn new(min_bend_rad: f64, max_bend_rad: f64) -> Self {
        let pi = std::f64::consts::PI;
        let min = min_bend_rad.clamp(0.0, pi);
        let max = max_bend_rad.clamp(min, pi);
        Self { min_bend_rad: min, max_bend_rad: max }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IkSolution {
    /// Solved middle-joint (elbow/knee) position.
    pub mid: Vec3,
    /// Solved end position; equals the target iff `reached`.
    pub end: Vec3,
    /// Bend angle of the solution (`0` straight, `PI` folded).
    pub bend_rad: f64,
    /// True when the target was inside the reachable, limit-respecting range.
    pub reached: bool,
}

/// Analytic two-bone IK (law of cosines). `pole` is a world point the
/// middle joint bends toward. Unreachable or limit-violating targets are
/// clamped along the root->target direction to the nearest legal distance,
/// so segment lengths are always preserved exactly.
pub fn solve_two_bone_ik(
    root: Vec3,
    len1: f64,
    len2: f64,
    target: Vec3,
    pole: Vec3,
    limits: IkLimits,
) -> IkSolution {
    let (l1, l2) = (len1.max(0.0), len2.max(0.0));
    // End distance as a function of bend: d^2 = l1^2 + l2^2 + 2 l1 l2 cos(bend).
    let dist_at = |bend: f64| (l1 * l1 + l2 * l2 + 2.0 * l1 * l2 * bend.cos()).max(0.0).sqrt();
    let d_max = dist_at(limits.min_bend_rad);
    let d_min = dist_at(limits.max_bend_rad);

    let to_target = target - root;
    let raw_d = to_target.len();
    let dir = if raw_d > EPS {
        to_target * (1.0 / raw_d)
    } else {
        (pole - root).normalized_or(Vec3::X)
    };
    let d = raw_d.clamp(d_min, d_max);
    let reached = (d - raw_d).abs() <= 1e-9;
    let end = root + dir * d;
    let bend_rad = if l1 > EPS && l2 > EPS {
        ((d * d - l1 * l1 - l2 * l2) / (2.0 * l1 * l2)).clamp(-1.0, 1.0).acos()
    } else {
        0.0
    };

    // Bend-plane direction: component of (pole - root) orthogonal to dir.
    let pole_vec = pole - root;
    let perp_raw = pole_vec - dir * pole_vec.dot(dir);
    let perp = if perp_raw.len() > EPS {
        perp_raw.normalized()
    } else {
        dir.any_perpendicular()
    };

    let mid = if d <= EPS {
        // Fully folded with equal lengths: end back at root, mid toward pole.
        root + perp * l1
    } else {
        // a: distance from root along dir to the foot of the mid joint;
        // h: height of the mid joint above that line (law of cosines).
        let a = (l1 * l1 - l2 * l2 + d * d) / (2.0 * d);
        let h = (l1 * l1 - a * a).max(0.0).sqrt();
        root + dir * a + perp * h
    };
    IkSolution { mid, end, bend_rad, reached }
}

// ---------------------------------------------------------------- Clip

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Ease {
    #[default]
    Linear,
    SmoothStep,
}

impl Ease {
    fn apply(self, u: f64) -> f64 {
        match self {
            Ease::Linear => u,
            Ease::SmoothStep => u * u * (3.0 - 2.0 * u),
        }
    }
}

/// One key on a bone track. `rotation`/`translation` are deltas on top of
/// rest; `ease` shapes the segment from this key to the next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoneKey {
    pub time: f64,
    pub rotation: Quat,
    pub translation: Option<Vec3>,
    pub ease: Ease,
}

impl BoneKey {
    pub fn rotation(time: f64, rotation: Quat) -> Self {
        Self { time, rotation, translation: None, ease: Ease::Linear }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BoneTrack {
    pub bone: BoneId,
    /// Keys sorted by time (enforced by [`Clip::add_track`]).
    pub keys: Vec<BoneKey>,
}

impl BoneTrack {
    fn sample(&self, t: f64) -> Option<Transform> {
        let first = self.keys.first()?;
        let to_transform = |k: &BoneKey| Transform {
            translation: k.translation.unwrap_or(Vec3::ZERO),
            rotation: k.rotation.normalized(),
            scale: Vec3::ONE,
        };
        if t <= first.time {
            return Some(to_transform(first));
        }
        let last = self.keys.last().expect("non-empty");
        if t >= last.time {
            return Some(to_transform(last));
        }
        let seg = self.keys.windows(2).find(|w| t >= w[0].time && t <= w[1].time)?;
        let (a, b) = (&seg[0], &seg[1]);
        let u = if b.time > a.time { (t - a.time) / (b.time - a.time) } else { 1.0 };
        Some(Transform::blend(to_transform(a), to_transform(b), a.ease.apply(u)))
    }
}

/// A simple animation clip: per-bone rotation keyframe tracks over
/// `duration` seconds. Sampling holds the first/last key outside a
/// track's keyed range; bones without a track stay at rest.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Clip {
    pub name: String,
    pub duration: f64,
    pub tracks: Vec<BoneTrack>,
}

impl Clip {
    pub fn new(name: impl Into<String>, duration: f64) -> Self {
        Self { name: name.into(), duration, tracks: Vec::new() }
    }
    /// Add (or replace) the track for `bone`; keys are sorted by time.
    /// Errors on non-finite times/rotations or an empty track.
    pub fn add_track(&mut self, bone: BoneId, mut keys: Vec<BoneKey>) -> Result<(), String> {
        if keys.is_empty() {
            return Err(format!("clip track for bone {bone} has no keys"));
        }
        for k in &keys {
            if !k.time.is_finite() || !k.rotation.is_finite() {
                return Err(format!("clip track for bone {bone} has a non-finite key"));
            }
        }
        keys.sort_by(|a, b| a.time.partial_cmp(&b.time).unwrap_or(std::cmp::Ordering::Equal));
        match self.tracks.iter_mut().find(|t| t.bone == bone) {
            Some(t) => t.keys = keys,
            None => self.tracks.push(BoneTrack { bone, keys }),
        }
        Ok(())
    }
    /// Pose at time `t`. With `looping` and positive duration, `t` wraps
    /// into `[0, duration)`; otherwise it is used as-is (keys hold).
    pub fn sample(&self, t: f64, looping: bool) -> Pose {
        let t = if looping && self.duration > 0.0 {
            t.rem_euclid(self.duration)
        } else {
            t
        };
        let mut pose = Pose::identity();
        for track in &self.tracks {
            if let Some(tr) = track.sample(t) {
                pose.set(track.bone, tr);
            }
        }
        pose
    }
}

// ---------------------------------------------------------------- Tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::{FRAC_PI_2, PI};

    fn close(a: Vec3, b: Vec3, eps: f64) -> bool {
        (a - b).len() <= eps
    }
    fn assert_close(a: Vec3, b: Vec3, eps: f64) {
        assert!(close(a, b, eps), "expected {b:?}, got {a:?}");
    }
    /// root(0) -> mid(1) -> end(2) along +X, unit segments, identity rest rotations.
    fn arm() -> Skeleton {
        let mut s = Skeleton::new();
        s.add_bone(0, "root", None, Transform::IDENTITY).unwrap();
        s.add_bone(1, "mid", Some(0), Transform::from_translation(Vec3::X)).unwrap();
        s.add_bone(2, "end", Some(1), Transform::from_translation(Vec3::X)).unwrap();
        s
    }

    #[test]
    fn quat_axis_angle_and_composition_order() {
        let z90 = Quat::from_axis_angle(Vec3::Z, FRAC_PI_2);
        assert_close(z90.rotate(Vec3::X), Vec3::Y, 1e-12);
        assert_close(z90.rotate(Vec3::Y), -Vec3::X, 1e-12);
        // (a*b) applies b first: rotate X by z90 -> Y, then x90 -> Z.
        let x90 = Quat::from_axis_angle(Vec3::X, FRAC_PI_2);
        assert_close((x90 * z90).rotate(Vec3::X), Vec3::Z, 1e-12);
        assert_close(z90.inverse().rotate(Vec3::Y), Vec3::X, 1e-12);
        assert_eq!(Quat::from_axis_angle(Vec3::ZERO, 1.0), Quat::IDENTITY);
    }

    #[test]
    fn slerp_midpoint_and_shortest_path() {
        let z90 = Quat::from_axis_angle(Vec3::Z, FRAC_PI_2);
        let mid = Quat::IDENTITY.slerp(z90, 0.5);
        let expect = Vec3::new(FRAC_PI_2.cos() * 0.0 + 0.5f64.sqrt(), 0.5f64.sqrt(), 0.0);
        assert_close(mid.rotate(Vec3::X), expect, 1e-12);
        // Negated quaternion is the same rotation: slerp must not spin around.
        let neg = Quat { w: -z90.w, x: -z90.x, y: -z90.y, z: -z90.z };
        assert_close(Quat::IDENTITY.slerp(neg, 0.5).rotate(Vec3::X), expect, 1e-12);
        assert_close(z90.slerp(z90, 0.3).rotate(Vec3::X), Vec3::Y, 1e-12);
    }

    #[test]
    fn mat4_trs_and_inverse_roundtrip() {
        let m = Mat4::from_trs(
            Vec3::new(1.0, 2.0, 3.0),
            Quat::from_axis_angle(Vec3::Z, FRAC_PI_2),
            Vec3::new(2.0, 1.0, 1.0),
        );
        // scale (1,0,0)->(2,0,0), rotate z90 -> (0,2,0), translate -> (1,4,3)
        assert_close(m.transform_point(Vec3::X), Vec3::new(1.0, 4.0, 3.0), 1e-12);
        let inv = m.inverse().unwrap();
        assert_close(inv.transform_point(m.transform_point(Vec3::new(0.3, -1.0, 2.0))),
                     Vec3::new(0.3, -1.0, 2.0), 1e-9);
        assert!(Mat4::from_trs(Vec3::ZERO, Quat::IDENTITY, Vec3::new(0.0, 1.0, 1.0))
            .inverse()
            .is_none());
    }

    #[test]
    fn skeleton_validation() {
        let mut s = Skeleton::new();
        s.add_bone(10, "hips", None, Transform::IDENTITY).unwrap();
        assert!(s.add_bone(10, "dup", None, Transform::IDENTITY).is_err());
        assert!(s.add_bone(11, "orphan", Some(99), Transform::IDENTITY).is_err());
        assert!(s
            .add_bone(12, "flat", Some(10), Transform {
                scale: Vec3::new(1.0, 0.0, 1.0),
                ..Transform::IDENTITY
            })
            .is_err());
        assert_eq!(s.len(), 1);
        assert_eq!(s.bone(10).unwrap().name, "hips");
    }

    #[test]
    fn fk_known_chain() {
        // Root at (1,0,0) rotated z90 at rest; children step +X in local space.
        let mut s = Skeleton::new();
        s.add_bone(0, "root", None, Transform {
            translation: Vec3::X,
            rotation: Quat::from_axis_angle(Vec3::Z, FRAC_PI_2),
            scale: Vec3::ONE,
        })
        .unwrap();
        s.add_bone(1, "mid", Some(0), Transform::from_translation(Vec3::X)).unwrap();
        s.add_bone(2, "end", Some(1), Transform::from_translation(Vec3::X)).unwrap();
        let rest = Pose::identity();
        assert_close(s.world_position(&rest, 0).unwrap(), Vec3::X, 1e-12);
        assert_close(s.world_position(&rest, 1).unwrap(), Vec3::new(1.0, 1.0, 0.0), 1e-12);
        assert_close(s.world_position(&rest, 2).unwrap(), Vec3::new(1.0, 2.0, 0.0), 1e-12);
        // Pose delta: bend mid by -90 deg about Z (local) -> end steps +X in world.
        let mut pose = Pose::identity();
        pose.set_rotation(1, Quat::from_axis_angle(Vec3::Z, -FRAC_PI_2));
        assert_close(s.world_position(&pose, 2).unwrap(), Vec3::new(2.0, 1.0, 0.0), 1e-12);
        // Root translation offset moves the whole chain.
        pose.set_translation(0, Vec3::new(0.0, 0.0, 5.0));
        assert_close(s.world_position(&pose, 2).unwrap(), Vec3::new(2.0, 1.0, 5.0), 1e-12);
    }

    #[test]
    fn skinning_matrices_identity_at_rest() {
        let s = arm();
        for (_, m) in s.skinning_matrices(&Pose::identity()) {
            assert_close(m.transform_point(Vec3::new(0.4, -0.7, 1.3)),
                         Vec3::new(0.4, -0.7, 1.3), 1e-12);
        }
    }

    #[test]
    fn skinning_full_and_blended_weights() {
        let s = arm();
        // Rotate root z90: whole arm points +Y. Vertex at end (2,0,0)
        // fully weighted to bone 2 -> (0,2,0).
        let mut pose = Pose::identity();
        pose.set_rotation(0, Quat::from_axis_angle(Vec3::Z, FRAC_PI_2));
        let out = s
            .skin_vertices(&pose, &[Vec3::new(2.0, 0.0, 0.0)], &[VertexWeights::single(2)])
            .unwrap();
        assert_close(out[0], Vec3::new(0.0, 2.0, 0.0), 1e-12);
        // Bend only mid z90. Vertex (1.5,0,0): bone0 (root, unmoved)
        // skinning leaves it at (1.5,0,0); bone2 skinning rotates it about
        // the mid joint (1,0,0) to (1,0.5,0). 50/50 -> (1.25,0.25,0).
        let mut pose2 = Pose::identity();
        pose2.set_rotation(1, Quat::from_axis_angle(Vec3::Z, FRAC_PI_2));
        let vw = VertexWeights::new(&[(0, 1.0), (2, 1.0)]); // unnormalized on purpose
        let out = s.skin_vertices(&pose2, &[Vec3::new(1.5, 0.0, 0.0)], &[vw]).unwrap();
        assert_close(out[0], Vec3::new(1.25, 0.25, 0.0), 1e-12);
    }

    #[test]
    fn skinning_weight_normalization_and_edges() {
        let vw = VertexWeights::new(&[(0, 2.0), (1, 2.0), (2, -5.0)]);
        assert_eq!(vw.normalized_weights(), [0.5, 0.5, 0.0, 0.0]);
        assert_eq!(VertexWeights::new(&[(0, 0.0)]).normalized_weights(), [0.0; 4]);
        let s = arm();
        // Zero-weight vertex passes through unchanged.
        let out = s
            .skin_vertices(&Pose::identity(), &[Vec3::new(3.0, 4.0, 5.0)],
                           &[VertexWeights::new(&[(0, 0.0)])])
            .unwrap();
        assert_eq!(out[0], Vec3::new(3.0, 4.0, 5.0));
        // Unknown bone / length mismatch are errors, not panics.
        assert!(s.skin_vertices(&Pose::identity(), &[Vec3::ZERO],
                                &[VertexWeights::single(77)]).is_err());
        assert!(s.skin_vertices(&Pose::identity(), &[Vec3::ZERO], &[]).is_err());
        // Normals follow rotation and stay unit.
        let mut pose = Pose::identity();
        pose.set_rotation(0, Quat::from_axis_angle(Vec3::Z, FRAC_PI_2));
        let n = skin_normals(&[Vec3::X], &[VertexWeights::single(2)],
                             &s.skinning_matrices(&pose)).unwrap();
        assert_close(n[0], Vec3::Y, 1e-12);
    }

    #[test]
    fn ik_reaches_target_and_respects_pole() {
        let sol = solve_two_bone_ik(
            Vec3::ZERO, 1.0, 1.0, Vec3::X, Vec3::new(0.5, 0.0, 5.0), IkLimits::default(),
        );
        assert!(sol.reached);
        assert_close(sol.end, Vec3::X, 1e-12);
        assert!((sol.mid.len() - 1.0).abs() < 1e-12);
        assert!(((sol.end - sol.mid).len() - 1.0).abs() < 1e-12);
        // Pole at +Z pulls the elbow to +Z: mid = (0.5, 0, sqrt(0.75)).
        assert_close(sol.mid, Vec3::new(0.5, 0.0, 0.75f64.sqrt()), 1e-12);
        // Interior angle 60 deg -> bend 120 deg.
        assert!((sol.bend_rad - 2.0 * PI / 3.0).abs() < 1e-12);
        // Pole on the other side flips the elbow.
        let sol2 = solve_two_bone_ik(
            Vec3::ZERO, 1.0, 1.0, Vec3::X, Vec3::new(0.5, 0.0, -5.0), IkLimits::default(),
        );
        assert!(sol2.mid.z < 0.0);
    }

    #[test]
    fn ik_unreachable_clamps_to_max_reach() {
        let sol = solve_two_bone_ik(
            Vec3::ZERO, 1.0, 2.0, Vec3::new(10.0, 0.0, 0.0), Vec3::Y, IkLimits::default(),
        );
        assert!(!sol.reached);
        assert_close(sol.end, Vec3::new(3.0, 0.0, 0.0), 1e-12);
        assert_close(sol.mid, Vec3::X, 1e-12); // straight chain
        assert!(sol.bend_rad.abs() < 1e-12);
        // Target closer than |l1-l2| clamps outward, lengths preserved.
        let sol = solve_two_bone_ik(
            Vec3::ZERO, 2.0, 1.0, Vec3::new(0.1, 0.0, 0.0), Vec3::Y, IkLimits::default(),
        );
        assert!(!sol.reached);
        assert!((sol.mid.len() - 2.0).abs() < 1e-9);
        assert!(((sol.end - sol.mid).len() - 1.0).abs() < 1e-9);
        assert!((sol.end.len() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn ik_angle_limits() {
        // max bend 90 deg: closest end distance is sqrt(2) for unit segments.
        let limits = IkLimits::new(0.0, FRAC_PI_2);
        let sol = solve_two_bone_ik(Vec3::ZERO, 1.0, 1.0, Vec3::new(0.5, 0.0, 0.0),
                                     Vec3::Y, limits);
        assert!(!sol.reached);
        assert!((sol.end.len() - 2.0f64.sqrt()).abs() < 1e-12);
        assert!((sol.bend_rad - FRAC_PI_2).abs() < 1e-12);
        // min bend 60 deg: chain may not straighten past d = sqrt(3).
        let limits = IkLimits::new(PI / 3.0, PI);
        let sol = solve_two_bone_ik(Vec3::ZERO, 1.0, 1.0, Vec3::new(2.0, 0.0, 0.0),
                                     Vec3::Y, limits);
        assert!(!sol.reached);
        assert!((sol.end.len() - 3.0f64.sqrt()).abs() < 1e-12);
        assert!((sol.bend_rad - PI / 3.0).abs() < 1e-12);
        // Inside the limits it still reaches exactly.
        let sol = solve_two_bone_ik(Vec3::ZERO, 1.0, 1.0, Vec3::new(1.5, 0.0, 0.0),
                                     Vec3::Y, limits);
        assert!(sol.reached);
        assert_close(sol.end, Vec3::new(1.5, 0.0, 0.0), 1e-12);
    }

    #[test]
    fn apply_ik_to_skeleton_reaches_target() {
        let s = arm();
        let mut pose = Pose::identity();
        let sol = s
            .apply_two_bone_ik(&mut pose, 0, 1, 2, Vec3::new(1.0, 1.0, 0.0),
                               Vec3::new(2.0, -1.0, 0.0), IkLimits::default())
            .unwrap();
        assert!(sol.reached);
        assert_close(s.world_position(&pose, 2).unwrap(), Vec3::new(1.0, 1.0, 0.0), 1e-9);
        // Elbow toward the pole (below-right): mid stays at (1,0,0).
        assert_close(s.world_position(&pose, 1).unwrap(), Vec3::X, 1e-9);
        // Wrong chain shape is an error.
        let mut p2 = Pose::identity();
        assert!(s.apply_two_bone_ik(&mut p2, 0, 2, 1, Vec3::ZERO, Vec3::Y,
                                    IkLimits::default()).is_err());
    }

    #[test]
    fn pose_blend_endpoints_and_midpoint() {
        let a = Pose::identity();
        let mut b = Pose::identity();
        b.set_rotation(1, Quat::from_axis_angle(Vec3::Z, FRAC_PI_2));
        b.set_translation(0, Vec3::new(2.0, 0.0, 0.0));
        let s = arm();
        // t=0 rest, t=1 full b: end = root offset (2,0,0) + (1,0,0) + rotated (0,1,0).
        assert_close(s.world_position(&a.blend(&b, 0.0), 2).unwrap(),
                     Vec3::new(2.0, 0.0, 0.0), 1e-12);
        assert_close(s.world_position(&a.blend(&b, 1.0), 2).unwrap(),
                     Vec3::new(3.0, 1.0, 0.0), 1e-12);
        // Midpoint: 45-degree bend, root offset (1,0,0).
        let mid = a.blend(&b, 0.5);
        let expect = Vec3::new(2.0 + 0.5f64.sqrt(), 0.5f64.sqrt(), 0.0);
        assert_close(s.world_position(&mid, 2).unwrap(), expect, 1e-12);
    }

    #[test]
    fn clip_sampling_interpolates_holds_and_loops() {
        let mut clip = Clip::new("wave", 2.0);
        clip.add_track(1, vec![
            BoneKey::rotation(2.0, Quat::from_axis_angle(Vec3::Z, FRAC_PI_2)),
            BoneKey::rotation(0.0, Quat::IDENTITY), // unsorted input is sorted
        ])
        .unwrap();
        let s = arm();
        // t=0 rest; t=1 half bend (45 deg); t=2 full bend.
        assert_close(s.world_position(&clip.sample(0.0, false), 2).unwrap(),
                     Vec3::new(2.0, 0.0, 0.0), 1e-12);
        assert_close(s.world_position(&clip.sample(1.0, false), 2).unwrap(),
                     Vec3::new(1.0 + 0.5f64.sqrt(), 0.5f64.sqrt(), 0.0), 1e-12);
        assert_close(s.world_position(&clip.sample(2.0, false), 2).unwrap(),
                     Vec3::new(1.0, 1.0, 0.0), 1e-12);
        // Holds outside the keyed range; looping wraps 3.0 -> 1.0.
        assert_close(s.world_position(&clip.sample(99.0, false), 2).unwrap(),
                     Vec3::new(1.0, 1.0, 0.0), 1e-12);
        assert_close(s.world_position(&clip.sample(3.0, true), 2).unwrap(),
                     Vec3::new(1.0 + 0.5f64.sqrt(), 0.5f64.sqrt(), 0.0), 1e-12);
        // Bones without tracks stay at rest.
        assert_close(s.world_position(&clip.sample(2.0, false), 0).unwrap(),
                     Vec3::ZERO, 1e-12);
        assert!(clip.add_track(3, vec![]).is_err());
    }

    #[test]
    fn clip_smoothstep_ease_and_translation_keys() {
        let mut clip = Clip::new("slide", 1.0);
        let mut k0 = BoneKey::rotation(0.0, Quat::IDENTITY);
        k0.translation = Some(Vec3::ZERO);
        k0.ease = Ease::SmoothStep;
        let mut k1 = BoneKey::rotation(1.0, Quat::IDENTITY);
        k1.translation = Some(Vec3::new(4.0, 0.0, 0.0));
        clip.add_track(0, vec![k0, k1]).unwrap();
        // Smoothstep at u=0.25 is 0.15625, so x = 0.625 (linear would be 1.0).
        let p = clip.sample(0.25, false);
        assert!((p.get(0).translation.x - 0.625).abs() < 1e-12);
        assert!((clip.sample(0.5, false).get(0).translation.x - 2.0).abs() < 1e-12);
    }
}
