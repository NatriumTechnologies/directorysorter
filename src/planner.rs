use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cli::{NamingStyle, SortMode};
use crate::heuristic::Classification;
use crate::providers::{sanitize_category, sanitize_name};
use crate::scanner::{EntryKind, ScannedItem};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanEntry {
    pub item: ScannedItem,
    pub classification: Classification,
    pub edited_name: Option<String>,
    pub edited_category: Option<String>,
    pub target_name: String,
    pub target_category: String,
    pub target_path: PathBuf,
    pub approved: bool,
    pub is_no_op: bool,
    pub skip_reason: Option<String>,
    pub from_cache: bool,
}

impl PlanEntry {
    pub fn from_classified(
        item: ScannedItem,
        classification: Classification,
        from_cache: bool,
        skip_dirty_git: bool,
    ) -> Self {
        let mut approved = true;
        let mut skip_reason = None;

        if item.looks_like_category_dir {
            approved = false;
            skip_reason = Some("Looks like an existing category folder".to_string());
        } else if item.is_empty {
            approved = false;
            skip_reason = Some("Empty directory (toggle with Space to move anyway)".to_string());
        } else if skip_dirty_git && item.git_dirty {
            approved = false;
            skip_reason = Some("Git repo has uncommitted changes".to_string());
        }

        let target_name = classification.suggested_name.clone();
        let target_category = classification.category.clone();
        let target_path = item.path.clone();

        Self {
            item,
            classification,
            edited_name: None,
            edited_category: None,
            target_name,
            target_category,
            target_path,
            approved,
            is_no_op: false,
            skip_reason,
            from_cache,
        }
    }

    pub fn display_target_rel(&self, root: &Path) -> String {
        self.target_path
            .strip_prefix(root)
            .unwrap_or(&self.target_path)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

/// Consolidates minor category drift across entries (e.g. "Discord Bot" vs "Discord Bots")
/// and computes collision-free target paths for the chosen mode and naming style.
pub fn recompute_plan(
    root: &Path,
    entries: &mut [PlanEntry],
    mode: SortMode,
    style: NamingStyle,
) {
    // Pass 1: Normalize category casing/singular-plural drift across the batch
    let mut canonical_cats: HashMap<String, String> = HashMap::new();
    for e in entries.iter() {
        let raw_cat = e
            .edited_category
            .as_deref()
            .unwrap_or(&e.classification.category);
        let clean = sanitize_category(raw_cat);
        if clean.is_empty() {
            continue;
        }
        let key = normalize_cat_key(&clean);
        canonical_cats.entry(key).or_insert(clean);
    }

    // Track all source paths that are approved to move so we don't treat a moving source as a collision
    let moving_sources: HashSet<PathBuf> = entries
        .iter()
        .filter(|e| e.approved)
        .map(|e| e.item.path.clone())
        .collect();

    let mut reserved_targets: HashSet<PathBuf> = HashSet::new();

    for entry in entries.iter_mut() {
        let raw_cat = entry
            .edited_category
            .as_deref()
            .unwrap_or(&entry.classification.category);
        let clean_cat = sanitize_category(raw_cat);
        let cat_key = normalize_cat_key(&clean_cat);
        let category = canonical_cats
            .get(&cat_key)
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Uncategorized".to_string());

        let effective_style = match mode {
            SortMode::Categorize => NamingStyle::Keep,
            _ => style,
        };

        let formatted_name = if let Some(ref manual) = entry.edited_name {
            let cleaned = sanitize_name(manual, entry.item.kind);
            if cleaned.is_empty() {
                entry.item.original_name.clone()
            } else {
                preserve_extension_if_file(&entry.item, &cleaned)
            }
        } else if effective_style == NamingStyle::Keep {
            entry.item.original_name.clone()
        } else {
            let base = format_name_with_style(
                &entry.classification.suggested_name,
                effective_style,
                entry.item.kind,
            );
            let base = if base.is_empty() {
                entry.item.original_name.clone()
            } else {
                base
            };
            preserve_extension_if_file(&entry.item, &base)
        };

        let desired_parent = match mode {
            SortMode::Organize | SortMode::Categorize => root.join(&category),
            SortMode::Rename | SortMode::Analyze => root.to_path_buf(),
        };

        let desired_path = desired_parent.join(&formatted_name);

        if desired_path == entry.item.path {
            entry.target_name = formatted_name;
            entry.target_category = category;
            entry.target_path = desired_path;
            entry.is_no_op = true;
            if entry.skip_reason.is_none() {
                entry.skip_reason = Some("Already matches target path".to_string());
            }
            entry.approved = false;
            continue;
        }

        // Clear stale no-op skip reason if mode/style/edit changed the target
        if entry.skip_reason.as_deref() == Some("Already matches target path") {
            entry.skip_reason = None;
            if !entry.item.looks_like_category_dir && !entry.item.is_empty {
                entry.approved = true;
            }
        }
        entry.is_no_op = false;

        let final_path = resolve_collision(
            &desired_parent,
            &formatted_name,
            entry.item.kind,
            effective_style,
            &entry.item.path,
            &reserved_targets,
            &moving_sources,
        );

        let final_name = final_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or(formatted_name);

        reserved_targets.insert(final_path.clone());
        entry.target_name = final_name;
        entry.target_category = category;
        entry.target_path = final_path;
    }
}

fn resolve_collision(
    parent: &Path,
    name: &str,
    kind: EntryKind,
    style: NamingStyle,
    source_path: &Path,
    reserved: &HashSet<PathBuf>,
    moving_sources: &HashSet<PathBuf>,
) -> PathBuf {
    let mut candidate = parent.join(name);
    let mut counter = 2usize;

    while is_taken(&candidate, source_path, reserved, moving_sources) {
        let sep = match style {
            NamingStyle::Kebab => "-",
            NamingStyle::Snake => "_",
            NamingStyle::Title | NamingStyle::Keep => " ",
        };

        let next_name = if kind == EntryKind::File {
            let p = Path::new(name);
            let stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| name.to_string());
            match p.extension().map(|e| e.to_string_lossy().to_string()) {
                Some(ext) => format!("{}{}{}.{}", stem, sep, counter, ext),
                None => format!("{}{}{}", stem, sep, counter),
            }
        } else {
            format!("{}{}{}", name, sep, counter)
        };

        candidate = parent.join(next_name);
        counter += 1;
    }
    candidate
}

fn is_taken(
    candidate: &Path,
    source_path: &Path,
    reserved: &HashSet<PathBuf>,
    moving_sources: &HashSet<PathBuf>,
) -> bool {
    if reserved.contains(candidate) {
        return true;
    }
    if candidate == source_path {
        return false;
    }
    if candidate.exists() && !moving_sources.contains(candidate) {
        return true;
    }
    false
}

fn preserve_extension_if_file(item: &ScannedItem, proposed: &str) -> String {
    if item.kind != EntryKind::File {
        return proposed.to_string();
    }
    let orig_ext = match item.path.extension().and_then(|e| e.to_str()) {
        Some(e) if !e.is_empty() => e,
        _ => return proposed.to_string(),
    };
    let lower_prop = proposed.to_lowercase();
    let suffix = format!(".{}", orig_ext.to_lowercase());
    if lower_prop.ends_with(&suffix) {
        proposed.to_string()
    } else {
        format!("{}.{}", proposed, orig_ext)
    }
}

pub fn format_name_with_style(raw: &str, style: NamingStyle, kind: EntryKind) -> String {
    if style == NamingStyle::Keep {
        return raw.to_string();
    }

    // For files, style only the stem so extensions stay intact
    let (stem, ext) = if kind == EntryKind::File {
        let p = Path::new(raw);
        let st = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| raw.to_string());
        let ex = p.extension().map(|e| e.to_string_lossy().to_string());
        (st, ex)
    } else {
        (raw.to_string(), None)
    };

    let tokens: Vec<String> = stem
        .replace(['_', '-', '.'], " ")
        .split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect();

    let styled_stem = match style {
        NamingStyle::Title => tokens
            .into_iter()
            .map(|w| {
                if w.chars().all(|c| c.is_uppercase()) && w.len() <= 4 {
                    w
                } else {
                    let mut chars = w.chars();
                    match chars.next() {
                        Some(f) => f.to_uppercase().to_string() + &chars.as_str().to_lowercase(),
                        None => String::new(),
                    }
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
        NamingStyle::Kebab => tokens
            .into_iter()
            .map(|w| w.to_lowercase())
            .collect::<Vec<_>>()
            .join("-"),
        NamingStyle::Snake => tokens
            .into_iter()
            .map(|w| w.to_lowercase())
            .collect::<Vec<_>>()
            .join("_"),
        NamingStyle::Keep => stem,
    };

    match ext {
        Some(e) if !styled_stem.is_empty() => format!("{}.{}", styled_stem, e),
        _ => styled_stem,
    }
}

fn normalize_cat_key(cat: &str) -> String {
    let lower = cat.to_lowercase();
    let trimmed = lower.trim();
    trimmed.strip_suffix('s').unwrap_or(trimmed).to_string()
}
