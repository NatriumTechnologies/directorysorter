mod cache;
mod cli;
mod config;
mod executor;
mod heuristic;
mod planner;
mod providers;
mod scanner;
mod tui;

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use clap::Parser;
use colored::Colorize;
use rayon::ThreadPoolBuilder;
use rayon::prelude::*;

use crate::cache::ClassificationCache;
use crate::cli::{Cli, Commands, RunOptions, SortMode};
use crate::config::AppConfig;
use crate::executor::{ExecutionSummary, apply_plan, list_journals, undo_run};
use crate::planner::{PlanEntry, recompute_plan};
use crate::providers::{ResolvedProvider, classify_item, resolve_provider, run_doctor};
use crate::scanner::{EntryKind, format_bytes, scan_directory};
use crate::tui::{TuiApp, TuiOutcome};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = AppConfig::load()?;

    match cli.command {
        Some(Commands::Organize { path, opts }) => {
            run_sort_pipeline(path, opts, Some(SortMode::Organize), false, &cfg)
        }
        Some(Commands::Rename { path, opts }) => {
            run_sort_pipeline(path, opts, Some(SortMode::Rename), false, &cfg)
        }
        Some(Commands::Categorize { path, opts }) => {
            run_sort_pipeline(path, opts, Some(SortMode::Categorize), false, &cfg)
        }
        Some(Commands::Analyze { path, opts, json }) => {
            run_sort_pipeline(path, opts, Some(SortMode::Analyze), json, &cfg)
        }
        Some(Commands::Undo { id, list, dry_run }) => handle_undo(id.as_deref(), list, dry_run),
        Some(Commands::Doctor) => {
            handle_doctor(&cfg);
            Ok(())
        }
        Some(Commands::Config {
            init,
            show,
            path,
            clear_cache,
        }) => handle_config(&cfg, init, show, path, clear_cache),
        None => {
            let target = cli.path.unwrap_or_else(|| PathBuf::from("."));
            let forced_mode = cli.run_opts.mode;
            run_sort_pipeline(target, cli.run_opts, forced_mode, false, &cfg)
        }
    }
}

fn run_sort_pipeline(
    target_path: PathBuf,
    opts: RunOptions,
    forced_mode: Option<SortMode>,
    json_output: bool,
    cfg: &AppConfig,
) -> Result<()> {
    let root = target_path
        .canonicalize()
        .with_context(|| format!("Target directory does not exist: {}", target_path.display()))?;

    let mode = forced_mode.or(opts.mode).unwrap_or(cfg.default_mode);
    let style = opts.style.unwrap_or(cfg.naming_style);
    let categories = opts
        .categories
        .clone()
        .unwrap_or_else(|| cfg.categories.clone());
    let provider = resolve_provider(cfg, &opts)?;

    if !json_output {
        eprintln!(
            "{} Scanning {} with {}...",
            "⚡".cyan(),
            root.display().to_string().bold(),
            provider.display_name().green()
        );
    }

    let items = scan_directory(&root, &cfg.ignore_names, &categories, opts.include_files)?;
    if items.is_empty() {
        if json_output {
            println!("[]");
        } else {
            println!(
                "{} Nothing to organize in {} (pass {} to include loose files).",
                "ℹ".cyan(),
                root.display(),
                "-f / --include-files".bold()
            );
        }
        return Ok(());
    }

    let mut cache = if opts.no_cache {
        ClassificationCache::default()
    } else {
        ClassificationCache::load()
    };

    let entries = classify_all(
        &items,
        &provider,
        &categories,
        &mut cache,
        opts.no_cache,
        opts.skip_dirty_git,
        opts.concurrency,
        json_output,
    )?;

    if !opts.no_cache {
        let _ = cache.save();
    }

    let mut plan = entries;
    recompute_plan(&root, &mut plan, mode, style);

    if mode == SortMode::Analyze {
        if json_output {
            println!("{}", serde_json::to_string_pretty(&plan)?);
        } else {
            print_analysis_report(&root, &plan, &provider);
        }
        return Ok(());
    }

    let use_tui = !opts.no_tui && !opts.yes && io::stdout().is_terminal() && io::stdin().is_terminal();

    if use_tui {
        let app = TuiApp::new(
            root.clone(),
            plan,
            mode,
            style,
            &provider,
            &categories,
            &mut cache,
            opts.dry_run,
        );
        match app.run()? {
            TuiOutcome::QuitWithoutChanges => {
                println!("{} Cancelled — no files were modified.", "ℹ".cyan());
            }
            TuiOutcome::Applied(summary) => {
                print_execution_summary(&root, &summary);
            }
        }
        return Ok(());
    }

    // Non-TUI / scripted CLI path
    print_cli_plan(&root, &plan, mode, &provider);

    if opts.dry_run {
        println!(
            "\n{} Dry run complete — no files were moved. Remove {} to apply.",
            "ℹ".cyan(),
            "--dry-run".bold()
        );
        return Ok(());
    }

    let actionable = plan
        .iter()
        .filter(|e| e.approved && !e.is_no_op && e.item.path != e.target_path)
        .count();

    if actionable == 0 {
        println!("\n{} Everything is already organized.", "✔".green());
        return Ok(());
    }

    if !opts.yes {
        print!(
            "\nApply {} move/rename operation(s)? [y/N]: ",
            actionable.to_string().bold()
        );
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
            println!("{} Cancelled — no files were modified.", "ℹ".cyan());
            return Ok(());
        }
    }

    let summary = apply_plan(&root, &plan, mode, &provider.display_name())?;
    print_execution_summary(&root, &summary);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn classify_all(
    items: &[scanner::ScannedItem],
    provider: &ResolvedProvider,
    categories: &[String],
    cache: &mut ClassificationCache,
    no_cache: bool,
    skip_dirty_git: bool,
    concurrency_override: Option<usize>,
    quiet: bool,
) -> Result<Vec<PlanEntry>> {
    let total = items.len();
    let ns = provider.cache_namespace();
    let workers = concurrency_override
        .unwrap_or_else(|| provider.default_concurrency())
        .max(1);

    let done = Arc::new(AtomicUsize::new(0));
    let print_lock = Arc::new(Mutex::new(()));

    // Pre-split cached hits from items requiring fresh classification
    let mut results: Vec<Option<PlanEntry>> = vec![None; total];
    let mut to_query: Vec<(usize, &scanner::ScannedItem)> = Vec::new();

    for (idx, item) in items.iter().enumerate() {
        if !no_cache {
            if let Some(hit) = cache.get(&ns, &item.fingerprint) {
                results[idx] = Some(PlanEntry::from_classified(
                    item.clone(),
                    hit.clone(),
                    true,
                    skip_dirty_git,
                ));
                done.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        }
        to_query.push((idx, item));
    }

    let pool = ThreadPoolBuilder::new().num_threads(workers).build()?;
    let fresh: Vec<(usize, heuristic::Classification)> = pool.install(|| {
        to_query
            .into_par_iter()
            .map(|(idx, item)| {
                let classification = classify_item(provider, item, categories, None);
                let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                if !quiet {
                    let _g = print_lock.lock();
                    eprint!(
                        "\r\x1b[2K{} [{}/{}] Classified: {} -> {}/{}",
                        "→".cyan(),
                        finished,
                        total,
                        item.original_name,
                        classification.category,
                        classification.suggested_name
                    );
                    let _ = io::stderr().flush();
                }
                (idx, classification)
            })
            .collect()
    });

    if !quiet {
        eprintln!("\r\x1b[2K{} Analyzed {} item(s).", "✔".green(), total);
    }

    for (idx, classification) in fresh {
        if !no_cache && !classification.provider_used.starts_with("heuristic (fallback") {
            cache.insert(&ns, &items[idx].fingerprint, classification.clone());
        }
        results[idx] = Some(PlanEntry::from_classified(
            items[idx].clone(),
            classification,
            false,
            skip_dirty_git,
        ));
    }

    Ok(results.into_iter().flatten().collect())
}

fn print_analysis_report(root: &Path, plan: &[PlanEntry], provider: &ResolvedProvider) {
    println!(
        "\n{} Analysis of {} ({})\n",
        "📊".cyan(),
        root.display().to_string().bold(),
        provider.display_name().green()
    );
    for entry in plan {
        let kind = if entry.item.kind == EntryKind::Directory {
            "DIR "
        } else {
            "FILE"
        };
        let git_flag = if entry.item.git_dirty {
            " [dirty git]".yellow().to_string()
        } else if entry.item.is_git_repo {
            " [git]".dimmed().to_string()
        } else {
            String::new()
        };
        println!(
            "  {} {}  {}  ({} files, {}){}",
            kind.dimmed(),
            entry.item.original_name.bold(),
            format!("[{}]", entry.target_category).magenta(),
            entry.item.file_count,
            format_bytes(entry.item.total_bytes),
            git_flag
        );
        println!(
            "       Suggested: {}  ({}%)",
            entry.target_name.cyan(),
            entry.classification.confidence
        );
        println!("       Summary:   {}", entry.classification.summary.dimmed());
    }
}

fn print_cli_plan(root: &Path, plan: &[PlanEntry], mode: SortMode, provider: &ResolvedProvider) {
    println!(
        "\n{} Plan for {}  [Mode: {} | AI: {}]\n",
        "📋".cyan(),
        root.display().to_string().bold(),
        mode.label().cyan(),
        provider.display_name().green()
    );

    for entry in plan {
        let dest = entry.display_target_rel(root);
        if entry.approved && !entry.is_no_op {
            println!(
                "  {} {}  {}  {}  {}",
                "[✓]".green().bold(),
                entry.item.original_name.white(),
                "→".dimmed(),
                dest.cyan().bold(),
                format!("({}%)", entry.classification.confidence).dimmed()
            );
            println!("      {}", entry.classification.summary.dimmed());
        } else {
            let reason = entry
                .skip_reason
                .as_deref()
                .unwrap_or("Skipped");
            println!(
                "  {} {}  {}",
                "[─]".dimmed(),
                entry.item.original_name.dimmed(),
                format!("({})", reason).yellow()
            );
        }
    }
}

fn print_execution_summary(root: &Path, summary: &ExecutionSummary) {
    println!(
        "\n{} Applied {} move(s) in {} ({} skipped, {} failed).",
        "✔".green().bold(),
        summary.succeeded.len().to_string().green().bold(),
        root.display(),
        summary.skipped,
        summary.failures.len()
    );

    for op in &summary.succeeded {
        let from_rel = op.from.strip_prefix(root).unwrap_or(&op.from);
        let to_rel = op.to.strip_prefix(root).unwrap_or(&op.to);
        println!(
            "  {} {} {} {}",
            "✔".green(),
            from_rel.display(),
            "→".dimmed(),
            to_rel.display().to_string().cyan()
        );
    }

    for (path, err) in &summary.failures {
        println!("  {} {}: {}", "✖".red(), path.display(), err.red());
    }

    if let Some(ref id) = summary.journal_id {
        println!(
            "\n{} Need to revert? Run: {}",
            "↩".cyan(),
            format!("dirsort undo --id {}", id).bold()
        );
    }
}

fn handle_undo(id: Option<&str>, list: bool, dry_run: bool) -> Result<()> {
    if list {
        let journals = list_journals()?;
        if journals.is_empty() {
            println!("{} No undo history found.", "ℹ".cyan());
            return Ok(());
        }
        println!("{}\n", "Undo History (most recent first):".bold());
        for j in journals {
            let state = if j.undone {
                "[undone]".dimmed()
            } else {
                "[active]".green()
            };
            println!(
                "  {} {}  {}  ({} ops, {} | {})",
                j.id.cyan().bold(),
                state,
                j.root.display(),
                j.operations.len(),
                j.mode.label(),
                j.provider.dimmed()
            );
        }
        return Ok(());
    }

    let summary = undo_run(id, dry_run)?;
    if dry_run {
        println!(
            "{} Dry-run undo for {}: would restore {} item(s).",
            "ℹ".cyan(),
            summary.journal_id.bold(),
            summary.restored
        );
    } else {
        println!(
            "{} Undid run {}: restored {} item(s), cleaned {} empty category folder(s).",
            "✔".green().bold(),
            summary.journal_id.bold(),
            summary.restored,
            summary.removed_empty_dirs
        );
        for (p, err) in summary.failures {
            println!("  {} {}: {}", "✖".red(), p.display(), err.red());
        }
    }
    Ok(())
}

fn handle_doctor(cfg: &AppConfig) {
    let report = run_doctor(cfg);
    println!("\n{}\n", "dirsort Provider & System Doctor".bold().cyan());
    println!(
        "  Active auto-selected provider: {}\n",
        report.auto_selected.green().bold()
    );

    if report.ollama_reachable {
        println!(
            "  {} Ollama ({}) — reachable ({} model(s) installed)",
            "✔".green().bold(),
            report.ollama_url,
            report.ollama_models.len()
        );
        if let Some(ref best) = report.ollama_recommended {
            println!("      Smartest local model found: {}", best.cyan().bold());
        } else {
            println!(
                "      No chat models pulled yet. Recommended (fits 8GB VRAM): {}",
                "ollama pull qwen3:8b".yellow()
            );
        }
    } else {
        println!(
            "  {} Ollama ({}) — not running  (install: https://ollama.com, then: {})",
            "○".yellow(),
            report.ollama_url,
            "ollama pull qwen3:8b".dimmed()
        );
    }

    println!(
        "  {} Groq Cloud Free ({}) — {}",
        if report.groq_ready { "✔".green().bold() } else { "○".yellow() },
        cfg.groq_model,
        if report.groq_ready {
            "GROQ_API_KEY configured".green().to_string()
        } else {
            "free key at https://console.groq.com (set GROQ_API_KEY)".dimmed().to_string()
        }
    );
    println!(
        "  {} OpenRouter Free ({}) — {}",
        if report.openrouter_ready { "✔".green().bold() } else { "○".yellow() },
        cfg.openrouter_model,
        if report.openrouter_ready {
            "OPENROUTER_API_KEY configured".green().to_string()
        } else {
            "free key at https://openrouter.ai (set OPENROUTER_API_KEY)".dimmed().to_string()
        }
    );
    println!(
        "  {} Google Gemini Free ({}) — {}",
        if report.gemini_ready { "✔".green().bold() } else { "○".yellow() },
        cfg.gemini_model,
        if report.gemini_ready {
            "GEMINI_API_KEY configured".green().to_string()
        } else {
            "free key at https://aistudio.google.com (set GEMINI_API_KEY)".dimmed().to_string()
        }
    );
    println!(
        "  {} Offline Heuristic Engine — always ready (instant zero-AI fallback)\n",
        "✔".green().bold()
    );
    println!("  Config : {}", AppConfig::config_path().display());
    println!("  Cache  : {}", AppConfig::cache_path().display());
    println!("  History: {}\n", AppConfig::history_dir().display());
}

fn handle_config(
    cfg: &AppConfig,
    init: bool,
    show: bool,
    path: bool,
    clear_cache: bool,
) -> Result<()> {
    if init {
        let p = AppConfig::write_default_file()?;
        println!("{} Wrote default config to {}", "✔".green(), p.display());
    }
    if clear_cache {
        let p = ClassificationCache::clear()?;
        println!("{} Cleared cache at {}", "✔".green(), p.display());
    }
    if path || (!init && !show && !clear_cache) {
        println!("Config : {}", AppConfig::config_path().display());
        println!("Cache  : {}", AppConfig::cache_path().display());
        println!("History: {}", AppConfig::history_dir().display());
    }
    if show {
        println!("\n{}", toml::to_string_pretty(cfg)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::NamingStyle;
    use crate::heuristic::classify_heuristic;
    use crate::providers::{
        extract_outer_json_object, ollama::pick_smartest_model, parse_llm_json,
        strip_think_and_fences,
    };
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn ollama_model_ranking_prefers_qwen3_over_legacy_llama3() {
        let models = vec![
            "nomic-embed-text:latest".to_string(),
            "llama3:8b".to_string(),
            "qwen2.5-coder:7b".to_string(),
            "qwen3:8b".to_string(),
        ];
        assert_eq!(pick_smartest_model(&models).as_deref(), Some("qwen3:8b"));
    }

    #[test]
    fn json_parser_strips_think_blocks_and_fences() {
        let raw = "<think>Analyzing Cargo.toml and main.rs...</think>\n```json\n{\"name\": \"Rust Directory Organizer\", \"category\": \"CLI & Dev Tools\", \"summary\": \"Organizes folders with AI.\", \"reasoning\": \"Uses clap and ratatui.\", \"confidence\": 0.94, \"tags\": [\"rust\", \"cli\"]}\n```";
        let stripped = strip_think_and_fences(raw);
        let obj = extract_outer_json_object(&stripped).expect("json object");
        assert!(obj.contains("Rust Directory Organizer"));

        let tmp = TempDir::new().unwrap();
        let proj = tmp.path().join("messy_proj");
        fs::create_dir(&proj).unwrap();
        fs::write(proj.join("main.rs"), "fn main() {}").unwrap();
        let items = scan_directory(tmp.path(), &[], &config::default_categories(), false).unwrap();
        let parsed =
            parse_llm_json(raw, &items[0], &config::default_categories(), "Ollama (qwen3:8b)")
                .unwrap();
        assert_eq!(parsed.suggested_name, "Rust Directory Organizer");
        assert_eq!(parsed.category, "CLI & Dev Tools");
        assert_eq!(parsed.confidence, 94);
    }

    #[test]
    fn scanner_planner_executor_and_undo_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        // Create messy Discord bot project
        let bot = root.join("old_stuff_123");
        fs::create_dir(&bot).unwrap();
        fs::write(
            bot.join("README.md"),
            "# Giveaway Helper Bot\nAutomates Discord server giveaways.",
        )
        .unwrap();
        fs::write(
            bot.join("bot.py"),
            "import discord\nfrom discord.ext import commands\nprint('giveaway bot')",
        )
        .unwrap();

        // Create messy Rust CLI project
        let tool = root.join("random_dir_x");
        fs::create_dir(&tool).unwrap();
        fs::write(
            tool.join("Cargo.toml"),
            "[package]\nname = \"fast-log-parser\"\ndescription = \"High speed CLI log analyzer\"\n[dependencies]\nclap = \"4\"",
        )
        .unwrap();
        fs::write(tool.join("main.rs"), "use clap::Parser;\nfn main() {}").unwrap();

        // Create loose installer file
        fs::write(root.join("installer.deb"), b"fake deb package").unwrap();

        let cats = config::default_categories();
        let items = scan_directory(root, &[], &cats, true).unwrap();
        assert_eq!(items.len(), 3);

        let mut plan: Vec<PlanEntry> = items
            .into_iter()
            .map(|it| {
                let c = classify_heuristic(&it, &cats);
                PlanEntry::from_classified(it, c, false, false)
            })
            .collect();

        recompute_plan(root, &mut plan, SortMode::Organize, NamingStyle::Title);

        let bot_entry = plan
            .iter()
            .find(|e| e.item.original_name == "old_stuff_123")
            .unwrap();
        assert_eq!(bot_entry.target_category, "Bots & Automation");
        assert_eq!(bot_entry.target_name, "Giveaway Helper Bot");

        let tool_entry = plan
            .iter()
            .find(|e| e.item.original_name == "random_dir_x")
            .unwrap();
        assert_eq!(tool_entry.target_category, "CLI & Dev Tools");
        assert_eq!(tool_entry.target_name, "Fast Log Parser");

        let file_entry = plan
            .iter()
            .find(|e| e.item.original_name == "installer.deb")
            .unwrap();
        assert_eq!(file_entry.target_category, "Archives & Installers");
        assert!(file_entry.target_name.ends_with(".deb"));

        // Apply plan and verify moved locations using isolated history dir
        let hist = TempDir::new().unwrap();
        let summary = executor::apply_plan_in_history_dir(
            root,
            &plan,
            SortMode::Organize,
            "heuristic",
            hist.path(),
        )
        .unwrap();
        assert_eq!(summary.succeeded.len(), 3);
        assert!(summary.failures.is_empty());
        assert!(root.join("Bots & Automation/Giveaway Helper Bot/bot.py").exists());
        assert!(root.join("CLI & Dev Tools/Fast Log Parser/Cargo.toml").exists());
        assert!(root.join("Archives & Installers").exists());
        assert!(!bot.exists());

        // Undo the run and verify exact restoration + empty category cleanup
        let journal_id = summary.journal_id.expect("journal id");
        let undo = executor::undo_run_in_dir(Some(&journal_id), false, hist.path()).unwrap();
        assert_eq!(undo.restored, 3);
        assert!(undo.failures.is_empty());
        assert!(bot.join("bot.py").exists());
        assert!(tool.join("Cargo.toml").exists());
        assert!(root.join("installer.deb").exists());
        assert!(!root.join("Bots & Automation").exists());
    }

    #[test]
    fn collision_resolution_and_naming_styles() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("dir_a")).unwrap();
        fs::write(root.join("dir_a/app.py"), "import flask").unwrap();
        fs::create_dir(root.join("dir_b")).unwrap();
        fs::write(root.join("dir_b/app.py"), "import flask").unwrap();

        let cats = config::default_categories();
        let items = scan_directory(root, &[], &cats, false).unwrap();
        let mut plan: Vec<PlanEntry> = items
            .into_iter()
            .map(|it| {
                let mut c = classify_heuristic(&it, &cats);
                c.suggested_name = "My Cool App".to_string();
                PlanEntry::from_classified(it, c, false, false)
            })
            .collect();

        recompute_plan(root, &mut plan, SortMode::Rename, NamingStyle::Kebab);
        let names: Vec<&str> = plan.iter().map(|e| e.target_name.as_str()).collect();
        assert_eq!(names, vec!["my-cool-app", "my-cool-app-2"]);
    }

    #[test]
    fn cyclic_swap_rename_succeeds_and_category_drift_consolidates() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("Alpha")).unwrap();
        fs::write(root.join("Alpha/main.py"), "print('alpha')").unwrap();
        fs::create_dir(root.join("Beta")).unwrap();
        fs::write(root.join("Beta/main.py"), "print('beta')").unwrap();

        let cats = config::default_categories();
        let items = scan_directory(root, &[], &cats, false).unwrap();
        let mut plan: Vec<PlanEntry> = items
            .into_iter()
            .map(|it| {
                let mut c = classify_heuristic(&it, &cats);
                if it.original_name == "Alpha" {
                    c.suggested_name = "Beta".to_string();
                    c.category = "Discord Bots".to_string();
                } else {
                    c.suggested_name = "Alpha".to_string();
                    c.category = "Discord Bot".to_string();
                }
                PlanEntry::from_classified(it, c, false, false)
            })
            .collect();

        // First verify category singular/plural consolidation in Organize mode
        recompute_plan(root, &mut plan, SortMode::Organize, NamingStyle::Title);
        assert_eq!(plan[0].target_category, plan[1].target_category);

        // Now verify safe cyclic swap in Rename mode (Alpha <-> Beta)
        let hist = TempDir::new().unwrap();
        recompute_plan(root, &mut plan, SortMode::Rename, NamingStyle::Title);
        let summary = executor::apply_plan_in_history_dir(
            root,
            &plan,
            SortMode::Rename,
            "heuristic",
            hist.path(),
        )
        .unwrap();
        assert_eq!(summary.succeeded.len(), 2);
        assert!(summary.failures.is_empty());
        assert_eq!(
            fs::read_to_string(root.join("Beta/main.py")).unwrap(),
            "print('alpha')"
        );
        assert_eq!(
            fs::read_to_string(root.join("Alpha/main.py")).unwrap(),
            "print('beta')"
        );

        // Undo swap cleanly and verify original contents restored
        let jid = summary.journal_id.unwrap();
        let undo = executor::undo_run_in_dir(Some(&jid), false, hist.path()).unwrap();
        assert_eq!(undo.restored, 2);
        assert!(undo.failures.is_empty());
        assert_eq!(
            fs::read_to_string(root.join("Alpha/main.py")).unwrap(),
            "print('alpha')"
        );
        assert_eq!(
            fs::read_to_string(root.join("Beta/main.py")).unwrap(),
            "print('beta')"
        );
    }

    #[test]
    fn existing_category_dir_is_unchecked_by_default() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let cat = root.join("Web Apps");
        fs::create_dir_all(cat.join("site_one")).unwrap();
        fs::create_dir_all(cat.join("site_two")).unwrap();
        fs::write(cat.join("site_one/index.html"), "<h1>One</h1>").unwrap();

        let cats = config::default_categories();
        let items = scan_directory(root, &[], &cats, false).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].looks_like_category_dir);
        let entry = PlanEntry::from_classified(
            items[0].clone(),
            classify_heuristic(&items[0], &cats),
            false,
            false,
        );
        assert!(!entry.approved);
    }
}
