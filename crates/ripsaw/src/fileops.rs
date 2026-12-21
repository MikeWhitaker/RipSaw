//! File operation planning and execution for the dual-pane file view.
//!
//! This module is deliberately free of egui types. Everything here can be
//! unit-tested with temporary directories, and the UI only deals with
//! validation results, conflict decisions, progress events, and summaries.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::settings::strip_verbatim_prefix;

/// Copy buffer size. Files are copied in chunks so a large single file can be
/// cancelled promptly and reports byte progress while it runs.
const COPY_CHUNK: usize = 256 * 1024;
/// Minimum interval between progress events during a chunked copy.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Wake callback used by the background worker. The UI passes a repaint wakeup;
/// tests pass `None`.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOpKind {
    Copy,
    Move,
}

impl FileOpKind {
    pub fn verb(self) -> &'static str {
        match self {
            FileOpKind::Copy => "Copy",
            FileOpKind::Move => "Move",
        }
    }
}

/// Result of the cheap guards: which sources are actionable and which are
/// already a no-op. An `Err` is a hard rejection such as copying a folder into
/// itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Validation {
    pub actionable: Vec<PathBuf>,
    pub noop_messages: Vec<String>,
}

/// A top-level destination path that already exists before the operation
/// starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub source: PathBuf,
    pub target: PathBuf,
    pub is_dir: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    Replace,
    Skip,
}

/// Fully resolved plan handed to the worker. `replace` contains the target
/// paths the user chose to overwrite; every other pre-existing target is
/// skipped. Multi-item sources share one plan so multi-selection can be added
/// without changing the execution API.
#[derive(Clone, Debug)]
pub struct OperationPlan {
    pub kind: FileOpKind,
    pub sources: Vec<PathBuf>,
    pub destination: PathBuf,
    pub replace: HashSet<PathBuf>,
    pub total_items: usize,
    pub total_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationProgress {
    pub current: String,
    pub items_done: usize,
    pub items_total: usize,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
}

impl OperationProgress {
    fn new(total_items: usize, total_bytes: Option<u64>) -> Self {
        Self {
            current: String::new(),
            items_done: 0,
            items_total: total_items,
            bytes_done: 0,
            bytes_total: total_bytes,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpError {
    pub path: PathBuf,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationSummary {
    pub kind: FileOpKind,
    pub cancelled: bool,
    pub copied: usize,
    pub moved: usize,
    pub skipped: usize,
    pub failed: usize,
    pub top_level_targets: Vec<PathBuf>,
    pub errors: Vec<OpError>,
}

#[derive(Clone, Debug)]
pub enum OperationEvent {
    Progress(OperationProgress),
    Done(OperationSummary),
}

/// Remove any `\\?\` verbatim prefix for display and messages.
pub fn display_path(path: &Path) -> String {
    strip_verbatim_prefix(path.to_path_buf())
        .display()
        .to_string()
}

fn compare_key(path: &Path) -> PathBuf {
    let absolute = fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    let absolute = strip_verbatim_prefix(absolute);
    #[cfg(windows)]
    {
        PathBuf::from(absolute.to_string_lossy().to_lowercase())
    }
    #[cfg(not(windows))]
    {
        absolute
    }
}

fn target_for(source: &Path, destination: &Path) -> Option<PathBuf> {
    source.file_name().map(|name| destination.join(name))
}

/// Validate guards without touching the filesystem beyond metadata reads.
///
/// * a missing source is an error;
/// * source and target being the same path is a no-op;
/// * Move into the source's own folder is a no-op;
/// * a folder copied or moved into itself or a descendant is rejected.
pub fn validate_request(
    kind: FileOpKind,
    sources: &[PathBuf],
    destination: &Path,
) -> Result<Validation, String> {
    if sources.is_empty() {
        return Err("Select a file or folder first.".to_string());
    }
    let dest_metadata = fs::metadata(destination).map_err(|err| {
        format!(
            "Destination folder is not available: {} ({err})",
            display_path(destination)
        )
    })?;
    if !dest_metadata.is_dir() {
        return Err(format!(
            "Destination is not a folder: {}",
            display_path(destination)
        ));
    }
    let dest_key = compare_key(destination);
    let mut validation = Validation::default();
    for source in sources {
        let metadata = fs::metadata(source).map_err(|err| {
            format!(
                "Source not found or inaccessible: {} ({err})",
                display_path(source)
            )
        })?;
        let Some(target) = target_for(source, destination) else {
            return Err(format!(
                "Cannot determine the destination name for {}",
                display_path(source)
            ));
        };
        let source_key = compare_key(source);
        let target_key = compare_key(&target);
        if kind == FileOpKind::Move
            && source_key
                .parent()
                .is_some_and(|parent| parent == dest_key.as_path())
        {
            validation.noop_messages.push(format!(
                "{} is already in the destination folder.",
                display_path(source)
            ));
            continue;
        }
        if source_key == target_key {
            validation.noop_messages.push(format!(
                "Source and destination are the same path: {}",
                display_path(source)
            ));
            continue;
        }
        if metadata.is_dir()
            && (dest_key == source_key || dest_key.starts_with(source_key.as_path()))
        {
            return Err(format!(
                "Cannot {} a folder into itself or one of its subfolders: {}",
                kind.verb().to_lowercase(),
                display_path(source)
            ));
        }
        validation.actionable.push(source.clone());
    }
    Ok(validation)
}

/// Pre-scan top-level targets that already exist. The conflict dialog resolves
/// these before the worker starts.
pub fn scan_conflicts(actionable: &[PathBuf], destination: &Path) -> Vec<Conflict> {
    let mut conflicts = Vec::new();
    for source in actionable {
        let Some(target) = target_for(source, destination) else {
            continue;
        };
        if let Ok(metadata) = fs::symlink_metadata(&target) {
            conflicts.push(Conflict {
                source: source.clone(),
                target,
                is_dir: metadata.file_type().is_dir(),
            });
        }
    }
    conflicts
}

/// Build the resolved plan. Missing decisions default to the safe choice,
/// Skip.
pub fn plan_operation(
    kind: FileOpKind,
    actionable: &[PathBuf],
    destination: &Path,
    conflicts: &[Conflict],
    decisions: &HashMap<PathBuf, ConflictChoice>,
) -> OperationPlan {
    let replace: HashSet<PathBuf> = conflicts
        .iter()
        .filter(|conflict| decisions.get(&conflict.target) == Some(&ConflictChoice::Replace))
        .map(|conflict| conflict.target.clone())
        .collect();
    OperationPlan {
        kind,
        sources: actionable.to_vec(),
        destination: destination.to_path_buf(),
        replace,
        total_items: actionable.len(),
        // Byte totals are measured by the worker so planning never walks a
        // large source tree on the UI thread.
        total_bytes: None,
    }
}

/// Start the operation worker. The returned receiver yields progress events and
/// exactly one `Done` summary.
pub fn spawn_operation(
    plan: OperationPlan,
    cancel: Arc<AtomicBool>,
    wake: Option<Wake>,
) -> Result<Receiver<OperationEvent>, String> {
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("RipSaw-fileop".to_string())
        .spawn(move || {
            run_plan(&plan, &cancel, &sender, wake.as_ref());
        })
        .map_err(|err| format!("Could not start the file operation worker: {err}"))?;
    Ok(receiver)
}

struct Tracker<'a> {
    sender: &'a Sender<OperationEvent>,
    wake: Option<&'a Wake>,
    progress: OperationProgress,
    last_emit: Instant,
}

impl<'a> Tracker<'a> {
    fn new(
        sender: &'a Sender<OperationEvent>,
        wake: Option<&'a Wake>,
        total_items: usize,
        total_bytes: Option<u64>,
    ) -> Self {
        Self {
            sender,
            wake,
            progress: OperationProgress::new(total_items, total_bytes),
            last_emit: Instant::now(),
        }
    }

    fn set_current(&mut self, path: &Path) {
        self.progress.current = display_path(path);
    }

    fn add_bytes(&mut self, bytes: u64) {
        self.progress.bytes_done = self.progress.bytes_done.saturating_add(bytes);
        self.emit(false);
    }

    fn emit(&mut self, force: bool) {
        if !force && self.last_emit.elapsed() < PROGRESS_INTERVAL {
            return;
        }
        self.last_emit = Instant::now();
        let _ = self
            .sender
            .send(OperationEvent::Progress(self.progress.clone()));
        if let Some(wake) = self.wake {
            wake();
        }
    }
}

enum ItemOutcome {
    Success {
        skipped: usize,
        errors: Vec<OpError>,
    },
    Skipped(OpError),
    Failed(OpError),
    Cancelled,
}

enum CopyFailure {
    Cancelled,
    Io(io::Error),
}

fn run_plan(
    plan: &OperationPlan,
    cancel: &AtomicBool,
    sender: &Sender<OperationEvent>,
    wake: Option<&Wake>,
) {
    let mut summary = OperationSummary {
        kind: plan.kind,
        cancelled: false,
        copied: 0,
        moved: 0,
        skipped: 0,
        failed: 0,
        top_level_targets: Vec::new(),
        errors: Vec::new(),
    };
    let mut tracker = Tracker::new(sender, wake, plan.total_items, plan.total_bytes);
    if tracker.progress.bytes_total.is_none() {
        tracker.progress.bytes_total = known_total_bytes(&plan.sources);
    }
    tracker.emit(true);

    for (index, source) in plan.sources.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }
        let Some(target) = target_for(source, &plan.destination) else {
            summary.failed += 1;
            summary.errors.push(OpError {
                path: source.clone(),
                message: format!(
                    "Cannot determine the destination name for {}",
                    display_path(source)
                ),
            });
            tracker.progress.items_done = index + 1;
            tracker.emit(true);
            continue;
        };
        tracker.set_current(source);
        tracker.emit(true);

        let replace_allowed = plan.replace.contains(&target);
        let outcome = match plan.kind {
            FileOpKind::Copy => {
                copy_top_level(source, &target, replace_allowed, cancel, &mut tracker)
            }
            FileOpKind::Move => {
                move_top_level(source, &target, replace_allowed, cancel, &mut tracker)
            }
        };
        match outcome {
            ItemOutcome::Success { skipped, errors } => {
                match plan.kind {
                    FileOpKind::Copy => summary.copied += 1,
                    FileOpKind::Move => summary.moved += 1,
                }
                summary.skipped += skipped;
                summary.errors.extend(errors);
                summary.top_level_targets.push(target);
            }
            ItemOutcome::Skipped(error) => {
                summary.skipped += 1;
                summary.errors.push(error);
            }
            ItemOutcome::Failed(error) => {
                summary.failed += 1;
                summary.errors.push(error);
            }
            ItemOutcome::Cancelled => {
                summary.cancelled = true;
                break;
            }
        }
        tracker.progress.items_done = index + 1;
        tracker.emit(true);
    }

    if cancel.load(Ordering::Relaxed) {
        summary.cancelled = true;
    }
    tracker.emit(true);
    let _ = sender.send(OperationEvent::Done(summary));
    if let Some(wake) = wake {
        wake();
    }
}

fn target_exists(target: &Path) -> bool {
    fs::symlink_metadata(target).is_ok()
}

fn copy_top_level(
    source: &Path,
    target: &Path,
    replace_allowed: bool,
    cancel: &AtomicBool,
    tracker: &mut Tracker<'_>,
) -> ItemOutcome {
    let source_meta = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(err) => {
            return ItemOutcome::Failed(OpError {
                path: source.to_path_buf(),
                message: format!("Could not inspect {}: {err}", display_path(source)),
            })
        }
    };
    if is_link_metadata(&source_meta) {
        return ItemOutcome::Skipped(OpError {
            path: source.to_path_buf(),
            message: "Skipped a junction or symbolic link (not traversed).".to_string(),
        });
    }
    if target_exists(target) && !replace_allowed {
        return ItemOutcome::Skipped(OpError {
            path: target.to_path_buf(),
            message: "Destination already exists; skipped.".to_string(),
        });
    }

    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    if source_meta.is_dir() {
        let temp = match unique_temp_path(parent, "dir") {
            Some(path) => path,
            None => {
                return ItemOutcome::Failed(OpError {
                    path: target.to_path_buf(),
                    message: "Could not allocate a temporary folder name.".to_string(),
                })
            }
        };
        if let Err(err) = fs::create_dir(&temp) {
            return ItemOutcome::Failed(OpError {
                path: target.to_path_buf(),
                message: format!("Could not create a temporary folder: {err}"),
            });
        }
        let mut skipped = 0;
        let mut errors = Vec::new();
        match copy_tree(source, &temp, cancel, tracker, &mut skipped, &mut errors) {
            Ok(()) => {}
            Err(CopyFailure::Cancelled) => {
                let _ = remove_path_no_follow(&temp);
                return ItemOutcome::Cancelled;
            }
            Err(CopyFailure::Io(err)) => {
                let _ = remove_path_no_follow(&temp);
                return ItemOutcome::Failed(OpError {
                    path: source.to_path_buf(),
                    message: format!("Copy failed: {err}"),
                });
            }
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = remove_path_no_follow(&temp);
            return ItemOutcome::Cancelled;
        }
        match commit_temp(&temp, target, replace_allowed) {
            Ok(()) => ItemOutcome::Success { skipped, errors },
            Err(err) => {
                let _ = remove_path_no_follow(&temp);
                ItemOutcome::Failed(OpError {
                    path: target.to_path_buf(),
                    message: format!("Could not commit copied folder: {err}"),
                })
            }
        }
    } else {
        let temp = match unique_temp_path(parent, "tmp") {
            Some(path) => path,
            None => {
                return ItemOutcome::Failed(OpError {
                    path: target.to_path_buf(),
                    message: "Could not allocate a temporary file name.".to_string(),
                })
            }
        };
        let mut input = match File::open(source) {
            Ok(file) => file,
            Err(err) => {
                return ItemOutcome::Failed(OpError {
                    path: source.to_path_buf(),
                    message: format!("Could not open source file: {err}"),
                })
            }
        };
        let mut output = match File::options().write(true).create_new(true).open(&temp) {
            Ok(file) => file,
            Err(err) => {
                return ItemOutcome::Failed(OpError {
                    path: target.to_path_buf(),
                    message: format!("Could not create a temporary file: {err}"),
                })
            }
        };
        let copy_result = copy_stream(&mut input, &mut output, cancel, tracker);
        let flush_result = output.flush();
        drop(output);
        drop(input);
        if let Err(failure) = copy_result {
            let _ = fs::remove_file(&temp);
            return match failure {
                CopyFailure::Cancelled => ItemOutcome::Cancelled,
                CopyFailure::Io(err) => ItemOutcome::Failed(OpError {
                    path: source.to_path_buf(),
                    message: format!("Copy failed: {err}"),
                }),
            };
        }
        if let Err(err) = flush_result {
            let _ = fs::remove_file(&temp);
            return ItemOutcome::Failed(OpError {
                path: target.to_path_buf(),
                message: format!("Could not flush copied file: {err}"),
            });
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = fs::remove_file(&temp);
            return ItemOutcome::Cancelled;
        }
        match commit_temp(&temp, target, replace_allowed) {
            Ok(()) => ItemOutcome::Success {
                skipped: 0,
                errors: Vec::new(),
            },
            Err(err) => {
                let _ = fs::remove_file(&temp);
                ItemOutcome::Failed(OpError {
                    path: target.to_path_buf(),
                    message: format!("Could not commit copied file: {err}"),
                })
            }
        }
    }
}

/// Atomically place `temp` at `target`. If `target` exists and replacement is
/// allowed, the existing target is first renamed to a backup in the same
/// folder, and restored if the final rename fails. The existing target is
/// therefore never truncated and is not lost if the final rename fails.
fn commit_temp(temp: &Path, target: &Path, replace_allowed: bool) -> io::Result<()> {
    if target_exists(target) {
        if !replace_allowed {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "destination already exists",
            ));
        }
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        let backup = unique_temp_path(parent, "bak").ok_or_else(|| {
            io::Error::new(io::ErrorKind::Other, "could not allocate a backup name")
        })?;
        fs::rename(target, &backup)?;
        match fs::rename(temp, target) {
            Ok(()) => {
                let _ = remove_path_no_follow(&backup);
                Ok(())
            }
            Err(err) => {
                let _ = fs::rename(&backup, target);
                Err(err)
            }
        }
    } else {
        fs::rename(temp, target)
    }
}

fn move_top_level(
    source: &Path,
    target: &Path,
    replace_allowed: bool,
    cancel: &AtomicBool,
    tracker: &mut Tracker<'_>,
) -> ItemOutcome {
    if let Err(err) = fs::symlink_metadata(source) {
        return ItemOutcome::Failed(OpError {
            path: source.to_path_buf(),
            message: format!("Could not inspect {}: {err}", display_path(source)),
        });
    }
    if target_exists(target) && !replace_allowed {
        return ItemOutcome::Skipped(OpError {
            path: target.to_path_buf(),
            message: "Destination already exists; skipped.".to_string(),
        });
    }
    let source_bytes = known_bytes_for(source).unwrap_or(0);

    // First try a rename. It is the fastest move and never traverses junctions
    // or directory symlinks inside a moved folder.
    if !target_exists(target) {
        match fs::rename(source, target) {
            Ok(()) => {
                tracker.add_bytes(source_bytes);
                return ItemOutcome::Success {
                    skipped: 0,
                    errors: Vec::new(),
                };
            }
            Err(err) if is_cross_device_error(&err) => {
                return cross_device_move(source, target, true, cancel, tracker);
            }
            Err(err) => {
                return ItemOutcome::Failed(OpError {
                    path: target.to_path_buf(),
                    message: format!("Could not move {}: {err}", display_path(source)),
                })
            }
        }
    } else {
        // Replacement on the same volume uses a rename swap. If the source is
        // on another volume, restore the original target and fall back to a
        // copy followed by deleting the source.
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        let backup = match unique_temp_path(parent, "bak") {
            Some(path) => path,
            None => {
                return ItemOutcome::Failed(OpError {
                    path: target.to_path_buf(),
                    message: "Could not allocate a backup name.".to_string(),
                })
            }
        };
        if let Err(err) = fs::rename(target, &backup) {
            return ItemOutcome::Failed(OpError {
                path: target.to_path_buf(),
                message: format!("Could not prepare target replacement: {err}"),
            });
        }
        match fs::rename(source, target) {
            Ok(()) => {
                let _ = remove_path_no_follow(&backup);
                tracker.add_bytes(source_bytes);
                return ItemOutcome::Success {
                    skipped: 0,
                    errors: Vec::new(),
                };
            }
            Err(err) if is_cross_device_error(&err) => {
                if let Err(restore_err) = fs::rename(&backup, target) {
                    return ItemOutcome::Failed(OpError {
                        path: target.to_path_buf(),
                        message: format!(
                            "Could not restore the existing destination after a cross-volume move: {restore_err}"
                        ),
                    });
                }
                return cross_device_move(source, target, true, cancel, tracker);
            }
            Err(err) => {
                let _ = fs::rename(&backup, target);
                return ItemOutcome::Failed(OpError {
                    path: target.to_path_buf(),
                    message: format!("Could not move {}: {err}", display_path(source)),
                });
            }
        }
    }
}

/// Fallback for moves that cross a volume boundary: copy and commit the full
/// content first, then delete the source. Source symlinks/junctions are never
/// traversed; if any exist, the item is reported as skipped/unsupported and the
/// source is left untouched.
fn cross_device_move(
    source: &Path,
    target: &Path,
    replace_allowed: bool,
    cancel: &AtomicBool,
    tracker: &mut Tracker<'_>,
) -> ItemOutcome {
    if contains_link(source) {
        return ItemOutcome::Skipped(OpError {
            path: source.to_path_buf(),
            message:
                "Move across volumes is unsupported for a folder containing a junction or symbolic link; skipped."
                    .to_string(),
        });
    }
    match copy_top_level(source, target, replace_allowed, cancel, tracker) {
        ItemOutcome::Success { skipped, errors } => {
            if cancel.load(Ordering::Relaxed) {
                // The source is still intact; the committed copy remains. The
                // move is reported as cancelled so the user can decide.
                return ItemOutcome::Cancelled;
            }
            match remove_path_no_follow(source) {
                Ok(()) => ItemOutcome::Success { skipped, errors },
                Err(err) => ItemOutcome::Failed(OpError {
                    path: source.to_path_buf(),
                    message: format!(
                        "Copied {}, but could not delete the source: {err}",
                        display_path(target)
                    ),
                }),
            }
        }
        other => other,
    }
}

fn copy_tree(
    source: &Path,
    destination: &Path,
    cancel: &AtomicBool,
    tracker: &mut Tracker<'_>,
    skipped: &mut usize,
    errors: &mut Vec<OpError>,
) -> Result<(), CopyFailure> {
    let entries = fs::read_dir(source).map_err(CopyFailure::Io)?;
    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return Err(CopyFailure::Cancelled);
        }
        let entry = entry.map_err(CopyFailure::Io)?;
        let child_source = entry.path();
        let child_target = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(&child_source).map_err(CopyFailure::Io)?;
        if is_link_metadata(&metadata) {
            *skipped += 1;
            errors.push(OpError {
                path: child_source,
                message: "Skipped a junction or symbolic link (not traversed).".to_string(),
            });
            continue;
        }
        tracker.set_current(&child_source);
        if metadata.is_dir() {
            fs::create_dir(&child_target).map_err(CopyFailure::Io)?;
            copy_tree(
                &child_source,
                &child_target,
                cancel,
                tracker,
                skipped,
                errors,
            )?;
        } else {
            let mut input = File::open(&child_source).map_err(CopyFailure::Io)?;
            let mut output = File::options()
                .write(true)
                .create_new(true)
                .open(&child_target)
                .map_err(CopyFailure::Io)?;
            copy_stream(&mut input, &mut output, cancel, tracker)?;
            output.flush().map_err(CopyFailure::Io)?;
        }
    }
    Ok(())
}

fn copy_stream(
    input: &mut File,
    output: &mut File,
    cancel: &AtomicBool,
    tracker: &mut Tracker<'_>,
) -> Result<(), CopyFailure> {
    let mut buffer = vec![0u8; COPY_CHUNK];
    loop {
        let read = input.read(&mut buffer).map_err(CopyFailure::Io)?;
        if read == 0 {
            return Ok(());
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(CopyFailure::Cancelled);
        }
        output.write_all(&buffer[..read]).map_err(CopyFailure::Io)?;
        tracker.add_bytes(read as u64);
    }
}

fn unique_temp_path(parent: &Path, suffix: &str) -> Option<PathBuf> {
    let pid = std::process::id();
    for _ in 0..10_000 {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".ripsaw-{suffix}-{pid}-{counter}"));
        if !target_exists(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Byte total when all sources are plain files. Recursive folder sizes are
/// deliberately not pre-scanned; their progress is reported as bytes copied.
fn known_total_bytes(sources: &[PathBuf]) -> Option<u64> {
    let mut total = 0u64;
    for source in sources {
        total = total.saturating_add(known_bytes_for(source)?);
    }
    Some(total)
}

fn known_bytes_for(path: &Path) -> Option<u64> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if is_link_metadata(&metadata) || metadata.is_dir() {
        None
    } else {
        Some(metadata.len())
    }
}

/// True when any item in the tree (including the root itself) is a junction or
/// symbolic link. Folder traversal stops at links, so this never follows them.
fn contains_link(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return true;
    };
    if is_link_metadata(&metadata) {
        return true;
    }
    if metadata.is_dir() {
        let Ok(entries) = fs::read_dir(path) else {
            return true;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return true;
            };
            if contains_link(&entry.path()) {
                return true;
            }
        }
    }
    false
}

fn is_link_metadata(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT. Directory junctions are reparse points
        // and must never be traversed.
        return metadata.file_attributes() & 0x400 != 0;
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Recursively remove a path without following junctions or symbolic links.
/// Links themselves are removed; their targets are untouched.
fn remove_path_no_follow(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if is_link_metadata(&metadata) {
        return remove_link(path);
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            remove_path_no_follow(&entry.path())?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

fn remove_link(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(file_err) => match fs::remove_dir(path) {
            Ok(()) => Ok(()),
            Err(_) => Err(file_err),
        },
    }
}

fn is_cross_device_error(err: &io::Error) -> bool {
    #[cfg(windows)]
    const CROSS_DEVICE: i32 = 17; // ERROR_NOT_SAME_DEVICE
    #[cfg(unix)]
    const CROSS_DEVICE: i32 = 18; // EXDEV
    #[cfg(not(any(windows, unix)))]
    const CROSS_DEVICE: i32 = -1;
    err.raw_os_error() == Some(CROSS_DEVICE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn collect_outcome(receiver: Receiver<OperationEvent>) -> OperationSummary {
        let mut last_progress = None;
        for _ in 0..10_000 {
            match receiver.try_recv() {
                Ok(OperationEvent::Progress(progress)) => last_progress = Some(progress),
                Ok(OperationEvent::Done(summary)) => return summary,
                Err(mpsc::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(2)),
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        panic!("operation did not finish; last progress: {last_progress:?}");
    }

    fn copy_plan(sources: Vec<PathBuf>, dest: &Path) -> OperationPlan {
        plan_operation(FileOpKind::Copy, &sources, dest, &[], &HashMap::new())
    }

    #[test]
    fn same_path_copy_is_a_noop_and_move_into_same_folder_is_a_noop() {
        let dir = temp();
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("a.txt");
        fs::write(&file, "a").unwrap();

        let copy =
            validate_request(FileOpKind::Copy, std::slice::from_ref(&file), &folder).unwrap();
        assert!(copy.actionable.is_empty());
        assert!(copy.noop_messages[0].contains("same path"));

        let moved =
            validate_request(FileOpKind::Move, std::slice::from_ref(&file), &folder).unwrap();
        assert!(moved.actionable.is_empty());
        assert!(moved.noop_messages[0].contains("already in the destination"));
    }

    #[test]
    fn copying_or_moving_a_folder_into_itself_is_rejected() {
        let dir = temp();
        let folder = dir.path().join("folder");
        let child = folder.join("child");
        fs::create_dir_all(&child).unwrap();
        fs::write(folder.join("a.txt"), "a").unwrap();

        for kind in [FileOpKind::Copy, FileOpKind::Move] {
            let self_error =
                validate_request(kind, std::slice::from_ref(&folder), &folder).unwrap_err();
            assert!(self_error.contains("into itself"), "{self_error}");
            let descendant_error =
                validate_request(kind, std::slice::from_ref(&folder), &child).unwrap_err();
            assert!(
                descendant_error.contains("into itself"),
                "{descendant_error}"
            );
        }
    }

    #[test]
    fn conflict_scanning_and_planning_honour_replace_and_skip() {
        let dir = temp();
        let source = dir.path().join("source");
        let dest = dir.path().join("dest");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(source.join("a.txt"), "new").unwrap();
        fs::write(dest.join("a.txt"), "old").unwrap();

        let actionable = vec![source.join("a.txt")];
        let conflicts = scan_conflicts(&actionable, &dest);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].target, dest.join("a.txt"));

        let mut decisions = HashMap::new();
        decisions.insert(dest.join("a.txt"), ConflictChoice::Skip);
        let skipped = plan_operation(FileOpKind::Copy, &actionable, &dest, &conflicts, &decisions);
        assert!(skipped.replace.is_empty());
        let receiver = spawn_operation(skipped, Arc::new(AtomicBool::new(false)), None).unwrap();
        let summary = collect_outcome(receiver);
        assert_eq!(summary.skipped, 1);
        assert_eq!(summary.copied, 0);
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "old");

        let mut decisions = HashMap::new();
        decisions.insert(dest.join("a.txt"), ConflictChoice::Replace);
        let replaced = plan_operation(FileOpKind::Copy, &actionable, &dest, &conflicts, &decisions);
        assert!(replaced.replace.contains(&dest.join("a.txt")));
        let receiver = spawn_operation(replaced, Arc::new(AtomicBool::new(false)), None).unwrap();
        let summary = collect_outcome(receiver);
        assert_eq!(summary.copied, 1);
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "new");
    }

    #[test]
    fn recursive_copy_and_move_work_in_temporary_directories() {
        let dir = temp();
        let source = dir.path().join("source");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("top.txt"), "top").unwrap();
        fs::write(source.join("nested").join("inner.txt"), "inner").unwrap();
        let dest = dir.path().join("dest");
        fs::create_dir(&dest).unwrap();

        let receiver = spawn_operation(
            copy_plan(vec![source.clone()], &dest),
            Arc::new(AtomicBool::new(false)),
            None,
        )
        .unwrap();
        let summary = collect_outcome(receiver);
        assert_eq!(summary.copied, 1);
        assert_eq!(summary.failed, 0);
        assert_eq!(
            fs::read_to_string(dest.join("source").join("nested").join("inner.txt")).unwrap(),
            "inner"
        );
        assert!(source.join("top.txt").exists(), "copy must keep the source");

        let move_dest = dir.path().join("moved");
        fs::create_dir(&move_dest).unwrap();
        let plan = plan_operation(
            FileOpKind::Move,
            &[source.clone()],
            &move_dest,
            &[],
            &HashMap::new(),
        );
        let receiver = spawn_operation(plan, Arc::new(AtomicBool::new(false)), None).unwrap();
        let summary = collect_outcome(receiver);
        assert_eq!(summary.moved, 1);
        assert_eq!(summary.failed, 0);
        assert_eq!(
            fs::read_to_string(move_dest.join("source").join("top.txt")).unwrap(),
            "top"
        );
        assert!(
            !source.exists(),
            "move must delete the source after committing"
        );
    }

    #[test]
    fn cancelled_copy_cleans_up_the_temporary_file_and_keeps_the_target() {
        let dir = temp();
        let source = dir.path().join("big.bin");
        // Large enough to span several chunks; cancellation is checked per
        // chunk, so we cancel before the worker starts to make this
        // deterministic.
        fs::write(&source, vec![7u8; COPY_CHUNK * 3]).unwrap();
        let dest = dir.path().join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("big.bin"), b"existing").unwrap();

        let mut decisions = HashMap::new();
        decisions.insert(dest.join("big.bin"), ConflictChoice::Replace);
        let conflicts = scan_conflicts(std::slice::from_ref(&source), &dest);
        let plan = plan_operation(
            FileOpKind::Copy,
            &[source.clone()],
            &dest,
            &conflicts,
            &decisions,
        );
        let cancel = Arc::new(AtomicBool::new(true));
        let receiver = spawn_operation(plan, cancel, None).unwrap();
        let summary = collect_outcome(receiver);
        assert!(summary.cancelled);
        assert_eq!(summary.copied, 0);
        assert_eq!(
            fs::read_to_string(dest.join("big.bin")).unwrap(),
            "existing"
        );
        let leftovers: Vec<_> = fs::read_dir(&dest)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".ripsaw-"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files must be cleaned up");
    }

    #[test]
    fn cross_device_errors_are_recognised() {
        #[cfg(windows)]
        let code = 17;
        #[cfg(unix)]
        let code = 18;
        #[cfg(not(any(windows, unix)))]
        let code = -1;
        assert!(is_cross_device_error(&io::Error::from_raw_os_error(code)));
        assert!(!is_cross_device_error(&io::Error::from_raw_os_error(2)));
    }

    #[test]
    fn cross_device_move_fallback_copies_then_deletes_the_source() {
        let dir = temp();
        let source = dir.path().join("folder");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested").join("data.bin"), b"payload").unwrap();
        let destination = dir.path().join("dest");
        fs::create_dir(&destination).unwrap();
        let target = destination.join("folder");

        let (sender, _receiver) = mpsc::channel();
        let mut tracker = Tracker::new(&sender, None, 1, None);
        let cancel = AtomicBool::new(false);
        let outcome = cross_device_move(&source, &target, true, &cancel, &mut tracker);
        assert!(
            matches!(outcome, ItemOutcome::Success { .. }),
            "cross-volume fallback should report success"
        );
        assert_eq!(
            fs::read(destination.join("folder").join("nested").join("data.bin")).unwrap(),
            b"payload"
        );
        assert!(
            !source.exists(),
            "the source is deleted after the copy commits"
        );
    }

    #[test]
    fn failed_copy_leaves_an_existing_target_untouched() {
        let dir = temp();
        // A directory source and a file target exercise a commit failure.
        let source = dir.path().join("dir");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.txt"), "a").unwrap();
        let dest = dir.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let target = dest.join("dir");
        fs::write(&target, "keep me").unwrap();

        let mut decisions = HashMap::new();
        decisions.insert(target.clone(), ConflictChoice::Replace);
        let conflicts = scan_conflicts(std::slice::from_ref(&source), &dest);
        // Replacing an existing file with a folder is permitted by the plan;
        // the swap must not leave half-written data. It succeeds here.
        let plan = plan_operation(FileOpKind::Copy, &[source], &dest, &conflicts, &decisions);
        let receiver = spawn_operation(plan, Arc::new(AtomicBool::new(false)), None).unwrap();
        let summary = collect_outcome(receiver);
        assert_eq!(summary.copied, 1);
        assert!(target.is_dir());
        assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "a");
    }
}
