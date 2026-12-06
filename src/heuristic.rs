use serde::{Deserialize, Serialize};

use crate::scanner::{EntryKind, ScannedItem};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Classification {
    pub suggested_name: String,
    pub category: String,
    pub summary: String,
    pub reasoning: String,
    pub confidence: u8,
    pub tags: Vec<String>,
    pub provider_used: String,
}

/// Smart zero-AI offline classifier that parses manifests, READMEs, git remotes,
/// dominant file types, and source code keywords.
pub fn classify_heuristic(item: &ScannedItem, allowed_categories: &[String]) -> Classification {
    if item.is_empty {
        return Classification {
            suggested_name: clean_readable_name(&item.original_name),
            category: pick_category("Empty & Misc", allowed_categories),
            summary: "Empty directory with no files".to_string(),
            reasoning: "Contains 0 files and 0 subdirectories.".to_string(),
            confidence: 95,
            tags: vec!["empty".into()],
            provider_used: "heuristic".to_string(),
        };
    }

    if item.kind == EntryKind::File {
        return classify_loose_file(item, allowed_categories);
    }

    let combined_lower = format!(
        "{}\n{}\n{}\n{}\n{}",
        item.original_name,
        item.git_remote.as_deref().unwrap_or(""),
        item.manifest_summary.as_deref().unwrap_or(""),
        item.readme_excerpt.as_deref().unwrap_or(""),
        item.code_context
    )
    .to_lowercase();

    // 1. Try to extract an authoritative project title from README, Cargo.toml, package.json, or git remote
    let manifest_name = extract_name_from_manifest(item.manifest_summary.as_deref().unwrap_or(""));
    let readme_title = extract_title_from_readme(item.readme_excerpt.as_deref().unwrap_or(""));
    let remote_name = item
        .git_remote
        .as_deref()
        .and_then(extract_repo_name_from_url);

    let suggested_name = readme_title
        .or(manifest_name)
        .or(remote_name)
        .map(|s| clean_readable_name(&s))
        .filter(|s| s.len() >= 3)
        .unwrap_or_else(|| clean_readable_name(&item.original_name));

    // 2. Determine best category using weighted domain signals
    let (category, reason, mut tags, confidence) =
        infer_domain_category(item, &combined_lower, allowed_categories);

    for lang in &item.languages {
        let tag = lang.to_lowercase();
        if !tags.contains(&tag) && tags.len() < 5 {
            tags.push(tag);
        }
    }

    let summary = extract_summary_from_readme_or_manifest(item)
        .unwrap_or_else(|| {
            if item.languages.is_empty() {
                format!("Folder with {} files", item.file_count)
            } else {
                format!(
                    "{} project ({} files)",
                    item.languages.join(" / "),
                    item.file_count
                )
            }
        });

    Classification {
        suggested_name,
        category,
        summary,
        reasoning: reason,
        confidence,
        tags,
        provider_used: "heuristic".to_string(),
    }
}

fn classify_loose_file(item: &ScannedItem, allowed_categories: &[String]) -> Classification {
    let ext = item
        .path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();

    let (cat_hint, desc) = match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "mp4" | "mkv"
        | "webm" | "mov" | "mp3" | "wav" | "flac" => ("Media & Assets", "Media asset file"),
        "pdf" | "doc" | "docx" | "odt" | "md" | "txt" | "pptx" | "xlsx" | "csv" | "epub" => {
            ("Documents & Notes", "Document or text file")
        }
        "zip" | "tar" | "gz" | "xz" | "7z" | "rar" | "deb" | "rpm" | "appimage" | "exe"
        | "msi" | "iso" => ("Archives & Installers", "Archive or software package"),
        "py" | "sh" | "bash" | "ps1" | "bat" | "js" | "ts" | "rs" | "go" | "rb" => {
            ("Scripts & Utilities", "Standalone script or source file")
        }
        _ => ("Documents & Notes", "General file"),
    };

    Classification {
        suggested_name: item.original_name.clone(),
        category: pick_category(cat_hint, allowed_categories),
        summary: format!("{} (.{})", desc, if ext.is_empty() { "file" } else { &ext }),
        reasoning: format!("Classified by file type '.{}'", ext),
        confidence: 82,
        tags: if ext.is_empty() {
            vec!["file".into()]
        } else {
            vec![ext]
        },
        provider_used: "heuristic".to_string(),
    }
}

fn infer_domain_category(
    item: &ScannedItem,
    text: &str,
    allowed: &[String],
) -> (String, String, Vec<String>, u8) {
    let rules: &[(&str, &[&str], &str)] = &[
        (
            "Security & Networking",
            &[
                "nmap", "scapy", "exploit", "pentest", "bruteforce", "brute force", "keylogger",
                "packet", "wireshark", "recon", "payload", "vuln", "ctf", "proxy", "mitm",
                "port scan", "wordlist", "cracker", "hashcat",
            ],
            "Matched security / networking signatures in code or docs",
        ),
        (
            "Bots & Automation",
            &[
                "discord.py", "discord.js", "discord.ext", "import discord", "from discord",
                "discord", "nextcord", "disnake", "serenity", "poise", "commands.bot",
                "telebot", "aiogram", "playwright", "selenium", "puppeteer", "scraper",
                "webhook", "bot token", "telegram", "automation", "crawler", "middleman",
                "giveaway",
            ],
            "Matched bot / browser automation / scraping keywords",
        ),
        (
            "Games & Mods",
            &[
                "roblox", "minecraft", "unity", "godot", "unreal", "pygame", "bevy",
                "macroquad", "ggez", "steam", "shader", "rbx", "forge", "fabric",
            ],
            "Matched gaming / mod / engine keywords",
        ),
        (
            "AI & Data",
            &[
                "torch", "tensorflow", "transformers", "langchain", "ollama", "openai",
                "anthropic", "gemini", "huggingface", "scikit-learn", "pandas", "jupyter",
                "embedding", "rag", "whisper", "llm", "neural",
            ],
            "Matched AI / ML / data-science dependencies",
        ),
        (
            "Desktop & Mobile Apps",
            &[
                "pyqt6", "pyqt5", "pyside", "gtk", "tauri", "electron", "egui", "eframe",
                "iced", "flutter", "react-native", "qml", "plasma", "wallpaper", "tkinter",
                "customtkinter", "kivy",
            ],
            "Matched desktop / mobile GUI framework dependencies",
        ),
        (
            "Web Apps",
            &[
                "react", "next", "nextjs", "vite", "svelte", "vue", "angular", "tailwind",
                "fastapi", "flask", "django", "express", "axum", "actix-web", "rocket",
                "gin-gonic", "graphql", "webpack", "nuxt", "astro",
            ],
            "Matched web frontend/backend framework signatures",
        ),
        (
            "CLI & Dev Tools",
            &[
                "clap", "argparse", "typer", "cobra", "commander", "yargs", "ratatui",
                "crossterm", "rich", "click", "linter", "formatter", "compiler", "bundler",
                "migrator", "uploader", "vscode", "extension",
            ],
            "Matched CLI / developer tooling signatures",
        ),
    ];

    let mut best: Option<(&str, usize, &str, Vec<String>)> = None;
    for &(cat, keywords, reason) in rules {
        let mut hits = Vec::new();
        for &kw in keywords {
            if text.contains(kw) {
                hits.push(kw.to_string());
            }
        }
        if !hits.is_empty() {
            let score = hits.len();
            if best.as_ref().map(|b| score > b.1).unwrap_or(true) {
                best = Some((cat, score, reason, hits.into_iter().take(3).collect()));
            }
        }
    }

    if let Some((cat, score, reason, tags)) = best {
        let conf = (65 + (score.min(5) * 6)) as u8;
        return (pick_category(cat, allowed), reason.to_string(), tags, conf);
    }

    // Fallback to file-type dominance (handles media, documents, archives, pure scripts)
    if let Some(top_lang) = item.languages.first() {
        let (cat, reason) = match top_lang.as_str() {
            "Images" | "Video" | "Audio" => ("Media & Assets", "Dominated by media files"),
            "Documents" | "Text/Docs" => ("Documents & Notes", "Dominated by documents/notes"),
            "Archives" | "Installers" => {
                ("Archives & Installers", "Dominated by archives or installers")
            }
            "Web Frontend" => ("Web Apps", "Dominated by HTML/CSS/frontend files"),
            "Shell/Scripts" => ("Scripts & Utilities", "Dominated by shell/utility scripts"),
            _ => (
                "Scripts & Utilities",
                "General code project without specific framework markers",
            ),
        };
        return (pick_category(cat, allowed), reason.to_string(), vec![], 62);
    }

    (
        pick_category("Documents & Notes", allowed),
        "Fallback classification based on folder contents".to_string(),
        vec![],
        50,
    )
}

pub fn pick_category(preferred: &str, allowed: &[String]) -> String {
    let pref_lower = preferred.to_lowercase();
    for cat in allowed {
        if cat.to_lowercase() == pref_lower {
            return cat.clone();
        }
    }
    for cat in allowed {
        let cl = cat.to_lowercase();
        if cl.contains(&pref_lower) || pref_lower.contains(&cl) {
            return cat.clone();
        }
    }
    preferred.to_string()
}

fn extract_title_from_readme(readme: &str) -> Option<String> {
    for line in readme.lines().take(12) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("# ") {
            // Strip trailing parenthetical subtitle like "dirsort (DirectorySorter v2 — Rust)"
            let without_parens = rest.split('(').next().unwrap_or(rest);
            let without_dash = without_parens.split(" — ").next().unwrap_or(without_parens);
            let cleaned = without_dash
                .trim()
                .trim_matches(|c: char| !c.is_alphanumeric() && c != ' ' && c != '-');
            if cleaned.len() >= 3 && cleaned.len() <= 45 {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

fn extract_name_from_manifest(manifest: &str) -> Option<String> {
    // Check JSON "name": "..." or TOML name = "..."
    for line in manifest.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("\"name\"") {
            if let Some(val) = rest.split(':').nth(1) {
                let v = val.trim().trim_matches(|c| c == '"' || c == ',' || c == ' ');
                if !v.is_empty() && v.len() <= 50 {
                    return Some(v.to_string());
                }
            }
        }
        if let Some(rest) = t.strip_prefix("name") {
            if rest.trim_start().starts_with('=') {
                if let Some(val) = rest.split('=').nth(1) {
                    let v = val.trim().trim_matches(|c| c == '"' || c == '\'' || c == ' ');
                    if !v.is_empty() && v.len() <= 50 {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

fn extract_repo_name_from_url(url: &str) -> Option<String> {
    let tail = url.trim_end_matches('/').rsplit('/').next()?;
    let clean = tail.strip_suffix(".git").unwrap_or(tail);
    if clean.len() >= 3 {
        Some(clean.to_string())
    } else {
        None
    }
}

fn extract_summary_from_readme_or_manifest(item: &ScannedItem) -> Option<String> {
    if let Some(ref m) = item.manifest_summary {
        for line in m.lines() {
            let t = line.trim();
            if t.starts_with("\"description\"") || t.starts_with("description") {
                if let Some(val) = t.split_once(':').or_else(|| t.split_once('=')) {
                    let v = val
                        .1
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'' || c == ',' || c == ' ');
                    if v.len() >= 8 {
                        return Some(truncate_summary(v, 120));
                    }
                }
            }
        }
    }
    if let Some(ref r) = item.readme_excerpt {
        for line in r.lines().skip(1).take(10) {
            let t = line.trim();
            if t.len() >= 15
                && !t.starts_with('#')
                && !t.starts_with("![")
                && !t.starts_with("[![")
                && !t.starts_with("---")
                && !t.starts_with("```")
            {
                let clean = t.replace("**", "").replace('`', "");
                return Some(truncate_summary(&clean, 120));
            }
        }
    }
    None
}

fn truncate_summary(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let slice: String = s.chars().take(max_chars).collect();
    if let Some(idx) = slice.rfind(' ') {
        format!("{}...", slice[..idx].trim_end())
    } else {
        format!("{}...", slice)
    }
}

pub fn clean_readable_name(raw: &str) -> String {
    let spaced = raw.replace(['_', '-', '.'], " ");
    let words: Vec<String> = spaced
        .split_whitespace()
        .map(|w| {
            let clean: String = w.chars().filter(|c| c.is_alphanumeric()).collect();
            if clean.is_empty() {
                return String::new();
            }
            if clean.chars().all(|c| c.is_uppercase()) && clean.len() <= 4 {
                clean
            } else {
                let mut chars = clean.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().to_string() + &chars.as_str().to_lowercase(),
                    None => String::new(),
                }
            }
        })
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        raw.trim().to_string()
    } else {
        words.join(" ")
    }
}
