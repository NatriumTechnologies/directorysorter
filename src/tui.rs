use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap,
};
use ratatui::{Frame, Terminal};

use crate::cache::ClassificationCache;
use crate::cli::{NamingStyle, SortMode};
use crate::executor::{ExecutionSummary, apply_plan};
use crate::planner::{PlanEntry, recompute_plan};
use crate::providers::{ResolvedProvider, classify_item};
use crate::scanner::{EntryKind, format_bytes};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Modal {
    None,
    EditName { input: String },
    EditCategory { input: String, cat_cursor: usize },
    ReaskHint { input: String },
    Filter { input: String },
    ConfirmApply,
    StatusMessage { title: String, body: String },
}

pub enum TuiOutcome {
    QuitWithoutChanges,
    Applied(ExecutionSummary),
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Terminal<CrosstermBackend<Stdout>>> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok(terminal)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

pub struct TuiApp<'a> {
    root: PathBuf,
    entries: Vec<PlanEntry>,
    filtered_indices: Vec<usize>,
    table_state: TableState,
    mode: SortMode,
    style: NamingStyle,
    provider: &'a ResolvedProvider,
    categories: &'a [String],
    cache: &'a mut ClassificationCache,
    filter_query: String,
    modal: Modal,
    dry_run: bool,
    status_toast: Option<String>,
}

impl<'a> TuiApp<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        root: PathBuf,
        entries: Vec<PlanEntry>,
        mode: SortMode,
        style: NamingStyle,
        provider: &'a ResolvedProvider,
        categories: &'a [String],
        cache: &'a mut ClassificationCache,
        dry_run: bool,
    ) -> Self {
        let mut app = Self {
            root,
            entries,
            filtered_indices: Vec::new(),
            table_state: TableState::default(),
            mode,
            style,
            provider,
            categories,
            cache,
            filter_query: String::new(),
            modal: Modal::None,
            dry_run,
            status_toast: None,
        };
        app.refresh_filter();
        if !app.filtered_indices.is_empty() {
            app.table_state.select(Some(0));
        }
        app
    }

    fn refresh_filter(&mut self) {
        let q = self.filter_query.trim().to_lowercase();
        self.filtered_indices = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                if q.is_empty() {
                    return true;
                }
                e.item.original_name.to_lowercase().contains(&q)
                    || e.target_name.to_lowercase().contains(&q)
                    || e.target_category.to_lowercase().contains(&q)
                    || e.classification.summary.to_lowercase().contains(&q)
                    || e.classification.tags.iter().any(|t| t.contains(&q))
            })
            .map(|(i, _)| i)
            .collect();

        if self.filtered_indices.is_empty() {
            self.table_state.select(None);
        } else {
            let cur = self.table_state.selected().unwrap_or(0);
            if cur >= self.filtered_indices.len() {
                self.table_state.select(Some(self.filtered_indices.len() - 1));
            }
        }
    }

    fn selected_entry_idx(&self) -> Option<usize> {
        let row = self.table_state.selected()?;
        self.filtered_indices.get(row).copied()
    }

    fn approved_actionable_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.approved && !e.is_no_op && e.item.path != e.target_path)
            .count()
    }

    fn move_selection(&mut self, delta: isize) {
        if self.filtered_indices.is_empty() {
            return;
        }
        let len = self.filtered_indices.len() as isize;
        let cur = self.table_state.selected().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, len - 1) as usize;
        self.table_state.select(Some(next));
    }

    fn recompute(&mut self) {
        recompute_plan(&self.root, &mut self.entries, self.mode, self.style);
        self.refresh_filter();
    }

    pub fn run(mut self) -> Result<TuiOutcome> {
        let _guard = TerminalGuard;
        let mut terminal = TerminalGuard::enter()?;

        loop {
            terminal.draw(|f| self.render(f))?;

            if !event::poll(Duration::from_millis(120))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }

            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                return Ok(TuiOutcome::QuitWithoutChanges);
            }

            match &mut self.modal {
                Modal::None => match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => {
                        if !self.filter_query.is_empty() {
                            self.filter_query.clear();
                            self.refresh_filter();
                        } else {
                            return Ok(TuiOutcome::QuitWithoutChanges);
                        }
                    }
                    KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
                    KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
                    KeyCode::PageDown => self.move_selection(10),
                    KeyCode::PageUp => self.move_selection(-10),
                    KeyCode::Home | KeyCode::Char('g') => {
                        if !self.filtered_indices.is_empty() {
                            self.table_state.select(Some(0));
                        }
                    }
                    KeyCode::End | KeyCode::Char('G') => {
                        if !self.filtered_indices.is_empty() {
                            self.table_state
                                .select(Some(self.filtered_indices.len() - 1));
                        }
                    }
                    KeyCode::Char(' ') => {
                        if let Some(idx) = self.selected_entry_idx() {
                            if !self.entries[idx].is_no_op {
                                self.entries[idx].approved = !self.entries[idx].approved;
                                self.recompute();
                            }
                        }
                    }
                    KeyCode::Char('a') => {
                        for &idx in &self.filtered_indices {
                            if !self.entries[idx].is_no_op {
                                self.entries[idx].approved = true;
                            }
                        }
                        self.recompute();
                        self.status_toast = Some("Approved all visible items".to_string());
                    }
                    KeyCode::Char('n') => {
                        for &idx in &self.filtered_indices {
                            self.entries[idx].approved = false;
                        }
                        self.recompute();
                        self.status_toast = Some("Deselected all visible items".to_string());
                    }
                    KeyCode::Char('m') => {
                        self.mode = self.mode.next_actionable();
                        self.recompute();
                        self.status_toast = Some(format!("Mode -> {}", self.mode.label()));
                    }
                    KeyCode::Char('s') => {
                        self.style = self.style.next();
                        self.recompute();
                        self.status_toast =
                            Some(format!("Naming style -> {}", self.style.label()));
                    }
                    KeyCode::Char('e') => {
                        if let Some(idx) = self.selected_entry_idx() {
                            let cur = self.entries[idx].target_name.clone();
                            self.modal = Modal::EditName { input: cur };
                        }
                    }
                    KeyCode::Char('c') => {
                        if let Some(idx) = self.selected_entry_idx() {
                            let cur = self.entries[idx].target_category.clone();
                            let pos = self
                                .categories
                                .iter()
                                .position(|c| c.eq_ignore_ascii_case(&cur))
                                .unwrap_or(0);
                            self.modal = Modal::EditCategory {
                                input: cur,
                                cat_cursor: pos,
                            };
                        }
                    }
                    KeyCode::Char('r') => {
                        if self.selected_entry_idx().is_some() {
                            self.modal = Modal::ReaskHint {
                                input: String::new(),
                            };
                        }
                    }
                    KeyCode::Char('/') => {
                        self.modal = Modal::Filter {
                            input: self.filter_query.clone(),
                        };
                    }
                    KeyCode::Enter => {
                        if self.dry_run {
                            self.modal = Modal::StatusMessage {
                                title: "Dry-Run Mode Active".to_string(),
                                body: "Launched with --dry-run, so no filesystem changes can be applied.\nRe-run without --dry-run to apply your plan.".to_string(),
                            };
                        } else if self.approved_actionable_count() == 0 {
                            self.modal = Modal::StatusMessage {
                                title: "Nothing Selected".to_string(),
                                body: "No approved changes to apply. Press Space on items to select them, or 'a' to select all.".to_string(),
                            };
                        } else {
                            self.modal = Modal::ConfirmApply;
                        }
                    }
                    _ => {}
                },

                Modal::EditName { input } => match key.code {
                    KeyCode::Esc => self.modal = Modal::None,
                    KeyCode::Enter => {
                        let new_val = input.trim().to_string();
                        self.modal = Modal::None;
                        if let Some(idx) = self.selected_entry_idx() {
                            self.entries[idx].edited_name = if new_val.is_empty() {
                                None
                            } else {
                                Some(new_val)
                            };
                            self.entries[idx].approved = true;
                            self.recompute();
                            self.status_toast = Some("Updated target name".to_string());
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Char(ch) => {
                        input.push(ch);
                    }
                    _ => {}
                },

                Modal::EditCategory { input, cat_cursor } => match key.code {
                    KeyCode::Esc => self.modal = Modal::None,
                    KeyCode::Tab => {
                        if !self.categories.is_empty() {
                            *cat_cursor = (*cat_cursor + 1) % self.categories.len();
                            *input = self.categories[*cat_cursor].clone();
                        }
                    }
                    KeyCode::BackTab => {
                        if !self.categories.is_empty() {
                            *cat_cursor =
                                (*cat_cursor + self.categories.len() - 1) % self.categories.len();
                            *input = self.categories[*cat_cursor].clone();
                        }
                    }
                    KeyCode::Enter => {
                        let new_cat = input.trim().to_string();
                        self.modal = Modal::None;
                        if let Some(idx) = self.selected_entry_idx() {
                            self.entries[idx].edited_category = if new_cat.is_empty() {
                                None
                            } else {
                                Some(new_cat)
                            };
                            self.entries[idx].approved = true;
                            self.recompute();
                            self.status_toast = Some("Updated target category".to_string());
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Char(ch) => {
                        input.push(ch);
                    }
                    _ => {}
                },

                Modal::ReaskHint { input } => match key.code {
                    KeyCode::Esc => self.modal = Modal::None,
                    KeyCode::Enter => {
                        let hint = input.trim().to_string();
                        self.modal = Modal::StatusMessage {
                            title: "Querying AI...".to_string(),
                            body: format!("Re-analyzing with {}...", self.provider.display_name()),
                        };
                        terminal.draw(|f| self.render(f))?;

                        if let Some(idx) = self.selected_entry_idx() {
                            let hint_opt = if hint.is_empty() {
                                None
                            } else {
                                Some(hint.as_str())
                            };
                            let updated = classify_item(
                                self.provider,
                                &self.entries[idx].item,
                                self.categories,
                                hint_opt,
                            );
                            self.cache.insert(
                                &self.provider.cache_namespace(),
                                &self.entries[idx].item.fingerprint,
                                updated.clone(),
                            );
                            let _ = self.cache.save();
                            self.entries[idx].classification = updated;
                            self.entries[idx].edited_name = None;
                            self.entries[idx].edited_category = None;
                            self.entries[idx].from_cache = false;
                            self.entries[idx].approved = true;
                            self.recompute();
                            self.status_toast = Some("Re-classified with AI".to_string());
                        }
                        self.modal = Modal::None;
                    }
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Char(ch) => {
                        input.push(ch);
                    }
                    _ => {}
                },

                Modal::Filter { input } => match key.code {
                    KeyCode::Esc => {
                        self.modal = Modal::None;
                    }
                    KeyCode::Enter => {
                        self.filter_query = input.clone();
                        self.modal = Modal::None;
                        self.refresh_filter();
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.filter_query = input.clone();
                        self.refresh_filter();
                    }
                    KeyCode::Char(ch) => {
                        input.push(ch);
                        self.filter_query = input.clone();
                        self.refresh_filter();
                    }
                    _ => {}
                },

                Modal::ConfirmApply => match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        self.modal = Modal::None;
                        let summary = apply_plan(
                            &self.root,
                            &self.entries,
                            self.mode,
                            &self.provider.display_name(),
                        )?;
                        return Ok(TuiOutcome::Applied(summary));
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                        self.modal = Modal::None;
                    }
                    _ => {}
                },

                Modal::StatusMessage { .. } => {
                    self.modal = Modal::None;
                }
            }
        }
    }

    fn render(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let outer = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(10),
                Constraint::Length(3),
            ])
            .split(area);

        self.render_header(frame, outer[0]);

        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(outer[1]);

        self.render_table(frame, body[0]);
        self.render_inspector(frame, body[1]);
        self.render_footer(frame, outer[2]);

        match &self.modal {
            Modal::None => {}
            Modal::EditName { input } => {
                render_input_modal(
                    frame,
                    area,
                    "Edit Target Name",
                    "Enter new folder/file name (Enter to save, Esc to cancel):",
                    input,
                    None,
                );
            }
            Modal::EditCategory { input, .. } => {
                render_input_modal(
                    frame,
                    area,
                    "Edit Target Category",
                    "Type a category or press Tab / Shift+Tab to cycle presets:",
                    input,
                    Some(format!("Presets: {}", self.categories.join(" · "))),
                );
            }
            Modal::ReaskHint { input } => {
                render_input_modal(
                    frame,
                    area,
                    "Re-ask AI for Selected Item",
                    "Optional guidance for the model (leave blank for a fresh attempt):",
                    input,
                    None,
                );
            }
            Modal::Filter { input } => {
                render_input_modal(
                    frame,
                    area,
                    "Filter Items",
                    "Filter by original name, category, summary, or tags:",
                    input,
                    None,
                );
            }
            Modal::ConfirmApply => {
                let count = self.approved_actionable_count();
                let skipped = self.entries.len().saturating_sub(count);
                let text = format!(
                    "Apply {} move/rename operation(s)? ({} skipped)\n\n\
                     Target root: {}\n\
                     Mode: {}\n\n\
                     A full Undo journal will be saved automatically.\n\
                     Press [Y / Enter] to apply, or [N / Esc] to cancel.",
                    count,
                    skipped,
                    self.root.display(),
                    self.mode.label()
                );
                render_message_modal(frame, area, "Confirm Apply Plan", &text, Color::Green);
            }
            Modal::StatusMessage { title, body } => {
                render_message_modal(frame, area, title, body, Color::Cyan);
            }
        }
    }

    fn render_header(&self, frame: &mut Frame, area: Rect) {
        let approved = self.approved_actionable_count();
        let total = self.entries.len();
        let dry_badge = if self.dry_run { " [DRY RUN]" } else { "" };

        let line = Line::from(vec![
            Span::styled(
                " dirsort v2.0 ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(
                self.root.display().to_string(),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                dry_badge,
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  │  "),
            Span::styled("Mode: ", Style::default().fg(Color::DarkGray)),
            Span::styled(self.mode.label(), Style::default().fg(Color::LightCyan)),
            Span::raw("  │  "),
            Span::styled("Style: ", Style::default().fg(Color::DarkGray)),
            Span::styled(self.style.label(), Style::default().fg(Color::LightMagenta)),
            Span::raw("  │  "),
            Span::styled("AI: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                self.provider.display_name(),
                Style::default().fg(Color::LightGreen),
            ),
            Span::raw("  │  "),
            Span::styled(
                format!("{}/{} selected", approved, total),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);

        let header = Paragraph::new(line).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::Cyan)),
        );
        frame.render_widget(header, area);
    }

    fn render_table(&mut self, frame: &mut Frame, area: Rect) {
        let rows: Vec<Row> = self
            .filtered_indices
            .iter()
            .map(|&idx| {
                let e = &self.entries[idx];
                let check = if e.is_no_op {
                    Span::styled("  ─ ", Style::default().fg(Color::DarkGray))
                } else if e.approved {
                    Span::styled(
                        " [✓]",
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::styled(" [ ]", Style::default().fg(Color::DarkGray))
                };

                let icon = if e.item.kind == EntryKind::Directory {
                    if e.item.git_dirty {
                        "⚠ "
                    } else {
                        "📁 "
                    }
                } else {
                    "📄 "
                };

                let orig_style = if e.approved {
                    Style::default().fg(Color::White)
                } else {
                    Style::default().fg(Color::DarkGray)
                };

                let target_rel = e.display_target_rel(&self.root);
                let target_style = if e.is_no_op {
                    Style::default().fg(Color::DarkGray)
                } else if e.approved {
                    Style::default()
                        .fg(Color::LightCyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Gray)
                };

                let conf = e.classification.confidence;
                let conf_color = if conf >= 80 {
                    Color::Green
                } else if conf >= 60 {
                    Color::Yellow
                } else {
                    Color::Red
                };

                Row::new(vec![
                    Cell::from(check),
                    Cell::from(Span::styled(
                        format!("{}{}", icon, e.item.original_name),
                        orig_style,
                    )),
                    Cell::from(Span::styled("→", Style::default().fg(Color::DarkGray))),
                    Cell::from(Span::styled(target_rel, target_style)),
                    Cell::from(Span::styled(
                        format!("{}%", conf),
                        Style::default().fg(conf_color),
                    )),
                ])
            })
            .collect();

        let title = if self.filter_query.is_empty() {
            format!(" Plan Review ({} items) ", self.filtered_indices.len())
        } else {
            format!(
                " Plan Review ({} matching '{}') ",
                self.filtered_indices.len(),
                self.filter_query
            )
        };

        let header = Row::new(vec!["Act", "Original", "", "Planned Destination", "Conf"])
            .style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )
            .bottom_margin(1);

        let table = Table::new(
            rows,
            [
                Constraint::Length(5),
                Constraint::Percentage(36),
                Constraint::Length(2),
                Constraint::Percentage(48),
                Constraint::Length(5),
            ],
        )
        .header(header)
        .block(
            Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::Blue)),
        )
        .row_highlight_style(
            Style::default()
                .bg(Color::Rgb(30, 48, 72))
                .add_modifier(Modifier::BOLD),
        );

        frame.render_stateful_widget(table, area, &mut self.table_state);
    }

    fn render_inspector(&self, frame: &mut Frame, area: Rect) {
        let lines = if let Some(idx) = self.selected_entry_idx() {
            build_inspector_lines(&self.root, &self.entries[idx])
        } else {
            vec![Line::from(Span::styled(
                "No item selected.",
                Style::default().fg(Color::DarkGray),
            ))]
        };

        let inspector = Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(
                Block::default()
                    .title(" Inspector & Reasoning ")
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(Color::Magenta)),
            );

        frame.render_widget(inspector, area);
    }

    fn render_footer(&self, frame: &mut Frame, area: Rect) {
        let keys = vec![
            Span::styled(" Space", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(":Toggle  "),
            Span::styled("a/n", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(":All/None  "),
            Span::styled("e", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(":Rename  "),
            Span::styled("c", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(":Category  "),
            Span::styled("m", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(":Mode  "),
            Span::styled("s", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(":Style  "),
            Span::styled("r", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(":Re-ask AI  "),
            Span::styled("/", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(":Filter  "),
            Span::styled("Enter", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
            Span::raw(":Apply  "),
            Span::styled("q", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
            Span::raw(":Quit"),
        ];

        let mut footer_spans = keys;
        if let Some(ref toast) = self.status_toast {
            footer_spans.push(Span::raw("   │  "));
            footer_spans.push(Span::styled(
                toast.clone(),
                Style::default().fg(Color::Yellow),
            ));
        }

        let footer = Paragraph::new(Line::from(footer_spans)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::DarkGray)),
        );
        frame.render_widget(footer, area);
    }
}

fn build_inspector_lines(root: &Path, e: &PlanEntry) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let dest_rel = e.display_target_rel(root);

    lines.push(Line::from(vec![
        Span::styled("From: ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            e.item.original_name.clone(),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  To: ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            dest_rel,
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Cat : ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            e.target_category.clone(),
            Style::default().fg(Color::LightMagenta),
        ),
        Span::raw("   "),
        Span::styled("Conf: ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("{}%", e.classification.confidence),
            Style::default().fg(Color::Green),
        ),
    ]));

    if let Some(ref reason) = e.skip_reason {
        lines.push(Line::from(Span::styled(
            format!("Note: {}", reason),
            Style::default().fg(Color::Yellow),
        )));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "AI Summary",
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(e.classification.summary.clone()));

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Reasoning",
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        e.classification.reasoning.clone(),
        Style::default().fg(Color::Gray),
    )));

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Details",
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(format!(
        "Size: {}  │  Files: {}  │  Subdirs: {}",
        format_bytes(e.item.total_bytes),
        e.item.file_count,
        e.item.subdir_count
    )));
    if !e.item.languages.is_empty() {
        lines.push(Line::from(format!("Stack: {}", e.item.languages.join(", "))));
    }
    if !e.classification.tags.is_empty() {
        lines.push(Line::from(format!(
            "Tags:  #{}",
            e.classification.tags.join(" #")
        )));
    }
    if e.item.is_git_repo {
        let git_state = if e.item.git_dirty {
            Span::styled(
                "⚠ Git repo (uncommitted changes)",
                Style::default().fg(Color::Yellow),
            )
        } else {
            Span::styled("Git repo (clean)", Style::default().fg(Color::Green))
        };
        lines.push(Line::from(git_state));
        if let Some(ref rem) = e.item.git_remote {
            lines.push(Line::from(Span::styled(
                format!("Remote: {}", rem),
                Style::default().fg(Color::DarkGray),
            )));
        }
    }
    let cache_tag = if e.from_cache { " (cached)" } else { "" };
    lines.push(Line::from(Span::styled(
        format!("Source: {}{}", e.classification.provider_used, cache_tag),
        Style::default().fg(Color::DarkGray),
    )));

    if !e.item.tree_preview.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "Top Files Preview",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )));
        for file in e.item.tree_preview.iter().take(10) {
            lines.push(Line::from(Span::styled(
                format!("  • {}", file),
                Style::default().fg(Color::Gray),
            )));
        }
    }

    lines
}

fn render_input_modal(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    prompt: &str,
    input: &str,
    hint: Option<String>,
) {
    let popup = centered_rect(64, 30, area);
    frame.render_widget(Clear, popup);

    let mut lines = vec![
        Line::from(Span::styled(prompt, Style::default().fg(Color::Gray))),
        Line::raw(""),
        Line::from(Span::styled(
            format!("› {}█", input),
            Style::default()
                .fg(Color::White)
                .bg(Color::Rgb(25, 38, 56))
                .add_modifier(Modifier::BOLD),
        )),
    ];
    if let Some(h) = hint {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            h,
            Style::default().fg(Color::DarkGray),
        )));
    }

    let widget = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .title(format!(" {} ", title))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::Cyan)),
        );
    frame.render_widget(widget, popup);
}

fn render_message_modal(frame: &mut Frame, area: Rect, title: &str, body: &str, border: Color) {
    let popup = centered_rect(62, 36, area);
    frame.render_widget(Clear, popup);

    let widget = Paragraph::new(body)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .title(format!(" {} ", title))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(border)),
        );
    frame.render_widget(widget, popup);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}
