# dirsort (DirectorySorter v2 | Coded in Rust)

A blazing-fast, **AI-powered directory organizer, semantic renamer, and project analyzer** rewritten from scratch in **Rust** with an **interactive terminal UI (`ratatui`)**, **multi-provider free AI support**, **smart project fingerprinting**, and **full transactional Undo**.

> Complete v2 Rust rewrite replacing the original single-file Python/Ollama `llama3:8b` script with a safe, visual, multi-mode tool that works on both codebases and general folders/files.

---

## What Changed in v2 (vs. original Python `sorter.py`)

| Feature | v1 (`sorter.py`) | v2 (`dirsort` in Rust) |
|---|---|---|
| **Speed & Safety** | Hardcoded Windows path, immediate destructive `shutil.move`, no undo | Parallel Rust scanner (`rayon`), **interactive TUI review**, `--dry-run`, collision-safe cyclic moves, **instant `dirsort undo`** |
| **Modes** | Flat rename only | **`organize`** (`Category/Smart Name`), **`rename`**, **`categorize`** (keep names), **`analyze`** (read-only audit + JSON) |
| **AI Models (100% Free)** | Hardcoded local `llama3:8b` | Auto-detects best free model: **Groq (`openai/gpt-oss-120b`)**, **OpenRouter (`openrouter/free`)**, **Gemini (`gemini-2.5-flash`)**, **Local Ollama (`qwen3:8b` / auto-ranked smartest installed model)**, custom OpenAI-compatible servers, or **instant zero-AI offline heuristics** |
| **Project Understanding** | Dumped first 10 code files & *excluded* `README.md`, `package.json`, `Cargo.toml` | **Smart Fingerprinter**: prioritizes `README`, manifests (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`), git remote/dirty status, directory tree, entrypoints, language stats, and non-code files |
| **Intuitive UX** | Terminal print spam, manual code edits to configure | Split-pane **Interactive TUI**: toggle items, edit names/categories, switch modes/naming styles live, re-ask AI with a custom hint, filter, and confirm before touching disk |

---

## Free AI Providers Supported

Run `dirsort doctor` to inspect which free providers are ready on your machine. In `--provider auto` mode (default), `dirsort` picks the smartest available free provider automatically:

1. **Groq Cloud (Free Tier — no credit card):** Defaults to `openai/gpt-oss-120b` (120B frontier open model, ultra-fast).
   ```bash
   export GROQ_API_KEY="gsk_..."   # Free at https://console.groq.com
   ```
2. **OpenRouter (`$0` Free Auto-Router — no credit card):** Defaults to `openrouter/free` (automatically routes to active `$0` models).
   ```bash
   export OPENROUTER_API_KEY="sk-or-..."   # Free at https://openrouter.ai
   ```
3. **Google Gemini API (Free Tier):** Defaults to `gemini-2.5-flash` (or override with `--model`).
   ```bash
   export GEMINI_API_KEY="AIza..."   # Free at https://aistudio.google.com
   ```
4. **Local Ollama (100% Free & Offline):** Automatically inspects `/api/tags` and selects the smartest pulled model (`qwen3` > `qwen2.5-coder` > `gemma3` > `deepseek-r1` > `llama3`). Recommended for 8GB+ GPUs:
   ```bash
   ollama pull qwen3:8b
   ```
5. **Any OpenAI-Compatible Server** (LM Studio, `llama-server`, Cerebras, vLLM):
   ```bash
   dirsort ~/Projects -p openai-compat --base-url http://localhost:1234/v1 --model qwen3-8b
   ```
6. **Offline Smart Heuristics (`-p heuristic`):** Zero network / zero GPU fallback that still extracts real titles, descriptions, and categories from manifests, READMEs, git remotes, code keywords, and file types.

---

## Quick Start

### Build & Install from Source

Requires Rust (`rustup` / `cargo`):

```bash
git clone https://github.com/NatriumTechnologies/directorysorter.git
cd directorysorter
cargo install --path .
```

### Usage

```bash
# Organize a messy folder interactively in the TUI (default: Category/Smart Name)
dirsort ~/Projects

# Include loose top-level files alongside folders
dirsort ~/Downloads -f

# Semantic rename only (upgraded v1 behavior, with TUI preview & undo)
dirsort rename ~/Projects

# Group into category folders without renaming existing projects
dirsort categorize ~/Projects

# Read-only audit report (or machine-readable JSON)
dirsort analyze ~/Projects
dirsort analyze ~/Projects --json

# Dry-run CLI preview (no TUI, never modifies disk)
dirsort ~/Projects --no-tui --dry-run

# Pick a specific free provider, model, or naming style (title | kebab | snake | keep)
dirsort ~/Projects -p groq --style kebab
dirsort ~/Projects -p ollama --model qwen3:8b --skip-dirty-git

# Undo the most recent run (or inspect undo history)
dirsort undo --list
dirsort undo

# Check available free AI providers & manage config/cache
dirsort doctor
dirsort config --init
dirsort config --clear-cache
```

---

## Interactive TUI Controls

| Key | Action |
|---|---|
| `↑/↓` or `j/k` | Navigate items (right pane shows live AI summary, reasoning, stack, git status & file tree) |
| `Space` | Approve / skip selected item |
| `a` / `n` | Approve all / deselect all visible items |
| `e` | Edit target name manually |
| `c` | Edit target category (`Tab` cycles category presets) |
| `m` | Cycle mode live (`Organize` → `Rename` → `Categorize`) |
| `s` | Cycle naming style live (`Title Case` → `kebab-case` → `snake_case` → `Keep Original`) |
| `r` | Re-ask AI for the selected item with an optional custom hint |
| `/` | Filter items by name, category, summary, or tag |
| `Enter` | Open confirmation modal and apply selected moves (auto-saves Undo journal) |
| `q` / `Esc` | Clear filter or quit without modifying anything |

---

## Safety & Architecture

- **Non-destructive by default:** Interactive review + confirmation before moving anything.
- **Git-aware:** Flags repositories with uncommitted changes (`⚠`) and supports `--skip-dirty-git`.
- **Category-folder aware:** Detects already-organized category directories and leaves them unchecked by default so folders aren't nested recursively.
- **Collision & swap safe:** Automatically handles duplicate names (`App 2`) and cyclic renames (`Alpha <-> Beta`) via temporary staging.
- **Persistent Undo Journal:** Every applied run writes a timestamped transaction log under `~/.local/share/dirsort/history/` so `dirsort undo` restores original paths and cleans up empty created category directories.
- **Content-Hash Caching:** Fingerprints each folder with SHA-256 so repeated runs skip redundant LLM requests until a folder's contents actually change.

---

## License

MIT — see [LICENSE](LICENSE).
