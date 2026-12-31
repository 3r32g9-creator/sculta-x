//! SCULTA X — Phase 3 modeling foundation (`model_x`).
//!
//! Self-contained, std-only triangle-mesh modeling module. It does NOT depend
//! on the rest of `sculta-core`; the coordinator wires it into `lib.rs`.
//! All geometry is `f64`, CPU-only, deterministic.
//!
//! # Honest limits (read before trusting any operation)
//! - Mesh is an indexed triangle soup: no half-edge structure, no n-gons
//!   internally (OBJ polygons are fan-triangulated on import), no creases,
//!   no per-face material groups (one descriptive [`Material`] per mesh),
//!   UVs are per-vertex (so UV seams require duplicated vertices).
//! - `extrude_face` / `inset_face` / `bevel_face` act on ONE triangle.
//!   Extruding one triangle of a quad top therefore makes a triangular
//!   prism, not a quad prism. No region/loop selection exists yet.
//! - `bevel_face` is a simplified inset+raise chamfer on one triangle,
//!   NOT a true edge bevel with arc segments / miter joins.
//! - `subdivide` is midpoint (1-to-4) subdivision: it adds vertices on the
//!   existing surface, it does not smooth/project (not Loop/Catmull-Clark),
//!   so volume is unchanged.
//! - `mirror` duplicates and flips winding; it does not weld the seam
//!   (call `merge_vertices` afterwards if the mirror plane cuts the mesh).
//! - `solidify` offsets along averaged vertex normals and stitches boundary
//!   edges. On a closed mesh it creates an inner shell (hollow solid);
//!   sharp corners can self-intersect for large thickness. No rim/crease
//!   control, no even-thickness guarantee.
//! - `decimate` is naive shortest-edge collapse to a target face count:
//!   no quadric-error metric, no boundary/feature preservation, can create
//!   non-manifold edges on complex meshes. It stops early rather than
//!   collapsing below 4 faces or when no collapsible edge remains; the
//!   achieved count is whatever `faces.len()` says afterwards.
//! - Boolean union (graph node) is APPROXIMATE: it concatenates both shells
//!   WITHOUT computing intersections or removing interior faces. Signed
//!   volume is only the true union volume for disjoint inputs. It is a
//!   placeholder for a real CSG kernel, not one.
//! - Sculpt brushes move existing vertices only (no dynamic topology /
//!   remeshing), falloff is a fixed smoothstep, symmetry mirrors the brush
//!   centre across a coordinate plane through the origin only.
//! - UVs: planar and per-vertex box projection only. Box projection picks a
//!   plane per vertex from its averaged normal, so triangles spanning two
//!   planes get stretched UVs (no per-face seams). No unwrapping/packing.
//! - Materials/textures are descriptive metadata only; nothing is sampled
//!   or rendered here, texture paths are not validated to exist.
//! - OBJ: `v`/`vt`/`f` (incl. negative indices, `v/vt/vn` forms); normals,
//!   groups and `.mtl` files are ignored on import. STL: ASCII + binary
//!   read/write; STL has no UVs/materials, so they are lost there.
//! - Validation is approximate: watertight = every undirected edge used
//!   exactly twice; manifold check additionally flags edges used >2 times
//!   and degenerate faces. It does NOT detect self-intersection, flipped
//!   patches, or non-manifold vertices (bow-tie fans).

#![allow(dead_code)]

use std::collections::HashMap;

// ------------------------------------------------------------------ vec math
pub type V3 = [f64; 3];
pub type V2 = [f64; 2];

fn add(a: V3, b: V3) -> V3 { [a[0] + b[0], a[1] + b[1], a[2] + b[2]] }
fn sub(a: V3, b: V3) -> V3 { [a[0] - b[0], a[1] - b[1], a[2] - b[2]] }
fn scale(a: V3, s: f64) -> V3 { [a[0] * s, a[1] * s, a[2] * s] }
fn dot(a: V3, b: V3) -> f64 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn len(a: V3) -> f64 { dot(a, a).sqrt() }
fn norm(a: V3) -> V3 { let l = len(a); if l < 1e-15 { [0.0; 3] } else { scale(a, 1.0 / l) } }
fn dist(a: V3, b: V3) -> f64 { len(sub(a, b)) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis { X, Y, Z }
impl Axis {
    pub fn idx(self) -> usize { match self { Axis::X => 0, Axis::Y => 1, Axis::Z => 2 } }
    pub fn unit(self) -> V3 { let mut v = [0.0; 3]; v[self.idx()] = 1.0; v }
}

// ------------------------------------------------------------------ material
/// Descriptive PBR-ish material. Metadata only — see module limits.
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    pub name: String,
    pub base_color: [f64; 4], // linear-ish RGBA, 0..1 by convention (not clamped)
    pub metallic: f64,
    pub roughness: f64,
    pub emissive: [f64; 3],
    pub texture: Option<String>,       // base-color texture path (not validated)
    pub normal_map: Option<String>,
    pub double_sided: bool,
}
impl Default for Material {
    fn default() -> Self {
        Material { name: "default".into(), base_color: [0.8, 0.8, 0.8, 1.0],
            metallic: 0.0, roughness: 0.6, emissive: [0.0; 3],
            texture: None, normal_map: None, double_sided: false }
    }
}

// ------------------------------------------------------------------ mesh
#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub vertices: Vec<V3>,
    pub faces: Vec<[usize; 3]>,
    /// Per-vertex UVs; empty = none. If non-empty, len == vertices.len().
    pub uvs: Vec<V2>,
    pub material: Material,
    pub name: String,
}

impl Mesh {
    pub fn new(name: &str) -> Self { Mesh { name: name.into(), ..Default::default() } }

    // ------------------------------------------------------------ primitives
    /// Axis-aligned box centred at origin, outward winding, 8 v / 12 f.
    pub fn box_mesh(sx: f64, sy: f64, sz: f64) -> Mesh {
        let (x, y, z) = (sx / 2.0, sy / 2.0, sz / 2.0);
        let v = vec![
            [-x,-y,-z],[x,-y,-z],[x,y,-z],[-x,y,-z],
            [-x,-y, z],[x,-y, z],[x,y, z],[-x,y, z],
        ];
        let f = vec![
            [0,2,1],[0,3,2], // bottom (-z)
            [4,5,6],[4,6,7], // top (+z)
            [0,1,5],[0,5,4], // front (-y)
            [2,3,7],[2,7,6], // back (+y)
            [0,4,7],[0,7,3], // left (-x)
            [1,2,6],[1,6,5], // right (+x)
        ];
        Mesh { vertices: v, faces: f, name: "box".into(), ..Default::default() }
    }

    /// Flat grid in XY facing +Z, centred at origin. `seg` quads per side.
    pub fn plane(sx: f64, sy: f64, seg: usize) -> Mesh {
        let seg = seg.max(1);
        let mut vertices = Vec::new();
        for j in 0..=seg { for i in 0..=seg {
            vertices.push([-sx/2.0 + sx * i as f64 / seg as f64,
                           -sy/2.0 + sy * j as f64 / seg as f64, 0.0]);
        }}
        let mut faces = Vec::new();
        let w = seg + 1;
        for j in 0..seg { for i in 0..seg {
            let a = j * w + i;
            faces.push([a, a + 1, a + 1 + w]);
            faces.push([a, a + 1 + w, a + w]);
        }}
        Mesh { vertices, faces, name: "plane".into(), ..Default::default() }
    }

    /// UV sphere. Poles are duplicated per segment (degenerate-free tris).
    pub fn sphere(radius: f64, width_seg: usize, height_seg: usize) -> Mesh {
        let (w, h) = (width_seg.max(3), height_seg.max(2));
        let mut vertices = Vec::new();
        for j in 0..=h {
            let phi = std::f64::consts::PI * j as f64 / h as f64; // 0=top
            for i in 0..=w {
                let th = std::f64::consts::TAU * i as f64 / w as f64;
                vertices.push([radius * phi.sin() * th.cos(),
                               radius * phi.sin() * th.sin(),
                               radius * phi.cos()]);
            }
        }
        let mut faces = Vec::new();
        let stride = w + 1;
        for j in 0..h { for i in 0..w {
            let a = j * stride + i;
            if j > 0 { faces.push([a, a + stride, a + 1]); }
            if j < h - 1 { faces.push([a + 1, a + stride, a + stride + 1]); }
        }}
        Mesh { vertices, faces, name: "sphere".into(), ..Default::default() }
    }

    /// Capped cylinder along Z, centred at origin.
    pub fn cylinder(radius: f64, height: f64, seg: usize) -> Mesh {
        let seg = seg.max(3);
        let mut vertices = Vec::new();
        for &z in &[-height / 2.0, height / 2.0] {
            for i in 0..seg {
                let th = std::f64::consts::TAU * i as f64 / seg as f64;
                vertices.push([radius * th.cos(), radius * th.sin(), z]);
            }
        }
        let cb = vertices.len(); vertices.push([0.0, 0.0, -height / 2.0]);
        let ct = vertices.len(); vertices.push([0.0, 0.0, height / 2.0]);
        let mut faces = Vec::new();
        for i in 0..seg {
            let n = (i + 1) % seg;
            faces.push([i, n, seg + n]);
            faces.push([i, seg + n, seg + i]);
            faces.push([cb, n, i]);              // bottom cap (-z)
            faces.push([ct, seg + i, seg + n]);  // top cap (+z)
        }
        Mesh { vertices, faces, name: "cylinder".into(), ..Default::default() }
    }

    // ------------------------------------------------------------ queries
    pub fn face_normal(&self, f: [usize; 3]) -> V3 {
        norm(cross(sub(self.vertices[f[1]], self.vertices[f[0]]),
                   sub(self.vertices[f[2]], self.vertices[f[0]])))
    }
    pub fn face_centroid(&self, f: [usize; 3]) -> V3 {
        scale(add(add(self.vertices[f[0]], self.vertices[f[1]]), self.vertices[f[2]]), 1.0 / 3.0)
    }
    /// Area-weighted averaged vertex normals.
    pub fn vertex_normals(&self) -> Vec<V3> {
        let mut n = vec![[0.0; 3]; self.vertices.len()];
        for f in &self.faces {
            let c = cross(sub(self.vertices[f[1]], self.vertices[f[0]]),
                          sub(self.vertices[f[2]], self.vertices[f[0]]));
            for &i in f { n[i] = add(n[i], c); }
        }
        n.iter().map(|&v| norm(v)).collect()
    }
    /// Signed volume (positive for outward winding on a closed mesh).
    pub fn volume(&self) -> f64 {
        self.faces.iter().map(|f| {
            dot(self.vertices[f[0]], cross(self.vertices[f[1]], self.vertices[f[2]])) / 6.0
        }).sum()
    }
    pub fn surface_area(&self) -> f64 {
        self.faces.iter().map(|f| {
            0.5 * len(cross(sub(self.vertices[f[1]], self.vertices[f[0]]),
                            sub(self.vertices[f[2]], self.vertices[f[0]])))
        }).sum()
    }
    pub fn bbox(&self) -> Option<(V3, V3)> {
        if self.vertices.is_empty() { return None; }
        let (mut lo, mut hi) = (self.vertices[0], self.vertices[0]);
        for v in &self.vertices { for k in 0..3 {
            lo[k] = lo[k].min(v[k]); hi[k] = hi[k].max(v[k]);
        }}
        Some((lo, hi))
    }
    pub fn centroid(&self) -> V3 {
        if self.vertices.is_empty() { return [0.0; 3]; }
        scale(self.vertices.iter().fold([0.0; 3], |a, &v| add(a, v)),
              1.0 / self.vertices.len() as f64)
    }
    fn adjacency(&self) -> Vec<Vec<usize>> {
        let mut adj = vec![Vec::new(); self.vertices.len()];
        for f in &self.faces { for i in 0..3 {
            let (a, b) = (f[i], f[(i + 1) % 3]);
            if !adj[a].contains(&b) { adj[a].push(b); }
            if !adj[b].contains(&a) { adj[b].push(a); }
        }}
        adj
    }

    // ------------------------------------------------------------ transforms
    pub fn translate(&mut self, d: V3) { for v in &mut self.vertices { *v = add(*v, d); } }
    pub fn scale_about(&mut self, s: V3, pivot: V3) {
        for v in &mut self.vertices {
            for k in 0..3 { v[k] = pivot[k] + (v[k] - pivot[k]) * s[k]; }
        }
        // Negative determinant mirrors space: flip winding to keep outward.
        if s[0] * s[1] * s[2] < 0.0 { self.flip_normals(); }
    }
    pub fn rotate(&mut self, axis: V3, degrees: f64, pivot: V3) {
        let a = norm(axis);
        if len(a) == 0.0 { return; }
        let (s, c) = degrees.to_radians().sin_cos();
        for v in &mut self.vertices {
            let p = sub(*v, pivot);
            // Rodrigues' formula.
            let r = add(add(scale(p, c), scale(cross(a, p), s)),
                        scale(a, dot(a, p) * (1.0 - c)));
            *v = add(pivot, r);
        }
    }
    pub fn flip_normals(&mut self) {
        for f in &mut self.faces { f.swap(1, 2); }
    }

    // ------------------------------------------------------------ edit ops
    /// Extrude one triangle along its normal by `dist` (may be negative).
    /// Original face is replaced by the raised face + 3 side quads (6 tris).
    pub fn extrude_face(&mut self, face_idx: usize, dist: f64) -> Result<(), String> {
        let f = *self.faces.get(face_idx).ok_or("face index out of range")?;
        let n = self.face_normal(f);
        if len(n) == 0.0 { return Err("degenerate face".into()); }
        let base = self.vertices.len();
        for &i in &f { self.vertices.push(add(self.vertices[i], scale(n, dist))); }
        if !self.uvs.is_empty() { for &i in &f { let uv = self.uvs[i]; self.uvs.push(uv); } }
        self.faces.remove(face_idx);
        self.faces.push([base, base + 1, base + 2]);
        for i in 0..3 {
            let (a, b) = (f[i], f[(i + 1) % 3]);
            let (a2, b2) = (base + i, base + (i + 1) % 3);
            self.faces.push([a, b, b2]);
            self.faces.push([a, b2, a2]);
        }
        Ok(())
    }

    /// Inset one triangle toward its centroid by `amount` (0..1 fraction of
    /// the way to the centroid), leaving a flat ring. 1 face -> 7 faces.
    pub fn inset_face(&mut self, face_idx: usize, amount: f64) -> Result<(), String> {
        let f = *self.faces.get(face_idx).ok_or("face index out of range")?;
        let t = amount.clamp(0.0, 0.95);
        let c = self.face_centroid(f);
        let base = self.vertices.len();
        for &i in &f {
            self.vertices.push(add(self.vertices[i], scale(sub(c, self.vertices[i]), t)));
        }
        if !self.uvs.is_empty() { for &i in &f { let uv = self.uvs[i]; self.uvs.push(uv); } }
        self.faces.remove(face_idx);
        self.faces.push([base, base + 1, base + 2]);
        for i in 0..3 {
            let (a, b) = (f[i], f[(i + 1) % 3]);
            let (a2, b2) = (base + i, base + (i + 1) % 3);
            self.faces.push([a, b, b2]);
            self.faces.push([a, b2, a2]);
        }
        Ok(())
    }

    /// Simplified bevel of one triangle: inset by `amount` then raise the
    /// inner face by `height` along the normal, ring becomes the chamfer.
    /// Not a true edge bevel — see module limits.
    pub fn bevel_face(&mut self, face_idx: usize, amount: f64, height: f64) -> Result<(), String> {
        let f = *self.faces.get(face_idx).ok_or("face index out of range")?;
        let n = self.face_normal(f);
        self.inset_face(face_idx, amount)?;
        // Inner face is the first face pushed by inset (now at the end-7..end-6
        // region); find it as the face using only the newest 3 vertices.
        let base = self.vertices.len() - 3;
        let inner = self.faces.iter().position(|x| *x == [base, base + 1, base + 2])
            .ok_or("inner face not found")?;
        for i in base..base + 3 {
            self.vertices[i] = add(self.vertices[i], scale(n, height));
        }
        let _ = inner;
        Ok(())
    }

    /// Midpoint subdivision, `levels` times. Each tri -> 4, shared edge
    /// midpoints are welded. Surface (and volume) unchanged.
    pub fn subdivide(&mut self, levels: usize) {
        for _ in 0..levels {
            let mut cache: HashMap<(usize, usize), usize> = HashMap::new();
            let mut verts = self.vertices.clone();
            let mut uvs = self.uvs.clone();
            let has_uv = !self.uvs.is_empty();
            let mut mid = |a: usize, b: usize, verts: &mut Vec<V3>, uvs: &mut Vec<V2>,
                           src_v: &[V3], src_uv: &[V2]| -> usize {
                let key = if a < b { (a, b) } else { (b, a) };
                if let Some(&i) = cache.get(&key) { return i; }
                verts.push(scale(add(src_v[a], src_v[b]), 0.5));
                if has_uv { uvs.push([(src_uv[a][0] + src_uv[b][0]) / 2.0,
                                       (src_uv[a][1] + src_uv[b][1]) / 2.0]); }
                let i = verts.len() - 1;
                cache.insert(key, i);
                i
            };
            let (src_v, src_uv) = (self.vertices.clone(), self.uvs.clone());
            let mut faces = Vec::with_capacity(self.faces.len() * 4);
            for f in &self.faces {
                let ab = mid(f[0], f[1], &mut verts, &mut uvs, &src_v, &src_uv);
                let bc = mid(f[1], f[2], &mut verts, &mut uvs, &src_v, &src_uv);
                let ca = mid(f[2], f[0], &mut verts, &mut uvs, &src_v, &src_uv);
                faces.push([f[0], ab, ca]);
                faces.push([ab, f[1], bc]);
                faces.push([ca, bc, f[2]]);
                faces.push([ab, bc, ca]);
            }
            self.vertices = verts;
            self.uvs = uvs;
            self.faces = faces;
        }
    }

    /// Duplicate mirrored across the plane `axis = plane_at`, winding flipped.
    /// With `keep_original=false` only the mirrored copy remains.
    pub fn mirror(&mut self, axis: Axis, plane_at: f64, keep_original: bool) {
        let k = axis.idx();
        let mut copy = self.clone();
        for v in &mut copy.vertices { v[k] = 2.0 * plane_at - v[k]; }
        copy.flip_normals();
        if keep_original { self.merge(&copy); } else { *self = copy; }
    }

    /// `count` copies total (including original), each offset by `step`.
    pub fn array(&mut self, count: usize, step: V3) {
        if count <= 1 { return; }
        let orig = self.clone();
        for i in 1..count {
            let mut c = orig.clone();
            c.translate(scale(step, i as f64));
            self.merge(&c);
        }
    }

    /// Append another mesh's geometry (no welding, no boolean).
    pub fn merge(&mut self, other: &Mesh) {
        let base = self.vertices.len();
        self.vertices.extend_from_slice(&other.vertices);
        for f in &other.faces {
            self.faces.push([f[0] + base, f[1] + base, f[2] + base]);
        }
        if !self.uvs.is_empty() || !other.uvs.is_empty() {
            if self.uvs.is_empty() { self.uvs = vec![[0.0; 2]; base]; }
            if other.uvs.is_empty() {
                self.uvs.extend(vec![[0.0; 2]; other.vertices.len()]);
            } else {
                self.uvs.extend_from_slice(&other.uvs);
            }
        }
    }

    /// Give the surface thickness: duplicate offset by `-thickness` along
    /// vertex normals (flipped), stitch boundary edges. See module limits.
    pub fn solidify(&mut self, thickness: f64) {
        let normals = self.vertex_normals();
        let base = self.vertices.len();
        for (i, v) in self.vertices.clone().iter().enumerate() {
            self.vertices.push(sub(*v, scale(normals[i], thickness)));
        }
        if !self.uvs.is_empty() {
            let u = self.uvs.clone();
            self.uvs.extend_from_slice(&u);
        }
        // Boundary edges: undirected edges used exactly once (directed form kept).
        let mut count: HashMap<(usize, usize), usize> = HashMap::new();
        for f in &self.faces { for i in 0..3 {
            let (a, b) = (f[i], f[(i + 1) % 3]);
            *count.entry(if a < b { (a, b) } else { (b, a) }).or_insert(0) += 1;
        }}
        let mut boundary = Vec::new();
        for f in &self.faces { for i in 0..3 {
            let (a, b) = (f[i], f[(i + 1) % 3]);
            if count[&if a < b { (a, b) } else { (b, a) }] == 1 { boundary.push((a, b)); }
        }}
        let orig_faces = self.faces.clone();
        for f in &orig_faces {
            self.faces.push([f[0] + base, f[2] + base, f[1] + base]);
        }
        for (a, b) in boundary {
            self.faces.push([a, b + base, b]);
            self.faces.push([a, a + base, b + base]);
        }
    }

    /// Weld vertices closer than `eps` (grid hash). Returns # removed.
    /// Faces that become degenerate are dropped.
    pub fn merge_vertices(&mut self, eps: f64) -> usize {
        let eps = eps.max(1e-12);
        let mut map: HashMap<(i64, i64, i64), usize> = HashMap::new();
        let mut remap = vec![0usize; self.vertices.len()];
        let mut verts: Vec<V3> = Vec::new();
        let mut uvs: Vec<V2> = Vec::new();
        for (i, v) in self.vertices.iter().enumerate() {
            let key = ((v[0] / eps).round() as i64,
                       (v[1] / eps).round() as i64,
                       (v[2] / eps).round() as i64);
            // Check the 27 neighbouring cells for an existing vertex in range.
            let mut found = None;
            'outer: for dx in -1..=1 { for dy in -1..=1 { for dz in -1..=1 {
                if let Some(&j) = map.get(&(key.0 + dx, key.1 + dy, key.2 + dz)) {
                    if dist(verts[j], *v) <= eps { found = Some(j); break 'outer; }
                }
            }}}
            match found {
                Some(j) => remap[i] = j,
                None => {
                    remap[i] = verts.len();
                    map.insert(key, verts.len());
                    verts.push(*v);
                    if !self.uvs.is_empty() { uvs.push(self.uvs[i]); }
                }
            }
        }
        let removed = self.vertices.len() - verts.len();
        self.vertices = verts;
        if !self.uvs.is_empty() { self.uvs = uvs; }
        self.faces = self.faces.iter()
            .map(|f| [remap[f[0]], remap[f[1]], remap[f[2]]])
            .filter(|f| f[0] != f[1] && f[1] != f[2] && f[2] != f[0])
            .collect();
        removed
    }

    /// Laplacian smoothing: move each vertex toward its neighbour average.
    pub fn smooth_laplacian(&mut self, iterations: usize, lambda: f64) {
        let adj = self.adjacency();
        for _ in 0..iterations {
            let old = self.vertices.clone();
            for i in 0..old.len() {
                if adj[i].is_empty() { continue; }
                let avg = scale(adj[i].iter().fold([0.0; 3], |a, &j| add(a, old[j])),
                                1.0 / adj[i].len() as f64);
                self.vertices[i] = add(old[i], scale(sub(avg, old[i]), lambda.clamp(0.0, 1.0)));
            }
        }
    }

    /// Naive shortest-edge-collapse decimation toward `target_faces`.
    /// See module limits. Returns the achieved face count.
    pub fn decimate(&mut self, target_faces: usize) -> usize {
        let target = target_faces.max(4);
        let mut guard = 0usize;
        while self.faces.len() > target {
            guard += 1;
            if guard > 100_000 { break; }
            // Find shortest edge.
            let mut best: Option<(f64, usize, usize)> = None;
            for f in &self.faces { for i in 0..3 {
                let (a, b) = (f[i], f[(i + 1) % 3]);
                let d = dist(self.vertices[a], self.vertices[b]);
                if best.map_or(true, |(bd, _, _)| d < bd) { best = Some((d, a, b)); }
            }}
            let Some((_, a, b)) = best else { break };
            if a == b { break; }
            // Collapse b into a at the midpoint.
            self.vertices[a] = scale(add(self.vertices[a], self.vertices[b]), 0.5);
            for f in &mut self.faces { for i in 0..3 { if f[i] == b { f[i] = a; } } }
            self.faces.retain(|f| f[0] != f[1] && f[1] != f[2] && f[2] != f[0]);
            // Drop exact duplicate faces (same vertex set).
            let mut seen = std::collections::HashSet::new();
            self.faces.retain(|f| {
                let mut s = *f; s.sort_unstable();
                seen.insert(s)
            });
        }
        // Compact unused vertices.
        self.merge_vertices(0.0);
        self.faces.len()
    }

    // ------------------------------------------------------------ UV
    /// Planar projection along `axis`, normalised to the bbox (0..1).
    pub fn uv_planar(&mut self, axis: Axis) {
        let Some((lo, hi)) = self.bbox() else { return };
        let (u, v) = match axis { Axis::X => (1, 2), Axis::Y => (0, 2), Axis::Z => (0, 1) };
        let du = (hi[u] - lo[u]).max(1e-12);
        let dv = (hi[v] - lo[v]).max(1e-12);
        self.uvs = self.vertices.iter()
            .map(|p| [(p[u] - lo[u]) / du, (p[v] - lo[v]) / dv]).collect();
    }
    /// Per-vertex box projection (dominant normal axis). See module limits.
    pub fn uv_box(&mut self, scale_uv: f64) {
        let normals = self.vertex_normals();
        self.uvs = self.vertices.iter().zip(&normals).map(|(p, n)| {
            let a = [n[0].abs(), n[1].abs(), n[2].abs()];
            let (u, v) = if a[0] >= a[1] && a[0] >= a[2] { (1, 2) }
                         else if a[1] >= a[2] { (0, 2) } else { (0, 1) };
            [p[u] * scale_uv, p[v] * scale_uv]
        }).collect();
    }

    // ------------------------------------------------------------ validation
    pub fn validate(&self) -> ValidationReport {
        let mut edge_count: HashMap<(usize, usize), usize> = HashMap::new();
        let mut degenerate = 0usize;
        for f in &self.faces {
            let area2 = len(cross(sub(self.vertices[f[1]], self.vertices[f[0]]),
                                  sub(self.vertices[f[2]], self.vertices[f[0]])));
            if area2 < 1e-14 || f[0] == f[1] || f[1] == f[2] || f[2] == f[0] {
                degenerate += 1;
            }
            for i in 0..3 {
                let (a, b) = (f[i], f[(i + 1) % 3]);
                *edge_count.entry(if a < b { (a, b) } else { (b, a) }).or_insert(0) += 1;
            }
        }
        let boundary = edge_count.values().filter(|&&c| c == 1).count();
        let non_manifold = edge_count.values().filter(|&&c| c > 2).count();
        let used: std::collections::HashSet<usize> =
            self.faces.iter().flat_map(|f| f.iter().copied()).collect();
        ValidationReport {
            vertices: self.vertices.len(),
            faces: self.faces.len(),
            edges: edge_count.len(),
            boundary_edges: boundary,
            non_manifold_edges: non_manifold,
            degenerate_faces: degenerate,
            unused_vertices: self.vertices.len() - used.len(),
            euler: self.vertices.len() as i64 - edge_count.len() as i64
                 + self.faces.len() as i64,
            watertight: boundary == 0 && non_manifold == 0 && !self.faces.is_empty(),
            volume: self.volume(),
            area: self.surface_area(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ValidationReport {
    pub vertices: usize,
    pub faces: usize,
    pub edges: usize,
    pub boundary_edges: usize,
    pub non_manifold_edges: usize,
    pub degenerate_faces: usize,
    pub unused_vertices: usize,
    pub euler: i64,
    pub watertight: bool,
    pub volume: f64,
    pub area: f64,
}
impl ValidationReport {
    pub fn summary(&self) -> String {
        format!("V={} F={} E={} boundary={} nonmanifold={} degenerate={} unused={} \
                 euler={} watertight={} vol={:.4} area={:.4}",
            self.vertices, self.faces, self.edges, self.boundary_edges,
            self.non_manifold_edges, self.degenerate_faces, self.unused_vertices,
            self.euler, self.watertight, self.volume, self.area)
    }
}

// ------------------------------------------------------------------ modifiers
#[derive(Clone, Debug)]
pub enum Modifier {
    Mirror { axis: Axis, plane_at: f64 },
    Array { count: usize, step: V3 },
    Solidify { thickness: f64 },
    Subdivide { levels: usize },
    Smooth { iterations: usize, lambda: f64 },
    Decimate { target_faces: usize },
    FlipNormals,
    Translate { delta: V3 },
    Scale { factor: V3 },
    Rotate { axis: V3, degrees: f64 },
    InsetTopFace { amount: f64 }, // demo of a face op as a modifier (face 0)
}
impl Modifier {
    pub fn apply_to(&self, m: &mut Mesh) {
        match self {
            Modifier::Mirror { axis, plane_at } => m.mirror(*axis, *plane_at, true),
            Modifier::Array { count, step } => m.array(*count, *step),
            Modifier::Solidify { thickness } => m.solidify(*thickness),
            Modifier::Subdivide { levels } => m.subdivide(*levels),
            Modifier::Smooth { iterations, lambda } => m.smooth_laplacian(*iterations, *lambda),
            Modifier::Decimate { target_faces } => { m.decimate(*target_faces); }
            Modifier::FlipNormals => m.flip_normals(),
            Modifier::Translate { delta } => m.translate(*delta),
            Modifier::Scale { factor } => m.scale_about(*factor, [0.0; 3]),
            Modifier::Rotate { axis, degrees } => m.rotate(*axis, *degrees, [0.0; 3]),
            Modifier::InsetTopFace { amount } => { let _ = m.inset_face(0, *amount); }
        }
    }
}

#[derive(Clone, Debug)]
pub struct ModifierEntry {
    pub name: String,
    pub enabled: bool,
    pub modifier: Modifier,
}

/// Non-destructive modifier stack: `base` is never mutated by `evaluate`.
#[derive(Clone, Debug)]
pub struct ModifierStack {
    pub base: Mesh,
    pub entries: Vec<ModifierEntry>,
}
impl ModifierStack {
    pub fn new(base: Mesh) -> Self { ModifierStack { base, entries: Vec::new() } }
    pub fn push(&mut self, name: &str, modifier: Modifier) {
        self.entries.push(ModifierEntry { name: name.into(), enabled: true, modifier });
    }
    pub fn set_enabled(&mut self, idx: usize, on: bool) -> bool {
        match self.entries.get_mut(idx) { Some(e) => { e.enabled = on; true } None => false }
    }
    pub fn remove(&mut self, idx: usize) -> bool {
        if idx < self.entries.len() { self.entries.remove(idx); true } else { false }
    }
    /// Move entry `from` to position `to` (reorder changes evaluation order).
    pub fn move_entry(&mut self, from: usize, to: usize) -> bool {
        if from >= self.entries.len() || to >= self.entries.len() { return false; }
        let e = self.entries.remove(from);
        self.entries.insert(to, e);
        true
    }
    pub fn evaluate(&self) -> Mesh {
        let mut m = self.base.clone();
        for e in &self.entries {
            if e.enabled { e.modifier.apply_to(&mut m); }
        }
        m
    }
    /// Bake: evaluated result becomes the new base, stack cleared.
    pub fn apply_all(&mut self) {
        self.base = self.evaluate();
        self.entries.clear();
    }
    /// Bake only up to and including entry `idx`; later entries stay live.
    pub fn apply_up_to(&mut self, idx: usize) {
        let mut m = self.base.clone();
        for (i, e) in self.entries.iter().enumerate() {
            if i > idx { break; }
            if e.enabled { e.modifier.apply_to(&mut m); }
        }
        self.base = m;
        self.entries.drain(..=idx.min(self.entries.len().saturating_sub(1)));
    }
}

// ------------------------------------------------------------------ graph
#[derive(Clone, Debug)]
pub enum PrimitiveKind {
    Box { size: V3 },
    Plane { size: V2, seg: usize },
    Sphere { radius: f64, width: usize, height: usize },
    Cylinder { radius: f64, height: f64, seg: usize },
}

#[derive(Clone, Debug)]
pub enum Node {
    Primitive(PrimitiveKind),
    Transform { input: usize, translate: V3, rotate_deg: V3, scale: V3 },
    Merge { inputs: Vec<usize> },
    /// APPROXIMATE union: concatenation, no CSG. See module limits.
    BooleanUnion { a: usize, b: usize },
    /// Instance `input` `count` times along `step` (linear distribute),
    /// or around Z if `radial_radius > 0` (then `step` is ignored).
    Distribute { input: usize, count: usize, step: V3, radial_radius: f64 },
    Modifier { input: usize, modifier: Modifier },
}

/// Minimal procedural graph: nodes referenced by index, one output node.
/// Cycles are detected and reported as errors.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub output: usize,
}
impl Graph {
    pub fn add(&mut self, node: Node) -> usize {
        self.nodes.push(node);
        self.nodes.len() - 1
    }
    pub fn evaluate(&self) -> Result<Mesh, String> {
        let mut cache: HashMap<usize, Mesh> = HashMap::new();
        let mut visiting = Vec::new();
        self.eval_node(self.output, &mut cache, &mut visiting)
    }
    fn eval_node(&self, idx: usize, cache: &mut HashMap<usize, Mesh>,
                 visiting: &mut Vec<usize>) -> Result<Mesh, String> {
        if let Some(m) = cache.get(&idx) { return Ok(m.clone()); }
        if visiting.contains(&idx) { return Err(format!("cycle at node {idx}")); }
        let node = self.nodes.get(idx).ok_or(format!("node {idx} out of range"))?.clone();
        visiting.push(idx);
        let result = (|| -> Result<Mesh, String> {
            Ok(match &node {
                Node::Primitive(kind) => match kind {
                    PrimitiveKind::Box { size } => Mesh::box_mesh(size[0], size[1], size[2]),
                    PrimitiveKind::Plane { size, seg } => Mesh::plane(size[0], size[1], *seg),
                    PrimitiveKind::Sphere { radius, width, height } =>
                        Mesh::sphere(*radius, *width, *height),
                    PrimitiveKind::Cylinder { radius, height, seg } =>
                        Mesh::cylinder(*radius, *height, *seg),
                },
                Node::Transform { input, translate, rotate_deg, scale: s } => {
                    let mut m = self.eval_node(*input, cache, visiting)?;
                    m.scale_about(*s, [0.0; 3]);
                    m.rotate([1.0, 0.0, 0.0], rotate_deg[0], [0.0; 3]);
                    m.rotate([0.0, 1.0, 0.0], rotate_deg[1], [0.0; 3]);
                    m.rotate([0.0, 0.0, 1.0], rotate_deg[2], [0.0; 3]);
                    m.translate(*translate);
                    m
                }
                Node::Merge { inputs } => {
                    let mut out = Mesh::new("merge");
                    for &i in inputs { out.merge(&self.eval_node(i, cache, visiting)?); }
                    out
                }
                Node::BooleanUnion { a, b } => {
                    // Approximate: shell concatenation only (documented).
                    let mut out = self.eval_node(*a, cache, visiting)?;
                    out.merge(&self.eval_node(*b, cache, visiting)?);
                    out.name = "boolean_union_approx".into();
                    out
                }
                Node::Distribute { input, count, step, radial_radius } => {
                    let src = self.eval_node(*input, cache, visiting)?;
                    let mut out = Mesh::new("distribute");
                    for i in 0..(*count).max(1) {
                        let mut c = src.clone();
                        if *radial_radius > 0.0 {
                            let th = std::f64::consts::TAU * i as f64 / (*count).max(1) as f64;
                            c.translate([radial_radius * th.cos(), radial_radius * th.sin(), 0.0]);
                        } else {
                            c.translate(scale(*step, i as f64));
                        }
                        out.merge(&c);
                    }
                    out
                }
                Node::Modifier { input, modifier } => {
                    let mut m = self.eval_node(*input, cache, visiting)?;
                    modifier.apply_to(&mut m);
                    m
                }
            })
        })();
        visiting.retain(|&x| x != idx);
        let mesh = result?;
        cache.insert(idx, mesh.clone());
        Ok(mesh)
    }
}

// ------------------------------------------------------------------ sculpt
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrushKind { Draw, Smooth, Grab, Inflate, Flatten }

#[derive(Clone, Debug)]
pub struct Brush {
    pub kind: BrushKind,
    pub center: V3,
    pub radius: f64,
    pub strength: f64,
    /// Draw/Grab direction; Flatten plane normal. Zero = use vertex normal
    /// (Draw/Inflate) or +Z (Flatten).
    pub direction: V3,
    /// Mirror the brush across this axis plane through the origin.
    pub symmetry: Option<Axis>,
}
impl Brush {
    pub fn new(kind: BrushKind, center: V3, radius: f64, strength: f64) -> Self {
        Brush { kind, center, radius, strength, direction: [0.0; 3], symmetry: None }
    }
    fn falloff(&self, d: f64) -> f64 {
        if d >= self.radius || self.radius <= 0.0 { return 0.0; }
        let t = 1.0 - (d / self.radius).powi(2);
        t * t // smooth, zero at rim
    }
    /// Apply to mesh; returns number of vertices moved (both symmetry sides).
    pub fn apply(&self, mesh: &mut Mesh) -> usize {
        let mut moved = self.apply_at(mesh, self.center, self.direction);
        if let Some(axis) = self.symmetry {
            let k = axis.idx();
            if self.center[k].abs() > 1e-12 {
                let mut c = self.center; c[k] = -c[k];
                let mut d = self.direction; d[k] = -d[k];
                moved += self.apply_at(mesh, c, d);
            }
        }
        moved
    }
    fn apply_at(&self, mesh: &mut Mesh, center: V3, direction: V3) -> usize {
        let normals = mesh.vertex_normals();
        let adj = mesh.adjacency();
        let old = mesh.vertices.clone();
        let dir = norm(direction);
        let mut moved = 0usize;
        for i in 0..old.len() {
            let w = self.falloff(dist(old[i], center)) * self.strength;
            if w == 0.0 { continue; }
            let new = match self.kind {
                BrushKind::Draw => {
                    let d = if len(dir) > 0.0 { dir } else { normals[i] };
                    add(old[i], scale(d, w))
                }
                BrushKind::Inflate => add(old[i], scale(normals[i], w)),
                BrushKind::Grab => {
                    let d = if len(dir) > 0.0 { dir } else { [0.0, 0.0, 1.0] };
                    add(old[i], scale(d, w))
                }
                BrushKind::Smooth => {
                    if adj[i].is_empty() { old[i] } else {
                        let avg = scale(adj[i].iter().fold([0.0; 3], |a, &j| add(a, old[j])),
                                        1.0 / adj[i].len() as f64);
                        add(old[i], scale(sub(avg, old[i]), w.clamp(0.0, 1.0)))
                    }
                }
                BrushKind::Flatten => {
                    let n = if len(dir) > 0.0 { dir } else { [0.0, 0.0, 1.0] };
                    let d = dot(sub(old[i], center), n);
                    sub(old[i], scale(n, d * w.clamp(0.0, 1.0)))
                }
            };
            if dist(new, old[i]) > 1e-15 { moved += 1; }
            mesh.vertices[i] = new;
        }
        moved
    }
}

// ------------------------------------------------------------------ OBJ / STL
pub fn export_obj(mesh: &Mesh) -> String {
    let mut s = String::new();
    s.push_str(&format!("# SCULTA X model_x export\no {}\n", mesh.name));
    s.push_str(&format!("# material {} color={:?} metallic={} roughness={} texture={:?}\n",
        mesh.material.name, mesh.material.base_color, mesh.material.metallic,
        mesh.material.roughness, mesh.material.texture));
    for v in &mesh.vertices { s.push_str(&format!("v {} {} {}\n", v[0], v[1], v[2])); }
    for uv in &mesh.uvs { s.push_str(&format!("vt {} {}\n", uv[0], uv[1])); }
    let has_uv = mesh.uvs.len() == mesh.vertices.len() && !mesh.uvs.is_empty();
    for f in &mesh.faces {
        if has_uv {
            s.push_str(&format!("f {}/{} {}/{} {}/{}\n",
                f[0] + 1, f[0] + 1, f[1] + 1, f[1] + 1, f[2] + 1, f[2] + 1));
        } else {
            s.push_str(&format!("f {} {} {}\n", f[0] + 1, f[1] + 1, f[2] + 1));
        }
    }
    s
}

pub fn import_obj(text: &str) -> Result<Mesh, String> {
    let mut mesh = Mesh::new("imported_obj");
    let mut raw_uvs: Vec<V2> = Vec::new();
    let mut face_uv: Vec<[Option<usize>; 3]> = Vec::new();
    let resolve = |tok: &str, count: usize| -> Result<usize, String> {
        let n: i64 = tok.parse().map_err(|_| format!("bad index '{tok}'"))?;
        let idx = if n > 0 { n - 1 } else if n < 0 { count as i64 + n } else {
            return Err("OBJ index 0 is invalid".into());
        };
        if idx < 0 || idx as usize >= count { return Err(format!("index {n} out of range")); }
        Ok(idx as usize)
    };
    for line in text.lines() {
        let line = line.trim();
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("v") => {
                let c: Vec<f64> = parts.take(3)
                    .map(|t| t.parse().map_err(|_| "bad vertex".to_string()))
                    .collect::<Result<_, _>>()?;
                if c.len() != 3 { return Err("vertex needs 3 coords".into()); }
                mesh.vertices.push([c[0], c[1], c[2]]);
            }
            Some("vt") => {
                let c: Vec<f64> = parts.take(2)
                    .map(|t| t.parse().map_err(|_| "bad vt".to_string()))
                    .collect::<Result<_, _>>()?;
                if c.len() != 2 { return Err("vt needs 2 coords".into()); }
                raw_uvs.push([c[0], c[1]]);
            }
            Some("o") | Some("g") => {
                if let Some(n) = parts.next() { mesh.name = n.into(); }
            }
            Some("f") => {
                let toks: Vec<&str> = parts.collect();
                if toks.len() < 3 { return Err("face needs >= 3 vertices".into()); }
                let mut idx = Vec::new();
                let mut uidx = Vec::new();
                for t in &toks {
                    let mut it = t.split('/');
                    idx.push(resolve(it.next().unwrap_or(""), mesh.vertices.len())?);
                    uidx.push(match it.next() {
                        Some(u) if !u.is_empty() => Some(resolve(u, raw_uvs.len())?),
                        _ => None,
                    });
                }
                for i in 1..idx.len() - 1 { // fan triangulation
                    mesh.faces.push([idx[0], idx[i], idx[i + 1]]);
                    face_uv.push([uidx[0], uidx[i], uidx[i + 1]]);
                }
            }
            _ => {}
        }
    }
    if mesh.faces.is_empty() { return Err("no faces in OBJ".into()); }
    // Materialise per-vertex UVs only if every face corner has one and the
    // mapping is consistent enough (last write wins; documented limit).
    if !raw_uvs.is_empty() && face_uv.iter().all(|f| f.iter().all(|u| u.is_some())) {
        mesh.uvs = vec![[0.0; 2]; mesh.vertices.len()];
        for (f, fu) in mesh.faces.iter().zip(&face_uv) {
            for i in 0..3 { mesh.uvs[f[i]] = raw_uvs[fu[i].unwrap()]; }
        }
    }
    Ok(mesh)
}

pub fn export_stl_ascii(mesh: &Mesh) -> String {
    let mut s = format!("solid {}\n", mesh.name);
    for f in &mesh.faces {
        let n = mesh.face_normal(*f);
        s.push_str(&format!(" facet normal {} {} {}\n  outer loop\n", n[0], n[1], n[2]));
        for &i in f {
            let v = mesh.vertices[i];
            s.push_str(&format!("   vertex {} {} {}\n", v[0], v[1], v[2]));
        }
        s.push_str("  endloop\n endfacet\n");
    }
    s.push_str(&format!("endsolid {}\n", mesh.name));
    s
}

pub fn import_stl_ascii(text: &str) -> Result<Mesh, String> {
    let mut mesh = Mesh::new("imported_stl");
    let mut tri: Vec<V3> = Vec::new();
    for line in text.lines() {
        let p: Vec<&str> = line.split_whitespace().collect();
        if p.len() == 4 && p[0] == "vertex" {
            let c: Vec<f64> = p[1..].iter()
                .map(|t| t.parse().map_err(|_| "bad STL vertex".to_string()))
                .collect::<Result<_, _>>()?;
            tri.push([c[0], c[1], c[2]]);
            if tri.len() == 3 {
                let base = mesh.vertices.len();
                mesh.vertices.extend_from_slice(&tri);
                mesh.faces.push([base, base + 1, base + 2]);
                tri.clear();
            }
        }
    }
    if mesh.faces.is_empty() { return Err("no facets in STL".into()); }
    mesh.merge_vertices(1e-9); // weld the soup so validation is meaningful
    Ok(mesh)
}

pub fn export_stl_binary(mesh: &Mesh) -> Vec<u8> {
    let mut out = Vec::with_capacity(84 + mesh.faces.len() * 50);
    let mut header = format!("SCULTA X model_x {}", mesh.name).into_bytes();
    header.resize(80, 0);
    out.extend_from_slice(&header[..80]);
    out.extend_from_slice(&(mesh.faces.len() as u32).to_le_bytes());
    for f in &mesh.faces {
        let n = mesh.face_normal(*f);
        for c in n { out.extend_from_slice(&(c as f32).to_le_bytes()); }
        for &i in f { for c in mesh.vertices[i] {
            out.extend_from_slice(&(c as f32).to_le_bytes());
        }}
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out
}

pub fn import_stl_binary(bytes: &[u8]) -> Result<Mesh, String> {
    if bytes.len() < 84 { return Err("binary STL too short".into()); }
    let count = u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize;
    if bytes.len() < 84 + count * 50 {
        return Err(format!("binary STL truncated: {count} facets promised"));
    }
    let f32at = |off: usize| f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()) as f64;
    let mut mesh = Mesh::new("imported_stl_binary");
    for i in 0..count {
        let base_off = 84 + i * 50 + 12; // skip normal
        let base = mesh.vertices.len();
        for j in 0..3 {
            let o = base_off + j * 12;
            mesh.vertices.push([f32at(o), f32at(o + 4), f32at(o + 8)]);
        }
        mesh.faces.push([base, base + 1, base + 2]);
    }
    if mesh.faces.is_empty() { return Err("no facets in binary STL".into()); }
    mesh.merge_vertices(1e-9);
    Ok(mesh)
}

// ================================================================== tests
#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64, eps: f64) -> bool { (a - b).abs() < eps }

    #[test]
    fn box_volume_area_watertight() {
        let m = Mesh::box_mesh(2.0, 2.0, 2.0);
        assert_eq!((m.vertices.len(), m.faces.len()), (8, 12));
        assert!(approx(m.volume(), 8.0, 1e-9), "vol {}", m.volume());
        assert!(approx(m.surface_area(), 24.0, 1e-9));
        let r = m.validate();
        assert!(r.watertight && r.euler == 2 && r.boundary_edges == 0, "{}", r.summary());
    }

    #[test]
    fn plane_is_open_and_sphere_approx_volume() {
        let p = Mesh::plane(2.0, 2.0, 4);
        assert_eq!(p.faces.len(), 32);
        assert!(!p.validate().watertight);
        assert!(p.validate().boundary_edges > 0);
        let s = Mesh::sphere(1.0, 32, 16);
        let exact = 4.0 / 3.0 * std::f64::consts::PI;
        assert!(approx(s.volume(), exact, 0.1), "sphere vol {}", s.volume());
    }

    #[test]
    fn cylinder_volume() {
        let c = Mesh::cylinder(1.0, 2.0, 64);
        assert!(approx(c.volume(), std::f64::consts::PI * 2.0, 0.02), "{}", c.volume());
        assert!(c.validate().watertight, "{}", c.validate().summary());
    }

    #[test]
    fn extrude_face_grows_volume_and_faces() {
        let mut m = Mesh::box_mesh(2.0, 2.0, 2.0);
        // Find a top (+z) triangle: centroid z == 1, area 2.
        let idx = m.faces.iter().position(|f| approx(m.face_centroid(*f)[2], 1.0, 1e-9)).unwrap();
        m.extrude_face(idx, 1.0).unwrap();
        assert_eq!(m.faces.len(), 12 - 1 + 7);
        assert_eq!(m.vertices.len(), 11);
        // Prism volume = triangle area (2) * distance (1) added.
        assert!(approx(m.volume(), 10.0, 1e-9), "vol {}", m.volume());
        assert!(m.extrude_face(9999, 1.0).is_err());
    }

    #[test]
    fn inset_and_bevel_change_geometry() {
        let mut m = Mesh::box_mesh(2.0, 2.0, 2.0);
        let idx = m.faces.iter().position(|f| approx(m.face_centroid(*f)[2], 1.0, 1e-9)).unwrap();
        m.inset_face(idx, 0.5).unwrap();
        assert_eq!(m.faces.len(), 18);
        assert!(approx(m.volume(), 8.0, 1e-9), "flat inset keeps volume {}", m.volume());

        let mut b = Mesh::box_mesh(2.0, 2.0, 2.0);
        let idx = b.faces.iter().position(|f| approx(b.face_centroid(*f)[2], 1.0, 1e-9)).unwrap();
        b.bevel_face(idx, 0.5, 0.5).unwrap();
        assert_eq!(b.faces.len(), 18);
        assert!(b.volume() > 8.0 && b.volume() < 9.0, "bevel vol {}", b.volume());
        let (_, hi) = b.bbox().unwrap();
        assert!(approx(hi[2], 1.5, 1e-9));
    }

    #[test]
    fn subdivide_quadruples_faces_keeps_volume() {
        let mut m = Mesh::box_mesh(2.0, 2.0, 2.0);
        m.subdivide(1);
        assert_eq!(m.faces.len(), 48);
        assert!(approx(m.volume(), 8.0, 1e-9));
        assert!(m.validate().watertight, "{}", m.validate().summary());
        m.subdivide(1);
        assert_eq!(m.faces.len(), 192);
    }

    #[test]
    fn mirror_and_array_multiply_geometry() {
        let mut m = Mesh::box_mesh(1.0, 1.0, 1.0);
        m.translate([2.0, 0.0, 0.0]);
        m.mirror(Axis::X, 0.0, true);
        assert_eq!(m.faces.len(), 24);
        assert!(approx(m.volume(), 2.0, 1e-9), "mirrored vol {}", m.volume());
        let (lo, hi) = m.bbox().unwrap();
        assert!(approx(lo[0], -2.5, 1e-9) && approx(hi[0], 2.5, 1e-9));

        let mut a = Mesh::box_mesh(1.0, 1.0, 1.0);
        a.array(4, [2.0, 0.0, 0.0]);
        assert_eq!(a.faces.len(), 48);
        assert!(approx(a.volume(), 4.0, 1e-9));
        assert!(approx(a.bbox().unwrap().1[0], 6.5, 1e-9));
    }

    #[test]
    fn solidify_plane_becomes_watertight_slab() {
        let mut p = Mesh::plane(2.0, 2.0, 2);
        p.solidify(0.5);
        let r = p.validate();
        assert!(r.watertight, "{}", r.summary());
        assert!(approx(p.volume().abs(), 2.0, 1e-9), "slab vol {}", p.volume());
    }

    #[test]
    fn merge_vertices_welds_duplicates() {
        let mut m = Mesh::box_mesh(1.0, 1.0, 1.0);
        let copy = m.clone();
        m.merge(&copy);
        assert_eq!(m.vertices.len(), 16);
        let removed = m.merge_vertices(1e-6);
        assert_eq!(removed, 8);
        assert_eq!(m.vertices.len(), 8);
    }

    #[test]
    fn smooth_shrinks_box_and_flip_inverts_volume() {
        let mut m = Mesh::box_mesh(2.0, 2.0, 2.0);
        m.subdivide(2);
        let v0 = m.volume();
        m.smooth_laplacian(5, 0.5);
        assert!(m.volume() < v0 - 0.1, "smoothed vol {} vs {v0}", m.volume());
        let v1 = m.volume();
        m.flip_normals();
        assert!(approx(m.volume(), -v1, 1e-9));
    }

    #[test]
    fn decimate_reduces_faces_honestly() {
        let mut s = Mesh::sphere(1.0, 24, 12);
        let before = s.faces.len();
        let after = s.decimate(100);
        assert!(before > 400 && after <= 110 && after >= 4, "{before} -> {after}");
        assert!(s.volume().abs() > 2.0, "decimated sphere vol {}", s.volume());
    }

    #[test]
    fn transforms_move_scale_rotate() {
        let mut m = Mesh::box_mesh(1.0, 2.0, 3.0);
        m.translate([10.0, 0.0, 0.0]);
        assert!(approx(m.centroid()[0], 10.0, 1e-9));
        m.scale_about([2.0, 1.0, 1.0], [10.0, 0.0, 0.0]);
        assert!(approx(m.volume(), 12.0, 1e-9));
        let mut r = Mesh::box_mesh(2.0, 1.0, 1.0);
        r.rotate([0.0, 0.0, 1.0], 90.0, [0.0; 3]);
        let (lo, hi) = r.bbox().unwrap();
        assert!(approx(hi[0] - lo[0], 1.0, 1e-9) && approx(hi[1] - lo[1], 2.0, 1e-9));
        assert!(approx(r.volume(), 2.0, 1e-9));
    }

    #[test]
    fn modifier_stack_disable_reorder_apply() {
        let mut stack = ModifierStack::new(Mesh::box_mesh(1.0, 1.0, 1.0));
        stack.push("array", Modifier::Array { count: 3, step: [2.0, 0.0, 0.0] });
        stack.push("subd", Modifier::Subdivide { levels: 1 });
        let out = stack.evaluate();
        assert_eq!(out.faces.len(), 12 * 3 * 4);
        assert_eq!(stack.base.faces.len(), 12, "base must stay untouched");
        stack.set_enabled(1, false);
        assert_eq!(stack.evaluate().faces.len(), 36);
        stack.set_enabled(1, true);
        // Reorder: scale-then-array vs array-then-scale differ in bbox.
        let mut s2 = ModifierStack::new(Mesh::box_mesh(1.0, 1.0, 1.0));
        s2.push("arr", Modifier::Array { count: 2, step: [2.0, 0.0, 0.0] });
        s2.push("scale", Modifier::Scale { factor: [2.0, 1.0, 1.0] });
        let wide = s2.evaluate().bbox().unwrap().1[0]; // (2+0.5)*2 = 5
        assert!(s2.move_entry(1, 0));
        let narrow = s2.evaluate().bbox().unwrap().1[0]; // 1+2 = 3
        assert!(approx(wide, 5.0, 1e-9) && approx(narrow, 3.0, 1e-9), "{wide} {narrow}");
        s2.apply_all();
        assert!(s2.entries.is_empty());
        assert!(approx(s2.base.volume(), 4.0, 1e-9));
        // Partial apply keeps later entries live.
        let mut s3 = ModifierStack::new(Mesh::box_mesh(1.0, 1.0, 1.0));
        s3.push("flip", Modifier::FlipNormals);
        s3.push("arr", Modifier::Array { count: 2, step: [3.0, 0.0, 0.0] });
        s3.apply_up_to(0);
        assert_eq!(s3.entries.len(), 1);
        assert!(approx(s3.evaluate().volume(), -2.0, 1e-9));
        assert!(s3.remove(0) && !s3.remove(9));
    }

    #[test]
    fn graph_primitive_transform_merge_distribute() {
        let mut g = Graph::default();
        let b = g.add(Node::Primitive(PrimitiveKind::Box { size: [1.0, 1.0, 1.0] }));
        let t = g.add(Node::Transform { input: b, translate: [5.0, 0.0, 0.0],
            rotate_deg: [0.0; 3], scale: [2.0, 1.0, 1.0] });
        let d = g.add(Node::Distribute { input: b, count: 5,
            step: [0.0, 0.0, 0.0], radial_radius: 3.0 });
        let m = g.add(Node::Merge { inputs: vec![t, d] });
        g.output = m;
        let out = g.evaluate().unwrap();
        assert_eq!(out.faces.len(), 12 + 5 * 12);
        assert!(approx(out.volume(), 2.0 + 5.0, 1e-9), "vol {}", out.volume());
    }

    #[test]
    fn graph_boolean_union_approx_and_cycle_error() {
        let mut g = Graph::default();
        let a = g.add(Node::Primitive(PrimitiveKind::Box { size: [1.0, 1.0, 1.0] }));
        let b0 = g.add(Node::Primitive(PrimitiveKind::Box { size: [1.0, 1.0, 1.0] }));
        let b = g.add(Node::Transform { input: b0, translate: [3.0, 0.0, 0.0],
            rotate_deg: [0.0; 3], scale: [1.0; 3] });
        let u = g.add(Node::BooleanUnion { a, b });
        g.output = u;
        let out = g.evaluate().unwrap();
        // Disjoint inputs: concatenated volume equals true union volume.
        assert!(approx(out.volume(), 2.0, 1e-9));
        assert_eq!(out.name, "boolean_union_approx");
        // Cycle: node referencing itself must error, not hang.
        let mut g2 = Graph::default();
        g2.add(Node::Merge { inputs: vec![0] });
        g2.output = 0;
        assert!(g2.evaluate().is_err());
    }

    #[test]
    fn sculpt_draw_inflate_grab_move_vertices() {
        let mut p = Mesh::plane(2.0, 2.0, 8);
        let brush = Brush::new(BrushKind::Draw, [0.0, 0.0, 0.0], 0.6, 0.5);
        let moved = brush.apply(&mut p);
        assert!(moved > 0);
        let max_z = p.vertices.iter().map(|v| v[2]).fold(f64::MIN, f64::max);
        assert!(max_z > 0.4, "draw peak {max_z}");

        let mut s = Mesh::sphere(1.0, 16, 8);
        let v0 = s.volume();
        Brush::new(BrushKind::Inflate, [0.0, 0.0, 1.0], 10.0, 0.1).apply(&mut s);
        assert!(s.volume() > v0 + 0.5, "inflate {} -> {}", v0, s.volume());

        let mut g = Mesh::plane(2.0, 2.0, 4);
        let mut grab = Brush::new(BrushKind::Grab, [0.0, 0.0, 0.0], 0.6, 1.0);
        grab.direction = [1.0, 0.0, 0.0];
        grab.apply(&mut g);
        assert!(g.vertices.iter().any(|v| v[0] > 0.9), "grab moved +x");
    }

    #[test]
    fn sculpt_smooth_flatten_symmetry() {
        // Spiked plane, smooth brush lowers the spike.
        let mut p = Mesh::plane(2.0, 2.0, 8);
        Brush::new(BrushKind::Draw, [0.0, 0.0, 0.0], 0.3, 1.0).apply(&mut p);
        let peak0 = p.vertices.iter().map(|v| v[2]).fold(f64::MIN, f64::max);
        Brush::new(BrushKind::Smooth, [0.0, 0.0, 0.0], 2.0, 1.0).apply(&mut p);
        let peak1 = p.vertices.iter().map(|v| v[2]).fold(f64::MIN, f64::max);
        assert!(peak1 < peak0 - 0.05, "smooth {peak0} -> {peak1}");

        // Flatten pulls a bump toward z=0 plane.
        Brush::new(BrushKind::Flatten, [0.0, 0.0, 0.0], 2.0, 1.0).apply(&mut p);
        let peak2 = p.vertices.iter().map(|v| v[2]).fold(f64::MIN, f64::max);
        assert!(peak2 < peak1, "flatten {peak1} -> {peak2}");

        // Symmetry: brush at +x also dents -x.
        let mut q = Mesh::plane(4.0, 2.0, 16);
        let mut b = Brush::new(BrushKind::Draw, [1.0, 0.0, 0.0], 0.4, 0.5);
        b.symmetry = Some(Axis::X);
        b.apply(&mut q);
        let left = q.vertices.iter().filter(|v| v[0] < -0.5)
            .map(|v| v[2]).fold(f64::MIN, f64::max);
        let right = q.vertices.iter().filter(|v| v[0] > 0.5)
            .map(|v| v[2]).fold(f64::MIN, f64::max);
        assert!(left > 0.3 && right > 0.3, "symmetry L={left} R={right}");
    }

    #[test]
    fn uv_planar_and_box() {
        let mut m = Mesh::box_mesh(2.0, 4.0, 1.0);
        m.uv_planar(Axis::Z);
        assert_eq!(m.uvs.len(), m.vertices.len());
        assert!(m.uvs.iter().all(|uv| uv[0] >= 0.0 && uv[0] <= 1.0
                                   && uv[1] >= 0.0 && uv[1] <= 1.0));
        assert!(m.uvs.iter().any(|uv| approx(uv[0], 1.0, 1e-9)));
        m.uv_box(0.5);
        assert_eq!(m.uvs.len(), m.vertices.len());
        assert!(m.uvs.iter().all(|uv| uv[0].is_finite() && uv[1].is_finite()));
    }

    #[test]
    fn material_metadata_roundtrips_in_obj_comment() {
        let mut m = Mesh::box_mesh(1.0, 1.0, 1.0);
        m.material = Material { name: "steel".into(), metallic: 0.9, roughness: 0.25,
            texture: Some("steel.png".into()), ..Default::default() };
        let obj = export_obj(&m);
        assert!(obj.contains("steel") && obj.contains("steel.png"));
    }

    #[test]
    fn obj_roundtrip_with_uv_and_polygon() {
        let mut m = Mesh::box_mesh(2.0, 2.0, 2.0);
        m.uv_planar(Axis::Z);
        let back = import_obj(&export_obj(&m)).unwrap();
        assert_eq!((back.vertices.len(), back.faces.len()), (8, 12));
        assert_eq!(back.uvs.len(), 8);
        assert!(approx(back.volume(), 8.0, 1e-9));
        assert!(back.validate().watertight);
        // Quad face + negative indices.
        let quad = "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf -4 -3 -2 -1\n";
        let q = import_obj(quad).unwrap();
        assert_eq!(q.faces.len(), 2);
        assert!(approx(q.surface_area(), 1.0, 1e-9));
        assert!(import_obj("v 0 0 0\n").is_err());
    }

    #[test]
    fn stl_ascii_and_binary_roundtrip() {
        let m = Mesh::box_mesh(2.0, 2.0, 2.0);
        let back = import_stl_ascii(&export_stl_ascii(&m)).unwrap();
        assert_eq!(back.faces.len(), 12);
        assert!(approx(back.volume(), 8.0, 1e-9), "ascii vol {}", back.volume());
        assert!(back.validate().watertight, "{}", back.validate().summary());

        let bytes = export_stl_binary(&m);
        assert_eq!(bytes.len(), 84 + 12 * 50);
        let back2 = import_stl_binary(&bytes).unwrap();
        assert_eq!(back2.faces.len(), 12);
        assert!(approx(back2.volume(), 8.0, 1e-6));
        assert!(import_stl_binary(&bytes[..40]).is_err());
        assert!(import_stl_binary(&bytes[..100]).is_err());
    }

    #[test]
    fn validation_report_flags_open_and_nonmanifold() {
        let mut m = Mesh::box_mesh(1.0, 1.0, 1.0);
        m.faces.pop();
        let r = m.validate();
        assert!(!r.watertight && r.boundary_edges == 3, "{}", r.summary());
        let mut dup = Mesh::box_mesh(1.0, 1.0, 1.0);
        let f = dup.faces[0];
        dup.faces.push(f);
        assert!(dup.validate().non_manifold_edges > 0);
    }
}
