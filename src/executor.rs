use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::cli::SortMode;
use crate::config::AppConfig;
use crate::planner::PlanEntry;
use crate::scanner::EntryKind;

static JOURNAL_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutedOp {
    pub from: PathBuf,
    pub to: PathBuf,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoJournal {
    pub id: String,
    pub timestamp: DateTime<Utc>,
    pub root: PathBuf,
    pub mode: SortMode,
    pub provider: String,
    pub operations: Vec<ExecutedOp>,
    pub created_dirs: Vec<PathBuf>,
    pub undone: bool,
}

#[derive(Debug, Default)]
pub struct ExecutionSummary {
    pub journal_id: Option<String>,
    pub succeeded: Vec<ExecutedOp>,
    pub skipped: usize,
    pub failures: Vec<(PathBuf, String)>,
}

pub fn apply_plan(
    root: &Path,
    entries: &[PlanEntry],
    mode: SortMode,
    provider_label: &str,
) -> Result<ExecutionSummary> {
    apply_plan_in_history_dir(root, entries, mode, provider_label, &AppConfig::history_dir())
}

pub fn apply_plan_in_history_dir(
    root: &Path,
    entries: &[PlanEntry],
    mode: SortMode,
    provider_label: &str,
    history_dir: &Path,
) -> Result<ExecutionSummary> {
    let mut summary = ExecutionSummary::default();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let mut created_dir_set: HashSet<PathBuf> = HashSet::new();

    let actionable: Vec<&PlanEntry> = entries
        .iter()
        .filter(|e| e.approved && !e.is_no_op && e.item.path != e.target_path)
        .collect();

    summary.skipped = entries.len().saturating_sub(actionable.len());
    if actionable.is_empty() {
        return Ok(summary);
    }

    let ops_to_run: Vec<(PathBuf, PathBuf, EntryKind)> = actionable
        .into_iter()
        .map(|e| (e.item.path.clone(), e.target_path.clone(), e.item.kind))
        .collect();

    execute_move_batch(
        root,
        &ops_to_run,
        &mut summary.succeeded,
        &mut summary.failures,
        &mut created_dirs,
        &mut created_dir_set,
    );

    if !summary.succeeded.is_empty() {
        let now = Utc::now();
        let seq = JOURNAL_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!(
            "{}-{:03}-{}-{}",
            now.format("%Y%m%d-%H%M%S"),
            now.timestamp_subsec_millis(),
            std::process::id(),
            seq
        );
        let journal = UndoJournal {
            id: id.clone(),
            timestamp: now,
            root: root.to_path_buf(),
            mode,
            provider: provider_label.to_string(),
            operations: summary.succeeded.clone(),
            created_dirs,
            undone: false,
        };
        save_journal_in_dir(&journal, history_dir)?;
        summary.journal_id = Some(id);
    }

    Ok(summary)
}

fn execute_move_batch(
    staging_root: &Path,
    ops: &[(PathBuf, PathBuf, EntryKind)],
    succeeded: &mut Vec<ExecutedOp>,
    failures: &mut Vec<(PathBuf, String)>,
    created_dirs: &mut Vec<PathBuf>,
    created_dir_set: &mut HashSet<PathBuf>,
) {
    let pending_sources: HashSet<PathBuf> = ops.iter().map(|(src, _, _)| src.clone()).collect();

    let mut staged: Vec<(PathBuf, PathBuf, PathBuf, EntryKind)> = Vec::new();
    let mut direct: Vec<(PathBuf, PathBuf, EntryKind)> = Vec::new();

    for (src, dst, kind) in ops {
        if pending_sources.contains(dst) {
            let seq = JOURNAL_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp_path = staging_root.join(format!(
                ".dirsort-tmp-{}-{}-{}",
                std::process::id(),
                seq,
                staged.len()
            ));
            staged.push((src.clone(), tmp_path, dst.clone(), *kind));
        } else {
            direct.push((src.clone(), dst.clone(), *kind));
        }
    }

    // Phase 1: Stage any source whose destination is currently occupied by another pending source
    let mut staged_ok = Vec::new();
    for (orig, tmp, dest, kind) in staged {
        if !orig.exists() {
            failures.push((orig, "Source path no longer exists".to_string()));
            continue;
        }
        match move_entry(&orig, &tmp) {
            Ok(()) => staged_ok.push((orig, tmp, dest, kind)),
            Err(e) => failures.push((orig, e.to_string())),
        }
    }

    // Phase 2: Execute non-cyclic direct moves
    for (orig, dest, kind) in direct {
        if !orig.exists() {
            failures.push((orig, "Source path no longer exists".to_string()));
            continue;
        }
        if let Some(parent) = dest.parent() {
            if !parent.exists() {
                if let Err(e) = fs::create_dir_all(parent) {
                    failures.push((orig, e.to_string()));
                    continue;
                }
                if created_dir_set.insert(parent.to_path_buf()) {
                    created_dirs.push(parent.to_path_buf());
                }
            }
        }
        if dest.exists() {
            failures.push((
                orig,
                format!("Destination already exists: {}", dest.display()),
            ));
            continue;
        }
        match move_entry(&orig, &dest) {
            Ok(()) => succeeded.push(ExecutedOp {
                from: orig,
                to: dest,
                kind,
            }),
            Err(e) => failures.push((orig, e.to_string())),
        }
    }

    // Phase 3: Move staged items into their final destinations
    for (orig, tmp, dest, kind) in staged_ok {
        if let Some(parent) = dest.parent() {
            if !parent.exists() {
                if let Err(e) = fs::create_dir_all(parent) {
                    let _ = move_entry(&tmp, &orig);
                    failures.push((orig, e.to_string()));
                    continue;
                }
                if created_dir_set.insert(parent.to_path_buf()) {
                    created_dirs.push(parent.to_path_buf());
                }
            }
        }
        if dest.exists() {
            let _ = move_entry(&tmp, &orig);
            failures.push((
                orig,
                format!("Destination already exists: {}", dest.display()),
            ));
            continue;
        }
        match move_entry(&tmp, &dest) {
            Ok(()) => succeeded.push(ExecutedOp {
                from: orig,
                to: dest,
                kind,
            }),
            Err(e) => {
                let _ = move_entry(&tmp, &orig);
                failures.push((orig, e.to_string()));
            }
        }
    }
}

pub fn list_journals() -> Result<Vec<UndoJournal>> {
    list_journals_in_dir(&AppConfig::history_dir())
}

pub fn list_journals_in_dir(dir: &Path) -> Result<Vec<UndoJournal>> {
    if !dir.exists() {
        return Ok(vec![]);
    }
    let mut journals = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(j) = serde_json::from_str::<UndoJournal>(&raw) {
                journals.push(j);
            }
        }
    }
    journals.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    Ok(journals)
}

#[derive(Debug)]
pub struct UndoSummary {
    pub journal_id: String,
    pub restored: usize,
    pub removed_empty_dirs: usize,
    pub failures: Vec<(PathBuf, String)>,
}

pub fn undo_run(id: Option<&str>, dry_run: bool) -> Result<UndoSummary> {
    undo_run_in_dir(id, dry_run, &AppConfig::history_dir())
}

pub fn undo_run_in_dir(id: Option<&str>, dry_run: bool, history_dir: &Path) -> Result<UndoSummary> {
    let journals = list_journals_in_dir(history_dir)?;
    let mut target = if let Some(wanted) = id {
        journals
            .into_iter()
            .find(|j| j.id == wanted)
            .ok_or_else(|| anyhow::anyhow!("No undo journal found with id '{}'", wanted))?
    } else {
        journals
            .into_iter()
            .find(|j| !j.undone)
            .ok_or_else(|| anyhow::anyhow!("No active undo history available"))?
    };

    if target.undone {
        bail!("Run '{}' has already been undone.", target.id);
    }

    let mut summary = UndoSummary {
        journal_id: target.id.clone(),
        restored: 0,
        removed_empty_dirs: 0,
        failures: Vec::new(),
    };

    if dry_run {
        summary.restored = target.operations.len();
        return Ok(summary);
    }

    let reverse_ops: Vec<(PathBuf, PathBuf, EntryKind)> = target
        .operations
        .iter()
        .rev()
        .map(|op| (op.to.clone(), op.from.clone(), op.kind))
        .collect();

    let mut restored_ops = Vec::new();
    let mut dummy_created = Vec::new();
    let mut dummy_set = HashSet::new();

    execute_move_batch(
        &target.root,
        &reverse_ops,
        &mut restored_ops,
        &mut summary.failures,
        &mut dummy_created,
        &mut dummy_set,
    );
    summary.restored = restored_ops.len();

    // Remove empty category directories created during the original run
    for dir in target.created_dirs.iter().rev() {
        if dir.exists() && is_dir_empty(dir) && fs::remove_dir(dir).is_ok() {
            summary.removed_empty_dirs += 1;
        }
    }
    if summary.failures.is_empty() {
        target.undone = true;
        save_journal_in_dir(&target, history_dir)?;
    }

    Ok(summary)
}

fn save_journal_in_dir(journal: &UndoJournal, dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.json", journal.id));
    let data = serde_json::to_string_pretty(journal)?;
    fs::write(&path, data)
        .with_context(|| format!("Failed to save undo journal {}", path.display()))?;
    Ok(())
}

pub fn move_entry(src: &Path, dst: &Path) -> Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(err) => {
            // Fallback for cross-device moves (EXDEV)
            if err.raw_os_error() == Some(18) {
                copy_recursive(src, dst)?;
                if src.is_dir() {
                    fs::remove_dir_all(src)?;
                } else {
                    fs::remove_file(src)?;
                }
                Ok(())
            } else {
                Err(err).with_context(|| {
                    format!("Failed to move '{}' -> '{}'", src.display(), dst.display())
                })
            }
        }
    }
}

fn copy_recursive(src: &Path, dst: &Path) -> Result<()> {
    if src.is_file() {
        fs::copy(src, dst)?;
        return Ok(());
    }
    fs::create_dir_all(dst)?;
    for entry in WalkDir::new(src).follow_links(false) {
        let entry = entry?;
        let rel = entry.path().strip_prefix(src)?;
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if entry.file_type().is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn is_dir_empty(path: &Path) -> bool {
    fs::read_dir(path)
        .map(|mut rd| rd.next().is_none())
        .unwrap_or(false)
}
