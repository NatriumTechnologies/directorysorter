use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

const MAX_CONTEXT_CHARS: usize = 6_800;
const MAX_SNIPPET_FILE_BYTES: u64 = 250_000;
const MAX_WALK_FILES: usize = 2_500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Directory,
    File,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScannedItem {
    pub path: PathBuf,
    pub original_name: String,
    pub kind: EntryKind,
    pub file_count: usize,
    pub subdir_count: usize,
    pub total_bytes: u64,
    pub is_empty: bool,
    pub is_git_repo: bool,
    pub git_dirty: bool,
    pub git_remote: Option<String>,
    pub looks_like_category_dir: bool,
    pub extension_counts: BTreeMap<String, usize>,
    pub languages: Vec<String>,
    pub tree_preview: Vec<String>,
    pub manifest_summary: Option<String>,
    pub readme_excerpt: Option<String>,
    pub code_context: String,
    pub fingerprint: String,
}

impl ScannedItem {
    /// Builds a compact, high-signal prompt digest for LLM classification.
    pub fn build_llm_dossier(&self) -> String {
        let mut out = String::with_capacity(MAX_CONTEXT_CHARS + 512);
        out.push_str(&format!(
            "Item Type: {:?}\nOriginal Name: {}\nStats: {} files, {} subdirs, {}\n",
            self.kind,
            self.original_name,
            self.file_count,
            self.subdir_count,
            format_bytes(self.total_bytes),
        ));
        if self.is_git_repo {
            out.push_str("Git Repo: yes");
            if let Some(ref remote) = self.git_remote {
                out.push_str(&format!(" (remote: {})", remote));
            }
            out.push('\n');
        }
        if !self.languages.is_empty() {
            out.push_str(&format!("Detected Stack/Types: {}\n", self.languages.join(", ")));
        }
        if !self.tree_preview.is_empty() {
            out.push_str("\nTop Files/Structure:\n");
            for entry in self.tree_preview.iter().take(28) {
                out.push_str("  - ");
                out.push_str(entry);
                out.push('\n');
            }
        }
        if let Some(ref manifest) = self.manifest_summary {
            out.push_str("\nProject Manifests:\n");
            out.push_str(manifest);
            out.push('\n');
        }
        if let Some(ref readme) = self.readme_excerpt {
            out.push_str("\nREADME Excerpt:\n");
            out.push_str(readme);
            out.push('\n');
        }
        if !self.code_context.is_empty() {
            out.push_str("\nKey Source/Content Samples:\n");
            out.push_str(&self.code_context);
        }
        truncate_chars(&out, MAX_CONTEXT_CHARS)
    }
}

pub fn scan_directory(
    root: &Path,
    ignore_names: &[String],
    categories: &[String],
    include_files: bool,
) -> Result<Vec<ScannedItem>> {
    let root = root
        .canonicalize()
        .with_context(|| format!("Cannot access target directory: {}", root.display()))?;

    let ignore_set: HashSet<String> = ignore_names.iter().map(|s| s.to_lowercase()).collect();
    let category_set: HashSet<String> = categories.iter().map(|s| s.to_lowercase()).collect();

    let mut raw_entries = Vec::new();
    for entry in fs::read_dir(&root)
        .with_context(|| format!("Failed to read directory {}", root.display()))?
    {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        // Never follow or move symlinks automatically
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || ignore_set.contains(&name.to_lowercase()) {
            continue;
        }
        if meta.is_dir() {
            raw_entries.push((path, name, EntryKind::Directory));
        } else if include_files && meta.is_file() {
            raw_entries.push((path, name, EntryKind::File));
        }
    }

    let mut items: Vec<ScannedItem> = raw_entries
        .into_par_iter()
        .map(|(path, name, kind)| match kind {
            EntryKind::Directory => scan_single_dir(&path, &name, &ignore_set, &category_set),
            EntryKind::File => scan_single_file(&path, &name),
        })
        .collect();

    items.sort_by(|a, b| {
        a.original_name
            .to_lowercase()
            .cmp(&b.original_name.to_lowercase())
    });

    Ok(items)
}

fn scan_single_file(path: &Path, name: &str) -> ScannedItem {
    let total_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();

    let mut extension_counts = BTreeMap::new();
    if !ext.is_empty() {
        extension_counts.insert(ext.clone(), 1);
    }

    let languages = detect_languages(&extension_counts);
    let code_context = if is_readable_text_ext(&ext) && total_bytes <= MAX_SNIPPET_FILE_BYTES {
        read_utf8_snippet(path, 2_200).unwrap_or_default()
    } else {
        String::new()
    };

    let mut hasher = Sha256::new();
    hasher.update(b"file:");
    hasher.update(name.as_bytes());
    hasher.update(total_bytes.to_le_bytes());
    hasher.update(code_context.as_bytes());
    let fingerprint = hex_digest(&hasher.finalize());

    ScannedItem {
        path: path.to_path_buf(),
        original_name: name.to_string(),
        kind: EntryKind::File,
        file_count: 1,
        subdir_count: 0,
        total_bytes,
        is_empty: total_bytes == 0,
        is_git_repo: false,
        git_dirty: false,
        git_remote: None,
        looks_like_category_dir: false,
        extension_counts,
        languages,
        tree_preview: vec![name.to_string()],
        manifest_summary: None,
        readme_excerpt: None,
        code_context,
        fingerprint,
    }
}

fn scan_single_dir(
    path: &Path,
    name: &str,
    ignore_set: &HashSet<String>,
    category_set: &HashSet<String>,
) -> ScannedItem {
    let git_dir = path.join(".git");
    let is_git_repo = git_dir.exists();
    let git_remote = if is_git_repo {
        extract_git_remote(&git_dir)
    } else {
        None
    };
    let git_dirty = if is_git_repo {
        check_git_dirty(path)
    } else {
        false
    };

    let mut file_count = 0usize;
    let mut subdir_count = 0usize;
    let mut total_bytes = 0u64;
    let mut extension_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut tree_preview: Vec<String> = Vec::new();
    let mut direct_child_dirs = 0usize;
    let mut direct_child_files = 0usize;

    let mut manifest_files: Vec<(usize, PathBuf, String)> = Vec::new();
    let mut readme_file: Option<PathBuf> = None;
    let mut code_candidates: Vec<(usize, u64, PathBuf, String)> = Vec::new();

    let walker = WalkDir::new(path)
        .follow_links(false)
        .max_depth(6)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let fname = e.file_name().to_string_lossy();
            if e.file_type().is_dir() && (fname.starts_with('.') || ignore_set.contains(&fname.to_lowercase())) {
                return false;
            }
            true
        });

    for entry in walker.flatten() {
        if entry.depth() == 0 {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(path)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");

        if entry.file_type().is_dir() {
            subdir_count += 1;
            if entry.depth() == 1 {
                direct_child_dirs += 1;
                if tree_preview.len() < 40 {
                    tree_preview.push(format!("{}/", rel));
                }
            }
            continue;
        }

        if !entry.file_type().is_file() {
            continue;
        }

        file_count += 1;
        if entry.depth() == 1 {
            direct_child_files += 1;
        }
        if tree_preview.len() < 40 && entry.depth() <= 2 {
            tree_preview.push(rel.clone());
        }

        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        total_bytes = total_bytes.saturating_add(size);

        let file_name_lower = entry.file_name().to_string_lossy().to_lowercase();
        let ext = entry
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase())
            .unwrap_or_default();

        if !ext.is_empty() {
            *extension_counts.entry(ext.clone()).or_insert(0) += 1;
        }

        if entry.depth() <= 2 && readme_file.is_none() && file_name_lower.starts_with("readme") {
            readme_file = Some(entry.path().to_path_buf());
        } else if entry.depth() <= 2 && is_manifest_file(&file_name_lower, &ext) {
            manifest_files.push((entry.depth(), entry.path().to_path_buf(), rel.clone()));
        } else if is_code_ext(&ext) && size > 0 && size <= MAX_SNIPPET_FILE_BYTES {
            let prio = entrypoint_priority(&file_name_lower, entry.depth());
            code_candidates.push((prio, size, entry.path().to_path_buf(), rel));
        }

        if file_count >= MAX_WALK_FILES {
            break;
        }
    }

    tree_preview.sort();

    // Manifest summaries (highest signal!)
    manifest_files.sort_by_key(|(depth, _, rel)| (*depth, rel.clone()));
    let mut manifest_buf = String::new();
    for (_, mpath, rel) in manifest_files.into_iter().take(4) {
        if let Some(snippet) = read_utf8_snippet(&mpath, 900) {
            if !snippet.trim().is_empty() {
                manifest_buf.push_str(&format!("--- {} ---\n{}\n", rel, snippet.trim()));
            }
        }
    }
    let manifest_summary = if manifest_buf.is_empty() {
        None
    } else {
        Some(truncate_chars(&manifest_buf, 1_900))
    };

    // README excerpt
    let readme_excerpt = readme_file
        .and_then(|rp| read_utf8_snippet(&rp, 1_400))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Ranked source code snippets (entrypoints first, then substantive source files)
    code_candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    let mut code_buf = String::new();
    let code_budget = 3_400usize;
    for (_, _, cpath, rel) in code_candidates.into_iter().take(8) {
        if code_buf.len() >= code_budget {
            break;
        }
        let remaining = code_budget.saturating_sub(code_buf.len()).min(1_100);
        if remaining < 180 {
            break;
        }
        if let Some(snippet) = read_utf8_snippet(&cpath, remaining) {
            if !snippet.trim().is_empty() {
                code_buf.push_str(&format!("--- {} ---\n{}\n", rel, snippet.trim()));
            }
        }
    }

    let languages = detect_languages(&extension_counts);
    let looks_like_category_dir = category_set.contains(&name.to_lowercase())
        && direct_child_dirs >= 2
        && direct_child_files == 0
        && !is_git_repo;

    let mut hasher = Sha256::new();
    hasher.update(b"dir:");
    hasher.update(name.as_bytes());
    hasher.update(file_count.to_le_bytes());
    hasher.update(total_bytes.to_le_bytes());
    for t in tree_preview.iter().take(20) {
        hasher.update(t.as_bytes());
        hasher.update(b"\n");
    }
    if let Some(ref m) = manifest_summary {
        hasher.update(m.as_bytes());
    }
    if let Some(ref r) = readme_excerpt {
        hasher.update(r.as_bytes());
    }
    hasher.update(code_buf.as_bytes());
    let fingerprint = hex_digest(&hasher.finalize());

    ScannedItem {
        path: path.to_path_buf(),
        original_name: name.to_string(),
        kind: EntryKind::Directory,
        file_count,
        subdir_count,
        total_bytes,
        is_empty: file_count == 0 && subdir_count == 0,
        is_git_repo,
        git_dirty,
        git_remote,
        looks_like_category_dir,
        extension_counts,
        languages,
        tree_preview,
        manifest_summary,
        readme_excerpt,
        code_context: code_buf,
        fingerprint,
    }
}

fn extract_git_remote(git_dir: &Path) -> Option<String> {
    let config_path = if git_dir.is_dir() {
        git_dir.join("config")
    } else {
        return None;
    };
    let text = fs::read_to_string(config_path).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("url =") {
            let url = rest.trim();
            // Strip any embedded credentials defensively
            let clean = if let Some(at_idx) = url.find('@') {
                if let Some(scheme_idx) = url.find("://") {
                    if scheme_idx < at_idx {
                        format!("{}{}", &url[..scheme_idx + 3], &url[at_idx + 1..])
                    } else {
                        url.to_string()
                    }
                } else {
                    url.to_string()
                }
            } else {
                url.to_string()
            };
            return Some(clean);
        }
    }
    None
}

fn check_git_dirty(repo_dir: &Path) -> bool {
    Command::new("git")
        .args(["-C", &repo_dir.to_string_lossy(), "status", "--porcelain"])
        .output()
        .map(|out| out.status.success() && !out.stdout.is_empty())
        .unwrap_or(false)
}

fn is_manifest_file(name_lower: &str, ext: &str) -> bool {
    matches!(
        name_lower,
        "cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "setup.py"
            | "setup.cfg"
            | "requirements.txt"
            | "go.mod"
            | "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "cmakelists.txt"
            | "makefile"
            | "dockerfile"
            | "docker-compose.yml"
            | "docker-compose.yaml"
            | "composer.json"
            | "gemfile"
            | "pubspec.yaml"
            | "manifest.json"
            | "metadata.json"
            | "plugin.yml"
    ) || matches!(ext, "csproj" | "sln" | "desktop")
}

fn is_code_ext(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "py"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "jsx"
            | "tsx"
            | "go"
            | "c"
            | "h"
            | "cpp"
            | "cc"
            | "hpp"
            | "cs"
            | "java"
            | "kt"
            | "kts"
            | "swift"
            | "rb"
            | "php"
            | "lua"
            | "sh"
            | "bash"
            | "zsh"
            | "ps1"
            | "bat"
            | "cmd"
            | "html"
            | "css"
            | "scss"
            | "vue"
            | "svelte"
            | "qml"
            | "sql"
            | "dart"
            | "zig"
            | "nim"
            | "ex"
            | "exs"
            | "glsl"
            | "wgsl"
    )
}

fn is_readable_text_ext(ext: &str) -> bool {
    is_code_ext(ext)
        || matches!(
            ext,
            "md" | "txt" | "json" | "toml" | "yaml" | "yml" | "xml" | "ini" | "cfg" | "csv" | "env"
        )
}

fn entrypoint_priority(name_lower: &str, depth: usize) -> usize {
    let stem = name_lower.split('.').next().unwrap_or(name_lower);
    let base_prio = match stem {
        "main" | "app" | "index" | "bot" | "server" | "cli" | "run" | "start" | "lib" => 0,
        "client" | "core" | "engine" | "manager" | "handler" | "sorter" | "scraper" | "scanner" => 1,
        _ => 2,
    };
    base_prio * 10 + depth
}

fn detect_languages(ext_counts: &BTreeMap<String, usize>) -> Vec<String> {
    let mut bucket_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for (ext, &count) in ext_counts {
        let label = match ext.as_str() {
            "rs" => "Rust",
            "py" | "ipynb" => "Python",
            "ts" | "tsx" => "TypeScript",
            "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
            "go" => "Go",
            "c" | "h" => "C",
            "cpp" | "cc" | "hpp" | "cxx" => "C++",
            "cs" => "C#",
            "java" => "Java",
            "kt" | "kts" => "Kotlin",
            "swift" => "Swift",
            "lua" => "Lua",
            "rb" => "Ruby",
            "php" => "PHP",
            "dart" => "Dart",
            "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" => "Shell/Scripts",
            "html" | "htm" | "css" | "scss" | "vue" | "svelte" => "Web Frontend",
            "qml" => "QML/Plasma",
            "sql" => "SQL",
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "psd" => "Images",
            "mp4" | "mkv" | "webm" | "mov" | "avi" => "Video",
            "mp3" | "wav" | "flac" | "ogg" | "m4a" => "Audio",
            "pdf" | "doc" | "docx" | "odt" | "pptx" | "xlsx" | "epub" => "Documents",
            "md" | "txt" | "rst" => "Text/Docs",
            "zip" | "tar" | "gz" | "xz" | "7z" | "rar" | "zst" => "Archives",
            "deb" | "rpm" | "appimage" | "exe" | "msi" | "dmg" | "iso" => "Installers",
            _ => continue,
        };
        *bucket_counts.entry(label).or_insert(0) += count;
    }

    let mut ranked: Vec<(&'static str, usize)> = bucket_counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    ranked.into_iter().take(4).map(|(k, _)| k.to_string()).collect()
}

fn read_utf8_snippet(path: &Path, max_chars: usize) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    // Skip obvious binary blobs containing NUL bytes in prefix
    let check_len = bytes.len().min(512);
    if bytes[..check_len].contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    Some(truncate_chars(&text, max_chars))
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push_str("\n...[truncated]");
    out
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx + 1 < UNITS.len() {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{} B", bytes)
    } else {
        format!("{:.1} {}", val, UNITS[idx])
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{:02x}", b);
    }
    s
}
