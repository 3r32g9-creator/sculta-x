//! SCULTA X scene graph (`scene_x`).
//!
//! A self-contained, pure-`std` scene graph for the Sculta fork:
//!
//! * objects with stable `u64` ids (an id never changes on rename and is
//!   never reused within a scene's lifetime),
//! * parent/children hierarchy with cycle prevention,
//! * transform (position / Euler rotation in degrees / scale), object kind
//!   (`Mesh`/`Camera`/`Light`/`Character`/`Empty`), a simple PBR-ish
//!   material, and a visibility flag,
//! * versioned JSON serialization with a hand-written writer *and* parser
//!   (no external dependencies, so this file also compiles standalone with
//!   `rustc --test`), with an exact roundtrip guarantee,
//! * transactions (`begin`/`commit`/`rollback`), undo/redo history and a
//!   monotonic revision counter,
//! * manifest listing with pagination + kind/name/visibility filters,
//!   per-object inspection, and structural validation (duplicate ids,
//!   missing parents, cycles, invalid transforms/materials),
//! * a CPU hardware capability report (threads via `std`, memory via
//!   `/proc/meminfo` where available, GPU explicitly reported as `none`).
//!
//! Integration note: this module is intentionally not wired into `lib.rs`
//! yet; the coordinator adds `pub mod scene_x;`.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

/// Stable object identifier. Ids start at 1; 0 is never assigned.
pub type ObjectId = u64;

/// JSON document format tag written by [`Scene::to_json`].
pub const SCENE_FORMAT: &str = "sculta-scene-x";
/// Current JSON document version.
pub const SCENE_VERSION: u64 = 1;
/// Maximum number of undo (and redo) snapshots retained.
pub const MAX_HISTORY: usize = 128;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum SceneError {
    NotFound(ObjectId),
    ParentNotFound(ObjectId),
    EmptyName,
    SelfParent(ObjectId),
    /// Reparenting would create a cycle (new parent is the object itself or
    /// one of its descendants).
    Cycle { id: ObjectId, parent: ObjectId },
    InvalidTransform(String),
    InvalidMaterial(String),
    TransactionAlreadyOpen,
    NoTransactionOpen,
    TransactionOpen,
    NothingToUndo,
    NothingToRedo,
    Json(String),
    UnsupportedVersion { format: String, version: u64 },
    ValidationFailed(Vec<String>),
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SceneError::NotFound(id) => write!(f, "object {id} not found"),
            SceneError::ParentNotFound(id) => write!(f, "parent object {id} not found"),
            SceneError::EmptyName => write!(f, "object name must not be empty"),
            SceneError::SelfParent(id) => write!(f, "object {id} cannot be its own parent"),
            SceneError::Cycle { id, parent } => {
                write!(f, "parenting {id} under {parent} would create a cycle")
            }
            SceneError::InvalidTransform(m) => write!(f, "invalid transform: {m}"),
            SceneError::InvalidMaterial(m) => write!(f, "invalid material: {m}"),
            SceneError::TransactionAlreadyOpen => write!(f, "a transaction is already open"),
            SceneError::NoTransactionOpen => write!(f, "no transaction is open"),
            SceneError::TransactionOpen => {
                write!(f, "operation not allowed while a transaction is open")
            }
            SceneError::NothingToUndo => write!(f, "nothing to undo"),
            SceneError::NothingToRedo => write!(f, "nothing to redo"),
            SceneError::Json(m) => write!(f, "json error: {m}"),
            SceneError::UnsupportedVersion { format, version } => {
                write!(f, "unsupported scene document: format={format:?} version={version}")
            }
            SceneError::ValidationFailed(issues) => {
                write!(f, "scene validation failed: {}", issues.join("; "))
            }
        }
    }
}

impl std::error::Error for SceneError {}

pub type Result<T> = std::result::Result<T, SceneError>;

// ---------------------------------------------------------------------------
// Core value types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ObjectKind {
    Mesh,
    Camera,
    Light,
    Character,
    Empty,
}

impl ObjectKind {
    pub const ALL: [ObjectKind; 5] = [
        ObjectKind::Mesh,
        ObjectKind::Camera,
        ObjectKind::Light,
        ObjectKind::Character,
        ObjectKind::Empty,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ObjectKind::Mesh => "mesh",
            ObjectKind::Camera => "camera",
            ObjectKind::Light => "light",
            ObjectKind::Character => "character",
            ObjectKind::Empty => "empty",
        }
    }

    pub fn parse(s: &str) -> Option<ObjectKind> {
        ObjectKind::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

impl fmt::Display for ObjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Local transform. Rotation is Euler angles in **degrees**, applied in
/// X, then Y, then Z order (rotation matrix `R = Rz * Ry * Rx`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub pos: [f64; 3],
    pub rot_euler_deg: [f64; 3],
    pub scale: [f64; 3],
}

impl Default for Transform {
    fn default() -> Self {
        Transform { pos: [0.0; 3], rot_euler_deg: [0.0; 3], scale: [1.0; 3] }
    }
}

impl Transform {
    pub fn at(pos: [f64; 3]) -> Self {
        Transform { pos, ..Transform::default() }
    }

    pub fn validate(&self) -> Result<()> {
        for (label, v) in [
            ("pos", &self.pos),
            ("rot_euler_deg", &self.rot_euler_deg),
            ("scale", &self.scale),
        ] {
            if v.iter().any(|x| !x.is_finite()) {
                return Err(SceneError::InvalidTransform(format!("{label} must be finite")));
            }
        }
        if self.scale.iter().any(|x| *x == 0.0) {
            return Err(SceneError::InvalidTransform("scale components must be non-zero".into()));
        }
        Ok(())
    }

    /// Row-major 4x4 local matrix `T * R * S`.
    pub fn to_matrix(&self) -> Mat4 {
        let (sx, cx) = self.rot_euler_deg[0].to_radians().sin_cos();
        let (sy, cy) = self.rot_euler_deg[1].to_radians().sin_cos();
        let (sz, cz) = self.rot_euler_deg[2].to_radians().sin_cos();
        // R = Rz * Ry * Rx
        let r = [
            [cz * cy, cz * sy * sx - sz * cx, cz * sy * cx + sz * sx],
            [sz * cy, sz * sy * sx + cz * cx, sz * sy * cx - cz * sx],
            [-sy, cy * sx, cy * cx],
        ];
        let mut m = [[0.0; 4]; 4];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] = r[i][j] * self.scale[j];
            }
            m[i][3] = self.pos[i];
        }
        m[3][3] = 1.0;
        m
    }
}

/// Row-major 4x4 matrix.
pub type Mat4 = [[f64; 4]; 4];

pub fn mat4_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [[0.0; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            out[i][j] = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

pub const MAT4_IDENTITY: Mat4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

/// Simple PBR-ish material. Colours are linear-ish `[r, g, b, a]` in 0..=1.
#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    pub name: String,
    pub base_color: [f64; 4],
    pub metallic: f64,
    pub roughness: f64,
    pub emissive: [f64; 3],
    pub emissive_strength: f64,
}

impl Default for Material {
    fn default() -> Self {
        Material {
            name: "default".into(),
            base_color: [1.0, 1.0, 1.0, 1.0],
            metallic: 0.0,
            roughness: 0.5,
            emissive: [0.0; 3],
            emissive_strength: 0.0,
        }
    }
}

impl Material {
    pub fn validate(&self) -> Result<()> {
        let unit = |label: &str, v: f64| -> Result<()> {
            if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                return Err(SceneError::InvalidMaterial(format!("{label} must be in 0..=1")));
            }
            Ok(())
        };
        for (i, c) in self.base_color.iter().enumerate() {
            unit(&format!("base_color[{i}]"), *c)?;
        }
        unit("metallic", self.metallic)?;
        unit("roughness", self.roughness)?;
        for (i, c) in self.emissive.iter().enumerate() {
            if !c.is_finite() || *c < 0.0 {
                return Err(SceneError::InvalidMaterial(format!("emissive[{i}] must be >= 0")));
            }
        }
        if !self.emissive_strength.is_finite() || self.emissive_strength < 0.0 {
            return Err(SceneError::InvalidMaterial("emissive_strength must be >= 0".into()));
        }
        Ok(())
    }
}

/// One node of the scene graph. `children` are derived from the `parent`
/// links of other objects (single source of truth, cannot desync).
#[derive(Debug, Clone, PartialEq)]
pub struct SceneObject {
    pub id: ObjectId,
    pub name: String,
    pub kind: ObjectKind,
    pub parent: Option<ObjectId>,
    pub transform: Transform,
    pub material: Option<Material>,
    pub visible: bool,
    /// Optional asset reference (mesh file, rig name, light preset, ...).
    pub source: Option<String>,
}

/// Everything needed to create an object except its id (assigned by scene).
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectSpec {
    pub name: String,
    pub kind: ObjectKind,
    pub parent: Option<ObjectId>,
    pub transform: Transform,
    pub material: Option<Material>,
    pub visible: bool,
    pub source: Option<String>,
}

impl ObjectSpec {
    pub fn new(name: impl Into<String>, kind: ObjectKind) -> Self {
        ObjectSpec {
            name: name.into(),
            kind,
            parent: None,
            transform: Transform::default(),
            material: None,
            visible: true,
            source: None,
        }
    }
    pub fn parent(mut self, parent: ObjectId) -> Self {
        self.parent = Some(parent);
        self
    }
    pub fn transform(mut self, transform: Transform) -> Self {
        self.transform = transform;
        self
    }
    pub fn material(mut self, material: Material) -> Self {
        self.material = Some(material);
        self
    }
    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }
    pub fn source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }
}

/// What happens to children when an object is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveMode {
    /// Remove the object and its whole subtree.
    Cascade,
    /// Children move up to the removed object's parent.
    ReparentToParent,
    /// Children become roots.
    DetachToRoot,
}

#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    name: String,
    objects: Vec<SceneObject>,
}

// ---------------------------------------------------------------------------
// Scene
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Scene {
    name: String,
    objects: Vec<SceneObject>,
    next_id: ObjectId,
    revision: u64,
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
    tx_snapshot: Option<Snapshot>,
}

impl Default for Scene {
    fn default() -> Self {
        Scene::new("scene")
    }
}

impl Scene {
    pub fn new(name: impl Into<String>) -> Self {
        Scene {
            name: name.into(),
            objects: Vec::new(),
            next_id: 1,
            revision: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            tx_snapshot: None,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Monotonic counter bumped by every committed change (mutation outside
    /// a transaction, transaction commit/rollback that changes state,
    /// undo, redo). Never decreases, including across undo/redo.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    pub fn in_transaction(&self) -> bool {
        self.tx_snapshot.is_some()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    // -- internal history plumbing ------------------------------------------

    fn snapshot(&self) -> Snapshot {
        Snapshot { name: self.name.clone(), objects: self.objects.clone() }
    }

    fn apply_snapshot(&mut self, snap: Snapshot) {
        self.name = snap.name;
        self.objects = snap.objects;
        // next_id never decreases: ids are never reused, even after undo.
        if let Some(max_id) = self.objects.iter().map(|o| o.id).max() {
            self.next_id = self.next_id.max(max_id + 1);
        }
    }

    fn push_capped(stack: &mut Vec<Snapshot>, snap: Snapshot) {
        stack.push(snap);
        if stack.len() > MAX_HISTORY {
            stack.drain(..stack.len() - MAX_HISTORY);
        }
    }

    /// Record pre-mutation state. Call only after validation has passed and
    /// immediately before applying an infallible mutation. Inside a
    /// transaction this is a no-op (the transaction snapshot covers it).
    fn record(&mut self) {
        if self.tx_snapshot.is_none() {
            let snap = self.snapshot();
            Self::push_capped(&mut self.undo_stack, snap);
            self.redo_stack.clear();
            self.revision += 1;
        }
    }

    fn index_of(&self, id: ObjectId) -> Option<usize> {
        self.objects.iter().position(|o| o.id == id)
    }

    fn fresh_id(&mut self) -> ObjectId {
        // Skip ids that already exist (possible after an unchecked load
        // whose next_id was too low).
        while self.index_of(self.next_id).is_some() {
            self.next_id += 1;
        }
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn check_name(name: &str) -> Result<()> {
        if name.trim().is_empty() {
            return Err(SceneError::EmptyName);
        }
        Ok(())
    }

    // -- mutations ------------------------------------------------------------

    pub fn rename_scene(&mut self, name: impl Into<String>) {
        self.record();
        self.name = name.into();
    }

    /// Add an object; returns its fresh stable id.
    pub fn add_object(&mut self, name: impl Into<String>, kind: ObjectKind) -> Result<ObjectId> {
        self.add_spec(ObjectSpec::new(name, kind))
    }

    pub fn add_spec(&mut self, spec: ObjectSpec) -> Result<ObjectId> {
        Self::check_name(&spec.name)?;
        spec.transform.validate()?;
        if let Some(m) = &spec.material {
            m.validate()?;
        }
        if let Some(p) = spec.parent {
            if self.index_of(p).is_none() {
                return Err(SceneError::ParentNotFound(p));
            }
        }
        self.record();
        let id = self.fresh_id();
        self.objects.push(SceneObject {
            id,
            name: spec.name,
            kind: spec.kind,
            parent: spec.parent,
            transform: spec.transform,
            material: spec.material,
            visible: spec.visible,
            source: spec.source,
        });
        Ok(id)
    }

    /// Rename an object. The id (and therefore every reference to it) is
    /// unchanged.
    pub fn rename(&mut self, id: ObjectId, name: impl Into<String>) -> Result<()> {
        let name = name.into();
        Self::check_name(&name)?;
        let idx = self.index_of(id).ok_or(SceneError::NotFound(id))?;
        self.record();
        self.objects[idx].name = name;
        Ok(())
    }

    pub fn set_parent(&mut self, id: ObjectId, parent: Option<ObjectId>) -> Result<()> {
        let idx = self.index_of(id).ok_or(SceneError::NotFound(id))?;
        if let Some(p) = parent {
            if p == id {
                return Err(SceneError::SelfParent(id));
            }
            if self.index_of(p).is_none() {
                return Err(SceneError::ParentNotFound(p));
            }
            // Cycle if `p` is inside `id`'s subtree.
            if self.descendants(id).contains(&p) {
                return Err(SceneError::Cycle { id, parent: p });
            }
        }
        self.record();
        self.objects[idx].parent = parent;
        Ok(())
    }

    pub fn set_transform(&mut self, id: ObjectId, transform: Transform) -> Result<()> {
        transform.validate()?;
        let idx = self.index_of(id).ok_or(SceneError::NotFound(id))?;
        self.record();
        self.objects[idx].transform = transform;
        Ok(())
    }

    pub fn set_visibility(&mut self, id: ObjectId, visible: bool) -> Result<()> {
        let idx = self.index_of(id).ok_or(SceneError::NotFound(id))?;
        self.record();
        self.objects[idx].visible = visible;
        Ok(())
    }

    pub fn set_material(&mut self, id: ObjectId, material: Option<Material>) -> Result<()> {
        if let Some(m) = &material {
            m.validate()?;
        }
        let idx = self.index_of(id).ok_or(SceneError::NotFound(id))?;
        self.record();
        self.objects[idx].material = material;
        Ok(())
    }

    pub fn set_source(&mut self, id: ObjectId, source: Option<String>) -> Result<()> {
        let idx = self.index_of(id).ok_or(SceneError::NotFound(id))?;
        self.record();
        self.objects[idx].source = source;
        Ok(())
    }

    pub fn set_kind(&mut self, id: ObjectId, kind: ObjectKind) -> Result<()> {
        let idx = self.index_of(id).ok_or(SceneError::NotFound(id))?;
        self.record();
        self.objects[idx].kind = kind;
        Ok(())
    }

    /// Remove an object. Returns the ids actually removed (the whole
    /// subtree for [`RemoveMode::Cascade`], otherwise just `id`).
    pub fn remove_object(&mut self, id: ObjectId, mode: RemoveMode) -> Result<Vec<ObjectId>> {
        let idx = self.index_of(id).ok_or(SceneError::NotFound(id))?;
        let parent = self.objects[idx].parent;
        self.record();
        match mode {
            RemoveMode::Cascade => {
                let mut doomed: HashSet<ObjectId> = self.descendants(id).into_iter().collect();
                doomed.insert(id);
                let removed: Vec<ObjectId> =
                    self.objects.iter().filter(|o| doomed.contains(&o.id)).map(|o| o.id).collect();
                self.objects.retain(|o| !doomed.contains(&o.id));
                Ok(removed)
            }
            RemoveMode::ReparentToParent | RemoveMode::DetachToRoot => {
                let new_parent = if mode == RemoveMode::ReparentToParent { parent } else { None };
                for o in self.objects.iter_mut() {
                    if o.parent == Some(id) {
                        o.parent = new_parent;
                    }
                }
                self.objects.retain(|o| o.id != id);
                Ok(vec![id])
            }
        }
    }

    /// Deep-copy an object and its subtree with fresh ids. The copy root
    /// keeps the original's parent. Returns the copy root's new id.
    pub fn duplicate_object(&mut self, id: ObjectId) -> Result<ObjectId> {
        let root_idx = self.index_of(id).ok_or(SceneError::NotFound(id))?;
        // Breadth-first collection so parents are copied before children.
        let mut order = vec![id];
        let mut i = 0;
        while i < order.len() {
            let cur = order[i];
            i += 1;
            for child in self.children_of(cur) {
                order.push(child);
            }
        }
        let originals: Vec<SceneObject> =
            order.iter().filter_map(|oid| self.get(*oid).cloned()).collect();
        let _ = root_idx;
        self.record();
        let mut id_map: BTreeMap<ObjectId, ObjectId> = BTreeMap::new();
        let mut new_root = 0;
        for orig in originals {
            let new_id = self.fresh_id();
            id_map.insert(orig.id, new_id);
            if orig.id == id {
                new_root = new_id;
            }
            let new_parent = match orig.parent {
                Some(p) if id_map.contains_key(&p) => Some(id_map[&p]),
                other => other,
            };
            self.objects.push(SceneObject { id: new_id, parent: new_parent, ..orig });
        }
        Ok(new_root)
    }

    // -- transactions & history ----------------------------------------------

    pub fn begin_transaction(&mut self) -> Result<()> {
        if self.tx_snapshot.is_some() {
            return Err(SceneError::TransactionAlreadyOpen);
        }
        self.tx_snapshot = Some(self.snapshot());
        Ok(())
    }

    /// Commit the open transaction as a single undo step. Returns `true`
    /// if the scene actually changed (and the revision was bumped).
    pub fn commit_transaction(&mut self) -> Result<bool> {
        let snap = self.tx_snapshot.take().ok_or(SceneError::NoTransactionOpen)?;
        if snap == self.snapshot() {
            return Ok(false);
        }
        Self::push_capped(&mut self.undo_stack, snap);
        self.redo_stack.clear();
        self.revision += 1;
        Ok(true)
    }

    /// Discard everything done since `begin_transaction`. Returns `true`
    /// if state had changed (and was therefore restored).
    pub fn rollback_transaction(&mut self) -> Result<bool> {
        let snap = self.tx_snapshot.take().ok_or(SceneError::NoTransactionOpen)?;
        if snap == self.snapshot() {
            return Ok(false);
        }
        self.apply_snapshot(snap);
        self.redo_stack.clear();
        self.revision += 1;
        Ok(true)
    }

    pub fn undo(&mut self) -> Result<()> {
        if self.tx_snapshot.is_some() {
            return Err(SceneError::TransactionOpen);
        }
        let snap = self.undo_stack.pop().ok_or(SceneError::NothingToUndo)?;
        let current = self.snapshot();
        Self::push_capped(&mut self.redo_stack, current);
        self.apply_snapshot(snap);
        self.revision += 1;
        Ok(())
    }

    pub fn redo(&mut self) -> Result<()> {
        if self.tx_snapshot.is_some() {
            return Err(SceneError::TransactionOpen);
        }
        let snap = self.redo_stack.pop().ok_or(SceneError::NothingToRedo)?;
        let current = self.snapshot();
        Self::push_capped(&mut self.undo_stack, current);
        self.apply_snapshot(snap);
        self.revision += 1;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Queries, manifest, inspection, validation
// ---------------------------------------------------------------------------

/// Filter for [`Scene::manifest`]. All set fields must match (AND).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ManifestFilter {
    pub kind: Option<ObjectKind>,
    /// Case-insensitive substring match on the object name.
    pub name_contains: Option<String>,
    pub visible_only: bool,
    pub roots_only: bool,
}

/// One row of a manifest page.
#[derive(Debug, Clone, PartialEq)]
pub struct ManifestEntry {
    pub id: ObjectId,
    pub name: String,
    pub kind: ObjectKind,
    pub parent: Option<ObjectId>,
    /// Depth in the hierarchy (root = 0); `None` if a cycle prevents
    /// reaching a root.
    pub depth: Option<usize>,
    pub visible: bool,
    pub child_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ManifestPage {
    pub entries: Vec<ManifestEntry>,
    /// Total entries matching the filter, across all pages.
    pub total: usize,
    /// Zero-based page index that was returned.
    pub page: usize,
    pub page_size: usize,
    pub total_pages: usize,
}

/// Full detail for one object, from [`Scene::inspect`].
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectInspect {
    pub object: SceneObject,
    pub children: Vec<ObjectId>,
    /// Ancestor ids, nearest parent first.
    pub ancestors: Vec<ObjectId>,
    pub descendant_count: usize,
    pub depth: Option<usize>,
    /// World-space matrix (ancestors composed); `None` on a parent cycle.
    pub world_matrix: Option<Mat4>,
    /// World-space position (translation of `world_matrix`).
    pub world_position: Option<[f64; 3]>,
    /// Effective visibility: own flag AND every ancestor's flag.
    pub effectively_visible: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ValidationIssue {
    DuplicateId(ObjectId),
    MissingParent { id: ObjectId, parent: ObjectId },
    SelfParent(ObjectId),
    Cycle { id: ObjectId },
    EmptyName(ObjectId),
    InvalidTransform { id: ObjectId, reason: String },
    InvalidMaterial { id: ObjectId, reason: String },
    /// `next_id` would collide with an existing id.
    NextIdTooLow { next_id: ObjectId, max_id: ObjectId },
}

impl fmt::Display for ValidationIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ValidationIssue::DuplicateId(id) => write!(f, "duplicate id {id}"),
            ValidationIssue::MissingParent { id, parent } => {
                write!(f, "object {id} has missing parent {parent}")
            }
            ValidationIssue::SelfParent(id) => write!(f, "object {id} is its own parent"),
            ValidationIssue::Cycle { id } => write!(f, "object {id} is part of a parent cycle"),
            ValidationIssue::EmptyName(id) => write!(f, "object {id} has an empty name"),
            ValidationIssue::InvalidTransform { id, reason } => {
                write!(f, "object {id} invalid transform: {reason}")
            }
            ValidationIssue::InvalidMaterial { id, reason } => {
                write!(f, "object {id} invalid material: {reason}")
            }
            ValidationIssue::NextIdTooLow { next_id, max_id } => {
                write!(f, "next_id {next_id} is not above max id {max_id}")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ValidationReport {
    pub issues: Vec<ValidationIssue>,
}

impl ValidationReport {
    pub fn is_valid(&self) -> bool {
        self.issues.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SceneStats {
    pub total: usize,
    pub roots: usize,
    pub visible: usize,
    pub hidden: usize,
    pub by_kind: Vec<(ObjectKind, usize)>,
}

impl Scene {
    pub fn get(&self, id: ObjectId) -> Option<&SceneObject> {
        self.objects.iter().find(|o| o.id == id)
    }

    pub fn contains(&self, id: ObjectId) -> bool {
        self.index_of(id).is_some()
    }

    /// All objects, in insertion order.
    pub fn objects(&self) -> &[SceneObject] {
        &self.objects
    }

    /// Ids of root objects (no parent), in insertion order.
    pub fn roots(&self) -> Vec<ObjectId> {
        self.objects.iter().filter(|o| o.parent.is_none()).map(|o| o.id).collect()
    }

    /// Direct children of `id`, in insertion order.
    pub fn children_of(&self, id: ObjectId) -> Vec<ObjectId> {
        self.objects.iter().filter(|o| o.parent == Some(id)).map(|o| o.id).collect()
    }

    /// All descendants of `id` (breadth-first), cycle-safe.
    pub fn descendants(&self, id: ObjectId) -> Vec<ObjectId> {
        let mut out = Vec::new();
        let mut seen: HashSet<ObjectId> = HashSet::from([id]);
        let mut queue = self.children_of(id);
        let mut i = 0;
        while i < queue.len() {
            let cur = queue[i];
            i += 1;
            if !seen.insert(cur) {
                continue;
            }
            out.push(cur);
            queue.extend(self.children_of(cur));
        }
        out
    }

    /// Ancestor ids of `id`, nearest parent first. Stops at a missing
    /// parent or before repeating an id (cycle).
    pub fn ancestors(&self, id: ObjectId) -> Vec<ObjectId> {
        let mut out = Vec::new();
        let mut seen: HashSet<ObjectId> = HashSet::from([id]);
        let mut cur = self.get(id).and_then(|o| o.parent);
        while let Some(pid) = cur {
            if !seen.insert(pid) {
                break;
            }
            match self.get(pid) {
                Some(parent_obj) => {
                    out.push(pid);
                    cur = parent_obj.parent;
                }
                None => break,
            }
        }
        out
    }

    /// Depth of `id` (root = 0); `None` if missing, or a cycle / missing
    /// parent prevents reaching a root.
    pub fn depth(&self, id: ObjectId) -> Option<usize> {
        let mut seen: HashSet<ObjectId> = HashSet::new();
        let mut cur = self.get(id)?;
        let mut depth = 0usize;
        loop {
            if !seen.insert(cur.id) {
                return None;
            }
            match cur.parent {
                None => return Some(depth),
                Some(pid) => {
                    cur = self.get(pid)?;
                    depth += 1;
                }
            }
        }
    }

    /// First object with exactly this name (names need not be unique; ids
    /// are the identity).
    pub fn find_by_name(&self, name: &str) -> Option<&SceneObject> {
        self.objects.iter().find(|o| o.name == name)
    }

    pub fn find_all_by_name(&self, name: &str) -> Vec<&SceneObject> {
        self.objects.iter().filter(|o| o.name == name).collect()
    }

    /// World-space matrix: ancestors' local matrices composed root-first.
    /// `None` if the object is missing or its parent chain is broken/cyclic.
    pub fn world_matrix(&self, id: ObjectId) -> Option<Mat4> {
        let mut chain: Vec<&SceneObject> = Vec::new();
        let mut seen: HashSet<ObjectId> = HashSet::new();
        let mut cur = self.get(id)?;
        loop {
            if !seen.insert(cur.id) {
                return None;
            }
            chain.push(cur);
            match cur.parent {
                None => break,
                Some(pid) => cur = self.get(pid)?,
            }
        }
        let mut m = MAT4_IDENTITY;
        for obj in chain.iter().rev() {
            m = mat4_mul(&m, &obj.transform.to_matrix());
        }
        Some(m)
    }

    pub fn world_position(&self, id: ObjectId) -> Option<[f64; 3]> {
        self.world_matrix(id).map(|m| [m[0][3], m[1][3], m[2][3]])
    }

    pub fn effectively_visible(&self, id: ObjectId) -> bool {
        match self.get(id) {
            None => false,
            Some(o) => {
                o.visible
                    && self
                        .ancestors(id)
                        .iter()
                        .all(|a| self.get(*a).map(|p| p.visible).unwrap_or(false))
            }
        }
    }

    /// Paginated, filtered listing sorted by id ascending.
    /// `page` is zero-based; `page_size` is clamped to `1..=1000`.
    /// A page past the end returns empty `entries` with correct totals.
    pub fn manifest(&self, filter: &ManifestFilter, page: usize, page_size: usize) -> ManifestPage {
        let page_size = page_size.clamp(1, 1000);
        let needle = filter.name_contains.as_ref().map(|s| s.to_lowercase());
        let mut matched: Vec<&SceneObject> = self
            .objects
            .iter()
            .filter(|o| filter.kind.map(|k| o.kind == k).unwrap_or(true))
            .filter(|o| {
                needle
                    .as_ref()
                    .map(|n| o.name.to_lowercase().contains(n.as_str()))
                    .unwrap_or(true)
            })
            .filter(|o| !filter.visible_only || o.visible)
            .filter(|o| !filter.roots_only || o.parent.is_none())
            .collect();
        matched.sort_by_key(|o| o.id);
        let total = matched.len();
        let total_pages = total.div_ceil(page_size);
        let entries = matched
            .iter()
            .skip(page.saturating_mul(page_size))
            .take(page_size)
            .map(|o| ManifestEntry {
                id: o.id,
                name: o.name.clone(),
                kind: o.kind,
                parent: o.parent,
                depth: self.depth(o.id),
                visible: o.visible,
                child_count: self.children_of(o.id).len(),
            })
            .collect();
        ManifestPage { entries, total, page, page_size, total_pages }
    }

    pub fn inspect(&self, id: ObjectId) -> Result<ObjectInspect> {
        let object = self.get(id).cloned().ok_or(SceneError::NotFound(id))?;
        let world_matrix = self.world_matrix(id);
        Ok(ObjectInspect {
            children: self.children_of(id),
            ancestors: self.ancestors(id),
            descendant_count: self.descendants(id).len(),
            depth: self.depth(id),
            world_position: world_matrix.map(|m| [m[0][3], m[1][3], m[2][3]]),
            world_matrix,
            effectively_visible: self.effectively_visible(id),
            object,
        })
    }

    pub fn stats(&self) -> SceneStats {
        let by_kind = ObjectKind::ALL
            .iter()
            .map(|k| (*k, self.objects.iter().filter(|o| o.kind == *k).count()))
            .collect();
        SceneStats {
            total: self.objects.len(),
            roots: self.objects.iter().filter(|o| o.parent.is_none()).count(),
            visible: self.objects.iter().filter(|o| o.visible).count(),
            hidden: self.objects.iter().filter(|o| !o.visible).count(),
            by_kind,
        }
    }

    /// Structural validation. Normal mutations keep a scene valid by
    /// construction; this exists to audit scenes loaded with
    /// [`Scene::from_json_unchecked`] (or any future unchecked path).
    pub fn validate(&self) -> ValidationReport {
        let mut issues = Vec::new();
        let mut seen: HashSet<ObjectId> = HashSet::new();
        for o in &self.objects {
            if !seen.insert(o.id) {
                issues.push(ValidationIssue::DuplicateId(o.id));
            }
        }
        let ids: HashSet<ObjectId> = self.objects.iter().map(|o| o.id).collect();
        for o in &self.objects {
            if o.name.trim().is_empty() {
                issues.push(ValidationIssue::EmptyName(o.id));
            }
            match o.parent {
                Some(p) if p == o.id => issues.push(ValidationIssue::SelfParent(o.id)),
                Some(p) if !ids.contains(&p) => {
                    issues.push(ValidationIssue::MissingParent { id: o.id, parent: p })
                }
                _ => {}
            }
            if let Err(e) = o.transform.validate() {
                issues.push(ValidationIssue::InvalidTransform { id: o.id, reason: e.to_string() });
            }
            if let Some(m) = &o.material {
                if let Err(e) = m.validate() {
                    issues.push(ValidationIssue::InvalidMaterial {
                        id: o.id,
                        reason: e.to_string(),
                    });
                }
            }
            // Cycle: walking up from o revisits an id (self-parent already
            // reported separately, skip it here to avoid double-reporting).
            if o.parent != Some(o.id) {
                let mut chain: HashSet<ObjectId> = HashSet::from([o.id]);
                let mut cur = o.parent;
                while let Some(pid) = cur {
                    if !chain.insert(pid) {
                        issues.push(ValidationIssue::Cycle { id: o.id });
                        break;
                    }
                    cur = self.get(pid).and_then(|p| p.parent);
                }
            }
        }
        if let Some(max_id) = self.objects.iter().map(|o| o.id).max() {
            if self.next_id <= max_id {
                issues.push(ValidationIssue::NextIdTooLow { next_id: self.next_id, max_id });
            }
        }
        ValidationReport { issues }
    }
}

// ---------------------------------------------------------------------------
// JSON serialization (hand-written, pure std, exact roundtrip)
// ---------------------------------------------------------------------------

fn escape_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Shortest roundtrip representation; `Debug` for `f64` guarantees that
/// parsing the output reproduces the exact same bits.
fn fmt_f64(v: f64) -> String {
    debug_assert!(v.is_finite());
    format!("{v:?}")
}

fn fmt_f64_array<const N: usize>(a: &[f64; N]) -> String {
    let parts: Vec<String> = a.iter().map(|v| fmt_f64(*v)).collect();
    format!("[{}]", parts.join(","))
}

impl Scene {
    /// Serialize to the versioned JSON document:
    /// `{"format":"sculta-scene-x","version":1,"name":...,"next_id":...,
    ///   "revision":...,"objects":[...]}`.
    /// History/transaction state is runtime-only and not serialized.
    pub fn to_json(&self) -> String {
        let mut s = String::with_capacity(256 + self.objects.len() * 192);
        s.push_str("{\"format\":");
        escape_json_string(SCENE_FORMAT, &mut s);
        s.push_str(&format!(
            ",\"version\":{},\"name\":",
            SCENE_VERSION
        ));
        escape_json_string(&self.name, &mut s);
        s.push_str(&format!(
            ",\"next_id\":{},\"revision\":{},\"objects\":[",
            self.next_id, self.revision
        ));
        for (i, o) in self.objects.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!("{{\"id\":{},\"name\":", o.id));
            escape_json_string(&o.name, &mut s);
            s.push_str(",\"kind\":");
            escape_json_string(o.kind.as_str(), &mut s);
            match o.parent {
                Some(p) => s.push_str(&format!(",\"parent\":{p}")),
                None => s.push_str(",\"parent\":null"),
            }
            s.push_str(&format!(
                ",\"transform\":{{\"pos\":{},\"rot_euler_deg\":{},\"scale\":{}}}",
                fmt_f64_array(&o.transform.pos),
                fmt_f64_array(&o.transform.rot_euler_deg),
                fmt_f64_array(&o.transform.scale),
            ));
            match &o.material {
                Some(m) => {
                    s.push_str(",\"material\":{\"name\":");
                    escape_json_string(&m.name, &mut s);
                    s.push_str(&format!(
                        ",\"base_color\":{},\"metallic\":{},\"roughness\":{},\
                         \"emissive\":{},\"emissive_strength\":{}}}",
                        fmt_f64_array(&m.base_color),
                        fmt_f64(m.metallic),
                        fmt_f64(m.roughness),
                        fmt_f64_array(&m.emissive),
                        fmt_f64(m.emissive_strength),
                    ));
                }
                None => s.push_str(",\"material\":null"),
            }
            s.push_str(&format!(",\"visible\":{}", o.visible));
            match &o.source {
                Some(src) => {
                    s.push_str(",\"source\":");
                    escape_json_string(src, &mut s);
                }
                None => s.push_str(",\"source\":null"),
            }
            s.push('}');
        }
        s.push_str("]}");
        s
    }

    /// Parse a scene document and reject it if [`Scene::validate`] finds
    /// any issue (duplicate ids, missing parents, cycles, ...).
    pub fn from_json(text: &str) -> Result<Scene> {
        let scene = Self::from_json_unchecked(text)?;
        let report = scene.validate();
        if report.is_valid() {
            Ok(scene)
        } else {
            Err(SceneError::ValidationFailed(
                report.issues.iter().map(|i| i.to_string()).collect(),
            ))
        }
    }

    /// Parse a scene document without structural validation, so a broken
    /// document can be loaded and audited with [`Scene::validate`].
    /// Syntax, format tag, version and field types are still checked.
    pub fn from_json_unchecked(text: &str) -> Result<Scene> {
        let value = json::parse(text)?;
        let root = value.as_object().ok_or_else(|| json_err("root must be an object"))?;
        let format = get_str(root, "format")?;
        let version = get_u64(root, "version")?;
        if format != SCENE_FORMAT || version != SCENE_VERSION {
            return Err(SceneError::UnsupportedVersion { format, version });
        }
        let mut scene = Scene::new(get_str(root, "name")?);
        scene.next_id = get_u64(root, "next_id")?;
        scene.revision = get_u64(root, "revision")?;
        let objects = get(root, "objects")?
            .as_array()
            .ok_or_else(|| json_err("\"objects\" must be an array"))?;
        for item in objects {
            let o = item.as_object().ok_or_else(|| json_err("object entry must be an object"))?;
            let kind_str = get_str(o, "kind")?;
            let kind = ObjectKind::parse(&kind_str)
                .ok_or_else(|| json_err(&format!("unknown kind {kind_str:?}")))?;
            let parent = match get(o, "parent")? {
                json::Value::Null => None,
                v => Some(
                    v.as_u64().ok_or_else(|| json_err("\"parent\" must be an id or null"))?,
                ),
            };
            let t = get(o, "transform")?
                .as_object()
                .ok_or_else(|| json_err("\"transform\" must be an object"))?;
            let transform = Transform {
                pos: get_f64_array(t, "pos")?,
                rot_euler_deg: get_f64_array(t, "rot_euler_deg")?,
                scale: get_f64_array(t, "scale")?,
            };
            let material = match get(o, "material")? {
                json::Value::Null => None,
                v => {
                    let m = v
                        .as_object()
                        .ok_or_else(|| json_err("\"material\" must be an object or null"))?;
                    Some(Material {
                        name: get_str(m, "name")?,
                        base_color: get_f64_array(m, "base_color")?,
                        metallic: get_f64(m, "metallic")?,
                        roughness: get_f64(m, "roughness")?,
                        emissive: get_f64_array(m, "emissive")?,
                        emissive_strength: get_f64(m, "emissive_strength")?,
                    })
                }
            };
            let visible = get(o, "visible")?
                .as_bool()
                .ok_or_else(|| json_err("\"visible\" must be a boolean"))?;
            let source = match get(o, "source")? {
                json::Value::Null => None,
                v => Some(
                    v.as_str()
                        .ok_or_else(|| json_err("\"source\" must be a string or null"))?
                        .to_string(),
                ),
            };
            scene.objects.push(SceneObject {
                id: get_u64(o, "id")?,
                name: get_str(o, "name")?,
                kind,
                parent,
                transform,
                material,
                visible,
                source,
            });
        }
        Ok(scene)
    }
}

fn json_err(msg: &str) -> SceneError {
    SceneError::Json(msg.to_string())
}

type JsonObject = [(String, json::Value)];

fn get<'a>(obj: &'a JsonObject, key: &str) -> Result<&'a json::Value> {
    obj.iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .ok_or_else(|| json_err(&format!("missing field \"{key}\"")))
}

fn get_str(obj: &JsonObject, key: &str) -> Result<String> {
    get(obj, key)?
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| json_err(&format!("\"{key}\" must be a string")))
}

fn get_u64(obj: &JsonObject, key: &str) -> Result<u64> {
    get(obj, key)?
        .as_u64()
        .ok_or_else(|| json_err(&format!("\"{key}\" must be a non-negative integer")))
}

fn get_f64(obj: &JsonObject, key: &str) -> Result<f64> {
    get(obj, key)?
        .as_f64()
        .ok_or_else(|| json_err(&format!("\"{key}\" must be a number")))
}

fn get_f64_array<const N: usize>(obj: &JsonObject, key: &str) -> Result<[f64; N]> {
    let arr = get(obj, key)?
        .as_array()
        .ok_or_else(|| json_err(&format!("\"{key}\" must be an array")))?;
    if arr.len() != N {
        return Err(json_err(&format!("\"{key}\" must have {N} numbers, got {}", arr.len())));
    }
    let mut out = [0.0; N];
    for (i, v) in arr.iter().enumerate() {
        out[i] = v.as_f64().ok_or_else(|| json_err(&format!("\"{key}[{i}]\" must be a number")))?;
    }
    Ok(out)
}

/// Minimal JSON parser. Numbers keep their raw text so `u64` ids above
/// 2^53 survive exactly (parsing through `f64` would lose bits).
mod json {
    use super::{json_err, Result};

    #[derive(Debug, Clone, PartialEq)]
    pub enum Value {
        Null,
        Bool(bool),
        Num(String),
        Str(String),
        Arr(Vec<Value>),
        Obj(Vec<(String, Value)>),
    }

    impl Value {
        pub fn as_object(&self) -> Option<&[(String, Value)]> {
            match self {
                Value::Obj(o) => Some(o),
                _ => None,
            }
        }
        pub fn as_array(&self) -> Option<&[Value]> {
            match self {
                Value::Arr(a) => Some(a),
                _ => None,
            }
        }
        pub fn as_str(&self) -> Option<&str> {
            match self {
                Value::Str(s) => Some(s),
                _ => None,
            }
        }
        pub fn as_bool(&self) -> Option<bool> {
            match self {
                Value::Bool(b) => Some(*b),
                _ => None,
            }
        }
        pub fn as_f64(&self) -> Option<f64> {
            match self {
                Value::Num(raw) => raw.parse::<f64>().ok().filter(|v| v.is_finite()),
                _ => None,
            }
        }
        pub fn as_u64(&self) -> Option<u64> {
            match self {
                // Accept "12" exactly; also "12.0" style integral values.
                Value::Num(raw) => raw.parse::<u64>().ok().or_else(|| {
                    let v: f64 = raw.parse().ok()?;
                    if v >= 0.0 && v.fract() == 0.0 && v <= u64::MAX as f64 {
                        Some(v as u64)
                    } else {
                        None
                    }
                }),
                _ => None,
            }
        }
    }

    const MAX_DEPTH: usize = 128;

    pub fn parse(text: &str) -> Result<Value> {
        let mut p = Parser { bytes: text.as_bytes(), pos: 0 };
        p.skip_ws();
        let value = p.value(0)?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(json_err(&format!("trailing characters at byte {}", p.pos)));
        }
        Ok(value)
    }

    struct Parser<'a> {
        bytes: &'a [u8],
        pos: usize,
    }

    impl<'a> Parser<'a> {
        fn skip_ws(&mut self) {
            while self.pos < self.bytes.len()
                && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
            {
                self.pos += 1;
            }
        }

        fn peek(&self) -> Result<u8> {
            self.bytes
                .get(self.pos)
                .copied()
                .ok_or_else(|| json_err("unexpected end of input"))
        }

        fn expect(&mut self, byte: u8) -> Result<()> {
            if self.peek()? == byte {
                self.pos += 1;
                Ok(())
            } else {
                Err(json_err(&format!("expected {:?} at byte {}", byte as char, self.pos)))
            }
        }

        fn value(&mut self, depth: usize) -> Result<Value> {
            if depth > MAX_DEPTH {
                return Err(json_err("nesting too deep"));
            }
            match self.peek()? {
                b'{' => {
                    self.pos += 1;
                    let mut obj = Vec::new();
                    self.skip_ws();
                    if self.peek()? == b'}' {
                        self.pos += 1;
                        return Ok(Value::Obj(obj));
                    }
                    loop {
                        self.skip_ws();
                        let key = match self.value(depth + 1)? {
                            Value::Str(s) => s,
                            _ => return Err(json_err("object key must be a string")),
                        };
                        self.skip_ws();
                        self.expect(b':')?;
                        self.skip_ws();
                        let val = self.value(depth + 1)?;
                        obj.push((key, val));
                        self.skip_ws();
                        match self.peek()? {
                            b',' => self.pos += 1,
                            b'}' => {
                                self.pos += 1;
                                return Ok(Value::Obj(obj));
                            }
                            _ => return Err(json_err("expected ',' or '}' in object")),
                        }
                    }
                }
                b'[' => {
                    self.pos += 1;
                    let mut arr = Vec::new();
                    self.skip_ws();
                    if self.peek()? == b']' {
                        self.pos += 1;
                        return Ok(Value::Arr(arr));
                    }
                    loop {
                        self.skip_ws();
                        arr.push(self.value(depth + 1)?);
                        self.skip_ws();
                        match self.peek()? {
                            b',' => self.pos += 1,
                            b']' => {
                                self.pos += 1;
                                return Ok(Value::Arr(arr));
                            }
                            _ => return Err(json_err("expected ',' or ']' in array")),
                        }
                    }
                }
                b'"' => Ok(Value::Str(self.string()?)),
                b't' => self.literal("true", Value::Bool(true)),
                b'f' => self.literal("false", Value::Bool(false)),
                b'n' => self.literal("null", Value::Null),
                b'-' | b'0'..=b'9' => self.number(),
                other => Err(json_err(&format!(
                    "unexpected character {:?} at byte {}",
                    other as char, self.pos
                ))),
            }
        }

        fn literal(&mut self, text: &str, value: Value) -> Result<Value> {
            if self.bytes[self.pos..].starts_with(text.as_bytes()) {
                self.pos += text.len();
                Ok(value)
            } else {
                Err(json_err(&format!("invalid literal at byte {}", self.pos)))
            }
        }

        fn number(&mut self) -> Result<Value> {
            let start = self.pos;
            while self.pos < self.bytes.len()
                && matches!(self.bytes[self.pos], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
            {
                self.pos += 1;
            }
            let raw = std::str::from_utf8(&self.bytes[start..self.pos])
                .map_err(|_| json_err("invalid number"))?;
            // Validate grammar via f64 parsing, but keep the raw text.
            match raw.parse::<f64>() {
                Ok(v) if v.is_finite() => Ok(Value::Num(raw.to_string())),
                _ => Err(json_err(&format!("invalid number {raw:?}"))),
            }
        }

        fn string(&mut self) -> Result<String> {
            self.expect(b'"')?;
            let mut out = String::new();
            loop {
                let byte = self.peek()?;
                match byte {
                    b'"' => {
                        self.pos += 1;
                        return Ok(out);
                    }
                    b'\\' => {
                        self.pos += 1;
                        let esc = self.peek()?;
                        self.pos += 1;
                        match esc {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'b' => out.push('\u{0008}'),
                            b'f' => out.push('\u{000C}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let hi = self.hex4()?;
                                if (0xD800..0xDC00).contains(&hi) {
                                    // High surrogate: expect a low one.
                                    if self.bytes[self.pos..].starts_with(b"\\u") {
                                        self.pos += 2;
                                        let lo = self.hex4()?;
                                        if (0xDC00..0xE000).contains(&lo) {
                                            let c = 0x10000
                                                + ((hi - 0xD800) << 10)
                                                + (lo - 0xDC00);
                                            out.push(
                                                char::from_u32(c)
                                                    .ok_or_else(|| json_err("bad surrogate pair"))?,
                                            );
                                        } else {
                                            return Err(json_err("bad low surrogate"));
                                        }
                                    } else {
                                        return Err(json_err("lone high surrogate"));
                                    }
                                } else {
                                    out.push(
                                        char::from_u32(hi)
                                            .ok_or_else(|| json_err("bad \\u escape"))?,
                                    );
                                }
                            }
                            _ => return Err(json_err("invalid escape")),
                        }
                    }
                    _ => {
                        // Copy one UTF-8 char verbatim.
                        let rest = std::str::from_utf8(&self.bytes[self.pos..])
                            .map_err(|_| json_err("invalid utf-8 in string"))?;
                        let c = rest.chars().next().ok_or_else(|| json_err("unterminated string"))?;
                        if (c as u32) < 0x20 {
                            return Err(json_err("control character in string"));
                        }
                        out.push(c);
                        self.pos += c.len_utf8();
                    }
                }
            }
        }

        fn hex4(&mut self) -> Result<u32> {
            if self.pos + 4 > self.bytes.len() {
                return Err(json_err("truncated \\u escape"));
            }
            let text = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
                .map_err(|_| json_err("bad \\u escape"))?;
            let value = u32::from_str_radix(text, 16)
                .map_err(|_| json_err("bad \\u escape"))?;
            self.pos += 4;
            Ok(value)
        }
    }
}

// ---------------------------------------------------------------------------
// CPU hardware capability report
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct HardwareReport {
    /// Logical CPU threads available to this process
    /// (`std::thread::available_parallelism`, fallback 1).
    pub cpu_threads: usize,
    pub mem_total_kb: Option<u64>,
    pub mem_available_kb: Option<u64>,
    /// Always `false`: SCULTA X core is CPU-only by design.
    pub gpu_available: bool,
    /// Always `"none"`, stated explicitly rather than omitted.
    pub gpu: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
}

impl HardwareReport {
    pub fn summary(&self) -> String {
        let mem = match (self.mem_total_kb, self.mem_available_kb) {
            (Some(total), Some(avail)) => {
                format!("mem_total={}MiB mem_available={}MiB", total / 1024, avail / 1024)
            }
            (Some(total), None) => format!("mem_total={}MiB mem_available=unknown", total / 1024),
            _ => "mem=unknown".to_string(),
        };
        format!(
            "cpu_threads={} {} gpu={} os={} arch={}",
            self.cpu_threads, mem, self.gpu, self.os, self.arch
        )
    }

    pub fn to_json(&self) -> String {
        let opt = |v: Option<u64>| v.map(|n| n.to_string()).unwrap_or_else(|| "null".into());
        format!(
            "{{\"cpu_threads\":{},\"mem_total_kb\":{},\"mem_available_kb\":{},\
             \"gpu_available\":{},\"gpu\":\"{}\",\"os\":\"{}\",\"arch\":\"{}\"}}",
            self.cpu_threads,
            opt(self.mem_total_kb),
            opt(self.mem_available_kb),
            self.gpu_available,
            self.gpu,
            self.os,
            self.arch
        )
    }
}

/// Parse `MemTotal` / `MemAvailable` (kB) out of `/proc/meminfo` content.
pub fn parse_meminfo(content: &str) -> (Option<u64>, Option<u64>) {
    let mut total = None;
    let mut available = None;
    for line in content.lines() {
        let mut parts = line.split_whitespace();
        match (parts.next(), parts.next()) {
            (Some("MemTotal:"), Some(v)) => total = v.parse().ok(),
            (Some("MemAvailable:"), Some(v)) => available = v.parse().ok(),
            _ => {}
        }
    }
    (total, available)
}

/// Report CPU capabilities of this machine. Memory comes from
/// `/proc/meminfo` on Linux and is `None` where that file is unavailable.
/// No GPU is probed or used: `gpu` is explicitly `"none"`.
pub fn hardware_report() -> HardwareReport {
    let cpu_threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let (mem_total_kb, mem_available_kb) = std::fs::read_to_string("/proc/meminfo")
        .map(|content| parse_meminfo(&content))
        .unwrap_or((None, None));
    HardwareReport {
        cpu_threads,
        mem_total_kb,
        mem_available_kb,
        gpu_available: false,
        gpu: "none",
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_scene() -> (Scene, ObjectId, ObjectId, ObjectId) {
        let mut s = Scene::new("level-1");
        let root = s.add_object("Root", ObjectKind::Empty).unwrap();
        let hero = s
            .add_spec(
                ObjectSpec::new("Hero", ObjectKind::Character)
                    .parent(root)
                    .transform(Transform {
                        pos: [1.5, -2.25, 3.0],
                        rot_euler_deg: [0.0, 90.0, 0.0],
                        scale: [1.0, 1.0, 1.0],
                    })
                    .material(Material {
                        name: "hero-skin".into(),
                        base_color: [0.8, 0.6, 0.4, 1.0],
                        metallic: 0.1,
                        roughness: 0.7,
                        emissive: [0.0, 0.0, 0.0],
                        emissive_strength: 0.0,
                    })
                    .source("hero.glb"),
            )
            .unwrap();
        let cam = s
            .add_spec(ObjectSpec::new("MainCam", ObjectKind::Camera).parent(root).visible(false))
            .unwrap();
        (s, root, hero, cam)
    }

    #[test]
    fn ids_are_stable_across_rename_and_never_reused() {
        let (mut s, _root, hero, _cam) = sample_scene();
        s.rename(hero, "بطل").unwrap();
        assert_eq!(s.get(hero).unwrap().name, "بطل");
        assert_eq!(s.find_by_name("بطل").unwrap().id, hero);
        // Removing then adding must not recycle the removed id.
        s.remove_object(hero, RemoveMode::Cascade).unwrap();
        let fresh = s.add_object("New", ObjectKind::Mesh).unwrap();
        assert_ne!(fresh, hero);
        assert!(fresh > hero);
    }

    #[test]
    fn hierarchy_queries() {
        let (mut s, root, hero, cam) = sample_scene();
        let sword = s.add_spec(ObjectSpec::new("Sword", ObjectKind::Mesh).parent(hero)).unwrap();
        assert_eq!(s.roots(), vec![root]);
        assert_eq!(s.children_of(root), vec![hero, cam]);
        assert_eq!(s.descendants(root).len(), 3);
        assert_eq!(s.ancestors(sword), vec![hero, root]);
        assert_eq!(s.depth(root), Some(0));
        assert_eq!(s.depth(sword), Some(2));
        assert_eq!(s.depth(9999), None);
        let stats = s.stats();
        assert_eq!(stats.total, 4);
        assert_eq!(stats.roots, 1);
        assert_eq!(stats.hidden, 1);
        assert!(stats.by_kind.contains(&(ObjectKind::Character, 1)));
    }

    #[test]
    fn reparenting_rejects_cycles_self_and_missing() {
        let (mut s, root, hero, _cam) = sample_scene();
        assert_eq!(s.set_parent(root, Some(hero)), Err(SceneError::Cycle { id: root, parent: hero }));
        assert_eq!(s.set_parent(hero, Some(hero)), Err(SceneError::SelfParent(hero)));
        assert_eq!(s.set_parent(hero, Some(4242)), Err(SceneError::ParentNotFound(4242)));
        assert_eq!(s.set_parent(4242, None), Err(SceneError::NotFound(4242)));
        // Failed mutations do not bump the revision.
        let rev = s.revision();
        let _ = s.set_parent(root, Some(hero));
        assert_eq!(s.revision(), rev);
        s.set_parent(hero, None).unwrap();
        assert!(s.roots().contains(&hero));
    }

    #[test]
    fn invalid_inputs_are_rejected() {
        let mut s = Scene::new("x");
        assert_eq!(s.add_object("  ", ObjectKind::Mesh), Err(SceneError::EmptyName));
        let a = s.add_object("a", ObjectKind::Mesh).unwrap();
        let bad_t = Transform { scale: [0.0, 1.0, 1.0], ..Transform::default() };
        assert!(matches!(s.set_transform(a, bad_t), Err(SceneError::InvalidTransform(_))));
        let nan_t = Transform { pos: [f64::NAN, 0.0, 0.0], ..Transform::default() };
        assert!(matches!(s.set_transform(a, nan_t), Err(SceneError::InvalidTransform(_))));
        let bad_m = Material { roughness: 2.0, ..Material::default() };
        assert!(matches!(s.set_material(a, Some(bad_m)), Err(SceneError::InvalidMaterial(_))));
        assert_eq!(
            s.add_spec(ObjectSpec::new("b", ObjectKind::Mesh).parent(777)),
            Err(SceneError::ParentNotFound(777))
        );
    }

    #[test]
    fn remove_modes() {
        // Cascade removes the subtree.
        let (mut s, root, hero, _cam) = sample_scene();
        let removed = s.remove_object(root, RemoveMode::Cascade).unwrap();
        assert_eq!(removed.len(), 3);
        assert!(s.is_empty());
        let _ = hero;
        // ReparentToParent lifts children.
        let (mut s, root, hero, cam) = sample_scene();
        s.remove_object(root, RemoveMode::ReparentToParent).unwrap();
        assert_eq!(s.get(hero).unwrap().parent, None);
        assert_eq!(s.get(cam).unwrap().parent, None);
        // DetachToRoot from a middle node.
        let (mut s, root, hero, _cam) = sample_scene();
        let sword = s.add_spec(ObjectSpec::new("Sword", ObjectKind::Mesh).parent(hero)).unwrap();
        s.remove_object(hero, RemoveMode::DetachToRoot).unwrap();
        assert_eq!(s.get(sword).unwrap().parent, None);
        assert!(s.contains(root));
        assert_eq!(s.remove_object(999, RemoveMode::Cascade), Err(SceneError::NotFound(999)));
    }

    #[test]
    fn duplicate_subtree_gets_fresh_ids() {
        let (mut s, root, hero, _cam) = sample_scene();
        let sword = s.add_spec(ObjectSpec::new("Sword", ObjectKind::Mesh).parent(hero)).unwrap();
        let copy = s.duplicate_object(hero).unwrap();
        assert_ne!(copy, hero);
        assert_eq!(s.get(copy).unwrap().parent, Some(root));
        assert_eq!(s.get(copy).unwrap().name, "Hero");
        let copy_children = s.children_of(copy);
        assert_eq!(copy_children.len(), 1);
        assert_ne!(copy_children[0], sword);
        assert_eq!(s.get(copy_children[0]).unwrap().name, "Sword");
        assert!(s.validate().is_valid());
    }

    #[test]
    fn world_transform_composes_parents() {
        let mut s = Scene::new("w");
        let parent = s
            .add_spec(
                ObjectSpec::new("p", ObjectKind::Empty).transform(Transform {
                    pos: [10.0, 0.0, 0.0],
                    rot_euler_deg: [0.0, 0.0, 90.0], // +90° about Z: X -> Y
                    scale: [2.0, 2.0, 2.0],
                }),
            )
            .unwrap();
        let child = s
            .add_spec(
                ObjectSpec::new("c", ObjectKind::Mesh)
                    .parent(parent)
                    .transform(Transform::at([1.0, 0.0, 0.0])),
            )
            .unwrap();
        let pos = s.world_position(child).unwrap();
        // child offset (1,0,0) scaled x2 then rotated to +Y, plus parent pos.
        assert!((pos[0] - 10.0).abs() < 1e-9, "{pos:?}");
        assert!((pos[1] - 2.0).abs() < 1e-9, "{pos:?}");
        assert!(pos[2].abs() < 1e-9, "{pos:?}");
        assert_eq!(s.world_position(999), None);
    }

    #[test]
    fn effective_visibility_inherits() {
        let (mut s, root, hero, cam) = sample_scene();
        assert!(s.effectively_visible(hero));
        assert!(!s.effectively_visible(cam)); // own flag off
        s.set_visibility(root, false).unwrap();
        assert!(!s.effectively_visible(hero)); // ancestor off
        assert!(!s.effectively_visible(999));
    }

    #[test]
    fn json_roundtrip_is_exact() {
        let (mut s, _root, hero, _cam) = sample_scene();
        // Tricky name + tricky floats.
        s.rename(hero, "بطل \"الأول\"\n\\path\t€").unwrap();
        s.set_transform(
            hero,
            Transform {
                pos: [0.1, -1.0 / 3.0, 1.0e15],
                rot_euler_deg: [12.345678901234567, -0.0, 359.999],
                scale: [1.0e-7, 2.5, 1.0],
            },
        )
        .unwrap();
        let text = s.to_json();
        let back = Scene::from_json(&text).unwrap();
        assert_eq!(back.name(), s.name());
        assert_eq!(back.revision(), s.revision());
        assert_eq!(back.objects(), s.objects());
        // Serializing the loaded scene reproduces the document byte-for-byte.
        assert_eq!(back.to_json(), text);
        // Ids continue above the loaded maximum.
        let mut back = back;
        let fresh = back.add_object("after-load", ObjectKind::Light).unwrap();
        assert!(s.objects().iter().all(|o| o.id != fresh));
    }

    #[test]
    fn json_rejects_bad_documents() {
        assert!(matches!(Scene::from_json("not json"), Err(SceneError::Json(_))));
        assert!(matches!(Scene::from_json("{}"), Err(SceneError::Json(_))));
        let wrong_version = r#"{"format":"sculta-scene-x","version":99,"name":"x","next_id":1,"revision":0,"objects":[]}"#;
        assert!(matches!(
            Scene::from_json(wrong_version),
            Err(SceneError::UnsupportedVersion { version: 99, .. })
        ));
        let wrong_format = r#"{"format":"other","version":1,"name":"x","next_id":1,"revision":0,"objects":[]}"#;
        assert!(matches!(Scene::from_json(wrong_format), Err(SceneError::UnsupportedVersion { .. })));
        let trailing = r#"{"format":"sculta-scene-x","version":1,"name":"x","next_id":1,"revision":0,"objects":[]} junk"#;
        assert!(matches!(Scene::from_json(trailing), Err(SceneError::Json(_))));
        let bad_kind = r#"{"format":"sculta-scene-x","version":1,"name":"x","next_id":2,"revision":0,"objects":[{"id":1,"name":"a","kind":"banana","parent":null,"transform":{"pos":[0,0,0],"rot_euler_deg":[0,0,0],"scale":[1,1,1]},"material":null,"visible":true,"source":null}]}"#;
        assert!(matches!(Scene::from_json(bad_kind), Err(SceneError::Json(_))));
        // Pretty-printed input with whitespace and \u escapes parses fine.
        let pretty = "{\n \"format\": \"sculta-scene-x\", \"version\": 1, \"name\": \"\\u0628\\u0637\\u0644\",\n \"next_id\": 1, \"revision\": 7, \"objects\": [] }";
        let s = Scene::from_json(pretty).unwrap();
        assert_eq!(s.name(), "بطل");
        assert_eq!(s.revision(), 7);
    }

    #[test]
    fn validate_detects_broken_documents() {
        // Duplicate id + missing parent + cycle + next_id too low.
        let broken = r#"{"format":"sculta-scene-x","version":1,"name":"b","next_id":2,"revision":0,"objects":[
          {"id":1,"name":"a","kind":"mesh","parent":3,"transform":{"pos":[0,0,0],"rot_euler_deg":[0,0,0],"scale":[1,1,1]},"material":null,"visible":true,"source":null},
          {"id":1,"name":"dup","kind":"mesh","parent":null,"transform":{"pos":[0,0,0],"rot_euler_deg":[0,0,0],"scale":[1,1,1]},"material":null,"visible":true,"source":null},
          {"id":3,"name":"c","kind":"mesh","parent":1,"transform":{"pos":[0,0,0],"rot_euler_deg":[0,0,0],"scale":[0,1,1]},"material":null,"visible":true,"source":null},
          {"id":4,"name":"d","kind":"mesh","parent":99,"transform":{"pos":[0,0,0],"rot_euler_deg":[0,0,0],"scale":[1,1,1]},"material":null,"visible":true,"source":null}
        ]}"#;
        // Strict load refuses it...
        assert!(matches!(Scene::from_json(broken), Err(SceneError::ValidationFailed(_))));
        // ...unchecked load lets validate() report every problem class.
        let s = Scene::from_json_unchecked(broken).unwrap();
        let report = s.validate();
        assert!(!report.is_valid());
        assert!(report.issues.contains(&ValidationIssue::DuplicateId(1)), "{:?}", report.issues);
        assert!(
            report.issues.contains(&ValidationIssue::MissingParent { id: 4, parent: 99 }),
            "{:?}",
            report.issues
        );
        assert!(
            report.issues.iter().any(|i| matches!(i, ValidationIssue::Cycle { .. })),
            "{:?}",
            report.issues
        );
        assert!(
            report.issues.iter().any(|i| matches!(i, ValidationIssue::NextIdTooLow { .. })),
            "{:?}",
            report.issues
        );
        assert!(
            report.issues.iter().any(|i| matches!(i, ValidationIssue::InvalidTransform { id: 3, .. })),
            "{:?}",
            report.issues
        );
        // Depth/world queries stay safe (no hang) on cyclic data.
        assert_eq!(s.depth(1), None);
        assert_eq!(s.world_matrix(1), None);
        // Adding to a scene whose next_id is too low skips existing ids.
        let mut s = s;
        let fresh = s.add_object("fresh", ObjectKind::Empty).unwrap();
        assert!(![1, 3, 4].contains(&fresh));
    }

    #[test]
    fn transactions_commit_as_one_undo_step() {
        let (mut s, _root, hero, _cam) = sample_scene();
        let rev0 = s.revision();
        s.begin_transaction().unwrap();
        assert!(s.in_transaction());
        assert_eq!(s.begin_transaction(), Err(SceneError::TransactionAlreadyOpen));
        assert_eq!(s.undo(), Err(SceneError::TransactionOpen));
        s.rename(hero, "Renamed").unwrap();
        let extra = s.add_object("Extra", ObjectKind::Light).unwrap();
        // No revision bump until commit.
        assert_eq!(s.revision(), rev0);
        assert!(s.commit_transaction().unwrap());
        assert_eq!(s.revision(), rev0 + 1);
        assert_eq!(s.commit_transaction(), Err(SceneError::NoTransactionOpen));
        // One undo reverts the whole transaction.
        s.undo().unwrap();
        assert_eq!(s.get(hero).unwrap().name, "Hero");
        assert!(!s.contains(extra));
        s.redo().unwrap();
        assert_eq!(s.get(hero).unwrap().name, "Renamed");
        assert!(s.contains(extra));
    }

    #[test]
    fn transaction_rollback_and_empty_commit() {
        let (mut s, _root, hero, _cam) = sample_scene();
        let rev0 = s.revision();
        // Empty transaction: commit reports no change, no revision bump.
        s.begin_transaction().unwrap();
        assert!(!s.commit_transaction().unwrap());
        assert_eq!(s.revision(), rev0);
        // Rollback discards changes.
        s.begin_transaction().unwrap();
        s.rename(hero, "Nope").unwrap();
        s.remove_object(hero, RemoveMode::Cascade).unwrap();
        assert!(!s.contains(hero));
        assert!(s.rollback_transaction().unwrap());
        assert_eq!(s.get(hero).unwrap().name, "Hero");
        assert_eq!(s.revision(), rev0 + 1);
        assert_eq!(s.rollback_transaction(), Err(SceneError::NoTransactionOpen));
    }

    #[test]
    fn undo_redo_and_revision_monotonicity() {
        let mut s = Scene::new("u");
        assert_eq!(s.undo(), Err(SceneError::NothingToUndo));
        assert_eq!(s.redo(), Err(SceneError::NothingToRedo));
        let a = s.add_object("a", ObjectKind::Mesh).unwrap();
        s.rename(a, "a2").unwrap();
        let rev = s.revision();
        s.undo().unwrap();
        assert_eq!(s.get(a).unwrap().name, "a");
        assert!(s.revision() > rev);
        s.undo().unwrap();
        assert!(s.is_empty());
        assert!(!s.can_undo());
        s.redo().unwrap();
        s.redo().unwrap();
        assert_eq!(s.get(a).unwrap().name, "a2");
        // A fresh mutation clears the redo stack.
        s.undo().unwrap();
        assert!(s.can_redo());
        s.add_object("b", ObjectKind::Mesh).unwrap();
        assert!(!s.can_redo());
        // Ids are not reused even though undo rewound the scene.
        let mut s2 = Scene::new("u2");
        let first = s2.add_object("x", ObjectKind::Mesh).unwrap();
        s2.undo().unwrap();
        let second = s2.add_object("y", ObjectKind::Mesh).unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn manifest_pagination_and_filters() {
        let mut s = Scene::new("m");
        for i in 0..25 {
            let kind = if i % 5 == 0 { ObjectKind::Light } else { ObjectKind::Mesh };
            s.add_spec(
                ObjectSpec::new(format!("Prop-{i:02}"), kind).visible(i % 2 == 0),
            )
            .unwrap();
        }
        let all = ManifestFilter::default();
        let page0 = s.manifest(&all, 0, 10);
        assert_eq!(page0.total, 25);
        assert_eq!(page0.total_pages, 3);
        assert_eq!(page0.entries.len(), 10);
        assert_eq!(page0.entries[0].name, "Prop-00");
        let page2 = s.manifest(&all, 2, 10);
        assert_eq!(page2.entries.len(), 5);
        let past_end = s.manifest(&all, 99, 10);
        assert!(past_end.entries.is_empty());
        assert_eq!(past_end.total, 25);
        // page_size clamps instead of panicking / dividing by zero.
        assert_eq!(s.manifest(&all, 0, 0).page_size, 1);
        assert_eq!(s.manifest(&all, 0, 5000).page_size, 1000);
        // Kind filter.
        let lights = ManifestFilter { kind: Some(ObjectKind::Light), ..Default::default() };
        assert_eq!(s.manifest(&lights, 0, 100).total, 5);
        // Name filter is a case-insensitive substring.
        let named = ManifestFilter { name_contains: Some("prop-1".into()), ..Default::default() };
        assert_eq!(s.manifest(&named, 0, 100).total, 10); // Prop-10..Prop-19
        // Visible-only + roots-only combine.
        let vis_roots =
            ManifestFilter { visible_only: true, roots_only: true, ..Default::default() };
        assert_eq!(s.manifest(&vis_roots, 0, 100).total, 13);
        // Entries carry depth/child_count.
        let (s2, root, _hero, _cam) = sample_scene();
        let page = s2.manifest(&ManifestFilter::default(), 0, 100);
        let root_entry = page.entries.iter().find(|e| e.id == root).unwrap();
        assert_eq!(root_entry.depth, Some(0));
        assert_eq!(root_entry.child_count, 2);
    }

    #[test]
    fn inspect_reports_full_detail() {
        let (mut s, root, hero, _cam) = sample_scene();
        let sword = s.add_spec(ObjectSpec::new("Sword", ObjectKind::Mesh).parent(hero)).unwrap();
        let info = s.inspect(hero).unwrap();
        assert_eq!(info.object.name, "Hero");
        assert_eq!(info.children, vec![sword]);
        assert_eq!(info.ancestors, vec![root]);
        assert_eq!(info.descendant_count, 1);
        assert_eq!(info.depth, Some(1));
        assert_eq!(info.world_position, Some([1.5, -2.25, 3.0]));
        assert!(info.effectively_visible);
        assert_eq!(s.inspect(12345), Err(SceneError::NotFound(12345)));
    }

    #[test]
    fn hardware_report_is_cpu_only() {
        let report = hardware_report();
        assert!(report.cpu_threads >= 1);
        assert!(!report.gpu_available);
        assert_eq!(report.gpu, "none");
        assert!(report.summary().contains("gpu=none"));
        assert!(report.to_json().contains("\"gpu\":\"none\""));
        // On Linux /proc/meminfo should yield real numbers.
        #[cfg(target_os = "linux")]
        {
            assert!(report.mem_total_kb.unwrap_or(0) > 0);
            assert!(report.mem_available_kb.unwrap_or(0) > 0);
        }
        let (total, avail) =
            parse_meminfo("MemTotal:       16384000 kB\nMemFree: 100 kB\nMemAvailable:   8192000 kB\n");
        assert_eq!(total, Some(16_384_000));
        assert_eq!(avail, Some(8_192_000));
        assert_eq!(parse_meminfo("garbage"), (None, None));
    }

    #[test]
    fn kind_strings_roundtrip() {
        for kind in ObjectKind::ALL {
            assert_eq!(ObjectKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ObjectKind::parse("banana"), None);
    }

    #[test]
    fn history_is_capped() {
        let mut s = Scene::new("cap");
        for i in 0..(MAX_HISTORY + 50) {
            s.add_object(format!("o{i}"), ObjectKind::Empty).unwrap();
        }
        let mut undos = 0;
        while s.undo().is_ok() {
            undos += 1;
        }
        assert_eq!(undos, MAX_HISTORY);
    }
}
