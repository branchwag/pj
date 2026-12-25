use crossterm::ExecutableCommand;
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use pj::tools::{self, ToolCall};
use pj::*;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use std::io::{self, IsTerminal, Write, stdout};
use std::os::unix::process::CommandExt;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

enum ContentBlock<'a> {
    Text(Vec<&'a str>),
    Code {
        language: &'a str,
        lines: Vec<&'a str>,
    },
}

fn parse_content_blocks(text: &str) -> Vec<ContentBlock<'_>> {
    let mut blocks = Vec::new();
    let mut text_lines = Vec::new();
    let mut code_lines = Vec::new();
    let mut language = "";
    let mut in_code = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            if in_code {
                blocks.push(ContentBlock::Code {
                    language,
                    lines: std::mem::take(&mut code_lines),
                });
                in_code = false;
                language = "";
            } else {
                if !text_lines.is_empty() {
                    blocks.push(ContentBlock::Text(std::mem::take(&mut text_lines)));
                }
                language = rest.trim();
                in_code = true;
            }
            continue;
        }
        if in_code {
            code_lines.push(line);
        } else {
            text_lines.push(line);
        }
    }
    if in_code {
        blocks.push(ContentBlock::Code {
            language,
            lines: code_lines,
        });
    } else if !text_lines.is_empty() {
        blocks.push(ContentBlock::Text(text_lines));
    }
    blocks
}

fn push_message_lines(lines: &mut Vec<Line<'static>>, content: &str) {
    for block in parse_content_blocks(content) {
        match block {
            ContentBlock::Text(text_lines) => {
                for line in text_lines {
                    lines.push(Line::from(line.to_string()));
                }
            }
            ContentBlock::Code {
                language,
                lines: code_lines,
            } => {
                let label = if language.is_empty() {
                    "code".to_string()
                } else {
                    language.to_string()
                };
                lines.push(Line::from(Span::styled(
                    format!("  ┌─ {label}"),
                    Style::default().fg(Color::DarkGray),
                )));
                for code_line in code_lines {
                    if code_line.is_empty() {
                        lines.push(Line::from(Span::styled(
                            "  │",
                            Style::default().fg(Color::DarkGray),
                        )));
                    } else {
                        lines.push(Line::from(vec![
                            Span::styled("  │ ", Style::default().fg(Color::DarkGray)),
                            Span::styled(code_line.to_string(), Style::default().fg(Color::LightCyan)),
                        ]));
                    }
                }
                lines.push(Line::from(Span::styled(
                    "  └─",
                    Style::default().fg(Color::DarkGray),
                )));
            }
        }
    }
}

fn format_plain_message(text: &str) -> String {
    let mut output = String::new();
    for block in parse_content_blocks(text) {
        match block {
            ContentBlock::Text(text_lines) => {
                for line in text_lines {
                    output.push_str(line);
                    output.push('\n');
                }
            }
            ContentBlock::Code {
                language,
                lines: code_lines,
            } => {
                let label = if language.is_empty() {
                    "code"
                } else {
                    language
                };
                output.push_str(&format!("  ┌─ {label}\n"));
                for code_line in code_lines {
                    if code_line.is_empty() {
                        output.push_str("  │\n");
                    } else {
                        output.push_str(&format!("  │ {code_line}\n"));
                    }
                }
                output.push_str("  └─\n");
            }
        }
    }
    output.trim_end_matches('\n').to_string()
}

fn truncate_display_width(text: &str, max_width: usize) -> String {
    let mut result = String::new();
    let mut width = 0;
    for ch in text.chars() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_width > max_width {
            break;
        }
        result.push(ch);
        width += ch_width;
    }
    result
}

fn default_workdir_string() -> Option<String> {
    Some(DEFAULT_WORKDIR.to_string())
}

fn shorten_path_from_left(path: &str, max_width: usize) -> String {
    if UnicodeWidthStr::width(path) <= max_width {
        return path.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let reversed: String = path.chars().rev().collect();
    let tail = truncate_display_width(&reversed, max_width.saturating_sub(1));
    format!(
        "\u{2026}{}",
        tail.chars().rev().collect::<String>()
    )
}

#[derive(PartialEq)]
enum Focus {
    Sidebar,
    Input,
}

enum CliEvent {
    TextReady {
        chat_id: i64,
    },
    ToolCallsPending {
        chat_id: i64,
    },
    Error {
        chat_id: i64,
        message: String,
    },
    ModelsLoaded {
        models: Vec<String>,
    },
}

struct App {
    chats: Vec<ChatSummary>,
    messages: Vec<MessageOut>,
    active_chat_id: Option<i64>,
    input: String,
    loading: bool,
    loading_chat_id: Option<i64>,
    sidebar_index: usize,
    focus: Focus,
    chat_history_open: bool,
    confirmation_scroll: u16,
    message_scroll_back: u16,
    exit: bool,
    pool: DbPool,
    ollama_url: String,
    model: String,
    model_options: Vec<String>,
    model_index: usize,
    model_picker_open: bool,
    delete_confirm: Option<i64>,
    workdir: Option<String>,
    tx: mpsc::UnboundedSender<CliEvent>,
    rx: mpsc::UnboundedReceiver<CliEvent>,
    pending_tool_calls: Option<(i64, Vec<ToolCall>)>,
    waiting_confirmation: bool,
    event_client: Option<EventClient>,
    thinking_started_at: Option<Instant>,
    show_thinking_timer: bool,
    monitor: ChangeMonitor,
    restart_status: RestartStatus,
    restart_requested: bool,
    last_live_check: Instant,
}

impl App {
    fn new(pool: DbPool, monitor: ChangeMonitor) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let ollama_url = ollama_url();
        let model = resolve_model_with_store(&pool);
        let mut app = Self {
            chats: vec![],
            messages: vec![],
            active_chat_id: None,
            input: String::new(),
            loading: false,
            loading_chat_id: None,
            sidebar_index: 0,
            focus: Focus::Input,
            chat_history_open: true,
            confirmation_scroll: 0,
            message_scroll_back: 0,
            exit: false,
            pool,
            ollama_url,
            model: model.clone(),
            model_options: vec![model],
            model_index: 0,
            model_picker_open: false,
            delete_confirm: None,
            workdir: default_workdir_string(),
            tx,
            rx,
            pending_tool_calls: None,
            waiting_confirmation: false,
            event_client: EventClient::connect(&socket_path()),
            thinking_started_at: None,
            show_thinking_timer: thinking_timer_mode().show_terminal(),
            monitor,
            restart_status: RestartStatus::default(),
            restart_requested: false,
            last_live_check: Instant::now(),
        };
        app.load_chats();
        app
    }

    fn refresh_live_state(&mut self) {
        if self.last_live_check.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.last_live_check = Instant::now();
        self.restart_status = self.monitor.check();
        self.show_thinking_timer = thinking_timer_mode().show_terminal();
        let new_url = ollama_url();
        if new_url != self.ollama_url {
            self.ollama_url = new_url;
        }
        if stored_selected_model(&self.pool).is_none() {
            let resolved = resolve_model();
            if resolved != self.model {
                self.model = resolved;
            }
        }
    }

    fn load_chats(&mut self) {
        self.chats = list_chats(&self.pool).unwrap_or_default();
        if !self.chats.is_empty() && self.sidebar_index >= self.chats.len() {
            self.sidebar_index = self.chats.len() - 1;
        }
        if let Some(id) = self.active_chat_id
            && let Some(chat) = self.chats.iter().find(|chat| chat.id == id)
        {
            self.workdir = chat.workdir.clone().or_else(default_workdir_string);
        }
    }

    fn load_messages(&mut self) {
        if let Some(id) = self.active_chat_id {
            self.messages = get_messages(&self.pool, id).unwrap_or_default();
        } else {
            self.messages = vec![];
        }
    }

    fn refresh_pending_for_active_chat(&mut self) {
        let already_shown = matches!(
            self.pending_tool_calls,
            Some((chat_id, _)) if Some(chat_id) == self.active_chat_id
        );
        if !already_shown
            && let Some(chat_id) = self.active_chat_id
            && let Ok(Some(calls)) = load_pending_tools(&self.pool, chat_id)
        {
            self.pending_tool_calls = Some((chat_id, calls));
            self.confirmation_scroll = 0;
            self.waiting_confirmation = true;
        }
    }

    fn is_active_chat_loading(&self) -> bool {
        self.loading && self.loading_chat_id == self.active_chat_id
    }

    fn thinking_label(&self) -> String {
        if !self.show_thinking_timer {
            return "Thinking...".to_string();
        }
        let secs = self
            .thinking_started_at
            .map(|started| started.elapsed().as_secs())
            .unwrap_or(0);
        format!("Thinking... {secs}s")
    }

    fn has_pending_confirmation_for_active_chat(&self) -> bool {
        matches!(
            self.pending_tool_calls,
            Some((chat_id, _)) if Some(chat_id) == self.active_chat_id
        )
    }

    fn confirmation_line_count(&self) -> usize {
        match &self.pending_tool_calls {
            Some((_, tool_calls)) => tool_calls
                .iter()
                .map(|tc| tools::tool_call_description(tc).lines().count() + 1)
                .sum(),
            None => 0,
        }
    }

    fn select_chat(&mut self, index: usize) {
        if index < self.chats.len() {
            self.active_chat_id = Some(self.chats[index].id);
            self.workdir = self.chats[index].workdir.clone().or_else(default_workdir_string);
            self.message_scroll_back = 0;
            self.load_messages();
            self.refresh_pending_for_active_chat();
            self.focus = Focus::Input;
        }
    }

    fn new_chat(&mut self) {
        if let Ok(chat) = create_chat(&self.pool) {
            let _ = publish_chat_change(&ChatChange::Upsert { id: chat.id });
            self.load_chats();
            self.sidebar_index = 0;
            self.active_chat_id = Some(chat.id);
            self.workdir = chat.workdir.clone().or_else(default_workdir_string);
            self.message_scroll_back = 0;
            self.messages = vec![];
            self.input.clear();
            self.focus = Focus::Input;
        }
    }

    fn open_model_picker(&mut self) {
        self.model_picker_open = true;
        self.model_index = self
            .model_options
            .iter()
            .position(|model| model == &self.model)
            .unwrap_or(0);

        let ollama_url = self.ollama_url.clone();
        let current_model = self.model.clone();
        let tx = self.tx.clone();

        tokio::spawn(async move {
            let mut models = fetch_models(&ollama_url).await.unwrap_or_default();
            if !models.iter().any(|model| model == &current_model) {
                models.insert(0, current_model);
            }
            let _ = tx.send(CliEvent::ModelsLoaded { models });
        });
    }

    fn apply_models(&mut self, mut models: Vec<String>) {
        if models.is_empty() {
            models.push(self.model.clone());
        }
        if !models.iter().any(|model| model == &self.model) {
            models.insert(0, self.model.clone());
        }
        self.model_index = models
            .iter()
            .position(|model| model == &self.model)
            .unwrap_or(0);
        self.model_options = models;
    }

    fn select_model(&mut self) {
        if let Some(model) = self.model_options.get(self.model_index).cloned() {
            self.model = model;
            let _ = remember_model(&self.pool, &self.model);
        }
        self.model_picker_open = false;
    }

    fn request_delete_chat(&mut self) {
        if let Some(chat) = self.chats.get(self.sidebar_index) {
            self.delete_confirm = Some(chat.id);
        }
    }

    fn confirm_delete_chat(&mut self) {
        let Some(id) = self.delete_confirm.take() else {
            return;
        };
        let _ = delete_chat(&self.pool, id);
        let _ = publish_chat_change(&ChatChange::Deleted { id });
        if self.active_chat_id == Some(id) {
            self.active_chat_id = None;
            self.messages = vec![];
            self.waiting_confirmation = false;
            self.pending_tool_calls = None;
        }
        self.load_chats();
    }

    fn send_message(&mut self) {
        let message = self.input.trim().to_string();
        if message.is_empty() || self.loading {
            return;
        }
        self.input.clear();
        self.message_scroll_back = 0;

        let chat_id = match self.active_chat_id {
            Some(id) => id,
            None => {
                self.new_chat();
                match self.active_chat_id {
                    Some(id) => id,
                    None => return,
                }
            }
        };

        let _ = update_title_from_message(&self.pool, chat_id, &message);
        let _ = add_message(&self.pool, chat_id, "user", &message, None);
        let _ = publish_chat_change(&ChatChange::Upsert { id: chat_id });
        self.load_chats();
        self.load_messages();

        self.start_turn();
    }

    fn start_turn(&mut self) {
        self.loading = true;
        self.loading_chat_id = self.active_chat_id;
        self.thinking_started_at = Some(Instant::now());
        let chat_id = match self.loading_chat_id {
            Some(id) => id,
            None => return,
        };
        let _ = publish_chat_change(&ChatChange::Activity {
            id: chat_id,
            state: ChatActivityState::Thinking,
        });
        let pool = self.pool.clone();
        let ollama_url = self.ollama_url.clone();
        let model = self.model.clone();
        let tx = self.tx.clone();

        tokio::spawn(async move {
            let outcome = run_chat_turn(&pool, &ollama_url, &model, chat_id).await;
            report_outcome(outcome, chat_id, &tx, &pool).await;
        });
    }

    fn confirm_tool(&mut self) {
        let (chat_id, _) = match self.pending_tool_calls.take() {
            Some(v) => v,
            None => return,
        };
        self.waiting_confirmation = false;
        self.resolve(chat_id, true);
    }

    fn deny_tool(&mut self) {
        let (chat_id, _) = match self.pending_tool_calls.take() {
            Some(v) => v,
            None => return,
        };
        self.waiting_confirmation = false;
        self.resolve(chat_id, false);
    }

    fn resolve(&mut self, chat_id: i64, approved: bool) {
        self.loading = true;
        self.loading_chat_id = Some(chat_id);
        self.thinking_started_at = Some(Instant::now());
        if approved {
            let _ = publish_chat_change(&ChatChange::Activity {
                id: chat_id,
                state: ChatActivityState::Thinking,
            });
        }

        let pool = self.pool.clone();
        let ollama_url = self.ollama_url.clone();
        let model = self.model.clone();
        let tx = self.tx.clone();

        tokio::spawn(async move {
            let outcome =
                resolve_pending_tools(&pool, &ollama_url, &model, chat_id, approved).await;
            report_outcome(outcome, chat_id, &tx, &pool).await;
        });
    }
}

async fn report_outcome(
    outcome: Result<TurnOutcome, String>,
    chat_id: i64,
    tx: &mpsc::UnboundedSender<CliEvent>,
    pool: &DbPool,
) {
    match outcome {
        Ok(TurnOutcome::Reply(_)) => {
            let _ = publish_chat_change(&ChatChange::Activity {
                id: chat_id,
                state: ChatActivityState::Idle,
            });
            let _ = tx.send(CliEvent::TextReady { chat_id });
        }
        Ok(TurnOutcome::PendingTools(_)) => {
            let _ = tx.send(CliEvent::ToolCallsPending { chat_id });
        }
        Err(e) => {
            let _ = add_message(pool, chat_id, "assistant", &format!("Error: {e}"), None);
            let _ = publish_chat_change(&ChatChange::Upsert { id: chat_id });
            let _ = publish_chat_change(&ChatChange::Activity {
                id: chat_id,
                state: ChatActivityState::Idle,
            });
            let _ = tx.send(CliEvent::Error { chat_id, message: e });
        }
    }
}

fn init_terminal() -> io::Result<Terminal<impl ratatui::backend::Backend>> {
    enable_raw_mode()?;
    stdout().execute(EnterAlternateScreen)?;
    stdout().execute(EnableBracketedPaste)?;
    let backend = ratatui::backend::CrosstermBackend::new(stdout());
    Terminal::new(backend)
}

fn restore_terminal() -> io::Result<()> {
    stdout().execute(DisableBracketedPaste)?;
    disable_raw_mode()?;
    stdout().execute(LeaveAlternateScreen)?;
    Ok(())
}

fn sanitize_pasted_text(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                result.push('\n');
            }
            '\n' | '\t' => result.push(ch),
            c if c.is_control() => {}
            c => result.push(c),
        }
    }
    result
}

fn draw_sidebar(frame: &mut Frame, area: Rect, app: &App) {
    let constraints = vec![Constraint::Min(1), Constraint::Length(1)];
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    let items: Vec<ListItem> = app
        .chats
        .iter()
        .enumerate()
        .map(|(i, chat)| {
            let prefix = if Some(chat.id) == app.active_chat_id {
                " \u{25b6} "
            } else {
                "   "
            };
            let truncated_title = truncate_display_width(&chat.title, 22);
            let label = if UnicodeWidthStr::width(chat.title.as_str()) > 22 {
                format!("{}{}", prefix, truncated_title)
            } else {
                format!("{}{}", prefix, chat.title)
            };
            let style = if i == app.sidebar_index && matches!(app.focus, Focus::Sidebar) {
                Style::default().bg(Color::DarkGray)
            } else if Some(chat.id) == app.active_chat_id {
                Style::default().fg(Color::Cyan)
            } else {
                Style::default()
            };
            ListItem::new(label).style(style)
        })
        .collect();

    let border_style = if matches!(app.focus, Focus::Sidebar) {
        Style::default().fg(Color::White)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let list = List::new(items)
        .block(
            Block::default()
                .title(" Chats ")
                .borders(Borders::ALL)
                .border_style(border_style),
        )
        .highlight_style(Style::default().bg(Color::DarkGray));

    let mut state = ratatui::widgets::ListState::default().with_selected(Some(app.sidebar_index));
    frame.render_stateful_widget(list, chunks[0], &mut state);

    let help_text = if matches!(app.focus, Focus::Sidebar) {
        " [n] new  [d] del  [Tab] focus  [Esc] quit "
    } else {
        " [Tab] focus  [Esc] quit "
    };
    let help = Paragraph::new(Line::from(Span::styled(
        help_text,
        Style::default().fg(Color::DarkGray),
    )));
    frame.render_widget(help, chunks[1]);
}

fn draw_confirmation_panel(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(area);

    let mut lines = vec![Line::from(Span::styled(
        "AI wants to use tools",
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    ))];

    if let Some((_, tool_calls)) = &app.pending_tool_calls {
        for tc in tool_calls {
            lines.push(Line::from(""));
            for line in tools::tool_call_description(tc).lines() {
                lines.push(Line::from(Span::styled(
                    format!("  {line}"),
                    Style::default().fg(Color::Cyan),
                )));
            }
        }
    }

    let details = Paragraph::new(Text::from(lines))
        .block(
            Block::default()
                .title(" Tool Approval ")
                .borders(Borders::ALL),
        )
        .wrap(Wrap { trim: false })
        .scroll((app.confirmation_scroll, 0));
    frame.render_widget(details, chunks[0]);

    let actions = Paragraph::new(Line::from(vec![
        Span::styled(
            "[y] accept",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(
            "[n] deny",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled("[↑/↓] scroll", Style::default().fg(Color::Yellow)),
    ]))
    .block(Block::default().borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM));
    frame.render_widget(actions, chunks[1]);
}

fn draw_main(frame: &mut Frame, area: Rect, app: &App) {
    let waiting_confirmation = app.has_pending_confirmation_for_active_chat();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(if waiting_confirmation {
            [Constraint::Min(1), Constraint::Length(10)]
        } else {
            [Constraint::Min(1), Constraint::Length(7)]
        })
        .split(area);

    let title = match app.active_chat_id {
        Some(id) => {
            let t = app
                .chats
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.title.as_str())
                .unwrap_or("Chat");
            format!(" {t} ")
        }
        None => "".to_string(),
    };

    let mut lines: Vec<Line> = Vec::new();

    if app.messages.is_empty()
        && app.active_chat_id.is_some()
        && !app.is_active_chat_loading()
        && !waiting_confirmation
    {
        let empty = Paragraph::new("No messages yet. Type below to start chatting.")
            .style(Style::default().fg(Color::DarkGray))
            .block(Block::default().title(title).borders(Borders::ALL));
        frame.render_widget(empty, chunks[0]);
    } else if app.active_chat_id.is_some() {
        for msg in &app.messages {
            match msg.role.as_str() {
                "tool" => {
                    let name = msg.name.as_deref().unwrap_or("tool");
                    let first_line: String = msg
                        .content
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(200)
                        .collect();
                    lines.push(Line::from(Span::styled(
                        format!("  [{name}] {first_line}"),
                        Style::default().fg(Color::DarkGray),
                    )));
                    continue;
                }
                role => {
                    let label = match role {
                        "user" => "You",
                        "assistant" => "AI",
                        other => other,
                    };
                    let color = match role {
                        "user" => Color::Green,
                        "assistant" => Color::Cyan,
                        _ => Color::White,
                    };
                    lines.push(Line::from(Span::styled(
                        format!("[{label}]"),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    )));
                    if let Some(calls) = &msg.tool_calls {
                        for tc in calls {
                            for line in tools::tool_call_description(tc).lines() {
                                lines.push(Line::from(Span::styled(
                                    format!("  {line}"),
                                    Style::default().fg(Color::DarkGray),
                                )));
                            }
                        }
                    }
                    if !msg.content.is_empty() {
                        push_message_lines(&mut lines, &msg.content);
                    }
                    lines.push(Line::from(""));
                }
            }
        }

        if app.is_active_chat_loading() {
            lines.push(Line::from(Span::styled(
                format!("[AI] {}", app.thinking_label()),
                Style::default().fg(Color::Yellow),
            )));
        }

        let messages = Paragraph::new(Text::from(lines))
            .block(Block::default().title(title).borders(Borders::ALL))
            .wrap(Wrap { trim: false });
        let line_count = messages.line_count(chunks[0].width);
        let max_scroll = line_count.saturating_sub(chunks[0].height as usize);
        let scroll = max_scroll
            .saturating_sub(app.message_scroll_back as usize)
            .min(u16::MAX as usize) as u16;
        frame.render_widget(messages.scroll((scroll, 0)), chunks[0]);
    } else {
        let empty = Paragraph::new("Select a chat from the sidebar or press n to create one.")
            .style(Style::default().fg(Color::DarkGray))
            .block(Block::default().title(title).borders(Borders::ALL));
        frame.render_widget(empty, chunks[0]);
    }

    let input_style = if matches!(app.focus, Focus::Input) {
        Style::default().fg(Color::White)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    if waiting_confirmation {
        draw_confirmation_panel(frame, chunks[1], app);
    } else {
        let inner_width = chunks[1].width.saturating_sub(2) as usize;
        let inner_height = chunks[1].height.saturating_sub(2) as usize;
        let (lines, cursor_line, cursor_col) = if app.input.is_empty() {
            (vec![" Type a message...".to_string()], 0, 1)
        } else {
            let wrapped = wrap_input(app.input.as_str(), inner_width);
            let mut cursor_line = wrapped.len().saturating_sub(1);
            let mut cursor_col =
                UnicodeWidthStr::width(wrapped.last().map(String::as_str).unwrap_or(""));
            if inner_width > 0 && cursor_col >= inner_width {
                cursor_line += 1;
                cursor_col = 0;
            }
            (wrapped, cursor_line, cursor_col)
        };
        let scroll = cursor_line.saturating_sub(inner_height.saturating_sub(1)) as u16;
        let text: Vec<Line> = lines.iter().map(|line| Line::from(line.as_str())).collect();
        let input = Paragraph::new(Text::from(text))
            .style(input_style)
            .block(Block::default().title(" Input ").borders(Borders::ALL))
            .scroll((scroll, 0));
        frame.render_widget(input, chunks[1]);

        if matches!(app.focus, Focus::Input)
            && chunks[1].width > 2
            && chunks[1].height > 2
        {
            let row = cursor_line.saturating_sub(scroll as usize);
            frame.set_cursor_position((
                chunks[1].x + 1 + cursor_col as u16,
                chunks[1].y + 1 + row as u16,
            ));
        }
    }
}

fn wrap_line(line: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return vec![line.to_string()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0;
    for c in line.chars() {
        let width = UnicodeWidthChar::width(c).unwrap_or(0);
        if current_width + width > max_width && !current.is_empty() {
            if let Some(space) = current.rfind(' ') {
                let remainder = current.split_off(space + 1);
                lines.push(std::mem::take(&mut current));
                current = remainder;
            } else {
                lines.push(std::mem::take(&mut current));
            }
            current_width = UnicodeWidthStr::width(current.as_str());
        }
        current.push(c);
        current_width += width;
    }
    lines.push(current);
    lines
}

fn wrap_input(input: &str, max_width: usize) -> Vec<String> {
    input
        .split('\n')
        .flat_map(|line| wrap_line(line, max_width))
        .collect()
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let help_lines = vec![
        Line::from(""),
        Line::from(" pj — Key Bindings").bold(),
        Line::from(""),
        Line::from("  Tab          Switch focus (sidebar / input)"),
        Line::from("  Up / Down    Navigate chat list"),
        Line::from("  ↑/↓ / PgUp   Scroll conversation (input focus)"),
        Line::from("  Enter        Select chat / Send message"),
        Line::from("  n            New chat"),
        Line::from("  d / Del      Delete selected chat"),
        Line::from("  Shift+~      Toggle chat history"),
        Line::from("  /model       Change model"),
        Line::from("  /restart     Rebuild and restart pj"),
        Line::from("  Esc / Ctrl+c Quit"),
        Line::from("  ?            Toggle this help"),
        Line::from(""),
        Line::from(" Press any key to close"),
    ];
    let help = Paragraph::new(Text::from(help_lines))
        .style(Style::default().fg(Color::White))
        .block(
            Block::default()
                .title(" Help ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan)),
        );
    frame.render_widget(help, area);
}

fn render_model_bar(frame: &mut Frame, area: Rect, app: &App) {
    let model_text = format!(" Model: {} ", app.model);
    let model_width = UnicodeWidthStr::width(model_text.as_str());
    let remaining = (area.width as usize).saturating_sub(model_width);
    let dir_text = if remaining > 6 {
        let dir = app.workdir.as_deref().unwrap_or(DEFAULT_WORKDIR);
        let shortened = shorten_path_from_left(dir, remaining.saturating_sub(6));
        format!(" Dir: {shortened} ")
    } else {
        String::new()
    };
    let bar = Paragraph::new(Line::from(vec![
        Span::styled(model_text, Style::default().fg(Color::DarkGray)),
        Span::styled(dir_text, Style::default().fg(Color::DarkGray)),
    ]));
    frame.render_widget(bar, area);
}

fn draw_model_picker(frame: &mut Frame, area: Rect, app: &App) {
    let popup = Rect {
        x: area.x + area.width / 6,
        y: area.y + area.height / 6,
        width: area.width * 2 / 3,
        height: area.height * 2 / 3,
    };
    let items: Vec<ListItem> = app
        .model_options
        .iter()
        .map(|model| ListItem::new(model.as_str()))
        .collect();
    let list = List::new(items)
        .block(Block::default().title(" Model ").borders(Borders::ALL))
        .highlight_style(Style::default().bg(Color::DarkGray))
        .highlight_symbol(" ");
    let mut state = ratatui::widgets::ListState::default().with_selected(Some(app.model_index));
    frame.render_widget(Clear, popup);
    frame.render_stateful_widget(list, popup, &mut state);
}

fn draw_delete_confirm(frame: &mut Frame, area: Rect) {
    let width = area.width.min(60);
    let height = area.height.min(5);
    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let lines = vec![
        Line::from("Are you sure you want to delete this chat?"),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "[y] yes",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled(
                "[n] no",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
        ]),
    ];
    let confirm = Paragraph::new(lines)
        .alignment(Alignment::Center)
        .block(Block::default().title(" Delete Chat ").borders(Borders::ALL));
    frame.render_widget(Clear, popup);
    frame.render_widget(confirm, popup);
}

fn draw_restart_banner(frame: &mut Frame, area: Rect, app: &App) {
    let text = format!(
        " Restart required ({}). Type /restart to rebuild and restart pj. ",
        app.restart_status.reasons.join("; ")
    );
    let banner = Paragraph::new(Line::from(Span::styled(
        text,
        Style::default()
            .fg(Color::Black)
            .bg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));
    frame.render_widget(banner, area);
}

fn ui(frame: &mut Frame, app: &App, show_help: bool) {
    let area = frame.area();
    let restart_required = app.restart_status.required;
    let constraints = if restart_required {
        vec![
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ]
    } else {
        vec![
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ]
    };
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);
    let (main_area, footer_area) = if restart_required {
        draw_restart_banner(frame, outer[1], app);
        (outer[2], outer[3])
    } else {
        (outer[1], outer[2])
    };

    if show_help {
        let help_area = Rect {
            x: area.width / 6,
            y: area.height / 6,
            width: area.width * 2 / 3,
            height: area.height * 2 / 3,
        };
        draw_help(frame, help_area);
        render_model_bar(frame, footer_area, app);
        return;
    }

    if app.chat_history_open {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(30), Constraint::Min(1)])
            .split(main_area);

        draw_sidebar(frame, chunks[0], app);
        draw_main(frame, chunks[1], app);
    } else {
        draw_main(frame, main_area, app);
    }

    let top_bar = if app.loading {
        Paragraph::new(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                " pj ",
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(
                format!(" {} ", app.thinking_label()),
                Style::default().fg(Color::Yellow),
            ),
        ]))
    } else if app.waiting_confirmation {
        Paragraph::new(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                " pj ",
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(" Awaiting confirmation ", Style::default().fg(Color::Green)),
            Span::raw(" "),
            Span::styled(
                "[y] accept [n] deny [↑/↓] scroll",
                Style::default().fg(Color::Yellow),
            ),
        ]))
    } else {
        Paragraph::new(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                " pj ",
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(
                format!(" {} chats ", app.chats.len()),
                Style::default().fg(Color::DarkGray),
            ),
        ]))
    };
    frame.render_widget(top_bar, outer[0]);
    render_model_bar(frame, footer_area, app);
    if app.model_picker_open {
        draw_model_picker(frame, main_area, app);
    }
    if app.delete_confirm.is_some() {
        draw_delete_confirm(frame, main_area);
    }
}

fn run_tui(pool: DbPool, monitor: ChangeMonitor) -> io::Result<bool> {
    let mut terminal = init_terminal()?;
    let mut app = App::new(pool, monitor);
    let mut show_help = false;

    terminal.clear()?;

    while !app.exit {
        app.refresh_live_state();
        terminal.draw(|f| ui(f, &app, show_help))?;

        if let Ok(event) = app.rx.try_recv() {
            match event {
                CliEvent::TextReady { chat_id, .. } => {
                    app.loading = false;
                    app.loading_chat_id = None;
                    app.thinking_started_at = None;
                    if app.active_chat_id == Some(chat_id) {
                        app.load_messages();
                    }
                }
                CliEvent::ToolCallsPending { chat_id } => {
                    app.loading = false;
                    app.loading_chat_id = None;
                    app.thinking_started_at = None;
                    if app.active_chat_id == Some(chat_id) {
                        app.load_messages();
                        if let Ok(Some(calls)) = load_pending_tools(&app.pool, chat_id) {
                            app.pending_tool_calls = Some((chat_id, calls));
                            app.confirmation_scroll = 0;
                            app.waiting_confirmation = true;
                        }
                    }
                }
                CliEvent::ModelsLoaded { models } => {
                    app.apply_models(models);
                }
                CliEvent::Error { chat_id, message } => {
                    app.loading = false;
                    app.loading_chat_id = None;
                    app.thinking_started_at = None;
                    let _ = add_message(
                        &app.pool,
                        chat_id,
                        "assistant",
                        &format!("Error: {message}"),
                        None,
                    );
                    let _ = publish_chat_change(&ChatChange::Upsert { id: chat_id });
                    let _ = publish_chat_change(&ChatChange::Activity {
                        id: chat_id,
                        state: ChatActivityState::Idle,
                    });
                    if app.active_chat_id == Some(chat_id) {
                        app.load_messages();
                    }
                }
            }
            app.waiting_confirmation = app.pending_tool_calls.is_some();
        }

        let mut socket_events = Vec::new();
        let sp = socket_path();
        if let Some(client) = app.event_client.as_mut() {
            if socket_inode(&sp) != Some(client.ino) {
                app.event_client = None;
            } else {
                loop {
                    match client.try_recv() {
                        Some(Some(change)) => socket_events.push(change),
                        Some(None) => break,
                        None => {
                            app.event_client = None;
                            break;
                        }
                    }
                }
            }
        }
        if app.event_client.is_none() {
            app.event_client = EventClient::connect(&sp);
            if app.event_client.is_some() {
                app.load_chats();
            }
        }
        if !socket_events.is_empty() {
            for ev in &socket_events {
                match ev {
                    ChatChange::Deleted { id } => {
                        if app.active_chat_id == Some(*id) {
                            app.active_chat_id = None;
                            app.messages = vec![];
                        }
                    }
                    ChatChange::Upsert { id } => {
                        if app.active_chat_id == Some(*id) && !app.loading {
                            app.load_messages();
                            app.refresh_pending_for_active_chat();
                        }
                    }
                    ChatChange::Activity { id, state } => {
                        if let ChatActivityState::Idle = state
                            && app.active_chat_id == Some(*id)
                        {
                            let still_pending = matches!(
                                app.pending_tool_calls,
                                Some((cid, _)) if cid == *id
                            );
                            if !still_pending {
                                app.waiting_confirmation = false;
                            }
                        }
                    }
                }
            }
            app.load_chats();
        }

        if !event::poll(std::time::Duration::from_millis(100))? {
            continue;
        }
        match event::read()? {
            Event::Paste(text)
                if matches!(app.focus, Focus::Input)
                    && !app.model_picker_open
                    && app.delete_confirm.is_none()
                    && !show_help
                    && !app.has_pending_confirmation_for_active_chat() =>
            {
                app.input.push_str(&sanitize_pasted_text(&text));
            }
            Event::Key(key) => {
                if key.kind != KeyEventKind::Press {
                    continue;
                }

                if key.code == KeyCode::Char('~') {
                    app.chat_history_open = !app.chat_history_open;
                    if !app.chat_history_open && matches!(app.focus, Focus::Sidebar) {
                        app.focus = Focus::Input;
                    }
                    continue;
                }

                if app.model_picker_open {
                    match key.code {
                        KeyCode::Esc => app.model_picker_open = false,
                        KeyCode::Enter => app.select_model(),
                        KeyCode::Up => {
                            app.model_index = app.model_index.saturating_sub(1);
                        }
                        KeyCode::Down => {
                            app.model_index = app
                                .model_index
                                .saturating_add(1)
                                .min(app.model_options.len().saturating_sub(1));
                        }
                        _ => {}
                    }
                    continue;
                }

                if app.delete_confirm.is_some() {
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') => app.confirm_delete_chat(),
                        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                            app.delete_confirm = None;
                        }
                        _ => {}
                    }
                    continue;
                }

                if show_help {
                    show_help = false;
                    continue;
                }

                match key.code {
                    KeyCode::Esc => {
                        app.exit = true;
                    }
                    KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                        app.exit = true;
                    }
                    KeyCode::Char('?') if app.focus == Focus::Sidebar => {
                        show_help = !show_help;
                    }
                    _ => {}
                }

                if show_help {
                    continue;
                }

                if app.has_pending_confirmation_for_active_chat() {
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') => {
                            app.confirm_tool();
                        }
                        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                            app.deny_tool();
                        }
                        KeyCode::Up => {
                            app.confirmation_scroll = app.confirmation_scroll.saturating_sub(1);
                        }
                        KeyCode::Down => {
                            let max_scroll = app.confirmation_line_count().saturating_sub(1) as u16;
                            app.confirmation_scroll =
                                app.confirmation_scroll.saturating_add(1).min(max_scroll);
                        }
                        _ => {}
                    }
                    continue;
                }

                match app.focus {
                    Focus::Sidebar => handle_sidebar_key(&mut app, key),
                    Focus::Input => handle_input_key(&mut app, key),
                }
            }
            _ => {}
        }
    }

    restore_terminal()?;
    Ok(app.restart_requested)
}

fn handle_sidebar_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Up | KeyCode::Char('k') if app.sidebar_index > 0 => {
            app.sidebar_index -= 1;
        }
        KeyCode::Down | KeyCode::Char('j') if app.sidebar_index + 1 < app.chats.len() => {
            app.sidebar_index += 1;
        }
        KeyCode::Enter => app.select_chat(app.sidebar_index),
        KeyCode::Char('n') => app.new_chat(),
        KeyCode::Char('d') | KeyCode::Delete => app.request_delete_chat(),
        KeyCode::Tab => app.focus = Focus::Input,
        KeyCode::Right => app.focus = Focus::Input,
        _ => {}
    }
}

fn handle_input_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Enter => {
            let input = app.input.trim().to_string();
            let normalized = input.to_ascii_lowercase();
            if input == "/exit" {
                app.input.clear();
                app.exit = true;
            } else if normalized == "/restart" || normalized == "/restart pj" {
                app.input.clear();
                app.restart_requested = true;
                app.exit = true;
            } else if input.eq_ignore_ascii_case("/model") {
                app.input.clear();
                app.open_model_picker();
            } else {
                app.send_message();
            }
        }
        KeyCode::Tab if app.chat_history_open => app.focus = Focus::Sidebar,
        KeyCode::Left if app.chat_history_open => app.focus = Focus::Sidebar,
        KeyCode::Up => app.message_scroll_back = app.message_scroll_back.saturating_add(1),
        KeyCode::Down => app.message_scroll_back = app.message_scroll_back.saturating_sub(1),
        KeyCode::PageUp => app.message_scroll_back = app.message_scroll_back.saturating_add(10),
        KeyCode::PageDown => app.message_scroll_back = app.message_scroll_back.saturating_sub(10),
        KeyCode::Char(c) => app.input.push(c),
        KeyCode::Backspace => {
            app.input.pop();
        }
        _ => {}
    }
}

async fn run_one_shot(pool: &DbPool, question: &str) {
    let ollama_url = ollama_url();
    let model = resolve_model_with_store(pool);

    let chat = match create_chat(pool) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error: {e}");
            return;
        }
    };
    let _ = publish_chat_change(&ChatChange::Upsert { id: chat.id });

    let _ = update_title_from_message(pool, chat.id, question);
    let _ = add_message(pool, chat.id, "user", question, None);
    let _ = publish_chat_change(&ChatChange::Upsert { id: chat.id });

    println!("You: {question}");
    run_cli_turn(pool, chat.id, &ollama_url, &model).await;
}

async fn await_with_thinking_timer<F>(
    future: F,
    show_timer: bool,
    prefix: &str,
) -> F::Output
where
    F: std::future::Future,
{
    if !show_timer {
        if !prefix.is_empty() {
            print!("{prefix}");
            io::stdout().flush().ok();
        }
        return future.await;
    }
    let started = Instant::now();
    let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut future = std::pin::pin!(future);
    loop {
        tokio::select! {
            output = &mut future => {
                print!("\r\x1b[2K{prefix}");
                io::stdout().flush().ok();
                return output;
            }
            _ = interval.tick() => {
                let secs = started.elapsed().as_secs();
                print!("\r\x1b[2K{prefix}Thinking... {secs}s");
                io::stdout().flush().ok();
            }
        }
    }
}

async fn run_cli_turn(pool: &DbPool, chat_id: i64, ollama_url: &str, model: &str) {
    let show_timer = thinking_timer_mode().show_terminal() && io::stdout().is_terminal();
    let mut turn =
        await_with_thinking_timer(run_chat_turn(pool, ollama_url, model, chat_id), show_timer, "AI: ")
            .await;
    loop {
        match turn {
            Ok(TurnOutcome::Reply(text)) => {
                if !text.trim().is_empty() {
                    println!("{}", format_plain_message(&text));
                }
                return;
            }
            Ok(TurnOutcome::PendingTools(calls)) => {
                println!();
                for tc in &calls {
                    println!("  {}", tools::tool_call_description(tc));
                }
                print!("\nExecute? [y/N] ");
                io::stdout().flush().ok();
                let mut input = String::new();
                io::stdin().read_line(&mut input).ok();
                let approved = input.trim().eq_ignore_ascii_case("y");
                turn = await_with_thinking_timer(
                    resolve_pending_tools(pool, ollama_url, model, chat_id, approved),
                    show_timer,
                    "",
                )
                .await;
            }
            Err(e) => {
                eprintln!("\nError: {e}");
                return;
            }
        }
    }
}

async fn run_plain_loop(pool: &DbPool, monitor: ChangeMonitor) -> bool {
    let mut model = resolve_model_with_store(pool);
    let mut restart_requested = false;

    let notice_monitor = monitor.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut shown: Vec<String> = Vec::new();
        loop {
            tick.tick().await;
            let status = notice_monitor.check();
            if status.required && status.reasons != shown {
                shown = status.reasons.clone();
                println!(
                    "\n[restart required] {} — type /restart to rebuild and restart pj.",
                    status.reasons.join("; ")
                );
                print!("You: ");
                io::stdout().flush().ok();
            } else if !status.required && !shown.is_empty() {
                shown.clear();
            }
        }
    });

    let chat = match create_chat(pool) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error: {e}");
            return false;
        }
    };
    let _ = publish_chat_change(&ChatChange::Upsert { id: chat.id });

    println!("pj plain mode. Type /model NAME to switch models, /restart to rebuild and restart, /exit to quit.\n");

    loop {
        print!("You: ");
        io::stdout().flush().ok();

        let mut input = String::new();
        if io::stdin().read_line(&mut input).is_err() {
            eprintln!("\nError: failed to read input");
            break;
        }

        let question = input.trim().to_string();
        if question.is_empty() {
            continue;
        }
        let normalized = question.to_ascii_lowercase();
        if question == "/exit" {
            break;
        }
        if normalized == "/restart" || normalized == "/restart pj" {
            restart_requested = true;
            break;
        }
        if stored_selected_model(pool).is_none() {
            let resolved = resolve_model();
            if resolved != model {
                model = resolved;
            }
        }
        let ollama_url = ollama_url();

        let mut parts = question.splitn(2, char::is_whitespace);
        if parts.next().is_some_and(|command| command.eq_ignore_ascii_case("/model")) {
            if let Some(name) = parts.next().map(str::trim).filter(|name| !name.is_empty()) {
                model = name.to_string();
                let _ = remember_model(pool, &model);
                println!("Model: {model}\n");
            } else {
                println!("Model: {model}");
                match fetch_models(&ollama_url).await {
                    Ok(models) => {
                        println!("Available models:");
                        for available in models {
                            println!("  {available}");
                        }
                        println!("\nUse /model NAME to change model.\n");
                    }
                    Err(e) => println!("Could not list models: {e}\n"),
                }
            }
            continue;
        }

        let _ = update_title_from_message(pool, chat.id, &question);
        let _ = add_message(pool, chat.id, "user", &question, None);
        let _ = publish_chat_change(&ChatChange::Upsert { id: chat.id });

        run_cli_turn(pool, chat.id, &ollama_url, &model).await;
        println!();
    }
    restart_requested
}

fn perform_cli_restart() -> ! {
    eprintln!("Rebuilding and restarting pj...");
    if let Err(e) = rebuild_release() {
        eprintln!("Build failed, not restarting:\n{e}");
        std::process::exit(1);
    }
    let _ = request_web_restart(server_port());
    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(e) => {
            eprintln!("Cannot determine executable path for restart: {e}");
            std::process::exit(1);
        }
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let err = std::process::Command::new(&exe).args(&args).exec();
    eprintln!("Failed to restart pj: {err}");
    std::process::exit(1);
}

#[tokio::main]
async fn main() {
    let database_url = database_url();
    let pool = create_pool(&database_url);
    init_db(&pool);

    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 && args[1] == "--plain" {
        let monitor = ChangeMonitor::new();
        if run_plain_loop(&pool, monitor).await {
            perform_cli_restart();
        }
    } else if args.len() > 1 && args[1] == "--tui" {
        let monitor = ChangeMonitor::new();
        match run_tui(pool, monitor) {
            Ok(true) => perform_cli_restart(),
            Ok(false) => {}
            Err(e) => {
                eprintln!("TUI error: {e}");
                let _ = restore_terminal();
            }
        }
    } else if args.len() > 1 {
        let question = args[1..].join(" ");
        run_one_shot(&pool, &question).await;
    } else {
        let monitor = ChangeMonitor::new();
        match run_tui(pool, monitor) {
            Ok(true) => perform_cli_restart(),
            Ok(false) => {}
            Err(e) => {
                eprintln!("TUI error: {e}");
                let _ = restore_terminal();
            }
        }
    }
}
