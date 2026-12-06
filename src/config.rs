use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::cli::{NamingStyle, ProviderKind, SortMode};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub default_mode: SortMode,
    pub default_provider: ProviderKind,
    pub naming_style: NamingStyle,

    pub ollama_url: String,
    pub ollama_model: String,

    pub groq_model: String,
    pub groq_api_key: Option<String>,

    pub openrouter_model: String,
    pub openrouter_api_key: Option<String>,

    pub gemini_model: String,
    pub gemini_api_key: Option<String>,

    pub openai_compat_url: String,
    pub openai_compat_model: String,
    pub openai_compat_api_key: Option<String>,

    pub ignore_names: Vec<String>,
    pub categories: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            default_mode: SortMode::Organize,
            default_provider: ProviderKind::Auto,
            naming_style: NamingStyle::Title,
            ollama_url: "http://localhost:11434".to_string(),
            ollama_model: "qwen3:8b".to_string(),
            groq_model: "openai/gpt-oss-120b".to_string(),
            groq_api_key: None,
            openrouter_model: "openrouter/free".to_string(),
            openrouter_api_key: None,
            gemini_model: "gemini-2.5-flash".to_string(),
            gemini_api_key: None,
            openai_compat_url: "http://localhost:1234/v1".to_string(),
            openai_compat_model: String::new(),
            openai_compat_api_key: None,
            ignore_names: vec![
                ".git".into(),
                ".hg".into(),
                ".svn".into(),
                ".idea".into(),
                ".vscode".into(),
                "node_modules".into(),
                "target".into(),
                "venv".into(),
                ".venv".into(),
                "__pycache__".into(),
                "dist".into(),
                "build".into(),
                ".cache".into(),
                ".Trash".into(),
                "$RECYCLE.BIN".into(),
                "System Volume Information".into(),
            ],
            categories: default_categories(),
        }
    }
}

pub fn default_categories() -> Vec<String> {
    vec![
        "Web Apps".into(),
        "Bots & Automation".into(),
        "CLI & Dev Tools".into(),
        "AI & Data".into(),
        "Games & Mods".into(),
        "Security & Networking".into(),
        "Desktop & Mobile Apps".into(),
        "Scripts & Utilities".into(),
        "Libraries & Packages".into(),
        "Media & Assets".into(),
        "Documents & Notes".into(),
        "Archives & Installers".into(),
    ]
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("dirsort")
            .join("config.toml")
    }

    pub fn cache_path() -> PathBuf {
        dirs::cache_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("dirsort")
            .join("classifications.json")
    }

    pub fn history_dir() -> PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("dirsort")
            .join("history")
    }

    pub fn load() -> Result<Self> {
        let path = Self::config_path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read config at {}", path.display()))?;
        let cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("Failed to parse TOML config at {}", path.display()))?;
        Ok(cfg)
    }

    pub fn write_default_file() -> Result<PathBuf> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let template = r#"# DirectorySorter (dirsort) Configuration
# Environment variables (GROQ_API_KEY, OPENROUTER_API_KEY, GEMINI_API_KEY,
# OLLAMA_HOST, DIRSORT_API_KEY) automatically override keys below.

default_mode = "organize"        # organize | rename | categorize | analyze
default_provider = "auto"        # auto | ollama | groq | openrouter | gemini | openai-compat | heuristic
naming_style = "title"           # title | kebab | snake | keep

# Local Ollama (100% free & private; auto-picks smartest installed model if qwen3:8b isn't pulled)
ollama_url = "http://localhost:11434"
ollama_model = "qwen3:8b"

# Groq Cloud Free Tier (https://console.groq.com — no credit card required)
groq_model = "openai/gpt-oss-120b"
# groq_api_key = "gsk_..."

# OpenRouter $0 Free Auto-Router (https://openrouter.ai — no credit card required)
openrouter_model = "openrouter/free"
# openrouter_api_key = "sk-or-..."

# Google Gemini Free Tier (https://aistudio.google.com)
gemini_model = "gemini-2.5-flash"
# gemini_api_key = "AIza..."

# Any OpenAI-compatible server (LM Studio, llama-server, Cerebras, vLLM)
openai_compat_url = "http://localhost:1234/v1"
openai_compat_model = ""
# openai_compat_api_key = ""

ignore_names = [
    ".git", ".hg", ".svn", ".idea", ".vscode",
    "node_modules", "target", "venv", ".venv", "__pycache__",
    "dist", "build", ".cache", ".Trash",
]

categories = [
    "Web Apps",
    "Bots & Automation",
    "CLI & Dev Tools",
    "AI & Data",
    "Games & Mods",
    "Security & Networking",
    "Desktop & Mobile Apps",
    "Scripts & Utilities",
    "Libraries & Packages",
    "Media & Assets",
    "Documents & Notes",
    "Archives & Installers",
]
"#;
        fs::write(&path, template)?;
        Ok(path)
    }

    pub fn resolve_groq_key(&self, cli_override: Option<&str>) -> Option<String> {
        cli_override
            .map(str::to_string)
            .or_else(|| std::env::var("GROQ_API_KEY").ok())
            .or_else(|| self.groq_api_key.clone())
            .filter(|s| !s.trim().is_empty())
    }

    pub fn resolve_openrouter_key(&self, cli_override: Option<&str>) -> Option<String> {
        cli_override
            .map(str::to_string)
            .or_else(|| std::env::var("OPENROUTER_API_KEY").ok())
            .or_else(|| self.openrouter_api_key.clone())
            .filter(|s| !s.trim().is_empty())
    }

    pub fn resolve_gemini_key(&self, cli_override: Option<&str>) -> Option<String> {
        cli_override
            .map(str::to_string)
            .or_else(|| std::env::var("GEMINI_API_KEY").ok())
            .or_else(|| std::env::var("GOOGLE_API_KEY").ok())
            .or_else(|| self.gemini_api_key.clone())
            .filter(|s| !s.trim().is_empty())
    }

    pub fn resolve_openai_compat_key(&self, cli_override: Option<&str>) -> Option<String> {
        cli_override
            .map(str::to_string)
            .or_else(|| std::env::var("DIRSORT_API_KEY").ok())
            .or_else(|| std::env::var("OPENAI_API_KEY").ok())
            .or_else(|| self.openai_compat_api_key.clone())
            .filter(|s| !s.trim().is_empty())
    }

    pub fn resolve_ollama_url(&self, cli_override: Option<&str>) -> String {
        cli_override
            .map(str::to_string)
            .or_else(|| std::env::var("OLLAMA_HOST").ok())
            .unwrap_or_else(|| self.ollama_url.clone())
            .trim_end_matches('/')
            .to_string()
    }
}
