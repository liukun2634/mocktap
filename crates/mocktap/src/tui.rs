use std::io;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use mocktap_core::{Severity, ViolationDirection};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Bar, BarChart, BarGroup, Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Tabs,
    Wrap,
};
use tokio::sync::oneshot;

use crate::telemetry::{RequestLogEntry, ServerMode, TelemetrySnapshot, TelemetryStore};

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

struct TuiApp {
    active_tab: usize,
    paused: bool,
    filter_mode: bool,
    filter_query: String,
    inspect_open: bool,
    inspect_scroll: u16,
    req_table_state: TableState,
    viol_table_state: TableState,
    route_table_state: TableState,
    frozen_snapshot: Option<TelemetrySnapshot>,
}

impl TuiApp {
    fn new() -> Self {
        let mut req_table_state = TableState::default();
        req_table_state.select(Some(0));
        let mut viol_table_state = TableState::default();
        viol_table_state.select(Some(0));
        let mut route_table_state = TableState::default();
        route_table_state.select(Some(0));
        Self {
            active_tab: 0,
            paused: false,
            filter_mode: false,
            filter_query: String::new(),
            inspect_open: false,
            inspect_scroll: 0,
            req_table_state,
            viol_table_state,
            route_table_state,
            frozen_snapshot: None,
        }
    }

    fn current_snapshot(&mut self, store: &TelemetryStore) -> TelemetrySnapshot {
        if self.paused {
            self.frozen_snapshot
                .get_or_insert_with(|| store.snapshot())
                .clone()
        } else {
            let snap = store.snapshot();
            self.frozen_snapshot = Some(snap.clone());
            snap
        }
    }

    fn move_selection(&mut self, delta: isize, snap: &TelemetrySnapshot) {
        let (state, len) = match self.active_tab {
            1 => (
                &mut self.req_table_state,
                filtered_requests(snap, &self.filter_query).len(),
            ),
            2 => (
                &mut self.viol_table_state,
                filtered_violations(snap, &self.filter_query).len(),
            ),
            3 => {
                let n = if snap.mode == ServerMode::Json {
                    snap.collection_stats.len()
                } else {
                    snap.route_stats.len()
                };
                (&mut self.route_table_state, n)
            }
            _ => return,
        };
        if len == 0 {
            state.select(None);
            return;
        }
        let cur = state.selected().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
        state.select(Some(next));
    }
}

pub fn run_tui(
    telemetry: Arc<TelemetryStore>,
    shutdown_tx: oneshot::Sender<()>,
) -> anyhow::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let _guard = TerminalGuard;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut app = TuiApp::new();
    let tick_rate = Duration::from_millis(100);

    loop {
        let snap = app.current_snapshot(&telemetry);
        terminal.draw(|frame| draw_ui(frame, &mut app, &snap))?;

        if event::poll(tick_rate)?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }

            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                break;
            }

            if app.filter_mode {
                match key.code {
                    KeyCode::Esc | KeyCode::Enter => app.filter_mode = false,
                    KeyCode::Backspace => {
                        app.filter_query.pop();
                    }
                    KeyCode::Char(c) => {
                        app.filter_query.push(c);
                    }
                    _ => {}
                }
                continue;
            }

            if app.inspect_open {
                match key.code {
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                        app.inspect_open = false;
                        app.inspect_scroll = 0;
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        app.inspect_scroll = app.inspect_scroll.saturating_add(2);
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        app.inspect_scroll = app.inspect_scroll.saturating_sub(2);
                    }
                    _ => {}
                }
                continue;
            }

            match key.code {
                KeyCode::Char('q') => break,
                KeyCode::Tab => app.active_tab = (app.active_tab + 1) % 4,
                KeyCode::BackTab => app.active_tab = (app.active_tab + 3) % 4,
                KeyCode::Char('1') => app.active_tab = 0,
                KeyCode::Char('2') => app.active_tab = 1,
                KeyCode::Char('3') => app.active_tab = 2,
                KeyCode::Char('4') => app.active_tab = 3,
                KeyCode::Char(' ') => {
                    app.paused = !app.paused;
                    if !app.paused {
                        app.frozen_snapshot = None;
                    }
                }
                KeyCode::Char('/') => {
                    app.filter_mode = true;
                    if app.active_tab == 0 || app.active_tab == 3 {
                        app.active_tab = 1;
                    }
                }
                KeyCode::Char('r') => {
                    telemetry.reset();
                    app.frozen_snapshot = None;
                }
                KeyCode::Down | KeyCode::Char('j') => app.move_selection(1, &snap),
                KeyCode::Up | KeyCode::Char('k') => app.move_selection(-1, &snap),
                KeyCode::Enter => {
                    if matches!(app.active_tab, 1 | 2) {
                        app.inspect_open = true;
                        app.inspect_scroll = 0;
                    }
                }
                KeyCode::Esc => {
                    app.filter_query.clear();
                }
                _ => {}
            }
        }
    }

    let _ = shutdown_tx.send(());
    Ok(())
}

fn draw_ui(frame: &mut ratatui::Frame<'_>, app: &mut TuiApp, snap: &TelemetrySnapshot) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(frame.area());

    draw_header(frame, chunks[0], app, snap);
    draw_tabs(frame, chunks[1], app, snap);

    match app.active_tab {
        0 => draw_overview(frame, chunks[2], snap),
        1 => draw_live_requests(frame, chunks[2], app, snap),
        2 => draw_violations(frame, chunks[2], app, snap),
        _ => draw_routes_or_collections(frame, chunks[2], app, snap),
    }

    draw_footer(frame, chunks[3], app, snap);

    if app.inspect_open {
        draw_inspect_modal(frame, app, snap);
    }
}

fn draw_header(frame: &mut ratatui::Frame<'_>, area: Rect, app: &TuiApp, snap: &TelemetrySnapshot) {
    let mode_color = match snap.mode {
        ServerMode::Mock => Color::Cyan,
        ServerMode::Proxy => Color::Magenta,
        ServerMode::Json => Color::Green,
    };

    let mut spans = vec![
        Span::styled(
            format!(" mocktap v1.0 | {} ", snap.mode.label()),
            Style::default()
                .fg(Color::Black)
                .bg(mode_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!("  http://{}  ", snap.listen_addr)),
        Span::styled(
            format!("source: {}", snap.source_label),
            Style::default().fg(Color::Yellow),
        ),
    ];

    if let Some(ref up) = snap.upstream_label {
        spans.push(Span::raw("  ->  "));
        spans.push(Span::styled(
            up.clone(),
            Style::default().fg(Color::LightBlue),
        ));
    }
    if app.paused {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            " PAUSED ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if snap.reload_count > 0 {
        spans.push(Span::styled(
            format!("  [reloads: {}]", snap.reload_count),
            Style::default().fg(Color::Green),
        ));
    }

    let header = Paragraph::new(Line::from(spans))
        .block(Block::default().borders(Borders::ALL).title("Runtime"));
    frame.render_widget(header, area);
}

fn draw_tabs(frame: &mut ratatui::Frame<'_>, area: Rect, app: &TuiApp, snap: &TelemetrySnapshot) {
    let tab4 = if snap.mode == ServerMode::Json {
        format!("[4] Collections ({})", snap.collection_stats.len())
    } else {
        format!("[4] Routes ({})", snap.route_stats.len())
    };
    let titles = vec![
        Line::from("[1] Overview"),
        Line::from(format!(
            "[2] Live Requests ({})",
            snap.recent_requests.len()
        )),
        Line::from(format!(
            "[3] Contract Violations ({})",
            snap.total_violations
        )),
        Line::from(tab4),
    ];
    let tabs = Tabs::new(titles)
        .select(app.active_tab)
        .block(Block::default().borders(Borders::ALL))
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    frame.render_widget(tabs, area);
}

fn draw_overview(frame: &mut ratatui::Frame<'_>, area: Rect, snap: &TelemetrySnapshot) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(5), Constraint::Min(6)])
        .split(area);

    let kpis = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(25),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
        ])
        .split(rows[0]);

    let violation_rate = if snap.total_requests == 0 {
        0.0
    } else {
        (snap.requests_with_violations as f64 / snap.total_requests as f64) * 100.0
    };

    render_kpi(
        frame,
        kpis[0],
        "Throughput",
        format!("{:.1} req/s", snap.qps),
        format!("Total: {} reqs", snap.total_requests),
        Color::Cyan,
    );
    render_kpi(
        frame,
        kpis[1],
        "Latency (P50 / P99)",
        format!("{:.2} / {:.2} ms", snap.p50_ms, snap.p99_ms),
        format!("P95: {:.2} ms", snap.p95_ms),
        Color::Green,
    );
    render_kpi(
        frame,
        kpis[2],
        "Contract Violations",
        format!("{:.1}%", violation_rate),
        format!("{} total violations", snap.total_violations),
        if snap.total_violations > 0 {
            Color::Red
        } else {
            Color::Green
        },
    );
    let catalog_label = if snap.mode == ServerMode::Json {
        format!("{} collections", snap.collection_stats.len())
    } else {
        format!("{} routes", snap.route_stats.len())
    };
    render_kpi(
        frame,
        kpis[3],
        "Catalog",
        catalog_label,
        snap.last_notice
            .clone()
            .unwrap_or_else(|| "Healthy & ready".into()),
        Color::Yellow,
    );

    let bottom = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
        .split(rows[1]);

    let bars = vec![
        Bar::default()
            .value(snap.status_2xx)
            .label(Line::from("2xx"))
            .style(Style::default().fg(Color::Green)),
        Bar::default()
            .value(snap.status_3xx)
            .label(Line::from("3xx"))
            .style(Style::default().fg(Color::Cyan)),
        Bar::default()
            .value(snap.status_4xx)
            .label(Line::from("4xx"))
            .style(Style::default().fg(Color::Yellow)),
        Bar::default()
            .value(snap.status_5xx)
            .label(Line::from("5xx"))
            .style(Style::default().fg(Color::Red)),
    ];
    let chart = BarChart::default()
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("HTTP Status Distribution"),
        )
        .data(BarGroup::default().bars(&bars))
        .bar_width(7)
        .bar_gap(3);
    frame.render_widget(chart, bottom[0]);

    let latest_rows: Vec<Row<'_>> = snap
        .recent_requests
        .iter()
        .take(12)
        .map(|entry| {
            let status_style = status_color(entry.status);
            let badge = if entry.violations.is_empty() {
                Span::styled("OK", Style::default().fg(Color::Green))
            } else {
                Span::styled(
                    format!("! {}", entry.violations.len()),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )
            };
            Row::new(vec![
                Cell::from(entry.method.clone()),
                Cell::from(entry.path.clone()),
                Cell::from(Span::styled(entry.status.to_string(), status_style)),
                Cell::from(format!("{:.2}ms", entry.latency_ms)),
                Cell::from(badge),
            ])
        })
        .collect();

    let latest_table = Table::new(
        latest_rows,
        [
            Constraint::Length(8),
            Constraint::Min(20),
            Constraint::Length(7),
            Constraint::Length(10),
            Constraint::Length(8),
        ],
    )
    .header(
        Row::new(vec!["Method", "Path", "Status", "Latency", "Check"])
            .style(Style::default().add_modifier(Modifier::BOLD)),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title("Recent Traffic"),
    );
    frame.render_widget(latest_table, bottom[1]);
}

fn render_kpi(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    title: &str,
    big: String,
    sub: String,
    color: Color,
) {
    let text = vec![
        Line::from(Span::styled(
            big,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(sub, Style::default().fg(Color::DarkGray))),
    ];
    let p = Paragraph::new(text).block(Block::default().borders(Borders::ALL).title(title));
    frame.render_widget(p, area);
}

fn draw_live_requests(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &mut TuiApp,
    snap: &TelemetrySnapshot,
) {
    let items = filtered_requests(snap, &app.filter_query);
    let rows: Vec<Row<'_>> = items
        .iter()
        .map(|entry| {
            let short_time = entry
                .timestamp
                .split('T')
                .nth(1)
                .unwrap_or(&entry.timestamp)
                .trim_end_matches('Z')
                .to_string();
            let v_cell = if entry.violations.is_empty() {
                Cell::from(Span::styled("PASS", Style::default().fg(Color::Green)))
            } else {
                Cell::from(Span::styled(
                    format!("{} DRIFT", entry.violations.len()),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ))
            };
            Row::new(vec![
                Cell::from(short_time),
                Cell::from(entry.method.clone()),
                Cell::from(entry.path.clone()),
                Cell::from(Span::styled(
                    entry.status.to_string(),
                    status_color(entry.status),
                )),
                Cell::from(format!("{:.2} ms", entry.latency_ms)),
                v_cell,
            ])
        })
        .collect();

    let title = if app.filter_query.is_empty() {
        "Live Requests (Enter to inspect JSON & violations)".to_string()
    } else {
        format!("Live Requests [filter: {}]", app.filter_query)
    };

    let table = Table::new(
        rows,
        [
            Constraint::Length(13),
            Constraint::Length(8),
            Constraint::Min(24),
            Constraint::Length(8),
            Constraint::Length(11),
            Constraint::Length(12),
        ],
    )
    .header(
        Row::new(vec![
            "Time (UTC)",
            "Method",
            "Path",
            "Status",
            "Latency",
            "Contract",
        ])
        .style(Style::default().add_modifier(Modifier::BOLD)),
    )
    .block(Block::default().borders(Borders::ALL).title(title))
    .row_highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    );

    frame.render_stateful_widget(table, area, &mut app.req_table_state);
}

fn draw_violations(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &mut TuiApp,
    snap: &TelemetrySnapshot,
) {
    let groups = filtered_violations(snap, &app.filter_query);
    let rows: Vec<Row<'_>> = groups
        .iter()
        .map(|g| {
            let dir = match g.direction {
                ViolationDirection::Request => "REQ",
                ViolationDirection::Response => "RESP",
            };
            let ptr = if g.pointer.is_empty() {
                "/"
            } else {
                g.pointer.as_str()
            };
            Row::new(vec![
                Cell::from(g.count.to_string()),
                Cell::from(dir),
                Cell::from(g.method.clone()),
                Cell::from(g.path.clone()),
                Cell::from(ptr.to_string()),
                Cell::from(Span::styled(
                    g.code.clone(),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )),
                Cell::from(g.sample_message.clone()),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(6),
            Constraint::Length(6),
            Constraint::Length(7),
            Constraint::Length(22),
            Constraint::Length(18),
            Constraint::Length(22),
            Constraint::Min(20),
        ],
    )
    .header(
        Row::new(vec![
            "Count", "Dir", "Method", "Endpoint", "Pointer", "Code", "Message",
        ])
        .style(Style::default().add_modifier(Modifier::BOLD)),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title("Contract Violations (Grouped by Endpoint & JSON Pointer)"),
    )
    .row_highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    );

    frame.render_stateful_widget(table, area, &mut app.viol_table_state);
}

fn draw_routes_or_collections(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &mut TuiApp,
    snap: &TelemetrySnapshot,
) {
    if snap.mode == ServerMode::Json {
        let rows: Vec<Row<'_>> = snap
            .collection_stats
            .iter()
            .map(|c| {
                Row::new(vec![
                    Cell::from(format!("/{}", c.name)),
                    Cell::from(c.kind.clone()),
                    Cell::from(c.count.to_string()),
                    Cell::from(c.hits.to_string()),
                ])
            })
            .collect();
        let table = Table::new(
            rows,
            [
                Constraint::Min(24),
                Constraint::Length(12),
                Constraint::Length(12),
                Constraint::Length(12),
            ],
        )
        .header(
            Row::new(vec!["Collection", "Kind", "Records", "Hits"])
                .style(Style::default().add_modifier(Modifier::BOLD)),
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("json-server Collections"),
        )
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        );
        frame.render_stateful_widget(table, area, &mut app.route_table_state);
    } else {
        let rows: Vec<Row<'_>> = snap
            .route_stats
            .iter()
            .map(|r| {
                Row::new(vec![
                    Cell::from(Span::styled(
                        r.method.clone(),
                        Style::default().fg(Color::Cyan),
                    )),
                    Cell::from(r.path.clone()),
                    Cell::from(r.summary.clone()),
                    Cell::from(r.hits.to_string()),
                    Cell::from(if r.violations > 0 {
                        Span::styled(
                            r.violations.to_string(),
                            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                        )
                    } else {
                        Span::styled("0", Style::default().fg(Color::Green))
                    }),
                ])
            })
            .collect();
        let table = Table::new(
            rows,
            [
                Constraint::Length(8),
                Constraint::Length(28),
                Constraint::Min(20),
                Constraint::Length(10),
                Constraint::Length(12),
            ],
        )
        .header(
            Row::new(vec![
                "Method",
                "Path Template",
                "Summary",
                "Hits",
                "Violations",
            ])
            .style(Style::default().add_modifier(Modifier::BOLD)),
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("OpenAPI Compiled Routes"),
        )
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        );
        frame.render_stateful_widget(table, area, &mut app.route_table_state);
    }
}

fn draw_footer(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &TuiApp,
    _snap: &TelemetrySnapshot,
) {
    let text = if app.filter_mode {
        Line::from(vec![
            Span::styled(
                " FILTER > ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(" {}_  (Enter/Esc to finish)", app.filter_query)),
        ])
    } else {
        Line::from(
            " Tab/1-4: Tabs | Up/Down/j/k: Navigate | Enter: Inspect | Space: Pause | /: Filter | r: Reset | q: Quit ",
        )
    };
    let footer = Paragraph::new(text).style(Style::default().fg(Color::Gray));
    frame.render_widget(footer, area);
}

fn draw_inspect_modal(frame: &mut ratatui::Frame<'_>, app: &TuiApp, snap: &TelemetrySnapshot) {
    let popup_area = centered_rect(84, 80, frame.area());
    frame.render_widget(Clear, popup_area);

    let (title, body_text) = if app.active_tab == 1 {
        let items = filtered_requests(snap, &app.filter_query);
        let idx = app.req_table_state.selected().unwrap_or(0);
        if let Some(entry) = items.get(idx) {
            (
                format!(
                    "Inspect #{} — {} {} -> {} ({:.2} ms)",
                    entry.id, entry.method, entry.path, entry.status, entry.latency_ms
                ),
                format_request_detail(entry),
            )
        } else {
            ("Inspect Request".into(), "No request selected.".into())
        }
    } else {
        let groups = filtered_violations(snap, &app.filter_query);
        let idx = app.viol_table_state.selected().unwrap_or(0);
        if let Some(g) = groups.get(idx) {
            (
                format!("Violation Group — {} {}", g.method, g.path),
                format!(
                    "Code:      {}\nDirection: {:?}\nPointer:   {}\nCount:     {}\nExpected:  {}\nActual:    {}\nMessage:   {}\n",
                    g.code,
                    g.direction,
                    if g.pointer.is_empty() {
                        "/"
                    } else {
                        &g.pointer
                    },
                    g.count,
                    g.expected,
                    g.actual,
                    g.sample_message
                ),
            )
        } else {
            ("Inspect Violation".into(), "No violation selected.".into())
        }
    };

    let p = Paragraph::new(body_text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("{title}  [j/k scroll | Esc close]"))
                .border_style(Style::default().fg(Color::Cyan)),
        )
        .wrap(Wrap { trim: false })
        .scroll((app.inspect_scroll, 0));
    frame.render_widget(p, popup_area);
}

fn format_request_detail(entry: &RequestLogEntry) -> String {
    let mut out = String::new();
    out.push_str(&format!("Timestamp: {}\n", entry.timestamp));
    if !entry.query.is_empty() {
        out.push_str(&format!("Query:     {:?}\n", entry.query));
    }

    out.push_str("\n--- Contract Violations ---\n");
    if entry.violations.is_empty() {
        out.push_str("None (100% conformant)\n");
    } else {
        for v in &entry.violations {
            let sev = match v.severity {
                Severity::Error => "ERROR",
                Severity::Warning => "WARN",
            };
            let ptr = if v.pointer.is_empty() {
                "/"
            } else {
                &v.pointer
            };
            out.push_str(&format!(
                "[{sev}] {:?} {} {} ({}) -> expected: {}, actual: {}\n  {}\n",
                v.direction, v.location, ptr, v.code, v.expected, v.actual, v.message
            ));
        }
    }

    out.push_str("\n--- Request Body ---\n");
    match &entry.request_body {
        Some(v) => out.push_str(&serde_json::to_string_pretty(v).unwrap_or_default()),
        None => out.push_str("(empty)"),
    }
    out.push('\n');

    out.push_str("\n--- Response Body ---\n");
    match &entry.response_body {
        Some(v) => out.push_str(&serde_json::to_string_pretty(v).unwrap_or_default()),
        None => out.push_str("(empty)"),
    }
    out.push('\n');

    out.push_str("\n--- Response Headers ---\n");
    for (k, v) in &entry.response_headers {
        out.push_str(&format!("{k}: {v}\n"));
    }
    out
}

fn filtered_requests<'a>(snap: &'a TelemetrySnapshot, query: &str) -> Vec<&'a RequestLogEntry> {
    if query.is_empty() {
        return snap.recent_requests.iter().collect();
    }
    let needle = query.to_ascii_lowercase();
    snap.recent_requests
        .iter()
        .filter(|e| {
            e.path.to_ascii_lowercase().contains(&needle)
                || e.method.to_ascii_lowercase().contains(&needle)
                || e.status.to_string().contains(&needle)
                || e.violations
                    .iter()
                    .any(|v| v.code.to_ascii_lowercase().contains(&needle))
        })
        .collect()
}

fn filtered_violations<'a>(
    snap: &'a TelemetrySnapshot,
    query: &str,
) -> Vec<&'a mocktap_core::EndpointViolationGroup> {
    if query.is_empty() {
        return snap.violation_groups.iter().collect();
    }
    let needle = query.to_ascii_lowercase();
    snap.violation_groups
        .iter()
        .filter(|g| {
            g.path.to_ascii_lowercase().contains(&needle)
                || g.code.to_ascii_lowercase().contains(&needle)
                || g.pointer.to_ascii_lowercase().contains(&needle)
                || g.sample_message.to_ascii_lowercase().contains(&needle)
        })
        .collect()
}

fn status_color(status: u16) -> Style {
    match status {
        200..=299 => Style::default().fg(Color::Green),
        300..=399 => Style::default().fg(Color::Cyan),
        400..=499 => Style::default().fg(Color::Yellow),
        _ => Style::default().fg(Color::Red),
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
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
        .split(popup_layout[1])[1]
}
