//! Phase 6 (cinematic / simulation) for SCULTA X: rigid bodies, cloth,
//! particles, procedural environment, compositing nodes, render queue
//! logic, and camera/lighting math.
//!
//! Pure `std`, CPU only, deliberately self-contained (own [`Vec3`], `f64`
//! throughout, Z-up to match the rest of `sculta-core`) so it can be
//! unit-tested standalone: `rustc --edition 2021 --test sim_x.rs`.
//! It is NOT yet wired into `lib.rs` — integration is the parent's call.
//!
//! # Honest limits (read before claiming anything)
//!
//! * **Rigid bodies are translational only.** No torque, inertia tensor,
//!   angular velocity or rotation: boxes are axis-aligned (AABB) forever
//!   and spheres have no meaningful orientation. Collision is
//!   sphere/sphere, sphere/AABB and AABB/AABB impulse resolution with
//!   restitution + Coulomb-style friction and positional correction.
//!   There is no continuous collision detection (fast bodies can tunnel),
//!   no stacking solver beyond iterated impulses (tall stacks jitter),
//!   no sleeping, and no joints other than distance rod/rope constraints.
//!   This is a believable prop/falling-debris solver, not a physics engine
//!   in the Bullet/PhysX sense.
//! * **Cloth is Verlet particles + distance constraints** (structural and
//!   shear; optional weak bend). No self-collision, no thickness, no
//!   anisotropic material model, wind is a uniform acceleration field with
//!   sinusoidal turbulence, not aerodynamics. Ground is a flat plane plus
//!   optional sphere colliders.
//! * **Particles** are points with gravity/drag/wind/turbulence and
//!   position-history trails. No particle-particle interaction, no fluid
//!   (SPH/FLIP), no rendering — positions/sizes/alpha only.
//! * **Terrain** is a deterministic value-noise fBm heightfield (not
//!   erosion-simulated, no overhangs/caves by construction). Scatter is
//!   rejection sampling with slope/spacing/density rules; "collision" is
//!   a 2D disc-spacing approximation, not mesh intersection.
//! * **Compositing** works on straight-alpha (non-premultiplied) f32 RGBA
//!   buffers. Box blur is separable and bleeds colour across alpha edges
//!   (documented, not hidden). Glare is bright-pass + box blur + add — a
//!   screen-space approximation, not optical PSF convolution. No colour
//!   management: values are treated as linear-light-ish floats as given.
//! * **Render queue is logic only**: states, priorities, progress,
//!   cancellation and ETA arithmetic. It spawns no threads and renders
//!   nothing; an executor elsewhere does the work and reports back.
//! * **Camera/lighting** is closed-form photographic math (thin-lens DOF,
//!   hyperfocal, EV, Tanner Helland Kelvin→RGB approximation). DOF here
//!   computes blur-circle sizes; it does not blur an image by depth.

use std::ops::{Add, Mul, Neg, Sub};

// ---------------------------------------------------------------- Vec3

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3 { x: 0.0, y: 0.0, z: 0.0 };
    pub fn new(x: f64, y: f64, z: f64) -> Self {
        Vec3 { x, y, z }
    }
    pub fn dot(self, o: Vec3) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub fn cross(self, o: Vec3) -> Vec3 {
        Vec3::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    pub fn len2(self) -> f64 {
        self.dot(self)
    }
    pub fn len(self) -> f64 {
        self.len2().sqrt()
    }
    pub fn normalized(self) -> Vec3 {
        let l = self.len();
        if l > 1e-12 {
            self * (1.0 / l)
        } else {
            Vec3::ZERO
        }
    }
}

impl Add for Vec3 {
    type Output = Vec3;
    fn add(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}
impl Sub for Vec3 {
    type Output = Vec3;
    fn sub(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}
impl Mul<f64> for Vec3 {
    type Output = Vec3;
    fn mul(self, s: f64) -> Vec3 {
        Vec3::new(self.x * s, self.y * s, self.z * s)
    }
}
impl Neg for Vec3 {
    type Output = Vec3;
    fn neg(self) -> Vec3 {
        self * -1.0
    }
}

// ---------------------------------------------------------------- RNG / noise

/// Deterministic splitmix64-based RNG. Same seed ⇒ same stream, everywhere.
#[derive(Debug, Clone)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng { state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15) }
    }
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform in [0, 1).
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

fn hash2(ix: i64, iy: i64, seed: u64) -> f64 {
    let mut h = seed ^ (ix as u64).wrapping_mul(0xA24B_AED4_963E_E407);
    h ^= (iy as u64).wrapping_mul(0x9FB2_1C65_1E98_DF25);
    h ^= h >> 29;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 32;
    (h >> 11) as f64 / (1u64 << 53) as f64 // [0,1)
}

fn smooth(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

/// Deterministic 2D value noise in [0, 1), C1-smooth via smoothstep interp.
pub fn value_noise(x: f64, y: f64, seed: u64) -> f64 {
    let ix = x.floor() as i64;
    let iy = y.floor() as i64;
    let fx = smooth(x - ix as f64);
    let fy = smooth(y - iy as f64);
    let a = hash2(ix, iy, seed);
    let b = hash2(ix + 1, iy, seed);
    let c = hash2(ix, iy + 1, seed);
    let d = hash2(ix + 1, iy + 1, seed);
    (a + (b - a) * fx) * (1.0 - fy) + (c + (d - c) * fx) * fy
}

/// Fractal Brownian motion of [`value_noise`], roughly in [0, 1).
pub fn fbm(x: f64, y: f64, seed: u64, octaves: u32) -> f64 {
    let mut sum = 0.0;
    let mut amp = 0.5;
    let mut norm = 0.0;
    let (mut fx, mut fy) = (x, y);
    for o in 0..octaves.max(1) {
        sum += amp * value_noise(fx, fy, seed.wrapping_add(o as u64 * 0x2545));
        norm += amp;
        fx *= 2.03;
        fy *= 2.03;
        amp *= 0.5;
    }
    sum / norm
}

// ---------------------------------------------------------------- rigid bodies

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Sphere { radius: f64 },
    /// Axis-aligned box; `half` = half extents. It never rotates (see limits).
    Box { half: Vec3 },
}

impl Shape {
    /// Vertical extent below the centre (for ground contact).
    fn bottom_extent(&self) -> f64 {
        match *self {
            Shape::Sphere { radius } => radius,
            Shape::Box { half } => half.z,
        }
    }
    /// Radius of the bounding sphere (broadphase / scatter spacing).
    pub fn bounding_radius(&self) -> f64 {
        match *self {
            Shape::Sphere { radius } => radius,
            Shape::Box { half } => half.len(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Body {
    pub pos: Vec3,
    pub vel: Vec3,
    pub shape: Shape,
    /// 0.0 = static (infinite mass).
    pub inv_mass: f64,
    /// Bounciness 0..=1.
    pub restitution: f64,
    /// Coulomb friction coefficient.
    pub friction: f64,
    /// Exponential-ish linear damping coefficient (1/s).
    pub damping: f64,
}

impl Body {
    pub fn new(pos: Vec3, shape: Shape, mass: f64) -> Self {
        Body {
            pos,
            vel: Vec3::ZERO,
            shape,
            inv_mass: if mass > 0.0 { 1.0 / mass } else { 0.0 },
            restitution: 0.3,
            friction: 0.5,
            damping: 0.0,
        }
    }
    pub fn is_static(&self) -> bool {
        self.inv_mass == 0.0
    }
    pub fn mass(&self) -> f64 {
        if self.inv_mass > 0.0 {
            1.0 / self.inv_mass
        } else {
            f64::INFINITY
        }
    }
    pub fn kinetic_energy(&self) -> f64 {
        if self.is_static() {
            0.0
        } else {
            0.5 * self.mass() * self.vel.len2()
        }
    }
    pub fn momentum(&self) -> Vec3 {
        if self.is_static() {
            Vec3::ZERO
        } else {
            self.vel * self.mass()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConstraintKind {
    /// Rigid rod: distance held both ways.
    Rod,
    /// Rope: only resists stretching beyond rest length.
    Rope,
}

#[derive(Debug, Clone, Copy)]
pub struct DistanceConstraint {
    pub a: usize,
    pub b: usize,
    pub rest: f64,
    /// 0..=1 correction scale per iteration.
    pub stiffness: f64,
    pub kind: ConstraintKind,
}

#[derive(Debug, Clone)]
pub struct RigidWorld {
    pub bodies: Vec<Body>,
    pub constraints: Vec<DistanceConstraint>,
    pub gravity: Vec3,
    pub ground_z: f64,
    pub substeps: u32,
    pub iterations: u32,
    /// Impacts slower than this (m/s) do not bounce (resting contact).
    pub rest_speed: f64,
}

impl Default for RigidWorld {
    fn default() -> Self {
        RigidWorld {
            bodies: Vec::new(),
            constraints: Vec::new(),
            gravity: Vec3::new(0.0, 0.0, -9.81),
            ground_z: 0.0,
            substeps: 4,
            iterations: 4,
            rest_speed: 0.5,
        }
    }
}

/// Contact between two bodies: normal points from A to B, penetration > 0.
fn contact(a: &Body, b: &Body) -> Option<(Vec3, f64)> {
    match (a.shape, b.shape) {
        (Shape::Sphere { radius: ra }, Shape::Sphere { radius: rb }) => {
            let d = b.pos - a.pos;
            let dist = d.len();
            let pen = ra + rb - dist;
            if pen <= 0.0 {
                None
            } else if dist > 1e-9 {
                Some((d * (1.0 / dist), pen))
            } else {
                Some((Vec3::new(0.0, 0.0, 1.0), pen))
            }
        }
        (Shape::Sphere { .. }, Shape::Box { .. }) => {
            sphere_box(a, b).map(|(n, p)| (-n, p)) // n was box→sphere; flip to A→B
        }
        (Shape::Box { .. }, Shape::Sphere { .. }) => sphere_box(b, a),
        (Shape::Box { half: ha }, Shape::Box { half: hb }) => {
            let d = b.pos - a.pos;
            let ox = ha.x + hb.x - d.x.abs();
            let oy = ha.y + hb.y - d.y.abs();
            let oz = ha.z + hb.z - d.z.abs();
            if ox <= 0.0 || oy <= 0.0 || oz <= 0.0 {
                return None;
            }
            // Push out along the axis of least penetration.
            if ox <= oy && ox <= oz {
                Some((Vec3::new(d.x.signum(), 0.0, 0.0), ox))
            } else if oy <= oz {
                Some((Vec3::new(0.0, d.y.signum(), 0.0), oy))
            } else {
                Some((Vec3::new(0.0, 0.0, d.z.signum()), oz))
            }
        }
    }
}

/// Normal points from box toward sphere.
fn sphere_box(sphere: &Body, bx: &Body) -> Option<(Vec3, f64)> {
    let (r, half) = match (sphere.shape, bx.shape) {
        (Shape::Sphere { radius }, Shape::Box { half }) => (radius, half),
        _ => unreachable!(),
    };
    let rel = sphere.pos - bx.pos;
    let clamped = Vec3::new(
        rel.x.clamp(-half.x, half.x),
        rel.y.clamp(-half.y, half.y),
        rel.z.clamp(-half.z, half.z),
    );
    let delta = rel - clamped;
    let dist = delta.len();
    if dist > 1e-9 {
        let pen = r - dist;
        if pen > 0.0 {
            Some((delta * (1.0 / dist), pen))
        } else {
            None
        }
    } else {
        // Centre inside the box: exit along the shallowest face.
        let dx = half.x - rel.x.abs();
        let dy = half.y - rel.y.abs();
        let dz = half.z - rel.z.abs();
        if dx <= dy && dx <= dz {
            Some((Vec3::new(rel.x.signum(), 0.0, 0.0), dx + r))
        } else if dy <= dz {
            Some((Vec3::new(0.0, rel.y.signum(), 0.0), dy + r))
        } else {
            Some((Vec3::new(0.0, 0.0, rel.z.signum()), dz + r))
        }
    }
}

impl RigidWorld {
    pub fn add(&mut self, body: Body) -> usize {
        self.bodies.push(body);
        self.bodies.len() - 1
    }

    pub fn step(&mut self, dt: f64) {
        if dt <= 0.0 {
            return;
        }
        let sub = self.substeps.max(1);
        let h = dt / sub as f64;
        for _ in 0..sub {
            for b in &mut self.bodies {
                if b.is_static() {
                    continue;
                }
                b.vel = b.vel + self.gravity * h;
                if b.damping > 0.0 {
                    b.vel = b.vel * (1.0 / (1.0 + b.damping * h));
                }
                b.pos = b.pos + b.vel * h;
            }
            for _ in 0..self.iterations.max(1) {
                self.solve_ground();
                self.solve_pairs();
                self.solve_constraints();
            }
        }
    }

    fn solve_ground(&mut self) {
        let gz = self.ground_z;
        let rest = self.rest_speed;
        for b in &mut self.bodies {
            if b.is_static() {
                continue;
            }
            let floor = gz + b.shape.bottom_extent();
            if b.pos.z < floor {
                b.pos.z = floor;
                if b.vel.z < 0.0 {
                    let impact = -b.vel.z;
                    // Coulomb friction: horizontal speed loss ≤ μ·Δv_normal.
                    let dv_n = if impact > rest {
                        impact * (1.0 + b.restitution)
                    } else {
                        impact
                    };
                    let horiz = Vec3::new(b.vel.x, b.vel.y, 0.0);
                    let hs = horiz.len();
                    if hs > 1e-9 {
                        let cut = (b.friction * dv_n).min(hs);
                        let s = (hs - cut) / hs;
                        b.vel.x *= s;
                        b.vel.y *= s;
                    }
                    b.vel.z = if impact > rest { impact * b.restitution } else { 0.0 };
                }
            }
        }
    }

    fn solve_pairs(&mut self) {
        let n = self.bodies.len();
        let rest = self.rest_speed;
        for i in 0..n {
            for j in (i + 1)..n {
                let (a, b) = {
                    let (lo, hi) = self.bodies.split_at_mut(j);
                    (&mut lo[i], &mut hi[0])
                };
                if a.is_static() && b.is_static() {
                    continue;
                }
                let Some((normal, pen)) = contact(a, b) else { continue };
                let inv_sum = a.inv_mass + b.inv_mass;
                // Positional correction (slop 1mm, 80% per iteration).
                let corr = ((pen - 0.001).max(0.0) * 0.8) / inv_sum;
                a.pos = a.pos - normal * (corr * a.inv_mass);
                b.pos = b.pos + normal * (corr * b.inv_mass);
                // Normal impulse.
                let rv = b.vel - a.vel;
                let vn = rv.dot(normal);
                if vn < 0.0 {
                    let e = if -vn > rest {
                        a.restitution.min(b.restitution)
                    } else {
                        0.0
                    };
                    let jn = -(1.0 + e) * vn / inv_sum;
                    a.vel = a.vel - normal * (jn * a.inv_mass);
                    b.vel = b.vel + normal * (jn * b.inv_mass);
                    // Friction impulse, clamped by μ·jn.
                    let rv2 = b.vel - a.vel;
                    let tangent = rv2 - normal * rv2.dot(normal);
                    let ts = tangent.len();
                    if ts > 1e-9 {
                        let t = tangent * (1.0 / ts);
                        let mu = (a.friction * b.friction).sqrt();
                        let jt = (-rv2.dot(t) / inv_sum).clamp(-mu * jn, mu * jn);
                        a.vel = a.vel - t * (jt * a.inv_mass);
                        b.vel = b.vel + t * (jt * b.inv_mass);
                    }
                }
            }
        }
    }

    fn solve_constraints(&mut self) {
        for c in self.constraints.clone() {
            if c.a >= self.bodies.len() || c.b >= self.bodies.len() || c.a == c.b {
                continue;
            }
            let (a, b) = if c.a < c.b {
                let (lo, hi) = self.bodies.split_at_mut(c.b);
                (&mut lo[c.a], &mut hi[0])
            } else {
                let (lo, hi) = self.bodies.split_at_mut(c.a);
                (&mut hi[0], &mut lo[c.b])
            };
            let inv_sum = a.inv_mass + b.inv_mass;
            if inv_sum == 0.0 {
                continue;
            }
            let d = b.pos - a.pos;
            let dist = d.len();
            if dist < 1e-9 {
                continue;
            }
            let err = dist - c.rest;
            if c.kind == ConstraintKind::Rope && err <= 0.0 {
                continue;
            }
            let n = d * (1.0 / dist);
            let corr = err * c.stiffness.clamp(0.0, 1.0) / inv_sum;
            a.pos = a.pos + n * (corr * a.inv_mass);
            b.pos = b.pos - n * (corr * b.inv_mass);
            // Kill relative velocity along the axis (rod) / when taut (rope).
            let rv = b.vel - a.vel;
            let vn = rv.dot(n);
            if c.kind == ConstraintKind::Rod || vn > 0.0 {
                let j = -vn * c.stiffness.clamp(0.0, 1.0) / inv_sum;
                a.vel = a.vel - n * (j * a.inv_mass);
                b.vel = b.vel + n * (j * b.inv_mass);
            }
        }
    }

    pub fn total_momentum(&self) -> Vec3 {
        self.bodies.iter().fold(Vec3::ZERO, |s, b| s + b.momentum())
    }
    pub fn total_kinetic_energy(&self) -> f64 {
        self.bodies.iter().map(|b| b.kinetic_energy()).sum()
    }
}

// ---------------------------------------------------------------- cloth

#[derive(Debug, Clone, Copy)]
struct ClothConstraint {
    a: usize,
    b: usize,
    rest: f64,
    stiffness: f64,
}

/// Verlet cloth grid in the XZ plane (x across, z down from the top row),
/// at fixed y. Pin the top row for a hanging curtain/flag.
#[derive(Debug, Clone)]
pub struct Cloth {
    pub nx: usize,
    pub ny: usize,
    pub pos: Vec<Vec3>,
    prev: Vec<Vec3>,
    pub pinned: Vec<bool>,
    constraints: Vec<ClothConstraint>,
    pub gravity: Vec3,
    /// Uniform wind acceleration (m/s²), plus sinusoidal turbulence.
    pub wind: Vec3,
    pub turbulence: f64,
    pub damping: f64,
    pub ground_z: f64,
    /// Optional sphere colliders (centre, radius).
    pub colliders: Vec<(Vec3, f64)>,
    pub iterations: u32,
    time: f64,
}

impl Cloth {
    /// Grid spanning `width` (x) by `height` (z, downward from `origin.z`).
    pub fn new(nx: usize, ny: usize, width: f64, height: f64, origin: Vec3) -> Self {
        let nx = nx.max(2);
        let ny = ny.max(2);
        let mut pos = Vec::with_capacity(nx * ny);
        for j in 0..ny {
            for i in 0..nx {
                pos.push(Vec3::new(
                    origin.x + width * i as f64 / (nx - 1) as f64,
                    origin.y,
                    origin.z - height * j as f64 / (ny - 1) as f64,
                ));
            }
        }
        let idx = |i: usize, j: usize| j * nx + i;
        let mut constraints = Vec::new();
        let mut link = |a: usize, b: usize, stiffness: f64, pos: &[Vec3]| {
            constraints.push(ClothConstraint {
                a,
                b,
                rest: (pos[b] - pos[a]).len(),
                stiffness,
            });
        };
        for j in 0..ny {
            for i in 0..nx {
                if i + 1 < nx {
                    link(idx(i, j), idx(i + 1, j), 1.0, &pos); // structural
                }
                if j + 1 < ny {
                    link(idx(i, j), idx(i, j + 1), 1.0, &pos); // structural
                }
                if i + 1 < nx && j + 1 < ny {
                    link(idx(i, j), idx(i + 1, j + 1), 0.9, &pos); // shear
                    link(idx(i + 1, j), idx(i, j + 1), 0.9, &pos); // shear
                }
                if i + 2 < nx {
                    link(idx(i, j), idx(i + 2, j), 0.25, &pos); // bend (weak)
                }
                if j + 2 < ny {
                    link(idx(i, j), idx(i, j + 2), 0.25, &pos); // bend (weak)
                }
            }
        }
        Cloth {
            nx,
            ny,
            prev: pos.clone(),
            pos,
            pinned: vec![false; nx * ny],
            constraints,
            gravity: Vec3::new(0.0, 0.0, -9.81),
            wind: Vec3::ZERO,
            turbulence: 0.0,
            damping: 0.02,
            ground_z: 0.0,
            colliders: Vec::new(),
            iterations: 8,
            time: 0.0,
        }
    }

    pub fn pin(&mut self, i: usize, j: usize) {
        self.pinned[j * self.nx + i] = true;
    }
    pub fn pin_top_row(&mut self) {
        for i in 0..self.nx {
            self.pin(i, 0);
        }
    }
    pub fn at(&self, i: usize, j: usize) -> Vec3 {
        self.pos[j * self.nx + i]
    }

    pub fn step(&mut self, dt: f64) {
        if dt <= 0.0 {
            return;
        }
        self.time += dt;
        let damp = 1.0 - self.damping.clamp(0.0, 0.9);
        for k in 0..self.pos.len() {
            if self.pinned[k] {
                self.prev[k] = self.pos[k];
                continue;
            }
            let p = self.pos[k];
            let vel = (p - self.prev[k]) * damp;
            let turb = if self.turbulence > 0.0 {
                let s = (self.time * 3.1 + p.x * 1.7 + p.z * 2.3).sin();
                Vec3::new(0.0, self.turbulence * s, self.turbulence * 0.3 * s)
            } else {
                Vec3::ZERO
            };
            let accel = self.gravity + self.wind + turb;
            self.prev[k] = p;
            self.pos[k] = p + vel + accel * (dt * dt);
        }
        for _ in 0..self.iterations.max(1) {
            for c in self.constraints.clone() {
                let (pa, pb) = (self.pos[c.a], self.pos[c.b]);
                let d = pb - pa;
                let dist = d.len();
                if dist < 1e-12 {
                    continue;
                }
                let diff = (dist - c.rest) / dist * c.stiffness;
                let (wa, wb) = (
                    if self.pinned[c.a] { 0.0 } else { 1.0 },
                    if self.pinned[c.b] { 0.0 } else { 1.0 },
                );
                if wa + wb == 0.0 {
                    continue;
                }
                self.pos[c.a] = pa + d * (diff * wa / (wa + wb));
                self.pos[c.b] = pb - d * (diff * wb / (wa + wb));
            }
            // Collisions inside the iteration loop so constraints respect them.
            for k in 0..self.pos.len() {
                if self.pinned[k] {
                    continue;
                }
                if self.pos[k].z < self.ground_z {
                    self.pos[k].z = self.ground_z;
                    // Ground friction: bleed horizontal Verlet velocity.
                    self.prev[k].x += (self.pos[k].x - self.prev[k].x) * 0.5;
                    self.prev[k].y += (self.pos[k].y - self.prev[k].y) * 0.5;
                }
                for &(centre, radius) in &self.colliders {
                    let d = self.pos[k] - centre;
                    let dist = d.len();
                    if dist < radius && dist > 1e-12 {
                        self.pos[k] = centre + d * (radius / dist);
                    }
                }
            }
        }
    }

    /// Worst |current − rest| / rest over structural constraints.
    pub fn max_strain(&self) -> f64 {
        self.constraints
            .iter()
            .filter(|c| c.stiffness >= 1.0)
            .map(|c| ((self.pos[c.b] - self.pos[c.a]).len() - c.rest).abs() / c.rest)
            .fold(0.0, f64::max)
    }

    /// Mean squared Verlet step (proxy for kinetic energy; → 0 at rest).
    pub fn mean_step2(&self) -> f64 {
        let s: f64 = self
            .pos
            .iter()
            .zip(&self.prev)
            .map(|(p, q)| (*p - *q).len2())
            .sum();
        s / self.pos.len() as f64
    }
}

// ---------------------------------------------------------------- particles

#[derive(Debug, Clone)]
pub struct Particle {
    pub pos: Vec3,
    pub vel: Vec3,
    pub age: f64,
    pub life: f64,
    pub size: f64,
    /// Oldest-first position history, capped by the emitter's trail length.
    pub trail: Vec<Vec3>,
}

impl Particle {
    /// 1 at birth → 0 at death (linear fade).
    pub fn alpha(&self) -> f64 {
        (1.0 - self.age / self.life).clamp(0.0, 1.0)
    }
    /// Grows then shrinks: sin curve over life, peak = `size` mid-life.
    pub fn size_now(&self) -> f64 {
        let u = (self.age / self.life).clamp(0.0, 1.0);
        self.size * (std::f64::consts::PI * u).sin().max(0.05)
    }
}

#[derive(Debug, Clone)]
pub struct Emitter {
    pub origin: Vec3,
    pub direction: Vec3,
    /// Cone half-angle, radians.
    pub spread: f64,
    pub speed: (f64, f64),
    /// Particles per second (fractional rates accumulate correctly).
    pub rate: f64,
    pub life: (f64, f64),
    pub size: (f64, f64),
    /// Multiplier on world gravity (negative = rises, e.g. sparks/smoke).
    pub gravity_factor: f64,
    pub gravity: Vec3,
    pub wind: Vec3,
    pub drag: f64,
    pub max_particles: usize,
    /// Trail points kept per particle (0 = no trails).
    pub trail_len: usize,
    pub particles: Vec<Particle>,
    rng: Rng,
    accumulator: f64,
    step_count: u64,
}

impl Emitter {
    pub fn new(origin: Vec3, seed: u64) -> Self {
        Emitter {
            origin,
            direction: Vec3::new(0.0, 0.0, 1.0),
            spread: 0.3,
            speed: (1.0, 2.0),
            rate: 50.0,
            life: (1.0, 2.0),
            size: (0.05, 0.1),
            gravity_factor: 1.0,
            gravity: Vec3::new(0.0, 0.0, -9.81),
            wind: Vec3::ZERO,
            drag: 0.0,
            max_particles: 10_000,
            trail_len: 0,
            particles: Vec::new(),
            rng: Rng::new(seed),
            accumulator: 0.0,
            step_count: 0,
        }
    }

    fn spawn_one(&mut self) {
        if self.particles.len() >= self.max_particles {
            return;
        }
        // Random direction inside the cone around `direction`.
        let dir = self.direction.normalized();
        let helper = if dir.z.abs() < 0.9 {
            Vec3::new(0.0, 0.0, 1.0)
        } else {
            Vec3::new(1.0, 0.0, 0.0)
        };
        let t1 = dir.cross(helper).normalized();
        let t2 = dir.cross(t1);
        let ang = self.spread * self.rng.next_f64().sqrt();
        let phi = self.rng.range(0.0, std::f64::consts::TAU);
        let d = (dir * ang.cos()
            + (t1 * phi.cos() + t2 * phi.sin()) * ang.sin())
        .normalized();
        let speed = self.rng.range(self.speed.0, self.speed.1);
        let life = self.rng.range(self.life.0, self.life.1).max(1e-6);
        let size = self.rng.range(self.size.0, self.size.1);
        self.particles.push(Particle {
            pos: self.origin,
            vel: d * speed,
            age: 0.0,
            life,
            size,
            trail: Vec::new(),
        });
    }

    /// Emit `n` particles immediately (explosion / burst).
    pub fn burst(&mut self, n: usize) {
        for _ in 0..n {
            self.spawn_one();
        }
    }

    pub fn step(&mut self, dt: f64) {
        if dt <= 0.0 {
            return;
        }
        self.step_count += 1;
        self.accumulator += self.rate * dt;
        while self.accumulator >= 1.0 {
            self.accumulator -= 1.0;
            self.spawn_one();
        }
        let accel = self.gravity * self.gravity_factor + self.wind;
        let drag_k = 1.0 / (1.0 + self.drag * dt);
        for p in &mut self.particles {
            p.age += dt;
            p.vel = (p.vel + accel * dt) * drag_k;
            p.pos = p.pos + p.vel * dt;
            if self.trail_len > 0 && self.step_count % 2 == 0 {
                p.trail.push(p.pos);
                if p.trail.len() > self.trail_len {
                    p.trail.remove(0);
                }
            }
        }
        self.particles.retain(|p| p.age < p.life);
    }
}

// ---------------------------------------------------------------- environment

/// Deterministic fBm heightfield. Heights in metres, Z-up; the field
/// covers `[0, (w-1)*cell] × [0, (h-1)*cell]` in XY.
#[derive(Debug, Clone)]
pub struct Heightfield {
    pub w: usize,
    pub h: usize,
    pub cell: f64,
    pub heights: Vec<f64>,
}

impl Heightfield {
    /// `frequency` = noise features per metre at the base octave.
    pub fn generate(
        w: usize,
        h: usize,
        cell: f64,
        seed: u64,
        amplitude: f64,
        frequency: f64,
        octaves: u32,
    ) -> Self {
        let mut heights = Vec::with_capacity(w * h);
        for j in 0..h {
            for i in 0..w {
                let x = i as f64 * cell * frequency;
                let y = j as f64 * cell * frequency;
                // Centre fBm [0,1) around 0 so terrain straddles z=0.
                heights.push((fbm(x, y, seed, octaves) - 0.5) * 2.0 * amplitude);
            }
        }
        Heightfield { w, h, cell, heights }
    }

    pub fn extent(&self) -> (f64, f64) {
        ((self.w - 1) as f64 * self.cell, (self.h - 1) as f64 * self.cell)
    }

    /// Bilinear height; clamps to the border outside the field.
    pub fn height_at(&self, x: f64, y: f64) -> f64 {
        let fx = (x / self.cell).clamp(0.0, (self.w - 1) as f64);
        let fy = (y / self.cell).clamp(0.0, (self.h - 1) as f64);
        let ix = (fx.floor() as usize).min(self.w - 2);
        let iy = (fy.floor() as usize).min(self.h - 2);
        let tx = fx - ix as f64;
        let ty = fy - iy as f64;
        let a = self.heights[iy * self.w + ix];
        let b = self.heights[iy * self.w + ix + 1];
        let c = self.heights[(iy + 1) * self.w + ix];
        let d = self.heights[(iy + 1) * self.w + ix + 1];
        (a + (b - a) * tx) * (1.0 - ty) + (c + (d - c) * tx) * ty
    }

    pub fn normal_at(&self, x: f64, y: f64) -> Vec3 {
        let e = self.cell * 0.5;
        let dx = self.height_at(x + e, y) - self.height_at(x - e, y);
        let dy = self.height_at(x, y + e) - self.height_at(x, y - e);
        Vec3::new(-dx / (2.0 * e), -dy / (2.0 * e), 1.0).normalized()
    }

    /// Slope angle from horizontal, degrees (0 = flat).
    pub fn slope_deg_at(&self, x: f64, y: f64) -> f64 {
        self.normal_at(x, y).z.clamp(-1.0, 1.0).acos().to_degrees()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ScatterInstance {
    pub pos: Vec3,
    pub scale: f64,
    pub yaw_deg: f64,
    /// Index into the caller's kind/weight table.
    pub kind: usize,
    /// 2D collision-disc radius used for spacing (approximation).
    pub radius: f64,
}

#[derive(Debug, Clone)]
pub struct ScatterParams {
    pub count: usize,
    pub seed: u64,
    pub max_slope_deg: f64,
    /// Extra clearance beyond the sum of instance radii.
    pub min_spacing: f64,
    pub radius: (f64, f64),
    pub scale: (f64, f64),
    /// Density-noise threshold in [0,1): higher = sparser clumps.
    pub density_threshold: f64,
    /// Relative weights per kind; empty = single kind 0.
    pub kind_weights: Vec<f64>,
}

impl Default for ScatterParams {
    fn default() -> Self {
        ScatterParams {
            count: 100,
            seed: 1,
            max_slope_deg: 30.0,
            min_spacing: 0.5,
            radius: (0.3, 0.6),
            scale: (0.8, 1.2),
            density_threshold: 0.0,
            kind_weights: Vec::new(),
        }
    }
}

/// Rejection-sample instances on the terrain. Returns fewer than `count`
/// if the constraints cannot be met within the attempt budget — it never
/// violates slope/spacing to hit the number.
pub fn scatter(field: &Heightfield, params: &ScatterParams) -> Vec<ScatterInstance> {
    let mut rng = Rng::new(params.seed);
    let (ex, ey) = field.extent();
    let total_weight: f64 = params.kind_weights.iter().sum();
    let mut out: Vec<ScatterInstance> = Vec::new();
    let max_attempts = params.count.saturating_mul(40).max(100);
    for _ in 0..max_attempts {
        if out.len() >= params.count {
            break;
        }
        let x = rng.range(0.0, ex);
        let y = rng.range(0.0, ey);
        if params.density_threshold > 0.0
            && fbm(x * 0.05, y * 0.05, params.seed ^ 0xDEAD, 3) < params.density_threshold
        {
            continue;
        }
        if field.slope_deg_at(x, y) > params.max_slope_deg {
            continue;
        }
        let radius = rng.range(params.radius.0, params.radius.1);
        let clear = out.iter().all(|o: &ScatterInstance| {
            let dx = o.pos.x - x;
            let dy = o.pos.y - y;
            let need = o.radius + radius + params.min_spacing;
            dx * dx + dy * dy >= need * need
        });
        if !clear {
            continue;
        }
        let kind = if total_weight > 0.0 {
            let mut pick = rng.next_f64() * total_weight;
            let mut k = params.kind_weights.len() - 1;
            for (i, w) in params.kind_weights.iter().enumerate() {
                if pick < *w {
                    k = i;
                    break;
                }
                pick -= *w;
            }
            k
        } else {
            0
        };
        out.push(ScatterInstance {
            pos: Vec3::new(x, y, field.height_at(x, y)),
            scale: rng.range(params.scale.0, params.scale.1),
            yaw_deg: rng.range(0.0, 360.0),
            kind,
            radius,
        });
    }
    out
}

// ---------------------------------------------------------------- compositing

/// Straight-alpha f32 RGBA image, row-major, values nominally 0..=1 but
/// HDR values > 1 are preserved until a node clamps them (none do except
/// where noted).
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[f32; 4]>,
}

impl Image {
    pub fn new(w: usize, h: usize, fill: [f32; 4]) -> Self {
        Image { w, h, px: vec![fill; w * h] }
    }
    pub fn get(&self, x: usize, y: usize) -> [f32; 4] {
        self.px[y * self.w + x]
    }
    pub fn set(&mut self, x: usize, y: usize, v: [f32; 4]) {
        self.px[y * self.w + x] = v;
    }
}

/// Separable box blur, edge-clamped. Alpha is blurred like colour
/// (straight-alpha bleed — see module limits).
pub fn box_blur(img: &Image, radius: usize) -> Image {
    if radius == 0 || img.w == 0 || img.h == 0 {
        return img.clone();
    }
    let r = radius as isize;
    let mut tmp = Image::new(img.w, img.h, [0.0; 4]);
    for y in 0..img.h {
        for x in 0..img.w {
            let mut acc = [0.0f32; 4];
            for k in -r..=r {
                let sx = (x as isize + k).clamp(0, img.w as isize - 1) as usize;
                let p = img.get(sx, y);
                for c in 0..4 {
                    acc[c] += p[c];
                }
            }
            let n = (2 * radius + 1) as f32;
            tmp.set(x, y, [acc[0] / n, acc[1] / n, acc[2] / n, acc[3] / n]);
        }
    }
    let mut out = Image::new(img.w, img.h, [0.0; 4]);
    for y in 0..img.h {
        for x in 0..img.w {
            let mut acc = [0.0f32; 4];
            for k in -r..=r {
                let sy = (y as isize + k).clamp(0, img.h as isize - 1) as usize;
                let p = tmp.get(x, sy);
                for c in 0..4 {
                    acc[c] += p[c];
                }
            }
            let n = (2 * radius + 1) as f32;
            out.set(x, y, [acc[0] / n, acc[1] / n, acc[2] / n, acc[3] / n]);
        }
    }
    out
}

/// Standard "over": `fg` (scaled by `opacity`) composited onto `bg` in
/// place at offset (dx, dy), clipped to bg bounds.
pub fn alpha_over(bg: &mut Image, fg: &Image, dx: isize, dy: isize, opacity: f32) {
    let op = opacity.clamp(0.0, 1.0);
    for fy in 0..fg.h {
        for fx in 0..fg.w {
            let bx = fx as isize + dx;
            let by = fy as isize + dy;
            if bx < 0 || by < 0 || bx >= bg.w as isize || by >= bg.h as isize {
                continue;
            }
            let f = fg.get(fx, fy);
            let b = bg.get(bx as usize, by as usize);
            let fa = (f[3] * op).clamp(0.0, 1.0);
            let out_a = fa + b[3] * (1.0 - fa);
            let mut out = [0.0f32; 4];
            for c in 0..3 {
                out[c] = if out_a > 1e-6 {
                    (f[c] * fa + b[c] * b[3] * (1.0 - fa)) / out_a
                } else {
                    0.0
                };
            }
            out[3] = out_a;
            bg.set(bx as usize, by as usize, out);
        }
    }
}

#[derive(Debug, Clone)]
pub enum CompNode {
    /// Multiply RGB by 2^ev.
    Exposure { ev: f32 },
    /// Scale around `pivot`: c' = pivot + (c − pivot)·amount.
    Contrast { amount: f32, pivot: f32 },
    /// 0 = greyscale, 1 = unchanged, >1 = oversaturate.
    Saturation { amount: f32 },
    Gamma { gamma: f32 },
    BlurBox { radius: usize },
    AlphaOver { fg: Image, dx: isize, dy: isize, opacity: f32 },
    /// Darken toward corners. `strength` 0..=1 at the extreme corner.
    Vignette { strength: f32, feather: f32 },
    /// Bright-pass + blur + add. Approximation, not optical glare.
    Glare { threshold: f32, strength: f32, radius: usize },
}

impl CompNode {
    pub fn apply(&self, img: &mut Image) {
        match self {
            CompNode::Exposure { ev } => {
                let k = 2.0f32.powf(*ev);
                for p in &mut img.px {
                    p[0] *= k;
                    p[1] *= k;
                    p[2] *= k;
                }
            }
            CompNode::Contrast { amount, pivot } => {
                for p in &mut img.px {
                    for c in 0..3 {
                        p[c] = pivot + (p[c] - pivot) * amount;
                    }
                }
            }
            CompNode::Saturation { amount } => {
                for p in &mut img.px {
                    let l = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                    for c in 0..3 {
                        p[c] = l + (p[c] - l) * amount;
                    }
                }
            }
            CompNode::Gamma { gamma } => {
                let g = gamma.max(1e-3);
                for p in &mut img.px {
                    for c in 0..3 {
                        p[c] = p[c].max(0.0).powf(1.0 / g);
                    }
                }
            }
            CompNode::BlurBox { radius } => {
                *img = box_blur(img, *radius);
            }
            CompNode::AlphaOver { fg, dx, dy, opacity } => {
                alpha_over(img, fg, *dx, *dy, *opacity);
            }
            CompNode::Vignette { strength, feather } => {
                let cx = (img.w as f32 - 1.0) / 2.0;
                let cy = (img.h as f32 - 1.0) / 2.0;
                let max_d = (cx * cx + cy * cy).sqrt().max(1e-6);
                let inner = (1.0 - feather.clamp(0.0, 1.0)).max(0.0);
                for y in 0..img.h {
                    for x in 0..img.w {
                        let d = (((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt()
                            / max_d)
                            .clamp(0.0, 1.0);
                        let t = ((d - inner) / (1.0 - inner).max(1e-6)).clamp(0.0, 1.0);
                        let k = 1.0 - strength.clamp(0.0, 1.0) * t * t;
                        let p = img.get(x, y);
                        img.set(x, y, [p[0] * k, p[1] * k, p[2] * k, p[3]]);
                    }
                }
            }
            CompNode::Glare { threshold, strength, radius } => {
                let mut bright = Image::new(img.w, img.h, [0.0, 0.0, 0.0, 0.0]);
                for (i, p) in img.px.iter().enumerate() {
                    bright.px[i] = [
                        (p[0] - threshold).max(0.0),
                        (p[1] - threshold).max(0.0),
                        (p[2] - threshold).max(0.0),
                        0.0,
                    ];
                }
                let glow = box_blur(&bright, *radius);
                for (p, g) in img.px.iter_mut().zip(&glow.px) {
                    p[0] += g[0] * strength;
                    p[1] += g[1] * strength;
                    p[2] += g[2] * strength;
                }
            }
        }
    }
}

/// Apply a node chain in order (the "compositing graph" is a linear pipe;
/// branching is done by the caller compositing intermediate images).
pub fn run_comp_pipe(img: &mut Image, nodes: &[CompNode]) {
    for n in nodes {
        n.apply(img);
    }
}

// ---------------------------------------------------------------- render queue

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RenderTier {
    Preview,
    Standard,
    Final,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TierSettings {
    /// Resolution multiplier vs. the scene's base size.
    pub resolution_scale: f64,
    /// Samples per pixel (path-tracing style budget knob; CPU raster
    /// executors may map this to supersampling).
    pub samples: u32,
    pub antialias: bool,
    pub motion_blur: bool,
}

impl RenderTier {
    pub fn settings(&self) -> TierSettings {
        match self {
            RenderTier::Preview => TierSettings {
                resolution_scale: 0.5,
                samples: 1,
                antialias: false,
                motion_blur: false,
            },
            RenderTier::Standard => TierSettings {
                resolution_scale: 1.0,
                samples: 4,
                antialias: true,
                motion_blur: false,
            },
            RenderTier::Final => TierSettings {
                resolution_scale: 1.0,
                samples: 64,
                antialias: true,
                motion_blur: true,
            },
        }
    }
    /// Relative cost estimate of one frame vs. Preview (scale² × samples).
    pub fn relative_cost(&self) -> f64 {
        let s = self.settings();
        s.resolution_scale * s.resolution_scale * s.samples as f64
            / (0.25 * 1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct RenderJob {
    pub id: u64,
    pub name: String,
    pub tier: RenderTier,
    /// Higher runs first; FIFO within equal priority.
    pub priority: i32,
    pub state: JobState,
    pub frames_total: u32,
    pub frames_done: u32,
    pub error: Option<String>,
    seq: u64,
}

impl RenderJob {
    /// 0..=1; a zero-frame job is trivially complete once started.
    pub fn progress(&self) -> f64 {
        if self.frames_total == 0 {
            if self.state == JobState::Done { 1.0 } else { 0.0 }
        } else {
            (self.frames_done as f64 / self.frames_total as f64).clamp(0.0, 1.0)
        }
    }
}

/// Scheduling logic only — no threads, no rendering (see module limits).
#[derive(Debug, Default)]
pub struct RenderQueue {
    jobs: Vec<RenderJob>,
    next_id: u64,
    next_seq: u64,
}

impl RenderQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn submit(
        &mut self,
        name: impl Into<String>,
        tier: RenderTier,
        priority: i32,
        frames_total: u32,
    ) -> u64 {
        self.next_id += 1;
        self.next_seq += 1;
        let id = self.next_id;
        self.jobs.push(RenderJob {
            id,
            name: name.into(),
            tier,
            priority,
            state: JobState::Queued,
            frames_total,
            frames_done: 0,
            error: None,
            seq: self.next_seq,
        });
        id
    }

    pub fn job(&self, id: u64) -> Option<&RenderJob> {
        self.jobs.iter().find(|j| j.id == id)
    }

    /// Highest-priority queued job (FIFO on ties), without starting it.
    pub fn peek_next(&self) -> Option<&RenderJob> {
        self.jobs
            .iter()
            .filter(|j| j.state == JobState::Queued)
            .max_by(|a, b| {
                a.priority
                    .cmp(&b.priority)
                    .then_with(|| b.seq.cmp(&a.seq))
            })
    }

    /// Mark the next job Running and return its id.
    pub fn start_next(&mut self) -> Option<u64> {
        let id = self.peek_next()?.id;
        let job = self.jobs.iter_mut().find(|j| j.id == id)?;
        job.state = JobState::Running;
        Some(id)
    }

    /// Report frames completed (monotonic: never moves backwards).
    /// Returns true when the job just reached Done.
    pub fn report_frames(&mut self, id: u64, frames_done: u32) -> bool {
        let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else {
            return false;
        };
        if job.state != JobState::Running {
            return false;
        }
        job.frames_done = job.frames_done.max(frames_done).min(job.frames_total);
        if job.frames_done >= job.frames_total {
            job.state = JobState::Done;
            return true;
        }
        false
    }

    pub fn fail(&mut self, id: u64, error: impl Into<String>) -> bool {
        let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else {
            return false;
        };
        if job.state == JobState::Done || job.state == JobState::Cancelled {
            return false;
        }
        job.state = JobState::Failed;
        job.error = Some(error.into());
        true
    }

    /// Cancel a queued or running job. Finished jobs cannot be cancelled.
    pub fn cancel(&mut self, id: u64) -> bool {
        let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else {
            return false;
        };
        if job.state == JobState::Queued || job.state == JobState::Running {
            job.state = JobState::Cancelled;
            true
        } else {
            false
        }
    }

    /// Estimated seconds remaining for a job at `ms_per_frame`.
    pub fn eta_seconds(&self, id: u64, ms_per_frame: f64) -> Option<f64> {
        let job = self.job(id)?;
        match job.state {
            JobState::Queued | JobState::Running => Some(
                (job.frames_total - job.frames_done) as f64 * ms_per_frame / 1000.0,
            ),
            _ => None,
        }
    }

    pub fn counts(&self) -> [(JobState, usize); 5] {
        let mut c = [
            (JobState::Queued, 0),
            (JobState::Running, 0),
            (JobState::Done, 0),
            (JobState::Failed, 0),
            (JobState::Cancelled, 0),
        ];
        for j in &self.jobs {
            for e in &mut c {
                if e.0 == j.state {
                    e.1 += 1;
                }
            }
        }
        c
    }
}

// ---------------------------------------------------------------- camera / light

/// Thin-lens photographic camera model. Distances in metres unless noted.
#[derive(Debug, Clone, Copy)]
pub struct CameraModel {
    pub sensor_w_mm: f64,
    pub sensor_h_mm: f64,
    pub focal_mm: f64,
    pub f_number: f64,
    pub focus_m: f64,
    /// Circle of confusion diameter, mm (full-frame ≈ 0.029).
    pub coc_mm: f64,
}

impl CameraModel {
    pub fn full_frame(focal_mm: f64, f_number: f64, focus_m: f64) -> Self {
        CameraModel {
            sensor_w_mm: 36.0,
            sensor_h_mm: 24.0,
            focal_mm,
            f_number,
            focus_m,
            coc_mm: 0.029,
        }
    }
    pub fn aps_c(focal_mm: f64, f_number: f64, focus_m: f64) -> Self {
        CameraModel {
            sensor_w_mm: 23.6,
            sensor_h_mm: 15.7,
            focal_mm,
            f_number,
            focus_m,
            coc_mm: 0.019,
        }
    }
    pub fn micro_four_thirds(focal_mm: f64, f_number: f64, focus_m: f64) -> Self {
        CameraModel {
            sensor_w_mm: 17.3,
            sensor_h_mm: 13.0,
            focal_mm,
            f_number,
            focus_m,
            coc_mm: 0.015,
        }
    }

    pub fn hfov_deg(&self) -> f64 {
        2.0 * (self.sensor_w_mm / (2.0 * self.focal_mm)).atan().to_degrees()
    }
    pub fn vfov_deg(&self) -> f64 {
        2.0 * (self.sensor_h_mm / (2.0 * self.focal_mm)).atan().to_degrees()
    }
    pub fn diag_fov_deg(&self) -> f64 {
        let d = (self.sensor_w_mm.powi(2) + self.sensor_h_mm.powi(2)).sqrt();
        2.0 * (d / (2.0 * self.focal_mm)).atan().to_degrees()
    }
    /// Focal length giving horizontal FOV `deg` on this sensor.
    pub fn focal_for_hfov(&self, deg: f64) -> f64 {
        self.sensor_w_mm / (2.0 * (deg.to_radians() / 2.0).tan())
    }

    /// Hyperfocal distance, metres: H = f²/(N·c) + f.
    pub fn hyperfocal_m(&self) -> f64 {
        let f = self.focal_mm;
        (f * f / (self.f_number * self.coc_mm) + f) / 1000.0
    }
    /// Near DOF limit, metres.
    pub fn dof_near_m(&self) -> f64 {
        let h = self.hyperfocal_m();
        let s = self.focus_m;
        let f = self.focal_mm / 1000.0;
        s * (h - f) / (h + s - 2.0 * f)
    }
    /// Far DOF limit, metres; `INFINITY` when focused at/after hyperfocal.
    pub fn dof_far_m(&self) -> f64 {
        let h = self.hyperfocal_m();
        let s = self.focus_m;
        let f = self.focal_mm / 1000.0;
        if s >= h {
            f64::INFINITY
        } else {
            s * (h - f) / (h - s)
        }
    }
    /// Blur-circle diameter (mm on sensor) for an object at `dist_m`.
    /// 0 at the focus plane; compare against `coc_mm` for "acceptably sharp".
    pub fn coc_at_m(&self, dist_m: f64) -> f64 {
        let f = self.focal_mm / 1000.0;
        let s = self.focus_m;
        let d = dist_m.max(1e-6);
        let aperture = f / self.f_number; // metres
        // Thin-lens: c = A·f·|d−s| / (d·(s−f))
        let c_m = aperture * f * (d - s).abs() / (d * (s - f).abs().max(1e-9));
        c_m * 1000.0
    }
}

/// Exposure value at ISO 100: EV = log2(N²/t).
pub fn ev100(f_number: f64, shutter_s: f64) -> f64 {
    (f_number * f_number / shutter_s.max(1e-9)).log2()
}

/// Shutter seconds for a target EV100 at `f_number` and `iso`.
pub fn shutter_for_ev(ev: f64, f_number: f64, iso: f64) -> f64 {
    let ev_at_iso = ev + (iso / 100.0).log2();
    f_number * f_number / 2.0f64.powf(ev_at_iso)
}

/// Kelvin → linear-ish RGB in [0,1], max channel normalised to 1.
/// Tanner Helland's approximation of black-body colour (valid ~1000–40000 K,
/// clamped). 6500 K ≈ neutral white, 2700 K warm, 10000 K blue.
pub fn kelvin_to_rgb(kelvin: f64) -> [f64; 3] {
    let t = kelvin.clamp(1000.0, 40000.0) / 100.0;
    let r = if t <= 66.0 {
        255.0
    } else {
        329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2)
    };
    let g = if t <= 66.0 {
        99.470_802_586_1 * t.ln() - 161.119_568_166_1
    } else {
        288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2)
    };
    let b = if t >= 66.0 {
        255.0
    } else if t <= 19.0 {
        0.0
    } else {
        138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7
    };
    let c = [
        r.clamp(0.0, 255.0) / 255.0,
        g.clamp(0.0, 255.0) / 255.0,
        b.clamp(0.0, 255.0) / 255.0,
    ];
    let m = c[0].max(c[1]).max(c[2]).max(1e-9);
    [c[0] / m, c[1] / m, c[2] / m]
}

/// Unit direction *toward* the sun from azimuth/elevation degrees
/// (azimuth 0 = +Y/north, clockwise toward +X/east; Z-up).
pub fn sun_direction(azimuth_deg: f64, elevation_deg: f64) -> Vec3 {
    let az = azimuth_deg.to_radians();
    let el = elevation_deg.to_radians();
    Vec3::new(el.cos() * az.sin(), el.cos() * az.cos(), el.sin()).normalized()
}

/// Inverse-square falloff: intensity at `dist` from a point light whose
/// intensity at 1 m is `intensity_at_1m`.
pub fn point_light_intensity(intensity_at_1m: f64, dist_m: f64) -> f64 {
    intensity_at_1m / dist_m.max(1e-6).powi(2)
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn sphere(x: f64, y: f64, z: f64, r: f64, mass: f64) -> Body {
        Body::new(Vec3::new(x, y, z), Shape::Sphere { radius: r }, mass)
    }

    #[test]
    fn free_fall_matches_half_g_t_squared() {
        let mut w = RigidWorld::default();
        let i = w.add(sphere(0.0, 0.0, 10.0, 0.5, 1.0));
        for _ in 0..60 {
            w.step(1.0 / 60.0);
        }
        let expected_z = 10.0 - 0.5 * 9.81;
        assert!((w.bodies[i].pos.z - expected_z).abs() < 0.05, "z={}", w.bodies[i].pos.z);
        assert!((w.bodies[i].vel.z + 9.81).abs() < 0.05);
    }

    #[test]
    fn bounce_apex_is_restitution_squared_of_drop() {
        let mut w = RigidWorld::default();
        let mut b = sphere(0.0, 0.0, 2.0, 0.5, 1.0); // 1.5 m gap above floor contact
        b.restitution = 0.8;
        b.friction = 0.0;
        let i = w.add(b);
        let mut apex = 0.0f64;
        let mut bounced = false;
        for _ in 0..240 {
            w.step(1.0 / 240.0);
            if w.bodies[i].vel.z > 0.0 {
                bounced = true;
                apex = apex.max(w.bodies[i].pos.z);
            } else if bounced {
                break;
            }
        }
        assert!(bounced);
        // Apex gap above contact (z=0.5) should be ~e²·1.5 = 0.96 m.
        let gap = apex - 0.5;
        assert!((gap - 0.96).abs() < 0.12, "apex gap {gap}");
    }

    #[test]
    fn dropped_sphere_settles_on_ground() {
        let mut w = RigidWorld::default();
        let i = w.add(sphere(0.0, 0.0, 1.0, 0.5, 1.0));
        for _ in 0..180 {
            w.step(1.0 / 60.0);
        }
        assert!((w.bodies[i].pos.z - 0.5).abs() < 0.01, "z={}", w.bodies[i].pos.z);
        assert!(w.bodies[i].vel.len() < 0.05, "vel={:?}", w.bodies[i].vel);
    }

    #[test]
    fn friction_stops_a_sliding_box() {
        let mut w = RigidWorld::default();
        let mut b = Body::new(
            Vec3::new(0.0, 0.0, 0.5),
            Shape::Box { half: Vec3::new(0.5, 0.5, 0.5) },
            2.0,
        );
        b.vel = Vec3::new(3.0, 0.0, 0.0);
        b.friction = 0.5;
        b.restitution = 0.0;
        let i = w.add(b);
        for _ in 0..180 {
            w.step(1.0 / 60.0);
        }
        // Coulomb: a = μg = 4.9 m/s², stopping distance v²/2a ≈ 0.92 m.
        assert!(w.bodies[i].vel.len() < 0.05, "vel={:?}", w.bodies[i].vel);
        assert!(w.bodies[i].pos.x > 0.5 && w.bodies[i].pos.x < 1.4, "x={}", w.bodies[i].pos.x);
        assert!((w.bodies[i].pos.z - 0.5).abs() < 0.01);
    }

    #[test]
    fn elastic_collision_swaps_velocities_and_conserves() {
        let mut w = RigidWorld { gravity: Vec3::ZERO, ground_z: -100.0, ..Default::default() };
        let mut a = sphere(-2.0, 0.0, 0.0, 0.5, 1.0);
        a.vel = Vec3::new(2.0, 0.0, 0.0);
        a.restitution = 1.0;
        a.friction = 0.0;
        let mut b = sphere(2.0, 0.0, 0.0, 0.5, 1.0);
        b.vel = Vec3::new(-2.0, 0.0, 0.0);
        b.restitution = 1.0;
        b.friction = 0.0;
        w.add(a);
        w.add(b);
        let (p0, e0) = (w.total_momentum(), w.total_kinetic_energy());
        for _ in 0..120 {
            w.step(1.0 / 60.0);
        }
        assert!((w.bodies[0].vel.x + 2.0).abs() < 0.05, "va={:?}", w.bodies[0].vel);
        assert!((w.bodies[1].vel.x - 2.0).abs() < 0.05, "vb={:?}", w.bodies[1].vel);
        assert!((w.total_momentum() - p0).len() < 1e-6);
        assert!((w.total_kinetic_energy() - e0).abs() < 0.05);
    }

    #[test]
    fn sphere_rests_on_static_box_and_box_on_box() {
        let mut w = RigidWorld::default();
        let base = Body::new(
            Vec3::new(0.0, 0.0, 0.5),
            Shape::Box { half: Vec3::new(1.0, 1.0, 0.5) },
            0.0, // static, top at z=1
        );
        w.add(base);
        let s = w.add(sphere(0.0, 0.0, 2.5, 0.5, 1.0));
        let top = w.add(Body::new(
            Vec3::new(3.0, 0.0, 0.5),
            Shape::Box { half: Vec3::new(0.5, 0.5, 0.5) },
            0.0,
        ));
        let upper = w.add(Body::new(
            Vec3::new(3.0, 0.0, 2.0),
            Shape::Box { half: Vec3::new(0.4, 0.4, 0.4) },
            1.0,
        ));
        for _ in 0..240 {
            w.step(1.0 / 60.0);
        }
        assert!((w.bodies[s].pos.z - 1.5).abs() < 0.02, "sphere z={}", w.bodies[s].pos.z);
        assert!((w.bodies[upper].pos.z - 1.4).abs() < 0.03, "box z={}", w.bodies[upper].pos.z);
        assert_eq!(w.bodies[top].pos, Vec3::new(3.0, 0.0, 0.5)); // static never moves
    }

    #[test]
    fn rod_constraint_holds_length_while_swinging() {
        let mut w = RigidWorld::default();
        let anchor = w.add(sphere(0.0, 0.0, 5.0, 0.1, 0.0));
        let bob = w.add(sphere(2.0, 0.0, 5.0, 0.2, 1.0));
        w.constraints.push(DistanceConstraint {
            a: anchor,
            b: bob,
            rest: 2.0,
            stiffness: 1.0,
            kind: ConstraintKind::Rod,
        });
        for _ in 0..180 {
            w.step(1.0 / 60.0);
            let d = (w.bodies[bob].pos - w.bodies[anchor].pos).len();
            assert!((d - 2.0).abs() < 0.05, "rod length {d}");
        }
        assert!(w.bodies[bob].pos.z < 4.9, "bob should have swung down");
    }

    #[test]
    fn slack_rope_exerts_no_force() {
        let mut w = RigidWorld { gravity: Vec3::ZERO, ground_z: -100.0, ..Default::default() };
        let a = w.add(sphere(0.0, 0.0, 0.0, 0.1, 0.0));
        let b = w.add(sphere(1.0, 0.0, 0.0, 0.1, 1.0));
        w.constraints.push(DistanceConstraint {
            a,
            b,
            rest: 3.0,
            stiffness: 1.0,
            kind: ConstraintKind::Rope,
        });
        for _ in 0..60 {
            w.step(1.0 / 60.0);
        }
        assert!(w.bodies[b].vel.len() < 1e-9);
        assert!((w.bodies[b].pos.x - 1.0).abs() < 1e-9);
    }

    #[test]
    fn cloth_hangs_settles_and_barely_stretches() {
        let mut c = Cloth::new(11, 11, 2.0, 2.0, Vec3::new(-1.0, 0.0, 3.0));
        c.pin_top_row();
        c.damping = 0.05;
        let top0 = c.at(5, 0);
        for _ in 0..30 {
            c.step(1.0 / 60.0);
        }
        let early = c.mean_step2();
        for _ in 0..270 {
            c.step(1.0 / 60.0);
        }
        assert_eq!(c.at(5, 0), top0, "pinned particle moved");
        assert!(c.max_strain() < 0.05, "strain {}", c.max_strain());
        // Bottom edge hangs ~2 m below the pinned row.
        assert!((c.at(5, 10).z - 1.0).abs() < 0.15, "bottom z={}", c.at(5, 10).z);
        assert!(c.mean_step2() < early, "not settling: {} vs {early}", c.mean_step2());
        assert!(c.mean_step2() < 1e-5, "still moving: {}", c.mean_step2());
    }

    #[test]
    fn cloth_wind_deflects_free_edge() {
        let mut c = Cloth::new(9, 9, 1.6, 1.6, Vec3::new(-0.8, 0.0, 3.0));
        c.pin_top_row();
        c.wind = Vec3::new(0.0, 6.0, 0.0);
        c.turbulence = 1.0;
        for _ in 0..120 {
            c.step(1.0 / 60.0);
        }
        assert!(c.at(4, 8).y > 0.25, "bottom y={}", c.at(4, 8).y);
    }

    #[test]
    fn cloth_never_sinks_below_ground_or_into_sphere() {
        let mut c = Cloth::new(9, 9, 1.6, 2.0, Vec3::new(-0.8, 0.0, 1.2));
        c.pin_top_row(); // cloth longer than its height: pools on the ground
        for _ in 0..180 {
            c.step(1.0 / 60.0);
        }
        assert!(c.pos.iter().all(|p| p.z >= -1e-9));

        let mut d = Cloth::new(9, 9, 1.6, 1.6, Vec3::new(-0.8, 0.0, 2.2));
        d.colliders.push((Vec3::new(0.0, 0.0, 0.8), 0.8));
        for _ in 0..180 {
            d.step(1.0 / 60.0);
        }
        let centre = Vec3::new(0.0, 0.0, 0.8);
        assert!(
            d.pos.iter().all(|p| (*p - centre).len() >= 0.78),
            "particle inside collider"
        );
    }

    #[test]
    fn emitter_rate_lifetime_cap_and_trails() {
        let mut e = Emitter::new(Vec3::ZERO, 42);
        e.rate = 100.0;
        e.life = (10.0, 10.0);
        for _ in 0..60 {
            e.step(1.0 / 60.0);
        }
        assert!((e.particles.len() as i64 - 100).abs() <= 2, "count {}", e.particles.len());

        let mut dying = Emitter::new(Vec3::ZERO, 7);
        dying.rate = 0.0;
        dying.life = (0.5, 0.5);
        dying.burst(50);
        assert_eq!(dying.particles.len(), 50);
        for _ in 0..40 {
            dying.step(1.0 / 60.0);
        }
        assert_eq!(dying.particles.len(), 0, "particles outlived their life");

        let mut capped = Emitter::new(Vec3::ZERO, 7);
        capped.max_particles = 10;
        capped.burst(100);
        assert_eq!(capped.particles.len(), 10);

        let mut trailed = Emitter::new(Vec3::ZERO, 7);
        trailed.rate = 0.0;
        trailed.life = (10.0, 10.0);
        trailed.trail_len = 5;
        trailed.burst(1);
        for _ in 0..60 {
            trailed.step(1.0 / 60.0);
        }
        assert_eq!(trailed.particles[0].trail.len(), 5);
    }

    #[test]
    fn particles_are_deterministic_and_rise_with_negative_gravity() {
        let make = || {
            let mut e = Emitter::new(Vec3::ZERO, 99);
            e.rate = 0.0;
            e.life = (5.0, 5.0);
            e.gravity_factor = -0.5; // buoyant smoke
            e.burst(20);
            for _ in 0..60 {
                e.step(1.0 / 60.0);
            }
            e
        };
        let (a, b) = (make(), make());
        for (pa, pb) in a.particles.iter().zip(&b.particles) {
            assert_eq!(pa.pos, pb.pos);
        }
        assert!(a.particles.iter().all(|p| p.vel.z > 0.0));
        assert!(a.particles.iter().all(|p| p.alpha() > 0.0 && p.alpha() < 1.0));
    }

    #[test]
    fn heightfield_is_deterministic_and_bilinear_at_nodes() {
        let a = Heightfield::generate(33, 33, 1.0, 1234, 5.0, 0.05, 4);
        let b = Heightfield::generate(33, 33, 1.0, 1234, 5.0, 0.05, 4);
        let c = Heightfield::generate(33, 33, 1.0, 999, 5.0, 0.05, 4);
        assert_eq!(a.heights, b.heights);
        assert_ne!(a.heights, c.heights);
        assert!((a.height_at(7.0, 9.0) - a.heights[9 * 33 + 7]).abs() < 1e-12);
        let flat = Heightfield::generate(9, 9, 1.0, 1, 0.0, 0.05, 4);
        assert!(flat.heights.iter().all(|h| *h == 0.0));
        assert!(flat.slope_deg_at(4.0, 4.0) < 1e-9);
        assert!((flat.normal_at(4.0, 4.0).z - 1.0).abs() < 1e-12);
    }

    #[test]
    fn scatter_respects_slope_spacing_and_ground() {
        let field = Heightfield::generate(65, 65, 1.0, 77, 4.0, 0.04, 4);
        let params = ScatterParams {
            count: 80,
            seed: 5,
            max_slope_deg: 25.0,
            min_spacing: 0.5,
            kind_weights: vec![3.0, 1.0],
            ..Default::default()
        };
        let inst = scatter(&field, &params);
        assert!(!inst.is_empty() && inst.len() <= 80);
        for o in &inst {
            assert!(field.slope_deg_at(o.pos.x, o.pos.y) <= 25.0 + 1e-9);
            assert!((o.pos.z - field.height_at(o.pos.x, o.pos.y)).abs() < 1e-9);
            assert!(o.kind < 2);
        }
        for i in 0..inst.len() {
            for j in (i + 1)..inst.len() {
                let dx = inst[i].pos.x - inst[j].pos.x;
                let dy = inst[i].pos.y - inst[j].pos.y;
                let need = inst[i].radius + inst[j].radius + 0.5;
                assert!(dx * dx + dy * dy >= need * need - 1e-9, "spacing violated");
            }
        }
        // Impossible spacing ⇒ honestly fewer, never a violation.
        let tight = ScatterParams { count: 500, min_spacing: 30.0, ..params.clone() };
        assert!(scatter(&field, &tight).len() < 500);
    }

    #[test]
    fn comp_exposure_contrast_saturation() {
        let mut img = Image::new(2, 1, [0.25, 0.5, 0.18, 1.0]);
        img.set(1, 0, [0.18, 0.18, 0.18, 1.0]);
        run_comp_pipe(
            &mut img,
            &[
                CompNode::Exposure { ev: 1.0 },
                CompNode::Contrast { amount: 2.0, pivot: 0.36 },
            ],
        );
        // 0.25→0.5→0.36+(0.5−0.36)·2=0.64 ; pivot value 0.18→0.36 stays 0.36.
        assert!((img.get(0, 0)[0] - 0.64).abs() < 1e-6);
        assert!((img.get(1, 0)[0] - 0.36).abs() < 1e-6);

        let mut grey = Image::new(1, 1, [0.8, 0.2, 0.1, 1.0]);
        CompNode::Saturation { amount: 0.0 }.apply(&mut grey);
        let p = grey.get(0, 0);
        assert!((p[0] - p[1]).abs() < 1e-6 && (p[1] - p[2]).abs() < 1e-6);
    }

    #[test]
    fn comp_blur_spreads_and_conserves_energy() {
        let mut img = Image::new(9, 9, [0.0, 0.0, 0.0, 1.0]);
        img.set(4, 4, [1.0, 1.0, 1.0, 1.0]);
        let blurred = box_blur(&img, 1);
        assert!(blurred.get(4, 4)[0] < 0.2 && blurred.get(4, 4)[0] > 0.0);
        assert!(blurred.get(5, 4)[0] > 0.0);
        let sum: f32 = blurred.px.iter().map(|p| p[0]).sum();
        assert!((sum - 1.0).abs() < 0.01, "sum {sum}");
        assert_eq!(box_blur(&img, 0), img);
    }

    #[test]
    fn comp_alpha_over_opaque_transparent_and_half() {
        let mut bg = Image::new(3, 1, [0.0, 0.0, 1.0, 1.0]);
        alpha_over(&mut bg, &Image::new(1, 1, [1.0, 0.0, 0.0, 1.0]), 0, 0, 1.0);
        alpha_over(&mut bg, &Image::new(1, 1, [1.0, 0.0, 0.0, 0.0]), 1, 0, 1.0);
        alpha_over(&mut bg, &Image::new(1, 1, [1.0, 0.0, 0.0, 0.5]), 2, 0, 1.0);
        assert_eq!(bg.get(0, 0), [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(bg.get(1, 0), [0.0, 0.0, 1.0, 1.0]);
        assert!((bg.get(2, 0)[0] - 0.5).abs() < 1e-6 && (bg.get(2, 0)[2] - 0.5).abs() < 1e-6);
        // Out-of-bounds offsets clip instead of panicking.
        alpha_over(&mut bg, &Image::new(4, 4, [1.0; 4]), -2, -2, 1.0);
    }

    #[test]
    fn comp_vignette_and_glare() {
        let mut img = Image::new(21, 21, [0.5, 0.5, 0.5, 1.0]);
        CompNode::Vignette { strength: 0.8, feather: 0.5 }.apply(&mut img);
        assert!((img.get(10, 10)[0] - 0.5).abs() < 1e-6, "centre changed");
        assert!(img.get(0, 0)[0] < 0.15, "corner {}", img.get(0, 0)[0]);

        let mut hot = Image::new(15, 15, [0.1, 0.1, 0.1, 1.0]);
        hot.set(7, 7, [4.0, 4.0, 4.0, 1.0]);
        CompNode::Glare { threshold: 1.0, strength: 1.0, radius: 2 }.apply(&mut hot);
        assert!(hot.get(9, 7)[0] > 0.1, "no glow beside bright pixel");
        assert!(hot.get(0, 0)[0] <= 0.1001, "glow leaked across the image");

        let mut dark = Image::new(5, 5, [0.2, 0.2, 0.2, 1.0]);
        CompNode::Glare { threshold: 1.0, strength: 2.0, radius: 2 }.apply(&mut dark);
        assert_eq!(dark.get(2, 2), [0.2, 0.2, 0.2, 1.0]);
    }

    #[test]
    fn queue_priority_fifo_progress_cancel_eta() {
        let mut q = RenderQueue::new();
        let low = q.submit("low", RenderTier::Preview, 0, 10);
        let high_a = q.submit("high-a", RenderTier::Final, 10, 100);
        let high_b = q.submit("high-b", RenderTier::Standard, 10, 50);
        assert_eq!(q.start_next(), Some(high_a)); // priority, then FIFO
        assert!(!q.report_frames(high_a, 40));
        assert!((q.job(high_a).unwrap().progress() - 0.4).abs() < 1e-12);
        assert!(!q.report_frames(high_a, 10)); // monotonic: ignored backwards
        assert_eq!(q.job(high_a).unwrap().frames_done, 40);
        assert_eq!(q.eta_seconds(high_a, 100.0), Some(6.0));
        assert!(q.report_frames(high_a, 100)); // reaches Done
        assert_eq!(q.job(high_a).unwrap().state, JobState::Done);
        assert!(!q.cancel(high_a), "done job must not cancel");
        assert!(q.cancel(low));
        assert_eq!(q.start_next(), Some(high_b)); // cancelled job skipped
        assert!(q.cancel(high_b)); // running job can cancel
        assert_eq!(q.start_next(), None);
        let counts = q.counts();
        assert_eq!(counts.iter().map(|c| c.1).sum::<usize>(), 3);
    }

    #[test]
    fn queue_failure_and_tier_costs() {
        let mut q = RenderQueue::new();
        let id = q.submit("boom", RenderTier::Standard, 0, 10);
        q.start_next();
        assert!(q.fail(id, "disk full"));
        assert_eq!(q.job(id).unwrap().error.as_deref(), Some("disk full"));
        assert_eq!(q.eta_seconds(id, 100.0), None);
        assert!(RenderTier::Preview.relative_cost() < RenderTier::Standard.relative_cost());
        assert!(RenderTier::Standard.relative_cost() < RenderTier::Final.relative_cost());
        assert!(RenderTier::Final.settings().motion_blur);
        assert!(!RenderTier::Preview.settings().antialias);
    }

    #[test]
    fn camera_fov_and_focal_roundtrip() {
        let cam = CameraModel::full_frame(50.0, 2.8, 3.0);
        assert!((cam.hfov_deg() - 39.6).abs() < 0.2, "hfov {}", cam.hfov_deg());
        assert!((cam.vfov_deg() - 27.0).abs() < 0.2, "vfov {}", cam.vfov_deg());
        assert!(cam.diag_fov_deg() > cam.hfov_deg());
        assert!((cam.focal_for_hfov(cam.hfov_deg()) - 50.0).abs() < 1e-9);
        // Same focal on a smaller sensor = narrower FOV.
        assert!(CameraModel::aps_c(50.0, 2.8, 3.0).hfov_deg() < cam.hfov_deg());
    }

    #[test]
    fn depth_of_field_physics() {
        let cam = CameraModel::full_frame(50.0, 8.0, 3.0);
        // Hyperfocal 50mm f/8 CoC 0.029 ≈ 10.8 m.
        assert!((cam.hyperfocal_m() - 10.8).abs() < 0.3, "H={}", cam.hyperfocal_m());
        assert!(cam.dof_near_m() < 3.0 && cam.dof_far_m() > 3.0);
        let at_h = CameraModel::full_frame(50.0, 8.0, cam.hyperfocal_m());
        assert_eq!(at_h.dof_far_m(), f64::INFINITY);
        assert!((at_h.dof_near_m() - cam.hyperfocal_m() / 2.0).abs() < 0.2);
        // Wider aperture ⇒ shallower DOF.
        let wide = CameraModel::full_frame(50.0, 1.4, 3.0);
        let depth = |c: &CameraModel| c.dof_far_m() - c.dof_near_m();
        assert!(depth(&wide) < depth(&cam));
        // Blur circle: zero at focus, grows away from it.
        assert!(cam.coc_at_m(3.0) < 1e-9);
        assert!(cam.coc_at_m(10.0) > cam.coc_at_m(4.0));
    }

    #[test]
    fn kelvin_sun_ev_and_falloff() {
        let neutral = kelvin_to_rgb(6500.0);
        assert!(neutral.iter().all(|c| *c > 0.9), "6500K {neutral:?}");
        let warm = kelvin_to_rgb(2700.0);
        assert!(warm[0] > 0.99 && warm[2] < 0.6, "2700K {warm:?}");
        let cool = kelvin_to_rgb(10000.0);
        assert!(cool[2] > 0.99 && cool[2] > cool[0], "10000K {cool:?}");

        assert!((ev100(8.0, 1.0 / 125.0) - 12.97).abs() < 0.02);
        let t = shutter_for_ev(ev100(8.0, 1.0 / 125.0), 8.0, 100.0);
        assert!((t - 1.0 / 125.0).abs() < 1e-9);
        // ISO 400 needs a 4× faster shutter for the same EV.
        assert!((shutter_for_ev(13.0, 8.0, 400.0) * 4.0
            - shutter_for_ev(13.0, 8.0, 100.0))
        .abs()
            < 1e-12);

        assert!((sun_direction(0.0, 90.0).z - 1.0).abs() < 1e-9);
        let north = sun_direction(0.0, 0.0);
        assert!((north.y - 1.0).abs() < 1e-9 && north.x.abs() < 1e-9);
        assert!((point_light_intensity(100.0, 2.0) - 25.0).abs() < 1e-12);
        assert!((point_light_intensity(100.0, 4.0) - 6.25).abs() < 1e-12);
    }
}
