pub mod gemini;
pub mod ollama;
pub mod openai_compat;

use anyhow::{Result, bail};
use serde::Deserialize;

use crate::cli::{ProviderKind, RunOptions};
use crate::config::AppConfig;
use crate::heuristic::{Classification, classify_heuristic, clean_readable_name, pick_category};
use crate::scanner::{EntryKind, ScannedItem};

const BANNED_GENERIC_NAMES: &[&str] = &[
    "unnamed project module",
    "unnamed project",
    "main application",
    "project folder",
    "core system",
    "software project",
    "misc project",
    "unknown project",
    "untitled",
];

#[derive(Debug, Clone)]
pub enum ResolvedProvider {
    Ollama {
        base_url: String,
        model: String,
    },
    Groq {
        api_key: String,
        model: String,
    },
    OpenRouter {
        api_key: String,
        model: String,
    },
    Gemini {
        api_key: String,
        model: String,
    },
    OpenAiCompat {
        base_url: String,
        api_key: Option<String>,
        model: String,
    },
    Heuristic,
}

impl ResolvedProvider {
    pub fn display_name(&self) -> String {
        match self {
            ResolvedProvider::Ollama { model, .. } => format!("Ollama ({})", model),
            ResolvedProvider::Groq { model, .. } => format!("Groq Free ({})", model),
            ResolvedProvider::OpenRouter { model, .. } => format!("OpenRouter Free ({})", model),
            ResolvedProvider::Gemini { model, .. } => format!("Gemini Free ({})", model),
            ResolvedProvider::OpenAiCompat { model, .. } => {
                format!("OpenAI-Compat ({})", model)
            }
            ResolvedProvider::Heuristic => "Offline Heuristic (zero-AI)".to_string(),
        }
    }

    pub fn cache_namespace(&self) -> String {
        match self {
            ResolvedProvider::Ollama { model, .. } => format!("ollama:{}", model),
            ResolvedProvider::Groq { model, .. } => format!("groq:{}", model),
            ResolvedProvider::OpenRouter { model, .. } => format!("openrouter:{}", model),
            ResolvedProvider::Gemini { model, .. } => format!("gemini:{}", model),
            ResolvedProvider::OpenAiCompat { model, .. } => format!("openai-compat:{}", model),
            ResolvedProvider::Heuristic => "heuristic:v2".to_string(),
        }
    }

    pub fn default_concurrency(&self) -> usize {
        match self {
            // Local GPU runs fastest and avoids VRAM thrashing with 1 sequential worker
            ResolvedProvider::Ollama { .. } => 1,
            // Cloud free tiers have RPM limits; 2 concurrent workers keeps throughput snappy without 429 storms
            ResolvedProvider::Groq { .. }
            | ResolvedProvider::OpenRouter { .. }
            | ResolvedProvider::Gemini { .. }
            | ResolvedProvider::OpenAiCompat { .. } => 2,
            ResolvedProvider::Heuristic => 8,
        }
    }

    pub fn is_llm(&self) -> bool {
        !matches!(self, ResolvedProvider::Heuristic)
    }
}

pub fn resolve_provider(cfg: &AppConfig, opts: &RunOptions) -> Result<ResolvedProvider> {
    let kind = opts.provider.unwrap_or(cfg.default_provider);
    let cli_key = opts.api_key.as_deref();
    let cli_model = opts.model.as_deref();
    let cli_url = opts.base_url.as_deref();

    match kind {
        ProviderKind::Heuristic => Ok(ResolvedProvider::Heuristic),
        ProviderKind::Ollama => {
            let base_url = cfg.resolve_ollama_url(cli_url);
            let installed = ollama::list_models(&base_url).unwrap_or_default();
            let model = if let Some(m) = cli_model {
                m.to_string()
            } else if !installed.is_empty() {
                if installed.iter().any(|m| m == &cfg.ollama_model) {
                    cfg.ollama_model.clone()
                } else {
                    ollama::pick_smartest_model(&installed)
                        .unwrap_or_else(|| cfg.ollama_model.clone())
                }
            } else {
                cfg.ollama_model.clone()
            };
            Ok(ResolvedProvider::Ollama { base_url, model })
        }
        ProviderKind::Groq => {
            let api_key = cfg.resolve_groq_key(cli_key).ok_or_else(|| {
                anyhow::anyhow!(
                    "Groq requires GROQ_API_KEY (free at https://console.groq.com — no credit card required)"
                )
            })?;
            let model = cli_model
                .map(str::to_string)
                .unwrap_or_else(|| cfg.groq_model.clone());
            Ok(ResolvedProvider::Groq { api_key, model })
        }
        ProviderKind::Openrouter => {
            let api_key = cfg.resolve_openrouter_key(cli_key).ok_or_else(|| {
                anyhow::anyhow!(
                    "OpenRouter requires OPENROUTER_API_KEY (free at https://openrouter.ai — $0 with openrouter/free)"
                )
            })?;
            let model = cli_model
                .map(str::to_string)
                .unwrap_or_else(|| cfg.openrouter_model.clone());
            Ok(ResolvedProvider::OpenRouter { api_key, model })
        }
        ProviderKind::Gemini => {
            let api_key = cfg.resolve_gemini_key(cli_key).ok_or_else(|| {
                anyhow::anyhow!(
                    "Gemini requires GEMINI_API_KEY (free at https://aistudio.google.com)"
                )
            })?;
            let model = cli_model
                .map(str::to_string)
                .unwrap_or_else(|| cfg.gemini_model.clone());
            Ok(ResolvedProvider::Gemini { api_key, model })
        }
        ProviderKind::OpenaiCompat => {
            let base_url = cli_url
                .map(str::to_string)
                .unwrap_or_else(|| cfg.openai_compat_url.clone())
                .trim_end_matches('/')
                .to_string();
            let model = cli_model
                .map(str::to_string)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    if cfg.openai_compat_model.is_empty() {
                        None
                    } else {
                        Some(cfg.openai_compat_model.clone())
                    }
                })
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "openai-compat requires --model <MODEL> (or openai_compat_model in config.toml)"
                    )
                })?;
            let api_key = cfg.resolve_openai_compat_key(cli_key);
            Ok(ResolvedProvider::OpenAiCompat {
                base_url,
                api_key,
                model,
            })
        }
        ProviderKind::Auto => {
            // 1. Free cloud frontier models if user already configured a free key
            if let Some(api_key) = cfg.resolve_groq_key(cli_key) {
                let model = cli_model
                    .map(str::to_string)
                    .unwrap_or_else(|| cfg.groq_model.clone());
                return Ok(ResolvedProvider::Groq { api_key, model });
            }
            if let Some(api_key) = cfg.resolve_openrouter_key(cli_key) {
                let model = cli_model
                    .map(str::to_string)
                    .unwrap_or_else(|| cfg.openrouter_model.clone());
                return Ok(ResolvedProvider::OpenRouter { api_key, model });
            }
            if let Some(api_key) = cfg.resolve_gemini_key(cli_key) {
                let model = cli_model
                    .map(str::to_string)
                    .unwrap_or_else(|| cfg.gemini_model.clone());
                return Ok(ResolvedProvider::Gemini { api_key, model });
            }

            // 2. Local Ollama if reachable and has at least one pulled model
            let ollama_url = cfg.resolve_ollama_url(cli_url);
            if let Ok(models) = ollama::list_models(&ollama_url) {
                if let Some(best) = cli_model
                    .map(str::to_string)
                    .or_else(|| ollama::pick_smartest_model(&models))
                {
                    return Ok(ResolvedProvider::Ollama {
                        base_url: ollama_url,
                        model: best,
                    });
                }
            }

            // 3. Always-available smart offline heuristic fallback
            Ok(ResolvedProvider::Heuristic)
        }
    }
}

pub fn classify_item(
    provider: &ResolvedProvider,
    item: &ScannedItem,
    categories: &[String],
    custom_hint: Option<&str>,
) -> Classification {
    // Empty directories and already-structured category dirs don't need an LLM call
    if item.is_empty {
        return classify_heuristic(item, categories);
    }

    if !provider.is_llm() {
        return classify_heuristic(item, categories);
    }

    let (system_prompt, user_prompt) = build_prompts(item, categories, custom_hint);

    let raw_result = match provider {
        ResolvedProvider::Ollama { base_url, model } => {
            ollama::chat_json(base_url, model, &system_prompt, &user_prompt)
        }
        ResolvedProvider::Groq { api_key, model } => openai_compat::chat_json(
            "https://api.groq.com/openai/v1",
            Some(api_key.as_str()),
            model,
            &system_prompt,
            &user_prompt,
            false,
        ),
        ResolvedProvider::OpenRouter { api_key, model } => openai_compat::chat_json(
            "https://openrouter.ai/api/v1",
            Some(api_key.as_str()),
            model,
            &system_prompt,
            &user_prompt,
            true,
        ),
        ResolvedProvider::Gemini { api_key, model } => {
            gemini::generate_json(api_key, model, &system_prompt, &user_prompt)
        }
        ResolvedProvider::OpenAiCompat {
            base_url,
            api_key,
            model,
        } => openai_compat::chat_json(
            base_url,
            api_key.as_deref(),
            model,
            &system_prompt,
            &user_prompt,
            false,
        ),
        ResolvedProvider::Heuristic => unreachable!(),
    };

    match raw_result.and_then(|raw| parse_llm_json(&raw, item, categories, &provider.display_name()))
    {
        Ok(c) => c,
        Err(err) => {
            let mut fallback = classify_heuristic(item, categories);
            fallback.provider_used = format!("heuristic (fallback: {})", short_err(&err.to_string()));
            fallback
        }
    }
}

fn build_prompts(
    item: &ScannedItem,
    categories: &[String],
    custom_hint: Option<&str>,
) -> (String, String) {
    let cats = categories.join(", ");
    let system = format!(
        "You are an expert software architect and file organizer. \
Analyze the provided folder or file dossier and return ONLY a valid JSON object (no markdown, no extra text) with this exact schema:\n\
{{\n\
  \"name\": \"Specific 2-5 word Title Case name describing what this actually is/does (no path characters, never generic like 'Project Folder' or 'Main Application')\",\n\
  \"category\": \"Best matching category from: [{cats}] (or a concise 2-3 word category only if none fit)\",\n\
  \"summary\": \"One clear sentence describing its real purpose\",\n\
  \"reasoning\": \"Short explanation citing the key files, libraries, or patterns\",\n\
  \"confidence\": 85,\n\
  \"tags\": [\"short\", \"lowercase\", \"tags\"]\n\
}}\n\
Rules:\n\
- For loose files (Item Type: File), keep the original file extension on \"name\" if renaming, or keep the filename clean.\n\
- Prefer concrete functionality/domain in \"name\" (e.g. 'Discord Giveaway Bot', 'Live Wallpaper Studio', 'Rust Directory Organizer').\n\
- Output strictly valid JSON."
    );

    let mut user = item.build_llm_dossier();
    if let Some(hint) = custom_hint {
        if !hint.trim().is_empty() {
            user.push_str(&format!("\n\nUser Guidance: {}\n", hint.trim()));
        }
    }
    (system, user)
}

#[derive(Debug, Deserialize)]
struct RawLlmClassification {
    name: Option<String>,
    category: Option<String>,
    summary: Option<String>,
    reasoning: Option<String>,
    confidence: Option<f64>,
    tags: Option<Vec<String>>,
}

pub fn parse_llm_json(
    raw: &str,
    item: &ScannedItem,
    categories: &[String],
    provider_label: &str,
) -> Result<Classification> {
    let stripped = strip_think_and_fences(raw);
    let json_slice = extract_outer_json_object(&stripped)
        .ok_or_else(|| anyhow::anyhow!("No JSON object found in model output"))?;

    let parsed: RawLlmClassification = serde_json::from_str(json_slice)
        .map_err(|e| anyhow::anyhow!("JSON parse error: {}", e))?;

    let heuristic_ref = classify_heuristic(item, categories);

    let mut suggested_name = parsed
        .name
        .unwrap_or_default()
        .trim()
        .to_string();

    suggested_name = sanitize_name(&suggested_name, item.kind);
    if suggested_name.len() < 2
        || BANNED_GENERIC_NAMES.contains(&suggested_name.to_lowercase().as_str())
    {
        suggested_name = heuristic_ref.suggested_name;
    }

    let raw_cat = parsed
        .category
        .unwrap_or_else(|| heuristic_ref.category.clone());
    let category = sanitize_category(&pick_category(raw_cat.trim(), categories));
    if category.is_empty() {
        bail!("Empty category in model output");
    }

    let summary = parsed
        .summary
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(heuristic_ref.summary);

    let reasoning = parsed
        .reasoning
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Classified from directory dossier".to_string());

    let confidence = parsed
        .confidence
        .map(|c| {
            let scaled = if c <= 1.0 && c > 0.0 { c * 100.0 } else { c };
            scaled.clamp(1.0, 100.0).round() as u8
        })
        .unwrap_or(82);

    let tags: Vec<String> = parsed
        .tags
        .unwrap_or(heuristic_ref.tags)
        .into_iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty() && t.len() <= 24)
        .take(5)
        .collect();

    Ok(Classification {
        suggested_name,
        category,
        summary,
        reasoning,
        confidence,
        tags,
        provider_used: provider_label.to_string(),
    })
}

pub fn strip_think_and_fences(raw: &str) -> String {
    // Strip <think>...</think> reasoning blocks emitted by Qwen3 / DeepSeek-R1
    let mut s = raw.to_string();
    while let (Some(start), Some(end)) = (s.find("<think>"), s.find("</think>")) {
        if end >= start {
            s.replace_range(start..end + "</think>".len(), "");
        } else {
            break;
        }
    }
    let trimmed = s.trim();
    if trimmed.starts_with("```") {
        let lines: Vec<&str> = trimmed.lines().collect();
        if lines.len() >= 3 && lines.last().map(|l| l.trim().starts_with("```")).unwrap_or(false) {
            return lines[1..lines.len() - 1].join("\n");
        }
    }
    trimmed.to_string()
}

pub fn extract_outer_json_object(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;

    for (idx, ch) in s[start..].char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[start..start + idx + ch.len_utf8()]);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn sanitize_name(raw: &str, kind: EntryKind) -> String {
    let stripped: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\n' | '\r' | '\t' => ' ',
            _ => c,
        })
        .collect();
    let collapsed: String = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c| c == '.' || c == ' ' || c == '-');
    if kind == EntryKind::Directory {
        clean_readable_name(trimmed)
    } else {
        trimmed.to_string()
    }
}

pub fn sanitize_category(raw: &str) -> String {
    let stripped: String = raw
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '&' | '-' | '+'))
        .collect();
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn short_err(s: &str) -> String {
    let first = s.lines().next().unwrap_or(s);
    if first.len() > 64 {
        format!("{}...", &first[..61])
    } else {
        first.to_string()
    }
}

#[derive(Debug)]
pub struct DoctorReport {
    pub auto_selected: String,
    pub ollama_url: String,
    pub ollama_reachable: bool,
    pub ollama_models: Vec<String>,
    pub ollama_recommended: Option<String>,
    pub groq_ready: bool,
    pub openrouter_ready: bool,
    pub gemini_ready: bool,
}

pub fn run_doctor(cfg: &AppConfig) -> DoctorReport {
    let ollama_url = cfg.resolve_ollama_url(None);
    let (ollama_reachable, ollama_models) = match ollama::list_models(&ollama_url) {
        Ok(m) => (true, m),
        Err(_) => (false, vec![]),
    };
    let ollama_recommended = ollama::pick_smartest_model(&ollama_models);
    let groq_ready = cfg.resolve_groq_key(None).is_some();
    let openrouter_ready = cfg.resolve_openrouter_key(None).is_some();
    let gemini_ready = cfg.resolve_gemini_key(None).is_some();

    let auto_selected = resolve_provider(cfg, &RunOptions::default())
        .map(|p| p.display_name())
        .unwrap_or_else(|_| "Offline Heuristic".to_string());

    DoctorReport {
        auto_selected,
        ollama_url,
        ollama_reachable,
        ollama_models,
        ollama_recommended,
        groq_ready,
        openrouter_ready,
        gemini_ready,
    }
}
