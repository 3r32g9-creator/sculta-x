//! SCULTA X production + agent layer (`production_x`), Phase 7+8.
//!
//! A self-contained, pure-`std` module (no external crates, no process
//! execution, no filesystem or network access) covering:
//!
//! * **Production project** — productions / sequences / shots with stable
//!   `u64` ids (never reused within a project's lifetime), shot durations
//!   and per-shot cameras, ordering, cumulative timing and validation.
//! * **Assembly timeline** — video / audio / subtitle tracks and clips,
//!   trim (head/tail), split, move, ripple delete, speed, transitions
//!   between adjacent clips, and synchronisation checks/alignment.
//! * **Export assembly plan** — a pure-data plan (ordered steps + an
//!   `ffmpeg` argv + `filter_complex` graph + generated SRT text) that
//!   merges rendered frame sequences / video clips, audio clips and
//!   subtitles. This module never spawns `ffmpeg`; executing the plan is
//!   the caller's job (CLI/MCP layer), so plans are inspectable and
//!   testable byte-for-byte.
//! * **Asset library** — assets with tags, categories and free-form
//!   metadata, token search, filtering/pagination, duplicate detection,
//!   and licence verification against a small known-licence table.
//! * **Capability registry** — supported operations with descriptive
//!   input/output field schemas and numeric limits, plus limit checking.
//! * **Replayable workflows** — named, versioned step lists over
//!   capabilities with declared parameters; instantiating a workflow
//!   with parameter values yields a deterministic run plan with a
//!   content fingerprint (same inputs ⇒ same fingerprint).
//! * **Long jobs** — a cooperative job queue: state machine
//!   (queued/running/paused/succeeded/failed/cancelled), monotonic
//!   progress, and cancellation (immediate for queued jobs, a flag the
//!   worker polls for running jobs). No threads are spawned here.
//! * **Bounded self-correction** — an attempt loop with a hard cap,
//!   a target score, a no-improvement patience, and a before/after
//!   record for every attempt.
//!
//! CPU-only by construction. Integration note: intentionally not wired
//! into `lib.rs` yet; the coordinator adds `pub mod production_x;`.
//! Compiles and tests standalone: `rustc --edition=2021 --test`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

// ---------------------------------------------------------------------------
// Ids, constants, errors
// ---------------------------------------------------------------------------

pub type ProductionId = u64;
pub type SequenceId = u64;
pub type ShotId = u64;
pub type TrackId = u64;
pub type ClipId = u64;
pub type TransitionId = u64;
pub type AssetId = u64;
pub type WorkflowId = u64;
pub type JobId = u64;

/// Hard upper bound for self-correction attempts, regardless of policy.
pub const MAX_CORRECTION_ATTEMPTS: u32 = 16;
/// Tolerance (seconds) for adjacency/overlap decisions.
pub const EPS_S: f64 = 1e-6;

#[derive(Debug, Clone, PartialEq)]
pub enum ProdError {
    NotFound { what: &'static str, id: u64 },
    EmptyName(&'static str),
    InvalidDuration(f64),
    InvalidFps(u32),
    InvalidSize { width: u32, height: u32 },
    InvalidCamera(String),
    InvalidTime(f64),
    InvalidSpeed(f64),
    InvalidGain(f64),
    Overlap { track: TrackId, clip: ClipId, other: ClipId },
    WrongTrackKind { track: TrackId, expected: &'static str },
    NotAdjacent { from: ClipId, to: ClipId },
    TransitionTooLong { duration_s: f64, max_s: f64 },
    SplitOutsideClip { clip: ClipId, at_s: f64 },
    SourceTooShort { clip: ClipId, needed_s: f64, available_s: f64 },
    DuplicateCapability(String),
    UnknownCapability(String),
    MissingParameter(String),
    UnknownParameter(String),
    InvalidJobTransition { job: JobId, from: &'static str, action: &'static str },
    InvalidPolicy(String),
    EmptyTimeline,
    NoVideoTrack,
}

impl fmt::Display for ProdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProdError::NotFound { what, id } => write!(f, "{what} {id} not found"),
            ProdError::EmptyName(what) => write!(f, "{what} name must not be empty"),
            ProdError::InvalidDuration(d) => write!(f, "invalid duration {d} (must be finite, > 0)"),
            ProdError::InvalidFps(fps) => write!(f, "invalid fps {fps} (1..=240)"),
            ProdError::InvalidSize { width, height } => {
                write!(f, "invalid size {width}x{height} (16..=8192 per side)")
            }
            ProdError::InvalidCamera(m) => write!(f, "invalid camera: {m}"),
            ProdError::InvalidTime(t) => write!(f, "invalid time {t} (must be finite, >= 0)"),
            ProdError::InvalidSpeed(s) => write!(f, "invalid speed {s} (0.05..=20)"),
            ProdError::InvalidGain(g) => write!(f, "invalid gain {g} dB (-60..=24)"),
            ProdError::Overlap { track, clip, other } => {
                write!(f, "clip {clip} would overlap clip {other} on track {track}")
            }
            ProdError::WrongTrackKind { track, expected } => {
                write!(f, "track {track} is not a {expected} track")
            }
            ProdError::NotAdjacent { from, to } => {
                write!(f, "clips {from} and {to} are not adjacent on the same track")
            }
            ProdError::TransitionTooLong { duration_s, max_s } => {
                write!(f, "transition {duration_s}s exceeds max {max_s}s")
            }
            ProdError::SplitOutsideClip { clip, at_s } => {
                write!(f, "split point {at_s}s is not strictly inside clip {clip}")
            }
            ProdError::SourceTooShort { clip, needed_s, available_s } => write!(
                f,
                "clip {clip} needs {needed_s}s of source, only {available_s}s available"
            ),
            ProdError::DuplicateCapability(n) => write!(f, "capability '{n}' already registered"),
            ProdError::UnknownCapability(n) => write!(f, "unknown capability '{n}'"),
            ProdError::MissingParameter(n) => write!(f, "missing required parameter '{n}'"),
            ProdError::UnknownParameter(n) => write!(f, "unknown parameter '{n}'"),
            ProdError::InvalidJobTransition { job, from, action } => {
                write!(f, "job {job} in state {from} cannot {action}")
            }
            ProdError::InvalidPolicy(m) => write!(f, "invalid correction policy: {m}"),
            ProdError::EmptyTimeline => write!(f, "timeline has no clips"),
            ProdError::NoVideoTrack => write!(f, "timeline has no video track with clips"),
        }
    }
}

impl std::error::Error for ProdError {}

pub type ProdResult<T> = Result<T, ProdError>;

fn check_name(what: &'static str, name: &str) -> ProdResult<()> {
    if name.trim().is_empty() {
        Err(ProdError::EmptyName(what))
    } else {
        Ok(())
    }
}
fn check_duration(d: f64) -> ProdResult<()> {
    if d.is_finite() && d > 0.0 {
        Ok(())
    } else {
        Err(ProdError::InvalidDuration(d))
    }
}
fn check_time(t: f64) -> ProdResult<()> {
    if t.is_finite() && t >= 0.0 {
        Ok(())
    } else {
        Err(ProdError::InvalidTime(t))
    }
}

/// FNV-1a 64-bit hash, hex-encoded. Used for workflow fingerprints and
/// correction state summaries (identity, not security).
pub fn fingerprint(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Minimal JSON string escaping (for descriptive schema output).
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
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
    out
}

/// POSIX shell quoting for a human-readable command preview. The argv
/// vector in a plan is authoritative; this is display only.
pub fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=,%@+[]".contains(c))
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

// ---------------------------------------------------------------------------
// Production project: productions / sequences / shots / cameras
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct CameraSpec {
    pub name: String,
    pub position: [f64; 3],
    pub target: [f64; 3],
    /// Vertical field of view in degrees.
    pub fov_deg: f64,
}

impl CameraSpec {
    pub fn new(name: &str, position: [f64; 3], target: [f64; 3], fov_deg: f64) -> ProdResult<Self> {
        check_name("camera", name)?;
        if position.iter().chain(target.iter()).any(|v| !v.is_finite()) {
            return Err(ProdError::InvalidCamera("non-finite position/target".into()));
        }
        if position == target {
            return Err(ProdError::InvalidCamera("position equals target".into()));
        }
        if !(1.0..=179.0).contains(&fov_deg) {
            return Err(ProdError::InvalidCamera(format!("fov {fov_deg} outside 1..=179")));
        }
        Ok(Self { name: name.to_string(), position, target, fov_deg })
    }
    /// Approximate focal length (mm) for a 24 mm-high sensor.
    pub fn focal_mm(&self) -> f64 {
        12.0 / (self.fov_deg.to_radians() / 2.0).tan()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotStatus {
    Planned,
    Blocked,
    Rendered,
    Approved,
}

impl ShotStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ShotStatus::Planned => "planned",
            ShotStatus::Blocked => "blocked",
            ShotStatus::Rendered => "rendered",
            ShotStatus::Approved => "approved",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shot {
    pub id: ShotId,
    pub sequence_id: SequenceId,
    pub name: String,
    pub duration_s: f64,
    pub camera: CameraSpec,
    /// Scene/animation document this shot renders from, if known
    /// (e.g. an `anim.json` path for `sculta anim`).
    pub scene_ref: Option<String>,
    pub status: ShotStatus,
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sequence {
    pub id: SequenceId,
    pub production_id: ProductionId,
    pub name: String,
    /// Ordered shot ids; the order is the edit order.
    pub shot_ids: Vec<ShotId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Production {
    pub id: ProductionId,
    pub name: String,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub sequence_ids: Vec<SequenceId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectIssue {
    pub severity: &'static str, // "error" | "warning"
    pub message: String,
}

/// A production project. Ids start at 1, are stable across renames and
/// reordering, and are never reused after removal.
#[derive(Debug, Clone, Default)]
pub struct Project {
    productions: BTreeMap<ProductionId, Production>,
    sequences: BTreeMap<SequenceId, Sequence>,
    shots: BTreeMap<ShotId, Shot>,
    next_production: u64,
    next_sequence: u64,
    next_shot: u64,
    revision: u64,
}

impl Project {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn add_production(
        &mut self,
        name: &str,
        fps: u32,
        width: u32,
        height: u32,
    ) -> ProdResult<ProductionId> {
        check_name("production", name)?;
        if !(1..=240).contains(&fps) {
            return Err(ProdError::InvalidFps(fps));
        }
        if !(16..=8192).contains(&width) || !(16..=8192).contains(&height) {
            return Err(ProdError::InvalidSize { width, height });
        }
        self.next_production += 1;
        let id = self.next_production;
        self.productions.insert(
            id,
            Production { id, name: name.to_string(), fps, width, height, sequence_ids: Vec::new() },
        );
        self.revision += 1;
        Ok(id)
    }

    pub fn add_sequence(&mut self, production: ProductionId, name: &str) -> ProdResult<SequenceId> {
        check_name("sequence", name)?;
        if !self.productions.contains_key(&production) {
            return Err(ProdError::NotFound { what: "production", id: production });
        }
        self.next_sequence += 1;
        let id = self.next_sequence;
        self.sequences.insert(
            id,
            Sequence { id, production_id: production, name: name.to_string(), shot_ids: Vec::new() },
        );
        self.productions.get_mut(&production).unwrap().sequence_ids.push(id);
        self.revision += 1;
        Ok(id)
    }

    pub fn add_shot(
        &mut self,
        sequence: SequenceId,
        name: &str,
        duration_s: f64,
        camera: CameraSpec,
    ) -> ProdResult<ShotId> {
        check_name("shot", name)?;
        check_duration(duration_s)?;
        if !self.sequences.contains_key(&sequence) {
            return Err(ProdError::NotFound { what: "sequence", id: sequence });
        }
        self.next_shot += 1;
        let id = self.next_shot;
        self.shots.insert(
            id,
            Shot {
                id,
                sequence_id: sequence,
                name: name.to_string(),
                duration_s,
                camera,
                scene_ref: None,
                status: ShotStatus::Planned,
                notes: String::new(),
            },
        );
        self.sequences.get_mut(&sequence).unwrap().shot_ids.push(id);
        self.revision += 1;
        Ok(id)
    }

    pub fn production(&self, id: ProductionId) -> ProdResult<&Production> {
        self.productions.get(&id).ok_or(ProdError::NotFound { what: "production", id })
    }
    pub fn sequence(&self, id: SequenceId) -> ProdResult<&Sequence> {
        self.sequences.get(&id).ok_or(ProdError::NotFound { what: "sequence", id })
    }
    pub fn shot(&self, id: ShotId) -> ProdResult<&Shot> {
        self.shots.get(&id).ok_or(ProdError::NotFound { what: "shot", id })
    }
    pub fn shot_mut(&mut self, id: ShotId) -> ProdResult<&mut Shot> {
        self.revision += 1;
        self.shots.get_mut(&id).ok_or(ProdError::NotFound { what: "shot", id })
    }

    /// Remove a shot from its sequence. The id is retired, never reused.
    pub fn remove_shot(&mut self, id: ShotId) -> ProdResult<Shot> {
        let shot = self
            .shots
            .remove(&id)
            .ok_or(ProdError::NotFound { what: "shot", id })?;
        if let Some(seq) = self.sequences.get_mut(&shot.sequence_id) {
            seq.shot_ids.retain(|s| *s != id);
        }
        self.revision += 1;
        Ok(shot)
    }

    /// Move a shot to a new index within its sequence (clamped to the end).
    pub fn reorder_shot(&mut self, sequence: SequenceId, shot: ShotId, new_index: usize) -> ProdResult<()> {
        let seq = self
            .sequences
            .get_mut(&sequence)
            .ok_or(ProdError::NotFound { what: "sequence", id: sequence })?;
        let pos = seq
            .shot_ids
            .iter()
            .position(|s| *s == shot)
            .ok_or(ProdError::NotFound { what: "shot", id: shot })?;
        seq.shot_ids.remove(pos);
        let idx = new_index.min(seq.shot_ids.len());
        seq.shot_ids.insert(idx, shot);
        self.revision += 1;
        Ok(())
    }

    pub fn sequence_duration_s(&self, sequence: SequenceId) -> ProdResult<f64> {
        let seq = self.sequence(sequence)?;
        Ok(seq.shot_ids.iter().filter_map(|id| self.shots.get(id)).map(|s| s.duration_s).sum())
    }

    pub fn production_duration_s(&self, production: ProductionId) -> ProdResult<f64> {
        let prod = self.production(production)?;
        let mut total = 0.0;
        for seq in &prod.sequence_ids {
            total += self.sequence_duration_s(*seq)?;
        }
        Ok(total)
    }

    /// Start offset (seconds) of a shot within its production, summing
    /// preceding sequences and preceding shots in its own sequence.
    pub fn shot_start_offset_s(&self, shot: ShotId) -> ProdResult<f64> {
        let sh = self.shot(shot)?;
        let seq = self.sequence(sh.sequence_id)?;
        let prod = self.production(seq.production_id)?;
        let mut offset = 0.0;
        for seq_id in &prod.sequence_ids {
            if *seq_id == seq.id {
                for id in &seq.shot_ids {
                    if *id == shot {
                        return Ok(offset);
                    }
                    offset += self.shots[id].duration_s;
                }
            } else {
                offset += self.sequence_duration_s(*seq_id)?;
            }
        }
        Err(ProdError::NotFound { what: "shot", id: shot })
    }

    /// Frame count of a shot at its production's fps (rounded).
    pub fn shot_frames(&self, shot: ShotId) -> ProdResult<u64> {
        let sh = self.shot(shot)?;
        let prod = self.production(self.sequence(sh.sequence_id)?.production_id)?;
        Ok((sh.duration_s * prod.fps as f64).round() as u64)
    }

    pub fn validate(&self) -> Vec<ProjectIssue> {
        let mut issues = Vec::new();
        for prod in self.productions.values() {
            if prod.sequence_ids.is_empty() {
                issues.push(ProjectIssue {
                    severity: "warning",
                    message: format!("production {} '{}' has no sequences", prod.id, prod.name),
                });
            }
        }
        for seq in self.sequences.values() {
            if seq.shot_ids.is_empty() {
                issues.push(ProjectIssue {
                    severity: "warning",
                    message: format!("sequence {} '{}' has no shots", seq.id, seq.name),
                });
            }
            let mut names = BTreeSet::new();
            for id in &seq.shot_ids {
                match self.shots.get(id) {
                    None => issues.push(ProjectIssue {
                        severity: "error",
                        message: format!("sequence {} references missing shot {}", seq.id, id),
                    }),
                    Some(sh) => {
                        if !names.insert(sh.name.clone()) {
                            issues.push(ProjectIssue {
                                severity: "warning",
                                message: format!(
                                    "duplicate shot name '{}' in sequence {}",
                                    sh.name, seq.id
                                ),
                            });
                        }
                        if sh.scene_ref.is_none() && sh.status == ShotStatus::Rendered {
                            issues.push(ProjectIssue {
                                severity: "warning",
                                message: format!("shot {} marked rendered but has no scene_ref", sh.id),
                            });
                        }
                    }
                }
            }
        }
        issues
    }

    /// One-line-per-entity manifest, stable ordering (by id / edit order).
    pub fn manifest(&self) -> String {
        let mut out = String::new();
        for prod in self.productions.values() {
            out.push_str(&format!(
                "production {} '{}' {}x{}@{}fps duration={:.3}s\n",
                prod.id,
                prod.name,
                prod.width,
                prod.height,
                prod.fps,
                self.production_duration_s(prod.id).unwrap_or(0.0)
            ));
            for seq_id in &prod.sequence_ids {
                if let Ok(seq) = self.sequence(*seq_id) {
                    out.push_str(&format!(
                        "  sequence {} '{}' shots={} duration={:.3}s\n",
                        seq.id,
                        seq.name,
                        seq.shot_ids.len(),
                        self.sequence_duration_s(seq.id).unwrap_or(0.0)
                    ));
                    for shot_id in &seq.shot_ids {
                        if let Ok(sh) = self.shot(*shot_id) {
                            out.push_str(&format!(
                                "    shot {} '{}' {:.3}s start={:.3}s cam='{}' fov={:.1} status={}\n",
                                sh.id,
                                sh.name,
                                sh.duration_s,
                                self.shot_start_offset_s(sh.id).unwrap_or(0.0),
                                sh.camera.name,
                                sh.camera.fov_deg,
                                sh.status.as_str()
                            ));
                        }
                    }
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Assembly timeline
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
}

impl TrackKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            TrackKind::Video => "video",
            TrackKind::Audio => "audio",
            TrackKind::Subtitle => "subtitle",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub id: TrackId,
    pub kind: TrackKind,
    pub name: String,
    pub muted: bool,
    pub locked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// Numbered PNG sequence, path is a printf pattern (`frame_%04d.png`).
    FrameSequence,
    VideoFile,
    AudioFile,
    /// Inline subtitle text (no file).
    SubtitleText,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub id: ClipId,
    pub track_id: TrackId,
    pub label: String,
    pub source_kind: SourceKind,
    pub source_path: String,
    pub asset_id: Option<AssetId>,
    /// Position on the timeline (seconds).
    pub start_s: f64,
    /// Duration on the timeline (seconds, after speed).
    pub duration_s: f64,
    /// In-point inside the source (seconds).
    pub source_in_s: f64,
    /// Total source duration if known (for bounds checking).
    pub source_duration_s: Option<f64>,
    /// Playback speed; source consumed = duration_s * speed.
    pub speed: f64,
    /// Audio gain in dB (audio clips).
    pub gain_db: f64,
    /// Subtitle text (subtitle clips).
    pub text: Option<String>,
    /// Shot this clip came from, when built from a production.
    pub shot_id: Option<ShotId>,
}

impl Clip {
    pub fn end_s(&self) -> f64 {
        self.start_s + self.duration_s
    }
    pub fn source_out_s(&self) -> f64 {
        self.source_in_s + self.duration_s * self.speed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionKind {
    Cut,
    Crossfade,
    DipToBlack,
    WipeLeft,
}

impl TransitionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            TransitionKind::Cut => "cut",
            TransitionKind::Crossfade => "crossfade",
            TransitionKind::DipToBlack => "dip_to_black",
            TransitionKind::WipeLeft => "wipe_left",
        }
    }
    /// ffmpeg `xfade` transition name, if this kind maps to one.
    pub fn xfade_name(&self) -> Option<&'static str> {
        match self {
            TransitionKind::Cut => None,
            TransitionKind::Crossfade => Some("fade"),
            TransitionKind::DipToBlack => Some("fadeblack"),
            TransitionKind::WipeLeft => Some("wipeleft"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    pub id: TransitionId,
    pub from_clip: ClipId,
    pub to_clip: ClipId,
    pub kind: TransitionKind,
    pub duration_s: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Marker {
    pub time_s: f64,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SyncIssue {
    pub kind: &'static str, // "gap" | "misaligned" | "duration_mismatch" | "subtitle_overlap"
    pub message: String,
    pub at_s: f64,
    pub delta_s: f64,
}

/// Multi-track assembly timeline. Clips on one track never overlap;
/// transitions join butt-adjacent clips on the same video track.
#[derive(Debug, Clone)]
pub struct Timeline {
    pub fps: u32,
    tracks: BTreeMap<TrackId, Track>,
    clips: BTreeMap<ClipId, Clip>,
    transitions: BTreeMap<TransitionId, Transition>,
    pub markers: Vec<Marker>,
    next_track: u64,
    next_clip: u64,
    next_transition: u64,
}

impl Timeline {
    pub fn new(fps: u32) -> ProdResult<Self> {
        if !(1..=240).contains(&fps) {
            return Err(ProdError::InvalidFps(fps));
        }
        Ok(Self {
            fps,
            tracks: BTreeMap::new(),
            clips: BTreeMap::new(),
            transitions: BTreeMap::new(),
            markers: Vec::new(),
            next_track: 0,
            next_clip: 0,
            next_transition: 0,
        })
    }

    pub fn add_track(&mut self, kind: TrackKind, name: &str) -> ProdResult<TrackId> {
        check_name("track", name)?;
        self.next_track += 1;
        let id = self.next_track;
        self.tracks.insert(
            id,
            Track { id, kind, name: name.to_string(), muted: false, locked: false },
        );
        Ok(id)
    }

    pub fn track(&self, id: TrackId) -> ProdResult<&Track> {
        self.tracks.get(&id).ok_or(ProdError::NotFound { what: "track", id })
    }
    pub fn clip(&self, id: ClipId) -> ProdResult<&Clip> {
        self.clips.get(&id).ok_or(ProdError::NotFound { what: "clip", id })
    }
    pub fn tracks(&self) -> Vec<&Track> {
        self.tracks.values().collect()
    }
    pub fn transitions(&self) -> Vec<&Transition> {
        self.transitions.values().collect()
    }

    /// Clips on a track, sorted by start time.
    pub fn clips_on(&self, track: TrackId) -> Vec<&Clip> {
        let mut v: Vec<&Clip> = self.clips.values().filter(|c| c.track_id == track).collect();
        v.sort_by(|a, b| a.start_s.partial_cmp(&b.start_s).unwrap());
        v
    }

    pub fn duration_s(&self) -> f64 {
        self.clips.values().map(|c| c.end_s()).fold(0.0, f64::max)
    }

    fn check_no_overlap(
        &self,
        track: TrackId,
        start: f64,
        end: f64,
        ignore: Option<ClipId>,
        new_clip: ClipId,
    ) -> ProdResult<()> {
        for c in self.clips.values() {
            if c.track_id != track || Some(c.id) == ignore {
                continue;
            }
            if start < c.end_s() - EPS_S && c.start_s < end - EPS_S {
                return Err(ProdError::Overlap { track, clip: new_clip, other: c.id });
            }
        }
        Ok(())
    }

    fn check_source_bounds(&self, clip: &Clip) -> ProdResult<()> {
        if let Some(total) = clip.source_duration_s {
            if clip.source_out_s() > total + 1e-6 {
                return Err(ProdError::SourceTooShort {
                    clip: clip.id,
                    needed_s: clip.source_out_s(),
                    available_s: total,
                });
            }
        }
        Ok(())
    }

    /// Add a clip. `clip.id`/`clip.track_id` fields are overwritten.
    pub fn add_clip(&mut self, track: TrackId, mut clip: Clip) -> ProdResult<ClipId> {
        let tr = self.track(track)?;
        let expected = match clip.source_kind {
            SourceKind::FrameSequence | SourceKind::VideoFile => TrackKind::Video,
            SourceKind::AudioFile => TrackKind::Audio,
            SourceKind::SubtitleText => TrackKind::Subtitle,
        };
        if tr.kind != expected {
            return Err(ProdError::WrongTrackKind { track, expected: expected.as_str() });
        }
        check_time(clip.start_s)?;
        check_duration(clip.duration_s)?;
        check_time(clip.source_in_s)?;
        if !(0.05..=20.0).contains(&clip.speed) || !clip.speed.is_finite() {
            return Err(ProdError::InvalidSpeed(clip.speed));
        }
        if !(-60.0..=24.0).contains(&clip.gain_db) {
            return Err(ProdError::InvalidGain(clip.gain_db));
        }
        if clip.source_kind == SourceKind::SubtitleText
            && clip.text.as_deref().unwrap_or("").trim().is_empty()
        {
            return Err(ProdError::EmptyName("subtitle text"));
        }
        self.next_clip += 1;
        clip.id = self.next_clip;
        clip.track_id = track;
        self.check_source_bounds(&clip)?;
        self.check_no_overlap(track, clip.start_s, clip.end_s(), None, clip.id)?;
        let id = clip.id;
        self.clips.insert(id, clip);
        Ok(id)
    }

    /// Convenience constructor for a plain clip with defaults.
    pub fn simple_clip(
        label: &str,
        source_kind: SourceKind,
        source_path: &str,
        start_s: f64,
        duration_s: f64,
    ) -> Clip {
        Clip {
            id: 0,
            track_id: 0,
            label: label.to_string(),
            source_kind,
            source_path: source_path.to_string(),
            asset_id: None,
            start_s,
            duration_s,
            source_in_s: 0.0,
            source_duration_s: None,
            speed: 1.0,
            gain_db: 0.0,
            text: None,
            shot_id: None,
        }
    }

    pub fn remove_clip(&mut self, id: ClipId, ripple: bool) -> ProdResult<Clip> {
        let clip = self
            .clips
            .remove(&id)
            .ok_or(ProdError::NotFound { what: "clip", id })?;
        self.transitions.retain(|_, t| t.from_clip != id && t.to_clip != id);
        if ripple {
            // Shift later clips on the same track left by the removed span.
            let shift = clip.duration_s;
            let from = clip.end_s();
            for c in self.clips.values_mut() {
                if c.track_id == clip.track_id && c.start_s >= from - EPS_S {
                    c.start_s = (c.start_s - shift).max(0.0);
                }
            }
        }
        Ok(clip)
    }

    pub fn move_clip(&mut self, id: ClipId, new_start_s: f64) -> ProdResult<()> {
        check_time(new_start_s)?;
        let c = self.clip(id)?.clone();
        self.check_no_overlap(c.track_id, new_start_s, new_start_s + c.duration_s, Some(id), id)?;
        self.clips.get_mut(&id).unwrap().start_s = new_start_s;
        Ok(())
    }

    /// Trim the head by `delta_s` (positive shortens from the front,
    /// advancing the source in-point; negative extends if source allows).
    pub fn trim_head(&mut self, id: ClipId, delta_s: f64) -> ProdResult<()> {
        let mut c = self.clip(id)?.clone();
        let new_duration = c.duration_s - delta_s;
        check_duration(new_duration)?;
        let new_start = c.start_s + delta_s;
        check_time(new_start)?;
        let new_in = c.source_in_s + delta_s * c.speed;
        if new_in < -EPS_S {
            return Err(ProdError::InvalidTime(new_in));
        }
        c.start_s = new_start;
        c.duration_s = new_duration;
        c.source_in_s = new_in.max(0.0);
        self.check_source_bounds(&c)?;
        self.check_no_overlap(c.track_id, c.start_s, c.end_s(), Some(id), id)?;
        *self.clips.get_mut(&id).unwrap() = c;
        Ok(())
    }

    /// Trim the tail by `delta_s` (positive shortens from the end).
    pub fn trim_tail(&mut self, id: ClipId, delta_s: f64) -> ProdResult<()> {
        let mut c = self.clip(id)?.clone();
        c.duration_s -= delta_s;
        check_duration(c.duration_s)?;
        self.check_source_bounds(&c)?;
        self.check_no_overlap(c.track_id, c.start_s, c.end_s(), Some(id), id)?;
        *self.clips.get_mut(&id).unwrap() = c;
        Ok(())
    }

    pub fn set_speed(&mut self, id: ClipId, speed: f64) -> ProdResult<()> {
        if !(0.05..=20.0).contains(&speed) || !speed.is_finite() {
            return Err(ProdError::InvalidSpeed(speed));
        }
        // Keep the same source span: timeline duration scales inversely.
        let mut c = self.clip(id)?.clone();
        c.duration_s = c.duration_s * c.speed / speed;
        c.speed = speed;
        self.check_source_bounds(&c)?;
        self.check_no_overlap(c.track_id, c.start_s, c.end_s(), Some(id), id)?;
        *self.clips.get_mut(&id).unwrap() = c;
        Ok(())
    }

    /// Split a clip at a timeline time strictly inside it. Returns the
    /// new (second-half) clip id; the original keeps its id and start.
    pub fn split_clip(&mut self, id: ClipId, at_s: f64) -> ProdResult<ClipId> {
        let c = self.clip(id)?.clone();
        if at_s <= c.start_s + EPS_S || at_s >= c.end_s() - EPS_S {
            return Err(ProdError::SplitOutsideClip { clip: id, at_s });
        }
        let first_dur = at_s - c.start_s;
        let mut second = c.clone();
        second.start_s = at_s;
        second.duration_s = c.duration_s - first_dur;
        second.source_in_s = c.source_in_s + first_dur * c.speed;
        second.label = format!("{} (2)", c.label);
        // A transition into the original now lands on the first half;
        // a transition out of it moves to the second half (done below).
        self.clips.get_mut(&id).unwrap().duration_s = first_dur;
        self.next_clip += 1;
        second.id = self.next_clip;
        let new_id = second.id;
        self.clips.insert(new_id, second);
        for t in self.transitions.values_mut() {
            if t.from_clip == id {
                t.from_clip = new_id;
            }
        }
        Ok(new_id)
    }

    /// Add a transition between butt-adjacent clips on the same track.
    /// `Cut` needs duration 0; other kinds need 0 < duration <= the
    /// shorter clip's duration.
    pub fn add_transition(
        &mut self,
        from: ClipId,
        to: ClipId,
        kind: TransitionKind,
        duration_s: f64,
    ) -> ProdResult<TransitionId> {
        let a = self.clip(from)?.clone();
        let b = self.clip(to)?.clone();
        if a.track_id != b.track_id || (a.end_s() - b.start_s).abs() > 1e-4 {
            return Err(ProdError::NotAdjacent { from, to });
        }
        if kind == TransitionKind::Cut {
            if duration_s.abs() > EPS_S {
                return Err(ProdError::TransitionTooLong { duration_s, max_s: 0.0 });
            }
        } else {
            check_duration(duration_s)?;
            let max_s = a.duration_s.min(b.duration_s);
            if duration_s > max_s + EPS_S {
                return Err(ProdError::TransitionTooLong { duration_s, max_s });
            }
        }
        self.transitions.retain(|_, t| !(t.from_clip == from && t.to_clip == to));
        self.next_transition += 1;
        let id = self.next_transition;
        self.transitions.insert(
            id,
            Transition { id, from_clip: from, to_clip: to, kind, duration_s },
        );
        Ok(id)
    }

    pub fn transition_between(&self, from: ClipId, to: ClipId) -> Option<&Transition> {
        self.transitions.values().find(|t| t.from_clip == from && t.to_clip == to)
    }

    pub fn add_marker(&mut self, time_s: f64, label: &str) -> ProdResult<()> {
        check_time(time_s)?;
        self.markers.push(Marker { time_s, label: label.to_string() });
        self.markers.sort_by(|a, b| a.time_s.partial_cmp(&b.time_s).unwrap());
        Ok(())
    }

    /// Shift every clip on a track by `delta_s` (may be negative, but
    /// no clip may start before 0). Used to apply a measured sync offset.
    pub fn shift_track(&mut self, track: TrackId, delta_s: f64) -> ProdResult<()> {
        self.track(track)?;
        for c in self.clips.values() {
            if c.track_id == track && c.start_s + delta_s < -EPS_S {
                return Err(ProdError::InvalidTime(c.start_s + delta_s));
            }
        }
        for c in self.clips.values_mut() {
            if c.track_id == track {
                c.start_s = (c.start_s + delta_s).max(0.0);
            }
        }
        Ok(())
    }

    /// Mean offset between two marker sets paired by label
    /// (`b - a`), e.g. clap markers in audio vs video. `None` if no
    /// label is shared.
    pub fn marker_offset(a: &[Marker], b: &[Marker]) -> Option<f64> {
        let mut sum = 0.0;
        let mut n = 0u32;
        for ma in a {
            if let Some(mb) = b.iter().find(|m| m.label == ma.label) {
                sum += mb.time_s - ma.time_s;
                n += 1;
            }
        }
        if n == 0 {
            None
        } else {
            Some(sum / n as f64)
        }
    }

    /// Snap a clip's start to the nearest reference time within
    /// `tolerance_s`. Returns the applied delta, or `None` if no
    /// reference was close enough (clip unchanged).
    pub fn snap_clip(&mut self, id: ClipId, references: &[f64], tolerance_s: f64) -> ProdResult<Option<f64>> {
        let start = self.clip(id)?.start_s;
        let mut best: Option<f64> = None;
        for r in references {
            let d = r - start;
            if d.abs() <= tolerance_s && best.map_or(true, |b| d.abs() < b.abs()) {
                best = Some(d);
            }
        }
        match best {
            Some(d) if d.abs() > EPS_S => {
                self.move_clip(id, start + d)?;
                Ok(Some(d))
            }
            Some(_) => Ok(Some(0.0)),
            None => Ok(None),
        }
    }

    /// Synchronisation report: gaps on the first video track, clip
    /// starts on other tracks misaligned with video cut points by more
    /// than `tolerance_s` (but within 0.5 s, i.e. plausibly intended to
    /// align), audio/video end mismatch, subtitle overlaps (impossible
    /// by construction on one track; checked across subtitle tracks).
    pub fn sync_report(&self, tolerance_s: f64) -> Vec<SyncIssue> {
        let mut issues = Vec::new();
        let video_track = self.tracks.values().find(|t| t.kind == TrackKind::Video);
        let mut cut_points: Vec<f64> = Vec::new();
        let mut video_end = 0.0;
        if let Some(vt) = video_track {
            let clips = self.clips_on(vt.id);
            let mut cursor = 0.0;
            for c in &clips {
                cut_points.push(c.start_s);
                if c.start_s > cursor + tolerance_s {
                    issues.push(SyncIssue {
                        kind: "gap",
                        message: format!(
                            "gap of {:.3}s on video track '{}' before clip {}",
                            c.start_s - cursor,
                            vt.name,
                            c.id
                        ),
                        at_s: cursor,
                        delta_s: c.start_s - cursor,
                    });
                }
                cursor = cursor.max(c.end_s());
            }
            video_end = cursor;
            cut_points.push(video_end);
        }
        for tr in self.tracks.values() {
            if tr.kind == TrackKind::Video {
                continue;
            }
            for c in self.clips_on(tr.id) {
                if let Some(nearest) = cut_points
                    .iter()
                    .min_by(|a, b| (*a - c.start_s).abs().partial_cmp(&(*b - c.start_s).abs()).unwrap())
                {
                    let delta = c.start_s - nearest;
                    if delta.abs() > tolerance_s && delta.abs() <= 0.5 {
                        issues.push(SyncIssue {
                            kind: "misaligned",
                            message: format!(
                                "clip {} on '{}' starts {:.3}s from nearest video cut",
                                c.id, tr.name, delta
                            ),
                            at_s: c.start_s,
                            delta_s: delta,
                        });
                    }
                }
            }
            if tr.kind == TrackKind::Audio && video_end > 0.0 {
                let audio_end = self.clips_on(tr.id).iter().map(|c| c.end_s()).fold(0.0, f64::max);
                if audio_end > 0.0 && (audio_end - video_end).abs() > tolerance_s {
                    issues.push(SyncIssue {
                        kind: "duration_mismatch",
                        message: format!(
                            "audio track '{}' ends at {:.3}s, video at {:.3}s",
                            tr.name, audio_end, video_end
                        ),
                        at_s: audio_end.min(video_end),
                        delta_s: audio_end - video_end,
                    });
                }
            }
        }
        issues
    }

    pub fn validate(&self) -> Vec<ProjectIssue> {
        let mut issues = Vec::new();
        for tr in self.tracks.values() {
            let clips = self.clips_on(tr.id);
            for w in clips.windows(2) {
                if w[1].start_s < w[0].end_s() - EPS_S {
                    issues.push(ProjectIssue {
                        severity: "error",
                        message: format!("clips {} and {} overlap on track {}", w[0].id, w[1].id, tr.id),
                    });
                }
            }
            if clips.is_empty() {
                issues.push(ProjectIssue {
                    severity: "warning",
                    message: format!("track {} '{}' is empty", tr.id, tr.name),
                });
            }
        }
        for t in self.transitions.values() {
            if self.clip(t.from_clip).is_err() || self.clip(t.to_clip).is_err() {
                issues.push(ProjectIssue {
                    severity: "error",
                    message: format!("transition {} references a missing clip", t.id),
                });
            }
        }
        issues
    }
}

// ---------------------------------------------------------------------------
// Export assembly plan (pure data; ffmpeg is never executed here)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleMode {
    None,
    BurnIn,
    SoftMux,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportSettings {
    pub output_path: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_codec: String,
    pub crf: u32,
    pub preset: String,
    pub audio_codec: String,
    pub audio_bitrate_kbps: u32,
    pub subtitle_mode: SubtitleMode,
    /// Path the caller writes the generated SRT to before running ffmpeg.
    pub subtitle_path: String,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            output_path: "output.mp4".to_string(),
            width: 1920,
            height: 1080,
            fps: 24,
            video_codec: "libx264".to_string(),
            crf: 18,
            preset: "medium".to_string(),
            audio_codec: "aac".to_string(),
            audio_bitrate_kbps: 192,
            subtitle_mode: SubtitleMode::SoftMux,
            subtitle_path: "subtitles.srt".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStepKind {
    RenderFrames,
    WriteSubtitles,
    FfmpegMux,
    VerifyOutput,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanStep {
    pub order: u32,
    pub kind: PlanStepKind,
    pub description: String,
    /// Exact argv for the caller to execute (empty for data-only steps
    /// like writing the SRT, whose content is in the plan).
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanInput {
    pub index: u32,
    pub path: String,
    pub role: &'static str, // "video" | "audio" | "subtitle"
    pub clip_id: Option<ClipId>,
}

/// A complete, inspectable assembly plan. Executing it (writing the
/// SRT, rendering frames, running `ffmpeg_argv`) is the caller's job.
#[derive(Debug, Clone, PartialEq)]
pub struct AssemblyPlan {
    pub steps: Vec<PlanStep>,
    pub inputs: Vec<PlanInput>,
    pub filter_complex: String,
    pub ffmpeg_argv: Vec<String>,
    /// Shell-quoted preview of `ffmpeg_argv` (display only).
    pub command_line: String,
    pub subtitle_srt: Option<String>,
    pub expected_duration_s: f64,
    pub warnings: Vec<String>,
}

fn fmt_s(v: f64) -> String {
    // Compact seconds for filter args: up to 6 decimals, no trailing zeros.
    let s = format!("{v:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn srt_time(t: f64) -> String {
    let ms = (t * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

/// Generate SRT text from subtitle clips (all subtitle tracks, sorted).
pub fn subtitles_to_srt(timeline: &Timeline) -> String {
    let mut subs: Vec<&Clip> = Vec::new();
    for tr in timeline.tracks() {
        if tr.kind == TrackKind::Subtitle && !tr.muted {
            subs.extend(timeline.clips_on(tr.id));
        }
    }
    subs.sort_by(|a, b| a.start_s.partial_cmp(&b.start_s).unwrap());
    let mut out = String::new();
    for (i, c) in subs.iter().enumerate() {
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            srt_time(c.start_s),
            srt_time(c.end_s()),
            c.text.as_deref().unwrap_or("")
        ));
    }
    out
}

/// `atempo` accepts 0.5..=100 per instance in modern ffmpeg; chain
/// instances so any supported clip speed (0.05..=20) is representable.
fn atempo_chain(speed: f64) -> String {
    if (speed - 1.0).abs() < EPS_S {
        return String::new();
    }
    let mut parts = Vec::new();
    let mut rest = speed;
    while rest < 0.5 {
        parts.push("atempo=0.5".to_string());
        rest /= 0.5;
    }
    while rest > 100.0 {
        parts.push("atempo=100".to_string());
        rest /= 100.0;
    }
    parts.push(format!("atempo={}", fmt_s(rest)));
    format!(",{}", parts.join(","))
}

/// Build the ffmpeg assembly plan for a timeline.
///
/// Video: clips of the first unmuted video track in start order; gaps
/// become black segments (`color` source) so timing is preserved.
/// Each clip is trimmed, speed-adjusted, scaled/padded to the output
/// size and fps-normalised, then joined with `concat` (cuts) or
/// `xfade` (transitions; the outgoing clip is freeze-padded with
/// `tpad` so total duration is preserved — noted in warnings).
/// Audio: every unmuted audio clip is trimmed, tempo/gain adjusted,
/// delayed to its timeline position and mixed with `amix`
/// (`normalize=0`); silence (`anullsrc`) when there is no audio.
/// Subtitles: generated SRT, burned in (`subtitles` filter) or
/// soft-muxed (`mov_text` for .mp4, `srt` otherwise) per settings.
pub fn build_assembly_plan(timeline: &Timeline, settings: &ExportSettings) -> ProdResult<AssemblyPlan> {
    if timeline.duration_s() <= 0.0 {
        return Err(ProdError::EmptyTimeline);
    }
    if !(16..=8192).contains(&settings.width) || !(16..=8192).contains(&settings.height) {
        return Err(ProdError::InvalidSize { width: settings.width, height: settings.height });
    }
    if !(1..=240).contains(&settings.fps) {
        return Err(ProdError::InvalidFps(settings.fps));
    }
    let video_track = timeline
        .tracks()
        .into_iter()
        .find(|t| t.kind == TrackKind::Video && !t.muted && !timeline.clips_on(t.id).is_empty())
        .ok_or(ProdError::NoVideoTrack)?;
    let vclips: Vec<Clip> = timeline.clips_on(video_track.id).into_iter().cloned().collect();
    let extra_video_tracks = timeline
        .tracks()
        .iter()
        .filter(|t| t.kind == TrackKind::Video && !t.muted && t.id != video_track.id)
        .count();

    let mut warnings = Vec::new();
    if extra_video_tracks > 0 {
        warnings.push(format!(
            "{extra_video_tracks} extra video track(s) ignored: assembly uses the first video track only (no compositing)"
        ));
    }

    let mut inputs: Vec<PlanInput> = Vec::new();
    let mut input_args: Vec<String> = Vec::new();
    let mut filters: Vec<String> = Vec::new();
    let mut next_input = 0u32;
    let mut add_input = |inputs: &mut Vec<PlanInput>,
                         input_args: &mut Vec<String>,
                         path: &str,
                         role: &'static str,
                         clip_id: Option<ClipId>,
                         pre_args: &[String]|
     -> u32 {
        let idx = next_input;
        next_input += 1;
        input_args.extend(pre_args.iter().cloned());
        input_args.push("-i".to_string());
        input_args.push(path.to_string());
        inputs.push(PlanInput { index: idx, path: path.to_string(), role, clip_id });
        idx
    };

    // --- video segments (clips + black gaps), in timeline order ---
    struct Seg {
        label: String,
        duration_s: f64,
        clip_id: Option<ClipId>,
    }
    let mut segs: Vec<Seg> = Vec::new();
    let mut cursor = 0.0;
    let mut seg_no = 0u32;
    for clip in &vclips {
        if clip.start_s > cursor + EPS_S {
            let gap = clip.start_s - cursor;
            let label = format!("gap{seg_no}");
            seg_no += 1;
            filters.push(format!(
                "color=c=black:s={}x{}:r={}:d={}[{}]",
                settings.width,
                settings.height,
                settings.fps,
                fmt_s(gap),
                label
            ));
            warnings.push(format!("black gap segment of {}s inserted at {}s", fmt_s(gap), fmt_s(cursor)));
            segs.push(Seg { label, duration_s: gap, clip_id: None });
        }
        let pre: Vec<String> = if clip.source_kind == SourceKind::FrameSequence {
            vec!["-framerate".to_string(), timeline.fps.to_string()]
        } else {
            Vec::new()
        };
        let idx = add_input(&mut inputs, &mut input_args, &clip.source_path, "video", Some(clip.id), &pre);
        let label = format!("v{seg_no}");
        seg_no += 1;
        filters.push(format!(
            "[{idx}:v]trim=start={}:end={},setpts=(PTS-STARTPTS)/{},scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2,fps={},format=yuv420p,setsar=1[{}]",
            fmt_s(clip.source_in_s),
            fmt_s(clip.source_out_s()),
            fmt_s(clip.speed),
            settings.width,
            settings.height,
            settings.width,
            settings.height,
            settings.fps,
            label
        ));
        segs.push(Seg { label, duration_s: clip.duration_s, clip_id: Some(clip.id) });
        cursor = clip.end_s();
    }

    // --- join video segments ---
    let mut current = segs[0].label.clone();
    let mut current_end = segs[0].duration_s; // timeline time where `current` ends
    for w in segs.windows(2) {
        let (prev, next) = (&w[0], &w[1]);
        let transition = match (prev.clip_id, next.clip_id) {
            (Some(a), Some(b)) => timeline.transition_between(a, b).cloned(),
            _ => None,
        };
        let out_label = format!("vx{}", seg_no);
        seg_no += 1;
        match transition.as_ref().and_then(|t| t.kind.xfade_name().map(|n| (n, t.duration_s))) {
            Some((xname, tdur)) => {
                // Freeze-pad the outgoing side so xfade (which overlaps
                // its inputs) does not shorten the total duration.
                let padded = format!("vp{}", seg_no);
                seg_no += 1;
                filters.push(format!(
                    "[{}]tpad=stop_mode=clone:stop_duration={}[{}]",
                    current,
                    fmt_s(tdur),
                    padded
                ));
                filters.push(format!(
                    "[{}][{}]xfade=transition={}:duration={}:offset={}[{}]",
                    padded,
                    next.label,
                    xname,
                    fmt_s(tdur),
                    fmt_s(current_end),
                    out_label
                ));
                warnings.push(format!(
                    "transition {} ({}s) freeze-pads the outgoing clip's last frame to preserve duration",
                    xname,
                    fmt_s(tdur)
                ));
            }
            None => {
                filters.push(format!(
                    "[{}][{}]concat=n=2:v=1:a=0[{}]",
                    current, next.label, out_label
                ));
            }
        }
        current = out_label;
        current_end += next.duration_s;
    }
    let video_label = current;
    let expected_duration_s = current_end;

    // --- subtitles ---
    let has_subs = timeline
        .tracks()
        .iter()
        .any(|t| t.kind == TrackKind::Subtitle && !t.muted && !timeline.clips_on(t.id).is_empty());
    let subtitle_srt = if has_subs && settings.subtitle_mode != SubtitleMode::None {
        Some(subtitles_to_srt(timeline))
    } else {
        None
    };
    let mut final_video_label = video_label.clone();
    let mut subtitle_input: Option<u32> = None;
    if subtitle_srt.is_some() {
        match settings.subtitle_mode {
            SubtitleMode::BurnIn => {
                let escaped = settings
                    .subtitle_path
                    .replace('\\', "\\\\")
                    .replace(':', "\\:")
                    .replace('\'', "\\'");
                filters.push(format!("[{}]subtitles='{}'[vout]", video_label, escaped));
                final_video_label = "vout".to_string();
            }
            SubtitleMode::SoftMux => {
                subtitle_input = Some(add_input(
                    &mut inputs,
                    &mut input_args,
                    &settings.subtitle_path,
                    "subtitle",
                    None,
                    &[],
                ));
            }
            SubtitleMode::None => {}
        }
    } else if has_subs && settings.subtitle_mode == SubtitleMode::None {
        warnings.push("subtitle clips present but subtitle_mode=None: subtitles dropped".to_string());
    }

    // --- audio ---
    let mut audio_labels: Vec<String> = Vec::new();
    for tr in timeline.tracks() {
        if tr.kind != TrackKind::Audio || tr.muted {
            continue;
        }
        for clip in timeline.clips_on(tr.id) {
            let idx = add_input(&mut inputs, &mut input_args, &clip.source_path, "audio", Some(clip.id), &[]);
            let label = format!("a{}", audio_labels.len());
            let delay_ms = (clip.start_s * 1000.0).round() as u64;
            filters.push(format!(
                "[{idx}:a]atrim=start={}:end={},asetpts=PTS-STARTPTS{},volume={}dB,adelay={}:all=1[{}]",
                fmt_s(clip.source_in_s),
                fmt_s(clip.source_out_s()),
                atempo_chain(clip.speed),
                fmt_s(clip.gain_db),
                delay_ms,
                label
            ));
            audio_labels.push(label);
        }
    }
    let audio_label = if audio_labels.is_empty() {
        filters.push(format!(
            "anullsrc=channel_layout=stereo:sample_rate=48000,atrim=0:{}[aout]",
            fmt_s(expected_duration_s)
        ));
        warnings.push("no audio clips: silent stereo track generated".to_string());
        "aout".to_string()
    } else if audio_labels.len() == 1 {
        audio_labels[0].clone()
    } else {
        let joined = audio_labels
            .iter()
            .map(|l| format!("[{l}]"))
            .collect::<Vec<_>>()
            .join("");
        filters.push(format!(
            "{}amix=inputs={}:duration=longest:normalize=0[aout]",
            joined,
            audio_labels.len()
        ));
        "aout".to_string()
    };

    let filter_complex = filters.join(";");
    let mut argv: Vec<String> = vec!["ffmpeg".into(), "-y".into()];
    argv.extend(input_args);
    argv.push("-filter_complex".into());
    argv.push(filter_complex.clone());
    argv.push("-map".into());
    argv.push(format!("[{final_video_label}]"));
    argv.push("-map".into());
    argv.push(format!("[{audio_label}]"));
    if let Some(si) = subtitle_input {
        argv.push("-map".into());
        argv.push(format!("{si}:s"));
    }
    argv.extend([
        "-c:v".into(),
        settings.video_codec.clone(),
        "-crf".into(),
        settings.crf.to_string(),
        "-preset".into(),
        settings.preset.clone(),
        "-r".into(),
        settings.fps.to_string(),
        "-c:a".into(),
        settings.audio_codec.clone(),
        "-b:a".into(),
        format!("{}k", settings.audio_bitrate_kbps),
    ]);
    if subtitle_input.is_some() {
        let codec = if settings.output_path.ends_with(".mp4") { "mov_text" } else { "srt" };
        argv.push("-c:s".into());
        argv.push(codec.into());
    }
    argv.push("-t".into());
    argv.push(fmt_s(expected_duration_s));
    argv.push(settings.output_path.clone());

    let command_line = argv.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ");

    let mut steps: Vec<PlanStep> = Vec::new();
    let mut order = 1u32;
    if subtitle_srt.is_some() {
        steps.push(PlanStep {
            order,
            kind: PlanStepKind::WriteSubtitles,
            description: format!(
                "write generated SRT ({} bytes) to {}",
                subtitle_srt.as_ref().unwrap().len(),
                settings.subtitle_path
            ),
            argv: Vec::new(),
        });
        order += 1;
    }
    steps.push(PlanStep {
        order,
        kind: PlanStepKind::FfmpegMux,
        description: format!(
            "ffmpeg assembly: {} video segment(s), {} audio clip(s), expected {:.3}s -> {}",
            segs.len(),
            audio_labels.len(),
            expected_duration_s,
            settings.output_path
        ),
        argv: argv.clone(),
    });
    order += 1;
    steps.push(PlanStep {
        order,
        kind: PlanStepKind::VerifyOutput,
        description: "probe output duration/streams (ffprobe) and compare with expected_duration_s".into(),
        argv: vec![
            "ffprobe".into(),
            "-v".into(),
            "error".into(),
            "-show_entries".into(),
            "format=duration".into(),
            "-of".into(),
            "default=noprint_wrappers=1".into(),
            settings.output_path.clone(),
        ],
    });

    Ok(AssemblyPlan {
        steps,
        inputs,
        filter_complex,
        ffmpeg_argv: argv,
        command_line,
        subtitle_srt,
        expected_duration_s,
        warnings,
    })
}

/// Build a timeline from a production: one frame-sequence video clip
/// per shot, butt-joined in edit order across all sequences.
/// `frames_dir(shot)` yields the printf pattern for that shot.
pub fn timeline_from_production<F: Fn(&Shot) -> String>(
    project: &Project,
    production: ProductionId,
    frames_pattern: F,
) -> ProdResult<Timeline> {
    let prod = project.production(production)?.clone();
    let mut timeline = Timeline::new(prod.fps)?;
    let vtrack = timeline.add_track(TrackKind::Video, "picture")?;
    let mut cursor = 0.0;
    for seq_id in &prod.sequence_ids {
        let seq = project.sequence(*seq_id)?.clone();
        for shot_id in &seq.shot_ids {
            let shot = project.shot(*shot_id)?.clone();
            let mut clip = Timeline::simple_clip(
                &shot.name,
                SourceKind::FrameSequence,
                &frames_pattern(&shot),
                cursor,
                shot.duration_s,
            );
            clip.shot_id = Some(shot.id);
            timeline.add_clip(vtrack, clip)?;
            cursor += shot.duration_s;
        }
    }
    if cursor <= 0.0 {
        return Err(ProdError::EmptyTimeline);
    }
    Ok(timeline)
}

/// Render steps for a production's shots (data only): one
/// `sculta anim` invocation per shot that has a `scene_ref`;
/// shots without one produce a warning step with empty argv.
pub fn render_steps_for_production(
    project: &Project,
    production: ProductionId,
    frames_root: &str,
) -> ProdResult<Vec<PlanStep>> {
    let prod = project.production(production)?.clone();
    let mut steps = Vec::new();
    let mut order = 1u32;
    for seq_id in &prod.sequence_ids {
        let seq = project.sequence(*seq_id)?.clone();
        for shot_id in &seq.shot_ids {
            let shot = project.shot(*shot_id)?.clone();
            let out_dir = format!("{frames_root}/shot_{:04}", shot.id);
            let (description, argv) = match &shot.scene_ref {
                Some(scene) => (
                    format!("render shot {} '{}' ({:.3}s @{}fps) to {out_dir}", shot.id, shot.name, shot.duration_s, prod.fps),
                    vec![
                        "sculta".into(),
                        "anim".into(),
                        "--out".into(),
                        out_dir,
                        "--fps".into(),
                        prod.fps.to_string(),
                        "--duration".into(),
                        fmt_s(shot.duration_s),
                        "--width".into(),
                        prod.width.to_string(),
                        "--height".into(),
                        prod.height.to_string(),
                        scene.clone(),
                    ],
                ),
                None => (
                    format!("shot {} '{}' has no scene_ref: caller must supply a scene before rendering", shot.id, shot.name),
                    Vec::new(),
                ),
            };
            steps.push(PlanStep { order, kind: PlanStepKind::RenderFrames, description, argv });
            order += 1;
        }
    }
    Ok(steps)
}

// ---------------------------------------------------------------------------
// Asset library + licence verification
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetKind {
    Model,
    Texture,
    Material,
    Audio,
    Image,
    Video,
    Animation,
    Hdri,
    Font,
    Other,
}

impl AssetKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            AssetKind::Model => "model",
            AssetKind::Texture => "texture",
            AssetKind::Material => "material",
            AssetKind::Audio => "audio",
            AssetKind::Image => "image",
            AssetKind::Video => "video",
            AssetKind::Animation => "animation",
            AssetKind::Hdri => "hdri",
            AssetKind::Font => "font",
            AssetKind::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct License {
    pub name: String,
    pub spdx: Option<String>,
    pub commercial_use: bool,
    pub attribution_required: bool,
    pub share_alike: bool,
    pub redistribution: bool,
    /// Whether a human/agent actually checked the licence at the source.
    /// Unverified licences never pass a commercial check.
    pub verified: bool,
    pub source_url: Option<String>,
    pub author: Option<String>,
}

impl License {
    /// Known-licence table. Returns `None` for an unrecognised SPDX id —
    /// callers must then supply explicit terms, not assume freedom.
    pub fn from_spdx(spdx: &str) -> Option<License> {
        let (name, commercial, attribution, share_alike, redistribution) = match spdx {
            "CC0-1.0" => ("Creative Commons Zero 1.0", true, false, false, true),
            "CC-BY-4.0" => ("Creative Commons Attribution 4.0", true, true, false, true),
            "CC-BY-SA-4.0" => ("Creative Commons Attribution-ShareAlike 4.0", true, true, true, true),
            "CC-BY-NC-4.0" => ("Creative Commons Attribution-NonCommercial 4.0", false, true, false, true),
            "CC-BY-NC-SA-4.0" => {
                ("Creative Commons Attribution-NonCommercial-ShareAlike 4.0", false, true, true, true)
            }
            "MIT" => ("MIT License", true, true, false, true),
            "Apache-2.0" => ("Apache License 2.0", true, true, false, true),
            "GPL-3.0-only" => ("GNU GPL v3", true, true, true, true),
            _ => return None,
        };
        Some(License {
            name: name.to_string(),
            spdx: Some(spdx.to_string()),
            commercial_use: commercial,
            attribution_required: attribution,
            share_alike,
            redistribution,
            verified: false,
            source_url: None,
            author: None,
        })
    }

    pub fn unknown() -> License {
        License {
            name: "unknown".to_string(),
            spdx: None,
            commercial_use: false,
            attribution_required: true,
            share_alike: false,
            redistribution: false,
            verified: false,
            source_url: None,
            author: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntendedUse {
    Commercial,
    NonCommercial,
    Redistribution,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LicenseVerdict {
    pub allowed: bool,
    pub warnings: Vec<String>,
    /// Attribution line the caller must include, when required.
    pub required_attribution: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub id: AssetId,
    pub name: String,
    pub kind: AssetKind,
    pub category: String,
    pub tags: BTreeSet<String>,
    pub path: String,
    pub size_bytes: u64,
    pub metadata: BTreeMap<String, String>,
    pub license: License,
    pub checksum: Option<String>,
}

fn normalize_tag(tag: &str) -> String {
    tag.trim().to_lowercase().replace(' ', "-")
}

#[derive(Debug, Clone, Default)]
pub struct AssetLibrary {
    assets: BTreeMap<AssetId, Asset>,
    next_id: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AssetQuery {
    /// Whitespace-separated tokens, AND-matched (case-insensitive)
    /// against name, category, tags and metadata values.
    pub text: String,
    pub kind: Option<AssetKind>,
    pub category: Option<String>,
    pub tag: Option<String>,
    pub offset: usize,
    pub limit: usize, // 0 = no limit
}

impl AssetLibrary {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.assets.len()
    }
    pub fn is_empty(&self) -> bool {
        self.assets.is_empty()
    }

    pub fn add(&mut self, mut asset: Asset) -> ProdResult<AssetId> {
        check_name("asset", &asset.name)?;
        check_name("asset path", &asset.path)?;
        asset.tags = asset.tags.iter().map(|t| normalize_tag(t)).filter(|t| !t.is_empty()).collect();
        if asset.category.trim().is_empty() {
            asset.category = "uncategorized".to_string();
        }
        self.next_id += 1;
        asset.id = self.next_id;
        let id = asset.id;
        self.assets.insert(id, asset);
        Ok(id)
    }

    pub fn get(&self, id: AssetId) -> ProdResult<&Asset> {
        self.assets.get(&id).ok_or(ProdError::NotFound { what: "asset", id })
    }

    pub fn remove(&mut self, id: AssetId) -> ProdResult<Asset> {
        self.assets.remove(&id).ok_or(ProdError::NotFound { what: "asset", id })
    }

    fn matches(asset: &Asset, q: &AssetQuery) -> bool {
        if let Some(kind) = q.kind {
            if asset.kind != kind {
                return false;
            }
        }
        if let Some(cat) = &q.category {
            if !asset.category.eq_ignore_ascii_case(cat) {
                return false;
            }
        }
        if let Some(tag) = &q.tag {
            if !asset.tags.contains(&normalize_tag(tag)) {
                return false;
            }
        }
        let haystack = format!(
            "{} {} {} {}",
            asset.name.to_lowercase(),
            asset.category.to_lowercase(),
            asset.tags.iter().cloned().collect::<Vec<_>>().join(" "),
            asset
                .metadata
                .iter()
                .map(|(k, v)| format!("{} {}", k.to_lowercase(), v.to_lowercase()))
                .collect::<Vec<_>>()
                .join(" ")
        );
        q.text
            .split_whitespace()
            .all(|tok| haystack.contains(&tok.to_lowercase()))
    }

    /// Search with filters + pagination. Returns (page, total_matches).
    pub fn search(&self, q: &AssetQuery) -> (Vec<&Asset>, usize) {
        let matched: Vec<&Asset> = self.assets.values().filter(|a| Self::matches(a, q)).collect();
        let total = matched.len();
        let page = matched
            .into_iter()
            .skip(q.offset)
            .take(if q.limit == 0 { usize::MAX } else { q.limit })
            .collect();
        (page, total)
    }

    pub fn categories(&self) -> Vec<(String, usize)> {
        let mut map: BTreeMap<String, usize> = BTreeMap::new();
        for a in self.assets.values() {
            *map.entry(a.category.clone()).or_default() += 1;
        }
        map.into_iter().collect()
    }

    pub fn tags(&self) -> Vec<(String, usize)> {
        let mut map: BTreeMap<String, usize> = BTreeMap::new();
        for a in self.assets.values() {
            for t in &a.tags {
                *map.entry(t.clone()).or_default() += 1;
            }
        }
        map.into_iter().collect()
    }

    /// Groups of asset ids sharing a checksum (or, absent a checksum,
    /// the same path) — probable duplicates.
    pub fn duplicates(&self) -> Vec<Vec<AssetId>> {
        let mut by_key: BTreeMap<String, Vec<AssetId>> = BTreeMap::new();
        for a in self.assets.values() {
            let key = match &a.checksum {
                Some(c) => format!("sum:{c}"),
                None => format!("path:{}", a.path),
            };
            by_key.entry(key).or_default().push(a.id);
        }
        by_key.into_values().filter(|g| g.len() > 1).collect()
    }

    /// Verify an asset's licence for an intended use. Conservative:
    /// unverified or unknown licences fail commercial/redistribution
    /// checks; attribution and share-alike obligations are surfaced.
    pub fn check_license(&self, id: AssetId, intended: IntendedUse) -> ProdResult<LicenseVerdict> {
        let asset = self.get(id)?;
        let lic = &asset.license;
        let mut warnings = Vec::new();
        let mut allowed = true;
        if !lic.verified {
            warnings.push(format!(
                "licence '{}' for asset {} is not verified at source",
                lic.name, asset.id
            ));
            if intended != IntendedUse::NonCommercial {
                allowed = false;
            }
        }
        match intended {
            IntendedUse::Commercial if !lic.commercial_use => {
                allowed = false;
                warnings.push("licence does not permit commercial use".to_string());
            }
            IntendedUse::Redistribution if !lic.redistribution => {
                allowed = false;
                warnings.push("licence does not permit redistribution".to_string());
            }
            _ => {}
        }
        if lic.share_alike {
            warnings.push("share-alike: derivatives must use the same licence".to_string());
        }
        let required_attribution = if lic.attribution_required {
            Some(match (&lic.author, &lic.source_url) {
                (Some(author), Some(url)) => {
                    format!("'{}' by {} ({}) — {}", asset.name, author, url, lic.name)
                }
                (Some(author), None) => format!("'{}' by {} — {}", asset.name, author, lic.name),
                _ => format!("'{}' — {}", asset.name, lic.name),
            })
        } else {
            None
        };
        Ok(LicenseVerdict { allowed, warnings, required_attribution })
    }

    /// Check every asset; returns (asset_id, verdict) for failures only.
    pub fn license_audit(&self, intended: IntendedUse) -> Vec<(AssetId, LicenseVerdict)> {
        self.assets
            .keys()
            .filter_map(|id| {
                let v = self.check_license(*id, intended).ok()?;
                if v.allowed {
                    None
                } else {
                    Some((*id, v))
                }
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Capability registry
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct FieldSchema {
    pub name: String,
    /// Descriptive type name, e.g. "u64", "f64", "string", "bool",
    /// "string[]", "enum(planned|blocked|rendered|approved)".
    pub type_name: String,
    pub required: bool,
    pub description: String,
}

impl FieldSchema {
    pub fn new(name: &str, type_name: &str, required: bool, description: &str) -> Self {
        Self {
            name: name.to_string(),
            type_name: type_name.to_string(),
            required,
            description: description.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Limit {
    pub name: String,
    pub max: f64,
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Capability {
    /// Namespaced operation name, e.g. "production.timeline.split".
    pub name: String,
    /// Owning module, e.g. "production_x".
    pub module: String,
    pub description: String,
    pub inputs: Vec<FieldSchema>,
    pub outputs: Vec<FieldSchema>,
    pub limits: Vec<Limit>,
    pub cpu_only: bool,
    pub deterministic: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CapabilityRegistry {
    caps: BTreeMap<String, Capability>,
}

impl CapabilityRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, cap: Capability) -> ProdResult<()> {
        if cap.name.trim().is_empty() {
            return Err(ProdError::EmptyName("capability"));
        }
        if self.caps.contains_key(&cap.name) {
            return Err(ProdError::DuplicateCapability(cap.name.clone()));
        }
        self.caps.insert(cap.name.clone(), cap);
        Ok(())
    }

    pub fn get(&self, name: &str) -> ProdResult<&Capability> {
        self.caps.get(name).ok_or_else(|| ProdError::UnknownCapability(name.to_string()))
    }

    pub fn list(&self, module: Option<&str>) -> Vec<&Capability> {
        self.caps
            .values()
            .filter(|c| module.map_or(true, |m| c.module == m))
            .collect()
    }

    /// Check proposed numeric values against a capability's limits.
    /// Returns human-readable violations (empty = within limits).
    /// Unknown limit names in `values` are reported as violations so
    /// callers cannot silently assume an unchecked bound.
    pub fn check_limits(&self, name: &str, values: &[(&str, f64)]) -> ProdResult<Vec<String>> {
        let cap = self.get(name)?;
        let mut violations = Vec::new();
        for (key, value) in values {
            match cap.limits.iter().find(|l| l.name == *key) {
                Some(limit) => {
                    if !value.is_finite() || *value > limit.max {
                        violations.push(format!(
                            "{key}={value} exceeds limit {} {}",
                            limit.max, limit.unit
                        ));
                    }
                }
                None => violations.push(format!("no declared limit named '{key}'")),
            }
        }
        Ok(violations)
    }

    /// Descriptive JSON for the whole registry (for MCP/docs surfaces).
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"capabilities\":[");
        for (i, cap) in self.caps.values().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let fields = |fs: &[FieldSchema]| -> String {
                fs.iter()
                    .map(|f| {
                        format!(
                            "{{\"name\":\"{}\",\"type\":\"{}\",\"required\":{},\"description\":\"{}\"}}",
                            json_escape(&f.name),
                            json_escape(&f.type_name),
                            f.required,
                            json_escape(&f.description)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let limits = cap
                .limits
                .iter()
                .map(|l| {
                    format!(
                        "{{\"name\":\"{}\",\"max\":{},\"unit\":\"{}\"}}",
                        json_escape(&l.name),
                        l.max,
                        json_escape(&l.unit)
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            out.push_str(&format!(
                "{{\"name\":\"{}\",\"module\":\"{}\",\"description\":\"{}\",\"cpu_only\":{},\"deterministic\":{},\"inputs\":[{}],\"outputs\":[{}],\"limits\":[{}]}}",
                json_escape(&cap.name),
                json_escape(&cap.module),
                json_escape(&cap.description),
                cap.cpu_only,
                cap.deterministic,
                fields(&cap.inputs),
                fields(&cap.outputs),
                limits
            ));
        }
        out.push_str("]}");
        out
    }
}

fn cap(
    name: &str,
    description: &str,
    inputs: Vec<FieldSchema>,
    outputs: Vec<FieldSchema>,
    limits: Vec<Limit>,
) -> Capability {
    Capability {
        name: name.to_string(),
        module: "production_x".to_string(),
        description: description.to_string(),
        inputs,
        outputs,
        limits,
        cpu_only: true,
        deterministic: true,
    }
}

/// Registry pre-populated with the real operations of this module.
/// Other modules (model_x, anim_x, character_x, sim_x) register their
/// own capabilities at integration time; nothing is claimed for them here.
pub fn default_registry() -> CapabilityRegistry {
    let mut r = CapabilityRegistry::new();
    let f = FieldSchema::new;
    let lim = |name: &str, max: f64, unit: &str| Limit {
        name: name.to_string(),
        max,
        unit: unit.to_string(),
    };
    let caps = vec![
        cap(
            "production.project.create",
            "Create a production with sequences and shots (stable ids, durations, cameras)",
            vec![
                f("name", "string", true, "production name"),
                f("fps", "u32", true, "frames per second"),
                f("width", "u32", true, "frame width px"),
                f("height", "u32", true, "frame height px"),
            ],
            vec![f("production_id", "u64", true, "stable production id")],
            vec![lim("fps", 240.0, "fps"), lim("width", 8192.0, "px"), lim("height", 8192.0, "px")],
        ),
        cap(
            "production.timeline.edit",
            "Add/trim/split/move/ripple-delete clips and transitions on video/audio/subtitle tracks",
            vec![
                f("operation", "enum(add|trim_head|trim_tail|split|move|remove|transition)", true, "edit operation"),
                f("clip_id", "u64", false, "target clip"),
                f("at_s", "f64", false, "timeline time in seconds"),
            ],
            vec![f("clip_id", "u64", false, "affected/new clip id")],
            vec![lim("speed", 20.0, "x"), lim("gain_db", 24.0, "dB")],
        ),
        cap(
            "production.timeline.sync_report",
            "Report gaps, misaligned clip starts and audio/video duration mismatch",
            vec![f("tolerance_s", "f64", false, "alignment tolerance seconds")],
            vec![f("issues", "SyncIssue[]", true, "kind/message/at_s/delta_s")],
            vec![],
        ),
        cap(
            "production.export.plan",
            "Build a pure-data ffmpeg assembly plan (argv + filter_complex + SRT) merging frames/video, audio and subtitles; never executes ffmpeg",
            vec![
                f("output_path", "string", true, "output file"),
                f("subtitle_mode", "enum(none|burn_in|soft_mux)", false, "subtitle handling"),
                f("crf", "u32", false, "x264 quality"),
            ],
            vec![
                f("ffmpeg_argv", "string[]", true, "exact argv for caller to run"),
                f("expected_duration_s", "f64", true, "planned duration"),
                f("warnings", "string[]", true, "gaps/transitions/dropped tracks"),
            ],
            vec![lim("width", 8192.0, "px"), lim("height", 8192.0, "px"), lim("fps", 240.0, "fps")],
        ),
        cap(
            "production.assets.search",
            "Search the asset library by text tokens, kind, category and tag with pagination",
            vec![
                f("text", "string", false, "AND-matched tokens"),
                f("kind", "string", false, "asset kind filter"),
                f("tag", "string", false, "tag filter"),
            ],
            vec![
                f("assets", "Asset[]", true, "page of matches"),
                f("total", "usize", true, "total matches"),
            ],
            vec![],
        ),
        cap(
            "production.assets.license_check",
            "Verify an asset licence for commercial/non-commercial/redistribution use; unverified licences fail commercial checks",
            vec![
                f("asset_id", "u64", true, "asset to check"),
                f("intended_use", "enum(commercial|non_commercial|redistribution)", true, "intended use"),
            ],
            vec![
                f("allowed", "bool", true, "verdict"),
                f("warnings", "string[]", true, "obligations/problems"),
                f("required_attribution", "string?", false, "attribution line if required"),
            ],
            vec![],
        ),
        cap(
            "production.workflow.instantiate",
            "Instantiate a versioned workflow with parameter values into a deterministic run plan with fingerprint",
            vec![
                f("workflow_id", "u64", true, "workflow"),
                f("params", "map<string,ParamValue>", false, "parameter overrides"),
            ],
            vec![
                f("steps", "ResolvedStep[]", true, "steps with substituted params"),
                f("fingerprint", "string", true, "content fingerprint of the run plan"),
            ],
            vec![],
        ),
        cap(
            "production.jobs.control",
            "Submit/start/progress/pause/cancel/fail/complete long jobs in a cooperative queue",
            vec![
                f("action", "enum(submit|start_next|progress|cancel|pause|resume|complete|fail)", true, "job action"),
                f("job_id", "u64", false, "target job"),
            ],
            vec![f("job", "Job", true, "job state after the action")],
            vec![],
        ),
        cap(
            "production.self_correct",
            "Bounded self-correction loop: hard attempt cap, target score, no-improvement patience, before/after log",
            vec![
                f("max_attempts", "u32", true, "attempt cap (hard max 16)"),
                f("target_score", "f64", true, "score that counts as success"),
            ],
            vec![
                f("success", "bool", true, "target reached"),
                f("attempts", "AttemptRecord[]", true, "before/after log"),
            ],
            vec![lim("max_attempts", MAX_CORRECTION_ATTEMPTS as f64, "attempts")],
        ),
    ];
    for c in caps {
        // Internal table is duplicate-free by construction.
        let _ = r.register(c);
    }
    r
}

// ---------------------------------------------------------------------------
// Replayable workflows
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum ParamValue {
    Text(String),
    Number(f64),
    Bool(bool),
    List(Vec<String>),
}

impl ParamValue {
    /// Canonical rendering for substitution and fingerprinting.
    pub fn render(&self) -> String {
        match self {
            ParamValue::Text(s) => s.clone(),
            ParamValue::Number(n) => fmt_s(*n),
            ParamValue::Bool(b) => b.to_string(),
            ParamValue::List(items) => items.join(","),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParamDef {
    pub name: String,
    pub required: bool,
    pub default: Option<ParamValue>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowStep {
    /// Capability name this step invokes.
    pub capability: String,
    /// Step parameters; text values may contain `{{param}}` placeholders
    /// substituted from the workflow's resolved parameters.
    pub params: BTreeMap<String, ParamValue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Workflow {
    pub id: WorkflowId,
    pub name: String,
    pub version: u32,
    pub params: Vec<ParamDef>,
    pub steps: Vec<WorkflowStep>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedStep {
    pub order: u32,
    pub capability: String,
    pub params: BTreeMap<String, ParamValue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunPlan {
    pub workflow_id: WorkflowId,
    pub workflow_name: String,
    pub workflow_version: u32,
    pub resolved_params: BTreeMap<String, ParamValue>,
    pub steps: Vec<ResolvedStep>,
    /// Deterministic content fingerprint: replaying with the same
    /// workflow version and parameter values yields the same plan
    /// and the same fingerprint.
    pub fingerprint: String,
}

#[derive(Debug, Clone, Default)]
pub struct WorkflowLibrary {
    workflows: BTreeMap<WorkflowId, Workflow>,
    next_id: u64,
}

impl WorkflowLibrary {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, mut workflow: Workflow) -> ProdResult<WorkflowId> {
        check_name("workflow", &workflow.name)?;
        if workflow.steps.is_empty() {
            return Err(ProdError::EmptyName("workflow steps"));
        }
        self.next_id += 1;
        workflow.id = self.next_id;
        let id = workflow.id;
        self.workflows.insert(id, workflow);
        Ok(id)
    }

    pub fn get(&self, id: WorkflowId) -> ProdResult<&Workflow> {
        self.workflows.get(&id).ok_or(ProdError::NotFound { what: "workflow", id })
    }

    pub fn list(&self) -> Vec<&Workflow> {
        self.workflows.values().collect()
    }

    /// Every step capability must exist in the registry.
    pub fn validate_against(&self, id: WorkflowId, registry: &CapabilityRegistry) -> ProdResult<()> {
        for step in &self.get(id)?.steps {
            registry.get(&step.capability)?;
        }
        Ok(())
    }

    /// Resolve parameters (defaults + overrides) and substitute
    /// `{{param}}` placeholders in step text params.
    pub fn instantiate(
        &self,
        id: WorkflowId,
        overrides: &BTreeMap<String, ParamValue>,
    ) -> ProdResult<RunPlan> {
        let wf = self.get(id)?;
        let mut resolved: BTreeMap<String, ParamValue> = BTreeMap::new();
        for def in &wf.params {
            if let Some(v) = overrides.get(&def.name) {
                resolved.insert(def.name.clone(), v.clone());
            } else if let Some(d) = &def.default {
                resolved.insert(def.name.clone(), d.clone());
            } else if def.required {
                return Err(ProdError::MissingParameter(def.name.clone()));
            }
        }
        for key in overrides.keys() {
            if !wf.params.iter().any(|d| &d.name == key) {
                return Err(ProdError::UnknownParameter(key.clone()));
            }
        }
        let substitute = |text: &str| -> ProdResult<String> {
            let mut out = text.to_string();
            // Bounded substitution passes; placeholders must resolve.
            for _ in 0..8 {
                let Some(start) = out.find("{{") else { break };
                let Some(end_rel) = out[start..].find("}}") else { break };
                let key = out[start + 2..start + end_rel].trim().to_string();
                let value = resolved
                    .get(&key)
                    .ok_or_else(|| ProdError::MissingParameter(key.clone()))?;
                out.replace_range(start..start + end_rel + 2, &value.render());
            }
            Ok(out)
        };
        let mut steps = Vec::new();
        for (i, step) in wf.steps.iter().enumerate() {
            let mut params = BTreeMap::new();
            for (k, v) in &step.params {
                let value = match v {
                    ParamValue::Text(s) => ParamValue::Text(substitute(s)?),
                    other => other.clone(),
                };
                params.insert(k.clone(), value);
            }
            steps.push(ResolvedStep {
                order: i as u32 + 1,
                capability: step.capability.clone(),
                params,
            });
        }
        let mut canonical = format!("{}@v{}\n", wf.name, wf.version);
        for (k, v) in &resolved {
            canonical.push_str(&format!("{k}={}\n", v.render()));
        }
        for step in &steps {
            canonical.push_str(&format!("{}:", step.capability));
            for (k, v) in &step.params {
                canonical.push_str(&format!("{k}={};", v.render()));
            }
            canonical.push('\n');
        }
        Ok(RunPlan {
            workflow_id: wf.id,
            workflow_name: wf.name.clone(),
            workflow_version: wf.version,
            resolved_params: resolved,
            steps,
            fingerprint: fingerprint(&canonical),
        })
    }
}

// ---------------------------------------------------------------------------
// Long jobs (cooperative queue; no threads spawned here)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Paused,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Paused => "paused",
            JobState::Succeeded => "succeeded",
            JobState::Failed => "failed",
            JobState::Cancelled => "cancelled",
        }
    }
    pub fn is_terminal(&self) -> bool {
        matches!(self, JobState::Succeeded | JobState::Failed | JobState::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: JobId,
    /// Job kind, e.g. "render_shot", "ffmpeg_mux", "workflow_run".
    pub kind: String,
    pub label: String,
    pub state: JobState,
    pub done_units: u64,
    pub total_units: u64,
    pub message: String,
    pub error: Option<String>,
    /// Set when cancellation is requested for a running/paused job;
    /// the worker polls `should_cancel` and acknowledges with
    /// `mark_cancelled`. Queued jobs cancel immediately.
    pub cancel_requested: bool,
    /// Monotonic submission sequence (FIFO order).
    pub seq: u64,
}

impl Job {
    /// Progress in 0.0..=1.0. A job with no units reports 0 until it
    /// succeeds (then 1).
    pub fn progress(&self) -> f64 {
        if self.state == JobState::Succeeded {
            return 1.0;
        }
        if self.total_units == 0 {
            return 0.0;
        }
        (self.done_units as f64 / self.total_units as f64).clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone, Default)]
pub struct JobQueue {
    jobs: BTreeMap<JobId, Job>,
    next_id: u64,
    next_seq: u64,
}

impl JobQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn submit(&mut self, kind: &str, label: &str, total_units: u64) -> ProdResult<JobId> {
        check_name("job kind", kind)?;
        check_name("job label", label)?;
        self.next_id += 1;
        self.next_seq += 1;
        let id = self.next_id;
        self.jobs.insert(
            id,
            Job {
                id,
                kind: kind.to_string(),
                label: label.to_string(),
                state: JobState::Queued,
                done_units: 0,
                total_units,
                message: String::new(),
                error: None,
                cancel_requested: false,
                seq: self.next_seq,
            },
        );
        Ok(id)
    }

    pub fn get(&self, id: JobId) -> ProdResult<&Job> {
        self.jobs.get(&id).ok_or(ProdError::NotFound { what: "job", id })
    }

    pub fn list(&self, state: Option<JobState>) -> Vec<&Job> {
        let mut v: Vec<&Job> = self
            .jobs
            .values()
            .filter(|j| state.map_or(true, |s| j.state == s))
            .collect();
        v.sort_by_key(|j| j.seq);
        v
    }

    fn job_mut(&mut self, id: JobId) -> ProdResult<&mut Job> {
        self.jobs.get_mut(&id).ok_or(ProdError::NotFound { what: "job", id })
    }

    fn transition_err(job: &Job, action: &'static str) -> ProdError {
        ProdError::InvalidJobTransition { job: job.id, from: job.state.as_str(), action }
    }

    /// Start the oldest queued job (FIFO). `None` if the queue is empty.
    pub fn start_next(&mut self) -> Option<JobId> {
        let id = self
            .jobs
            .values()
            .filter(|j| j.state == JobState::Queued)
            .min_by_key(|j| j.seq)
            .map(|j| j.id)?;
        let job = self.jobs.get_mut(&id).unwrap();
        job.state = JobState::Running;
        Some(id)
    }

    pub fn start(&mut self, id: JobId) -> ProdResult<()> {
        let job = self.job_mut(id)?;
        if job.state != JobState::Queued {
            return Err(Self::transition_err(job, "start"));
        }
        job.state = JobState::Running;
        Ok(())
    }

    /// Report progress. Monotonic: `done_units` never decreases;
    /// `total_units` may be revised upward by the worker.
    pub fn report_progress(
        &mut self,
        id: JobId,
        done_units: u64,
        total_units: Option<u64>,
        message: &str,
    ) -> ProdResult<f64> {
        let job = self.job_mut(id)?;
        if job.state != JobState::Running {
            return Err(Self::transition_err(job, "report progress"));
        }
        if let Some(total) = total_units {
            job.total_units = job.total_units.max(total);
        }
        job.done_units = job.done_units.max(done_units).min(job.total_units.max(done_units));
        if job.total_units > 0 {
            job.done_units = job.done_units.min(job.total_units);
        }
        job.message = message.to_string();
        Ok(job.progress())
    }

    pub fn pause(&mut self, id: JobId) -> ProdResult<()> {
        let job = self.job_mut(id)?;
        if job.state != JobState::Running {
            return Err(Self::transition_err(job, "pause"));
        }
        job.state = JobState::Paused;
        Ok(())
    }

    pub fn resume(&mut self, id: JobId) -> ProdResult<()> {
        let job = self.job_mut(id)?;
        if job.state != JobState::Paused {
            return Err(Self::transition_err(job, "resume"));
        }
        job.state = JobState::Running;
        Ok(())
    }

    /// Request cancellation. Queued jobs become `Cancelled` at once;
    /// running/paused jobs get `cancel_requested` and the worker
    /// acknowledges via `mark_cancelled`. Returns the resulting state.
    pub fn request_cancel(&mut self, id: JobId) -> ProdResult<JobState> {
        let job = self.job_mut(id)?;
        match job.state {
            JobState::Queued => {
                job.state = JobState::Cancelled;
                job.cancel_requested = true;
            }
            JobState::Running | JobState::Paused => {
                job.cancel_requested = true;
            }
            _ => return Err(Self::transition_err(job, "cancel")),
        }
        Ok(job.state)
    }

    pub fn should_cancel(&self, id: JobId) -> bool {
        self.jobs.get(&id).map_or(false, |j| j.cancel_requested && !j.state.is_terminal())
    }

    pub fn mark_cancelled(&mut self, id: JobId) -> ProdResult<()> {
        let job = self.job_mut(id)?;
        if job.state.is_terminal() {
            return Err(Self::transition_err(job, "mark cancelled"));
        }
        job.state = JobState::Cancelled;
        job.cancel_requested = true;
        Ok(())
    }

    pub fn complete(&mut self, id: JobId, message: &str) -> ProdResult<()> {
        let job = self.job_mut(id)?;
        if job.state != JobState::Running && job.state != JobState::Paused {
            return Err(Self::transition_err(job, "complete"));
        }
        job.state = JobState::Succeeded;
        job.done_units = job.total_units;
        job.message = message.to_string();
        Ok(())
    }

    pub fn fail(&mut self, id: JobId, error: &str) -> ProdResult<()> {
        let job = self.job_mut(id)?;
        if job.state.is_terminal() {
            return Err(Self::transition_err(job, "fail"));
        }
        job.state = JobState::Failed;
        job.error = Some(error.to_string());
        Ok(())
    }

    /// Counts per state, in a stable order.
    pub fn summary(&self) -> Vec<(&'static str, usize)> {
        [
            JobState::Queued,
            JobState::Running,
            JobState::Paused,
            JobState::Succeeded,
            JobState::Failed,
            JobState::Cancelled,
        ]
        .iter()
        .map(|s| (s.as_str(), self.jobs.values().filter(|j| j.state == *s).count()))
        .collect()
    }
}

// ---------------------------------------------------------------------------
// Bounded self-correction
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct CorrectionPolicy {
    /// Attempt cap; must be 1..=MAX_CORRECTION_ATTEMPTS.
    pub max_attempts: u32,
    /// Score at/above which the state counts as fixed.
    pub target_score: f64,
    /// Stop after this many consecutive non-improving attempts.
    pub patience: u32,
}

impl Default for CorrectionPolicy {
    fn default() -> Self {
        Self { max_attempts: 4, target_score: 1.0, patience: 2 }
    }
}

impl CorrectionPolicy {
    pub fn validate(&self) -> ProdResult<()> {
        if self.max_attempts == 0 || self.max_attempts > MAX_CORRECTION_ATTEMPTS {
            return Err(ProdError::InvalidPolicy(format!(
                "max_attempts {} outside 1..={MAX_CORRECTION_ATTEMPTS}",
                self.max_attempts
            )));
        }
        if !self.target_score.is_finite() {
            return Err(ProdError::InvalidPolicy("target_score must be finite".into()));
        }
        if self.patience == 0 {
            return Err(ProdError::InvalidPolicy("patience must be >= 1".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttemptRecord {
    pub attempt: u32,
    /// Issue reported by evaluation before the fix.
    pub issue: String,
    /// What the fixer says it did.
    pub action: String,
    pub before_fingerprint: String,
    pub after_fingerprint: String,
    pub score_before: f64,
    pub score_after: f64,
    pub improved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorrectionStop {
    /// Target score reached (possibly before any attempt).
    Converged,
    /// Attempt cap hit.
    MaxAttempts,
    /// `patience` consecutive attempts did not improve the score.
    NoImprovement,
    /// Evaluation reported no issue but score is below target:
    /// nothing actionable to fix.
    NoIssueReported,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CorrectionReport {
    pub success: bool,
    pub stopped: CorrectionStop,
    pub attempts: Vec<AttemptRecord>,
    pub final_state: String,
    pub final_score: f64,
}

/// Bounded self-correction loop over a textual state (e.g. a scene
/// script, a timeline description, a JSON document).
///
/// * `evaluate(state) -> (score, Option<issue>)`: higher is better.
/// * `fix(state, issue, attempt) -> (new_state, action_description)`.
///
/// The loop never exceeds `policy.max_attempts` fixes, stops early on
/// convergence or repeated non-improvement, and logs before/after
/// fingerprints and scores for every attempt. A fix that makes the
/// score worse is kept in the log; the *best* state seen is returned
/// as `final_state` so a bad fix cannot destroy a good state.
pub fn run_correction<E, F>(
    initial_state: &str,
    policy: &CorrectionPolicy,
    mut evaluate: E,
    mut fix: F,
) -> ProdResult<CorrectionReport>
where
    E: FnMut(&str) -> (f64, Option<String>),
    F: FnMut(&str, &str, u32) -> (String, String),
{
    policy.validate()?;
    let mut state = initial_state.to_string();
    let (mut score, mut issue) = evaluate(&state);
    let mut best_state = state.clone();
    let mut best_score = score;
    let mut attempts: Vec<AttemptRecord> = Vec::new();
    let mut non_improving = 0u32;

    let stopped = loop {
        if score >= policy.target_score {
            break CorrectionStop::Converged;
        }
        if attempts.len() as u32 >= policy.max_attempts {
            break CorrectionStop::MaxAttempts;
        }
        let Some(current_issue) = issue.clone() else {
            break CorrectionStop::NoIssueReported;
        };
        let attempt_no = attempts.len() as u32 + 1;
        let before_fp = fingerprint(&state);
        let score_before = score;
        let (new_state, action) = fix(&state, &current_issue, attempt_no);
        let (new_score, new_issue) = evaluate(&new_state);
        let improved = new_score > score_before + 1e-12;
        attempts.push(AttemptRecord {
            attempt: attempt_no,
            issue: current_issue,
            action,
            before_fingerprint: before_fp,
            after_fingerprint: fingerprint(&new_state),
            score_before,
            score_after: new_score,
            improved,
        });
        state = new_state;
        score = new_score;
        issue = new_issue;
        if score > best_score {
            best_score = score;
            best_state = state.clone();
        }
        if improved {
            non_improving = 0;
        } else {
            non_improving += 1;
            if non_improving >= policy.patience && score < policy.target_score {
                break CorrectionStop::NoImprovement;
            }
        }
    };

    Ok(CorrectionReport {
        success: best_score >= policy.target_score,
        stopped,
        attempts,
        final_state: best_state,
        final_score: best_score,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn cam(name: &str) -> CameraSpec {
        CameraSpec::new(name, [5.0, -5.0, 3.0], [0.0, 0.0, 1.0], 40.0).unwrap()
    }

    fn sample_project() -> (Project, ProductionId, SequenceId, Vec<ShotId>) {
        let mut p = Project::new();
        let prod = p.add_production("film", 24, 1920, 1080).unwrap();
        let seq = p.add_sequence(prod, "opening").unwrap();
        let s1 = p.add_shot(seq, "wide", 4.0, cam("cam-a")).unwrap();
        let s2 = p.add_shot(seq, "close", 2.5, cam("cam-b")).unwrap();
        let seq2 = p.add_sequence(prod, "ending").unwrap();
        let s3 = p.add_shot(seq2, "hero", 3.0, cam("cam-a")).unwrap();
        (p, prod, seq, vec![s1, s2, s3])
    }

    #[test]
    fn project_timing_offsets_and_frames() {
        let (p, prod, seq, shots) = sample_project();
        assert_eq!(p.sequence_duration_s(seq).unwrap(), 6.5);
        assert_eq!(p.production_duration_s(prod).unwrap(), 9.5);
        assert_eq!(p.shot_start_offset_s(shots[0]).unwrap(), 0.0);
        assert_eq!(p.shot_start_offset_s(shots[1]).unwrap(), 4.0);
        assert_eq!(p.shot_start_offset_s(shots[2]).unwrap(), 6.5);
        assert_eq!(p.shot_frames(shots[0]).unwrap(), 96);
        assert!(p.manifest().contains("shot 2 'close'"));
        assert!(p.validate().is_empty());
    }

    #[test]
    fn ids_are_stable_and_never_reused() {
        let (mut p, _prod, seq, shots) = sample_project();
        p.remove_shot(shots[1]).unwrap();
        let s_new = p.add_shot(seq, "insert", 1.0, cam("cam-c")).unwrap();
        assert!(s_new > shots[2], "removed id must not be reused");
        assert!(p.shot(shots[1]).is_err());
        p.reorder_shot(seq, s_new, 0).unwrap();
        assert_eq!(p.sequence(seq).unwrap().shot_ids[0], s_new);
        assert_eq!(p.shot_start_offset_s(shots[0]).unwrap(), 1.0);
    }

    #[test]
    fn project_rejects_invalid_inputs() {
        let mut p = Project::new();
        assert!(p.add_production("", 24, 1920, 1080).is_err());
        assert!(p.add_production("x", 0, 1920, 1080).is_err());
        assert!(p.add_production("x", 24, 8, 1080).is_err());
        let prod = p.add_production("x", 24, 1920, 1080).unwrap();
        let seq = p.add_sequence(prod, "s").unwrap();
        assert!(p.add_shot(seq, "a", 0.0, cam("c")).is_err());
        assert!(p.add_shot(999, "a", 1.0, cam("c")).is_err());
        assert!(CameraSpec::new("c", [0.0, 0.0, 0.0], [0.0, 0.0, 0.0], 40.0).is_err());
        assert!(CameraSpec::new("c", [1.0, 0.0, 0.0], [0.0, 0.0, 0.0], 200.0).is_err());
        // 40 deg vertical fov on 24mm sensor ~= 33mm focal.
        assert!((cam("c").focal_mm() - 33.0).abs() < 1.0);
    }

    fn sample_timeline() -> (Timeline, TrackId, TrackId, TrackId, ClipId, ClipId) {
        let mut tl = Timeline::new(24).unwrap();
        let v = tl.add_track(TrackKind::Video, "picture").unwrap();
        let a = tl.add_track(TrackKind::Audio, "music").unwrap();
        let s = tl.add_track(TrackKind::Subtitle, "subs").unwrap();
        let c1 = tl
            .add_clip(v, Timeline::simple_clip("shot1", SourceKind::FrameSequence, "f1/frame_%04d.png", 0.0, 4.0))
            .unwrap();
        let c2 = tl
            .add_clip(v, Timeline::simple_clip("shot2", SourceKind::FrameSequence, "f2/frame_%04d.png", 4.0, 2.5))
            .unwrap();
        let mut music = Timeline::simple_clip("music", SourceKind::AudioFile, "music.wav", 0.0, 6.5);
        music.gain_db = -6.0;
        tl.add_clip(a, music).unwrap();
        let mut sub = Timeline::simple_clip("sub1", SourceKind::SubtitleText, "", 0.5, 2.0);
        sub.text = Some("hello".to_string());
        tl.add_clip(s, sub).unwrap();
        (tl, v, a, s, c1, c2)
    }

    #[test]
    fn timeline_overlap_and_kind_checks() {
        let (mut tl, v, a, _s, _c1, _c2) = sample_timeline();
        // Overlapping video clip rejected.
        assert!(matches!(
            tl.add_clip(v, Timeline::simple_clip("x", SourceKind::VideoFile, "x.mp4", 3.0, 2.0)),
            Err(ProdError::Overlap { .. })
        ));
        // Audio clip on video track rejected.
        assert!(matches!(
            tl.add_clip(v, Timeline::simple_clip("x", SourceKind::AudioFile, "x.wav", 10.0, 1.0)),
            Err(ProdError::WrongTrackKind { .. })
        ));
        // Source bounds.
        let mut short = Timeline::simple_clip("short", SourceKind::AudioFile, "s.wav", 10.0, 5.0);
        short.source_duration_s = Some(3.0);
        assert!(matches!(tl.add_clip(a, short), Err(ProdError::SourceTooShort { .. })));
        assert_eq!(tl.duration_s(), 6.5);
    }

    #[test]
    fn trim_split_speed_and_ripple() {
        let (mut tl, v, _a, _s, c1, c2) = sample_timeline();
        tl.trim_tail(c2, 0.5).unwrap();
        assert_eq!(tl.clip(c2).unwrap().duration_s, 2.0);
        let second = tl.split_clip(c1, 1.5).unwrap();
        assert_eq!(tl.clip(c1).unwrap().duration_s, 1.5);
        assert_eq!(tl.clip(second).unwrap().start_s, 1.5);
        assert_eq!(tl.clip(second).unwrap().source_in_s, 1.5);
        assert!(tl.split_clip(c1, 0.0).is_err());
        assert!(tl.split_clip(c1, 99.0).is_err());
        // Speed 2x halves timeline duration, same source span.
        tl.set_speed(second, 2.0).unwrap();
        assert_eq!(tl.clip(second).unwrap().duration_s, 1.25);
        assert_eq!(tl.clip(second).unwrap().source_out_s(), 4.0);
        // Ripple delete pulls later clips left.
        tl.remove_clip(c1, true).unwrap();
        assert_eq!(tl.clip(second).unwrap().start_s, 0.0);
        assert_eq!(tl.clips_on(v).len(), 2);
    }

    #[test]
    fn transitions_require_adjacency_and_bounds() {
        let (mut tl, _v, _a, _s, c1, c2) = sample_timeline();
        let t = tl.add_transition(c1, c2, TransitionKind::Crossfade, 0.5).unwrap();
        assert_eq!(tl.transition_between(c1, c2).unwrap().id, t);
        // Too long (shorter clip is 2.5s).
        assert!(matches!(
            tl.add_transition(c1, c2, TransitionKind::Crossfade, 3.0),
            Err(ProdError::TransitionTooLong { .. })
        ));
        // Reversed order is not adjacent.
        assert!(matches!(
            tl.add_transition(c2, c1, TransitionKind::Crossfade, 0.5),
            Err(ProdError::NotAdjacent { .. })
        ));
        // Cut with non-zero duration rejected.
        assert!(tl.add_transition(c1, c2, TransitionKind::Cut, 0.5).is_err());
        assert!(tl.add_transition(c1, c2, TransitionKind::Cut, 0.0).is_ok());
    }

    #[test]
    fn sync_report_and_alignment() {
        let mut tl = Timeline::new(24).unwrap();
        let v = tl.add_track(TrackKind::Video, "picture").unwrap();
        let a = tl.add_track(TrackKind::Audio, "voice").unwrap();
        tl.add_clip(v, Timeline::simple_clip("s1", SourceKind::VideoFile, "1.mp4", 0.0, 4.0)).unwrap();
        tl.add_clip(v, Timeline::simple_clip("s2", SourceKind::VideoFile, "2.mp4", 5.0, 4.0)).unwrap();
        // Voice starts 0.2s after the first cut and ends early.
        let voice = tl
            .add_clip(a, Timeline::simple_clip("vo", SourceKind::AudioFile, "vo.wav", 0.2, 7.0))
            .unwrap();
        let issues = tl.sync_report(0.05);
        assert!(issues.iter().any(|i| i.kind == "gap" && (i.delta_s - 1.0).abs() < 1e-9));
        assert!(issues.iter().any(|i| i.kind == "misaligned"));
        assert!(issues.iter().any(|i| i.kind == "duration_mismatch"));
        // Snap voice to the 0.0 cut.
        let applied = tl.snap_clip(voice, &[0.0, 4.0, 5.0, 9.0], 0.3).unwrap();
        assert_eq!(applied, Some(-0.2));
        assert_eq!(tl.clip(voice).unwrap().start_s, 0.0);
        // Marker offset pairing by label.
        let ma = vec![Marker { time_s: 1.0, label: "clap".into() }, Marker { time_s: 5.0, label: "clap2".into() }];
        let mb = vec![Marker { time_s: 1.25, label: "clap".into() }, Marker { time_s: 5.25, label: "clap2".into() }];
        assert_eq!(Timeline::marker_offset(&ma, &mb), Some(0.25));
        assert_eq!(Timeline::marker_offset(&ma, &[]), None);
        // Shift track by measured offset; refuse to go before zero.
        tl.shift_track(a, 0.25).unwrap();
        assert_eq!(tl.clip(voice).unwrap().start_s, 0.25);
        assert!(tl.shift_track(a, -1.0).is_err());
    }

    #[test]
    fn assembly_plan_merges_frames_audio_subtitles() {
        let (mut tl, _v, _a, _s, c1, c2) = sample_timeline();
        tl.add_transition(c1, c2, TransitionKind::Crossfade, 0.5).unwrap();
        let settings = ExportSettings::default();
        let plan = build_assembly_plan(&tl, &settings).unwrap();
        assert_eq!(plan.expected_duration_s, 6.5);
        assert_eq!(plan.ffmpeg_argv[0], "ffmpeg");
        // Frame-sequence inputs carry -framerate.
        let joined = plan.ffmpeg_argv.join(" ");
        assert!(joined.contains("-framerate 24 -i f1/frame_%04d.png"));
        assert!(plan.filter_complex.contains("xfade=transition=fade:duration=0.5:offset=4"));
        assert!(plan.filter_complex.contains("tpad=stop_mode=clone"));
        assert!(plan.filter_complex.contains("volume=-6dB"));
        assert!(plan.filter_complex.contains("adelay=0:all=1"));
        // Soft-muxed subtitles: SRT generated, extra input, mov_text.
        let srt = plan.subtitle_srt.clone().unwrap();
        assert!(srt.contains("00:00:00,500 --> 00:00:02,500"));
        assert!(srt.contains("hello"));
        assert!(joined.contains("-c:s mov_text"));
        assert_eq!(plan.steps[0].kind, PlanStepKind::WriteSubtitles);
        assert!(plan.steps.iter().any(|s| s.kind == PlanStepKind::FfmpegMux));
        assert!(plan.command_line.starts_with("ffmpeg -y"));
        // Inputs: 2 video + 1 subtitle + 1 audio.
        assert_eq!(plan.inputs.len(), 4);
    }

    #[test]
    fn assembly_plan_gaps_silence_and_burn_in() {
        let mut tl = Timeline::new(30).unwrap();
        let v = tl.add_track(TrackKind::Video, "picture").unwrap();
        let s = tl.add_track(TrackKind::Subtitle, "subs").unwrap();
        tl.add_clip(v, Timeline::simple_clip("a", SourceKind::VideoFile, "a.mp4", 0.0, 2.0)).unwrap();
        tl.add_clip(v, Timeline::simple_clip("b", SourceKind::VideoFile, "b.mp4", 3.0, 2.0)).unwrap();
        let mut sub = Timeline::simple_clip("s", SourceKind::SubtitleText, "", 0.0, 1.0);
        sub.text = Some("hi".into());
        tl.add_clip(s, sub).unwrap();
        let settings = ExportSettings { subtitle_mode: SubtitleMode::BurnIn, ..Default::default() };
        let plan = build_assembly_plan(&tl, &settings).unwrap();
        assert_eq!(plan.expected_duration_s, 5.0);
        assert!(plan.filter_complex.contains("color=c=black"));
        assert!(plan.filter_complex.contains("concat=n=2:v=1:a=0"));
        assert!(plan.filter_complex.contains("anullsrc"));
        assert!(plan.filter_complex.contains("subtitles='subtitles.srt'"));
        assert!(plan.warnings.iter().any(|w| w.contains("black gap")));
        assert!(plan.warnings.iter().any(|w| w.contains("silent")));
        // Empty timeline / no video are errors, not empty plans.
        let empty = Timeline::new(24).unwrap();
        assert!(matches!(build_assembly_plan(&empty, &settings), Err(ProdError::EmptyTimeline)));
    }

    #[test]
    fn timeline_and_render_steps_from_production() {
        let (mut p, prod, _seq, shots) = sample_project();
        p.shot_mut(shots[0]).unwrap().scene_ref = Some("anim1.json".into());
        let tl = timeline_from_production(&p, prod, |shot| {
            format!("frames/shot_{:04}/frame_%04d.png", shot.id)
        })
        .unwrap();
        assert_eq!(tl.duration_s(), 9.5);
        let steps = render_steps_for_production(&p, prod, "frames").unwrap();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].argv[0], "sculta");
        assert!(steps[0].argv.contains(&"anim1.json".to_string()));
        assert!(steps[1].argv.is_empty(), "shot without scene_ref gets no argv");
        assert!(steps[1].description.contains("no scene_ref"));
    }

    fn sample_asset(name: &str, kind: AssetKind, tags: &[&str], lic: License) -> Asset {
        Asset {
            id: 0,
            name: name.to_string(),
            kind,
            category: "props".to_string(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            path: format!("assets/{name}.glb"),
            size_bytes: 1024,
            metadata: BTreeMap::from([("author".to_string(), "team".to_string())]),
            license: lic,
            checksum: None,
        }
    }

    #[test]
    fn asset_search_tags_categories_duplicates() {
        let mut lib = AssetLibrary::new();
        let cc0 = License::from_spdx("CC0-1.0").unwrap();
        let a1 = lib.add(sample_asset("rusty lamp", AssetKind::Model, &["Street", "lamp"], cc0.clone())).unwrap();
        let mut dup = sample_asset("rusty lamp copy", AssetKind::Model, &["lamp"], cc0.clone());
        dup.checksum = Some("abc".into());
        let a2 = lib.add(dup).unwrap();
        let mut dup2 = sample_asset("lamp again", AssetKind::Model, &["lamp"], cc0.clone());
        dup2.checksum = Some("abc".into());
        let a3 = lib.add(dup2).unwrap();
        lib.add(sample_asset("rain loop", AssetKind::Audio, &["rain", "ambience"], cc0)).unwrap();

        // Tags normalised to lowercase.
        assert!(lib.get(a1).unwrap().tags.contains("street"));
        let (page, total) = lib.search(&AssetQuery { text: "lamp".into(), ..Default::default() });
        assert_eq!(total, 3);
        assert_eq!(page.len(), 3);
        let (page, total) = lib.search(&AssetQuery {
            text: "lamp".into(),
            limit: 2,
            offset: 2,
            ..Default::default()
        });
        assert_eq!((page.len(), total), (1, 3));
        let (_, total) = lib.search(&AssetQuery { kind: Some(AssetKind::Audio), ..Default::default() });
        assert_eq!(total, 1);
        let (_, total) = lib.search(&AssetQuery { tag: Some("AMBIENCE".into()), ..Default::default() });
        assert_eq!(total, 1);
        assert_eq!(lib.categories(), vec![("props".to_string(), 4)]);
        assert!(lib.tags().contains(&("lamp".to_string(), 3)));
        assert_eq!(lib.duplicates(), vec![vec![a2, a3]]);
    }

    #[test]
    fn licence_verification_is_conservative() {
        let mut lib = AssetLibrary::new();
        // CC-BY but unverified: commercial fails, attribution surfaced.
        let mut by = License::from_spdx("CC-BY-4.0").unwrap();
        by.author = Some("someone".into());
        let a = lib.add(sample_asset("tree", AssetKind::Model, &[], by)).unwrap();
        let v = lib.check_license(a, IntendedUse::Commercial).unwrap();
        assert!(!v.allowed);
        assert!(v.required_attribution.unwrap().contains("someone"));
        // Verified CC0 passes everything, no attribution needed.
        let mut cc0 = License::from_spdx("CC0-1.0").unwrap();
        cc0.verified = true;
        let b = lib.add(sample_asset("rock", AssetKind::Model, &[], cc0)).unwrap();
        let v = lib.check_license(b, IntendedUse::Commercial).unwrap();
        assert!(v.allowed && v.required_attribution.is_none());
        // Verified CC-BY-NC still fails commercial, passes non-commercial.
        let mut nc = License::from_spdx("CC-BY-NC-4.0").unwrap();
        nc.verified = true;
        let c = lib.add(sample_asset("song", AssetKind::Audio, &[], nc)).unwrap();
        assert!(!lib.check_license(c, IntendedUse::Commercial).unwrap().allowed);
        assert!(lib.check_license(c, IntendedUse::NonCommercial).unwrap().allowed);
        // Unknown licence: nothing passes except non-commercial with warning.
        let d = lib.add(sample_asset("mystery", AssetKind::Other, &[], License::unknown())).unwrap();
        assert!(!lib.check_license(d, IntendedUse::Redistribution).unwrap().allowed);
        assert!(License::from_spdx("Made-Up-1.0").is_none());
        // Audit lists only failures.
        let failures: Vec<AssetId> = lib
            .license_audit(IntendedUse::Commercial)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(failures, vec![a, c, d]);
    }

    #[test]
    fn capability_registry_limits_and_json() {
        let mut r = default_registry();
        assert_eq!(r.list(Some("production_x")).len(), 9);
        assert!(r.get("production.export.plan").unwrap().cpu_only);
        assert!(r.get("nope").is_err());
        let dup = r.get("production.export.plan").unwrap().clone();
        assert!(matches!(r.register(dup), Err(ProdError::DuplicateCapability(_))));
        assert!(r.check_limits("production.export.plan", &[("width", 1920.0)]).unwrap().is_empty());
        let v = r.check_limits("production.export.plan", &[("width", 99999.0), ("bogus", 1.0)]).unwrap();
        assert_eq!(v.len(), 2);
        let json = r.to_json();
        assert!(json.contains("\"production.self_correct\""));
        assert!(json.contains("\"max\":16"));
    }

    #[test]
    fn workflow_instantiation_is_deterministic() {
        let mut lib = WorkflowLibrary::new();
        let wf = Workflow {
            id: 0,
            name: "render-and-assemble".into(),
            version: 2,
            params: vec![
                ParamDef { name: "output".into(), required: true, default: None, description: String::new() },
                ParamDef {
                    name: "crf".into(),
                    required: false,
                    default: Some(ParamValue::Number(18.0)),
                    description: String::new(),
                },
            ],
            steps: vec![
                WorkflowStep {
                    capability: "production.export.plan".into(),
                    params: BTreeMap::from([
                        ("output_path".to_string(), ParamValue::Text("{{output}}".into())),
                        ("crf".to_string(), ParamValue::Text("{{crf}}".into())),
                    ]),
                },
                WorkflowStep {
                    capability: "production.jobs.control".into(),
                    params: BTreeMap::from([("action".to_string(), ParamValue::Text("submit".into()))]),
                },
            ],
        };
        let id = lib.add(wf).unwrap();
        lib.validate_against(id, &default_registry()).unwrap();
        let overrides = BTreeMap::from([("output".to_string(), ParamValue::Text("film.mp4".into()))]);
        let plan1 = lib.instantiate(id, &overrides).unwrap();
        let plan2 = lib.instantiate(id, &overrides).unwrap();
        assert_eq!(plan1, plan2, "replay must be identical");
        assert_eq!(plan1.steps[0].params["output_path"], ParamValue::Text("film.mp4".into()));
        assert_eq!(plan1.steps[0].params["crf"], ParamValue::Text("18".into()));
        assert_eq!(plan1.fingerprint.len(), 16);
        // Missing required / unknown override are errors.
        assert!(matches!(
            lib.instantiate(id, &BTreeMap::new()),
            Err(ProdError::MissingParameter(_))
        ));
        let bad = BTreeMap::from([
            ("output".to_string(), ParamValue::Text("x".into())),
            ("nope".to_string(), ParamValue::Bool(true)),
        ]);
        assert!(matches!(lib.instantiate(id, &bad), Err(ProdError::UnknownParameter(_))));
    }

    #[test]
    fn job_lifecycle_progress_and_cancel() {
        let mut q = JobQueue::new();
        let j1 = q.submit("render_shot", "shot 1", 96).unwrap();
        let j2 = q.submit("ffmpeg_mux", "assemble", 1).unwrap();
        let j3 = q.submit("render_shot", "shot 2", 60).unwrap();
        assert_eq!(q.start_next(), Some(j1));
        assert_eq!(q.report_progress(j1, 48, None, "half").unwrap(), 0.5);
        // Progress is monotonic even if a worker reports less.
        assert_eq!(q.report_progress(j1, 10, None, "").unwrap(), 0.5);
        q.pause(j1).unwrap();
        assert!(q.report_progress(j1, 50, None, "").is_err());
        q.resume(j1).unwrap();
        q.complete(j1, "done").unwrap();
        assert_eq!(q.get(j1).unwrap().progress(), 1.0);
        assert!(q.request_cancel(j1).is_err(), "terminal jobs cannot cancel");
        // Queued job cancels immediately.
        assert_eq!(q.request_cancel(j3).unwrap(), JobState::Cancelled);
        // Running job: flag first, acknowledgement second.
        assert_eq!(q.start_next(), Some(j2));
        assert_eq!(q.request_cancel(j2).unwrap(), JobState::Running);
        assert!(q.should_cancel(j2));
        q.mark_cancelled(j2).unwrap();
        assert_eq!(q.get(j2).unwrap().state, JobState::Cancelled);
        let summary: BTreeMap<_, _> = q.summary().into_iter().collect();
        assert_eq!(summary["succeeded"], 1);
        assert_eq!(summary["cancelled"], 2);
        // Failure records the error.
        let j4 = q.submit("render_shot", "shot 3", 10).unwrap();
        q.start(j4).unwrap();
        q.fail(j4, "disk full").unwrap();
        assert_eq!(q.get(j4).unwrap().error.as_deref(), Some("disk full"));
    }

    #[test]
    fn correction_converges_with_before_after_log() {
        // State = number of remaining defects encoded as text length.
        let policy = CorrectionPolicy { max_attempts: 5, target_score: 1.0, patience: 2 };
        let report = run_correction(
            "xxx",
            &policy,
            |s| {
                let score = 1.0 - s.len() as f64 / 3.0;
                (score, if s.is_empty() { None } else { Some(format!("{} defects", s.len())) })
            },
            |s, _issue, _attempt| (s[1..].to_string(), "fixed one defect".to_string()),
        )
        .unwrap();
        assert!(report.success);
        assert_eq!(report.stopped, CorrectionStop::Converged);
        assert_eq!(report.attempts.len(), 3);
        assert!(report.attempts.iter().all(|a| a.improved));
        assert_ne!(report.attempts[0].before_fingerprint, report.attempts[0].after_fingerprint);
        assert_eq!(report.final_state, "");
    }

    #[test]
    fn correction_is_bounded_and_keeps_best_state() {
        // Fixer makes things worse: patience stops it, best state kept.
        let policy = CorrectionPolicy { max_attempts: 10, target_score: 1.0, patience: 2 };
        let report = run_correction(
            "good",
            &policy,
            |s| (if s == "good" { 0.9 } else { 0.1 }, Some("issue".to_string())),
            |_s, _i, _a| ("bad".to_string(), "broke it".to_string()),
        )
        .unwrap();
        assert!(!report.success);
        assert_eq!(report.stopped, CorrectionStop::NoImprovement);
        assert_eq!(report.attempts.len(), 2);
        assert_eq!(report.final_state, "good");
        assert_eq!(report.final_score, 0.9);

        // Slow improver hits the attempt cap exactly.
        let policy = CorrectionPolicy { max_attempts: 3, target_score: 100.0, patience: 9 };
        let report = run_correction(
            "0",
            &policy,
            |s| (s.parse::<f64>().unwrap(), Some("more".to_string())),
            |s, _i, _a| ((s.parse::<i64>().unwrap() + 1).to_string(), "inc".to_string()),
        )
        .unwrap();
        assert_eq!(report.stopped, CorrectionStop::MaxAttempts);
        assert_eq!(report.attempts.len(), 3);
        assert_eq!(report.final_state, "3");

        // Already-good state: zero attempts.
        let report = run_correction("ok", &CorrectionPolicy::default(), |_| (1.0, None), |s, _, _| {
            (s.to_string(), String::new())
        })
        .unwrap();
        assert!(report.success && report.attempts.is_empty());

        // Policy validation enforces the hard cap.
        let bad = CorrectionPolicy { max_attempts: MAX_CORRECTION_ATTEMPTS + 1, ..Default::default() };
        assert!(run_correction("x", &bad, |_| (0.0, None), |s, _, _| (s.into(), String::new())).is_err());
    }

    #[test]
    fn shell_quote_and_fingerprint() {
        assert_eq!(shell_quote("output.mp4"), "output.mp4");
        assert_eq!(shell_quote("a b.mp4"), "'a b.mp4'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(fingerprint("same"), fingerprint("same"));
        assert_ne!(fingerprint("a"), fingerprint("b"));
        assert_eq!(json_escape("a\"b\n"), "a\\\"b\\n");
    }
}
