use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

#[derive(Parser, Debug)]
#[command(
    name = "dirsort",
    version,
    about = "Blazing-fast AI-powered directory organizer, semantic renamer, and project analyzer",
    long_about = "DirectorySorter v2 (Rust) — analyzes codebases and folders with smart fingerprinting \
and free local/cloud LLMs (Ollama qwen3, Groq 120B, OpenRouter :free, Gemini Flash, or instant offline heuristics), \
then lets you interactively review, edit, apply, and undo every move safely."
)]
pub struct Cli {
    /// Target directory to organize when no subcommand is given (defaults to current directory)
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    #[command(flatten)]
    pub run_opts: RunOptions,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Categorize and semantically rename folders (default mode)
    Organize {
        /// Target directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        #[command(flatten)]
        opts: RunOptions,
    },
    /// Semantically rename folders in place without grouping into categories
    Rename {
        /// Target directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        #[command(flatten)]
        opts: RunOptions,
    },
    /// Group folders into category subdirectories while preserving original names
    Categorize {
        /// Target directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        #[command(flatten)]
        opts: RunOptions,
    },
    /// Inspect and report what every folder/file is without modifying anything
    Analyze {
        /// Target directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        #[command(flatten)]
        opts: RunOptions,
        /// Emit machine-readable JSON report
        #[arg(long)]
        json: bool,
    },
    /// Undo a previous dirsort run from the transaction journal
    Undo {
        /// Specific run ID to undo (defaults to the most recent run)
        #[arg(long)]
        id: Option<String>,
        /// List available undo history entries without modifying anything
        #[arg(long)]
        list: bool,
        /// Preview undo actions without touching the filesystem
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    /// Check available free AI providers, Ollama models, and local setup
    Doctor,
    /// Manage dirsort configuration and cache
    Config {
        /// Create or reset ~/.config/dirsort/config.toml with documented defaults
        #[arg(long)]
        init: bool,
        /// Print current effective configuration
        #[arg(long)]
        show: bool,
        /// Print config, cache, and history file paths
        #[arg(long)]
        path: bool,
        /// Clear the cached AI classifications
        #[arg(long)]
        clear_cache: bool,
    },
}

#[derive(Args, Debug, Clone, Default)]
pub struct RunOptions {
    /// Operation mode override
    #[arg(short = 'm', long, value_enum)]
    pub mode: Option<SortMode>,

    /// AI provider (auto detects best available free provider)
    #[arg(short = 'p', long, value_enum)]
    pub provider: Option<ProviderKind>,

    /// Override model name (e.g. qwen3:8b, openai/gpt-oss-120b, openrouter/free, gemini-2.5-flash)
    #[arg(long)]
    pub model: Option<String>,

    /// Custom base URL for Ollama or OpenAI-compatible servers (LM Studio, llama-server, Cerebras)
    #[arg(long)]
    pub base_url: Option<String>,

    /// API key override (normally read from GROQ_API_KEY / OPENROUTER_API_KEY / GEMINI_API_KEY)
    #[arg(long)]
    pub api_key: Option<String>,

    /// Target folder naming convention
    #[arg(short = 's', long, value_enum)]
    pub style: Option<NamingStyle>,

    /// Also classify and sort loose top-level files alongside directories
    #[arg(short = 'f', long)]
    pub include_files: bool,

    /// Comma-separated custom category list (e.g. "Web Apps,Bots,CLI Tools,Games")
    #[arg(long, value_delimiter = ',')]
    pub categories: Option<Vec<String>>,

    /// Ignore cached classifications and re-query the model
    #[arg(long)]
    pub no_cache: bool,

    /// Disable the interactive TUI and print a colorized CLI plan instead
    #[arg(long)]
    pub no_tui: bool,

    /// Preview planned changes without modifying the filesystem
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Automatically apply all approved moves without interactive confirmation
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// Leave git repositories with uncommitted changes unchecked by default
    #[arg(long)]
    pub skip_dirty_git: bool,

    /// Number of parallel AI classification workers
    #[arg(short = 'j', long)]
    pub concurrency: Option<usize>,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SortMode {
    /// Organize into Category/Smart Name
    #[default]
    Organize,
    /// Semantically rename in place (no category folders)
    Rename,
    /// Group into Category/Original Name (keep existing names)
    Categorize,
    /// Report only, never modify files
    Analyze,
}

impl SortMode {
    pub fn label(self) -> &'static str {
        match self {
            SortMode::Organize => "Organize (Category + Rename)",
            SortMode::Rename => "Rename Only",
            SortMode::Categorize => "Categorize Only (Keep Names)",
            SortMode::Analyze => "Analyze Only",
        }
    }

    pub fn next_actionable(self) -> Self {
        match self {
            SortMode::Organize => SortMode::Rename,
            SortMode::Rename => SortMode::Categorize,
            SortMode::Categorize => SortMode::Organize,
            SortMode::Analyze => SortMode::Organize,
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    /// Auto-detect best available free provider (Groq/OpenRouter/Gemini -> Ollama -> Heuristic)
    #[default]
    Auto,
    /// Local Ollama (defaults to qwen3:8b or smartest installed model)
    Ollama,
    /// Groq Cloud free tier (defaults to openai/gpt-oss-120b)
    Groq,
    /// OpenRouter $0 free router (defaults to openrouter/free)
    Openrouter,
    /// Google Gemini API free tier (defaults to gemini-2.5-flash)
    Gemini,
    /// Any OpenAI-compatible server (LM Studio, llama-server, Cerebras, vLLM)
    OpenaiCompat,
    /// Instant 100% offline zero-AI smart heuristic engine
    Heuristic,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum NamingStyle {
    /// Clean Title Case ("Discord Giveaway Bot")
    #[default]
    Title,
    /// Lowercase kebab-case ("discord-giveaway-bot")
    Kebab,
    /// Lowercase snake_case ("discord_giveaway_bot")
    Snake,
    /// Keep original folder/file name unchanged
    Keep,
}

impl NamingStyle {
    pub fn label(self) -> &'static str {
        match self {
            NamingStyle::Title => "Title Case",
            NamingStyle::Kebab => "kebab-case",
            NamingStyle::Snake => "snake_case",
            NamingStyle::Keep => "Keep Original",
        }
    }

    pub fn next(self) -> Self {
        match self {
            NamingStyle::Title => NamingStyle::Kebab,
            NamingStyle::Kebab => NamingStyle::Snake,
            NamingStyle::Snake => NamingStyle::Keep,
            NamingStyle::Keep => NamingStyle::Title,
        }
    }
}
