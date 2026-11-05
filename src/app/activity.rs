use super::{Application, Job, Metric, Overlay, SourceState, Tab};
use crate::{
    backend::{self, CloseResult, Connection, LogRecord, LogSubscription},
    config::{Change, LogLevel},
};
use crossterm::event::KeyCode as K;
use std::collections::{HashMap, VecDeque};
use tokio::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct ConnectionRow {
    pub data: Connection,
    pub down: Option<f64>,
    pub up: Option<f64>,
    at: Instant,
}
#[derive(Default)]
pub struct Connections {
    pub source: Metric<()>,
    pub live: Vec<ConnectionRow>,
    pub frozen: Option<Vec<ConnectionRow>>,
    pub selected: Option<String>,
}
impl Connections {
    pub fn rows(&self) -> &[ConnectionRow] {
        self.frozen.as_deref().unwrap_or(&self.live)
    }
    pub fn index(&self) -> usize {
        self.rows()
            .iter()
            .position(|r| Some(&r.data.id) == self.selected.as_ref())
            .unwrap_or(0)
    }
    pub fn select(&mut self, index: usize) {
        self.selected = self
            .rows()
            .get(index.min(self.rows().len().saturating_sub(1)))
            .map(|r| r.data.id.clone());
    }
    pub fn toggle_pause(&mut self) {
        let index = self.index();
        self.frozen = if self.frozen.is_some() {
            None
        } else {
            Some(self.live.clone())
        };
        self.keep_selection(index);
    }
    fn keep_selection(&mut self, fallback: usize) {
        if !self
            .rows()
            .iter()
            .any(|r| Some(&r.data.id) == self.selected.as_ref())
        {
            self.select(fallback);
        }
    }
    pub fn update(&mut self, generation: u64, rows: Vec<Connection>, at: Instant) {
        if generation != self.source.generation
            || self.source.received.is_some_and(|last| at < last)
        {
            return;
        }
        let index = self.index();
        let baseline = self.source.state == SourceState::Live;
        let mut incoming: HashMap<_, _> = rows.into_iter().map(|r| (r.id.clone(), r)).collect();
        let mut next = Vec::with_capacity(incoming.len());
        for old in self.live.drain(..) {
            if let Some(data) = incoming.remove(&old.data.id) {
                let elapsed = at.saturating_duration_since(old.at).as_secs_f64();
                let rate = |current: Option<u64>, previous: Option<u64>| {
                    if !baseline || elapsed <= 0.0 {
                        return None;
                    }
                    Some(current?.checked_sub(previous?)? as f64 / elapsed)
                };
                next.push(ConnectionRow {
                    down: rate(data.download, old.data.download),
                    up: rate(data.upload, old.data.upload),
                    data,
                    at,
                });
            }
        }
        let mut added: Vec<_> = incoming.into_values().collect();
        added.sort_by_cached_key(|c| {
            (
                c.start
                    .as_deref()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()),
                c.id.clone(),
            )
        });
        next.extend(added.into_iter().map(|data| ConnectionRow {
            data,
            down: None,
            up: None,
            at,
        }));
        self.live = next;
        self.source.set(generation, (), at);
        self.keep_selection(index);
    }
    pub fn remove(&mut self, id: &str) {
        let index = self.index();
        self.live.retain(|row| row.data.id != id);
        self.source.received = Some(Instant::now());
        self.keep_selection(index);
    }
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub id: u64,
    pub record: LogRecord,
}
pub struct Logs {
    pub source: Metric<()>,
    pub entries: VecDeque<LogEntry>,
    pub selected: Option<u64>,
    pub paused: bool,
    pub follow: bool,
    next_id: u64,
    bytes: usize,
    accept_since: Instant,
}
impl Default for Logs {
    fn default() -> Self {
        Self {
            source: Metric::default(),
            entries: VecDeque::new(),
            selected: None,
            paused: false,
            follow: true,
            next_id: 0,
            bytes: 0,
            accept_since: Instant::now(),
        }
    }
}
impl Logs {
    pub fn index(&self) -> usize {
        self.entries
            .iter()
            .position(|r| Some(r.id) == self.selected)
            .unwrap_or(0)
    }
    pub fn select(&mut self, index: usize) {
        self.follow = false;
        self.selected = self
            .entries
            .get(index.min(self.entries.len().saturating_sub(1)))
            .map(|r| r.id);
    }
    pub fn toggle_pause(&mut self) {
        self.paused = !self.paused;
        if !self.paused {
            self.accept_since = Instant::now();
        }
    }
    pub fn push(&mut self, generation: u64, record: LogRecord) -> bool {
        if generation != self.source.generation {
            return false;
        }
        self.source.set(generation, (), record.received);
        if self.paused || record.received < self.accept_since {
            return false;
        }
        self.next_id += 1;
        self.bytes += record.message.len();
        self.entries.push_back(LogEntry {
            id: self.next_id,
            record,
        });
        // A byte bound also prevents 1000 individually valid large messages exhausting memory.
        while self.entries.len() > 1000 || self.bytes > 8 * 1024 * 1024 {
            if let Some(old) = self.entries.pop_front() {
                self.bytes -= old.record.message.len();
            }
        }
        if self.follow {
            self.selected = self.entries.back().map(|r| r.id);
        } else if !self.entries.iter().any(|r| Some(r.id) == self.selected) {
            let expired = self.selected.is_some();
            self.selected = self.entries.front().map(|r| r.id);
            return expired;
        }
        false
    }
}

pub struct ConnectionDialog {
    pub row: ConnectionRow,
    pub yes: bool,
    pub scroll: u16,
    pub result: Option<String>,
    pub closed: bool,
}
pub struct LogDetail {
    pub entry: LogEntry,
    pub scroll: u16,
}
pub struct LogSettings {
    pub index: usize,
    pub busy: bool,
    pub error: Option<String>,
}

impl Application {
    pub fn detail_text(&self) -> String {
        match &self.overlay {
            Some(Overlay::RoutingDetail(d)) => d.text.clone(),
            Some(Overlay::Connection(dialog)) => {
                let raw = serde_json::to_string_pretty(&dialog.row.data).unwrap_or_default();
                let secret =
                    serde_json::to_string(self.target.as_ref().map_or("", |b| b.secret.as_str()))
                        .unwrap();
                backend::display_text(&raw, &secret[1..secret.len() - 1])
            }
            Some(Overlay::LogDetail(detail)) => format!(
                "{}  {}\n\n{}",
                detail.entry.record.time,
                detail.entry.record.level.as_str(),
                detail.entry.record.message
            ),
            _ => String::new(),
        }
    }
    pub(super) fn detail_scroll_limit(&self) -> u16 {
        let width = 76.min(self.size.0.saturating_sub(4)).saturating_sub(2);
        let reserved = if matches!(self.overlay, Some(Overlay::Connection(_))) {
            6
        } else {
            2
        };
        let height = self
            .size
            .1
            .saturating_sub(6)
            .min(28)
            .saturating_sub(reserved);
        ratatui::widgets::Paragraph::new(self.detail_text())
            .wrap(ratatui::widgets::Wrap { trim: false })
            .line_count(width)
            .saturating_sub(height as usize)
            .min(u16::MAX as usize) as u16
    }
    pub fn log_subscription(&self) -> LogSubscription {
        *self.log_tx.borrow()
    }
    pub(super) fn sync_log_level(&mut self) {
        if self.log_tx.borrow().level != self.config.log_level {
            self.log_tx.send_modify(|s| {
                s.revision += 1;
                s.level = self.config.log_level;
            });
            self.logs.source.connecting(0);
        }
    }
    pub(super) fn open_log_settings(&mut self) {
        self.overlay = Some(Overlay::LogSettings(LogSettings {
            index: LogLevel::ALL
                .iter()
                .position(|l| *l == self.config.log_level)
                .unwrap_or(1),
            busy: false,
            error: None,
        }));
    }
    pub(super) fn save_log_level(&mut self) {
        let Some(Overlay::LogSettings(form)) = &mut self.overlay else {
            return;
        };
        if form.busy {
            return;
        }
        form.busy = true;
        form.error = None;
        let change = Change::LogLevel {
            original: self.config.log_level,
            updated: LogLevel::ALL[form.index],
        };
        let store = self.store.clone();
        let tx = self.job_tx.clone();
        self.log_setting_task = Some(tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || store.save(change))
                .await
                .unwrap_or_else(|_| Err("Could not save log level".into()));
            let _ = tx.send(Job::LogLevel { result }).await;
        }));
    }
    pub(super) fn cancel_close(&mut self) {
        if let Some(task) = self.close_task.take() {
            task.abort();
            self.notice =
                "Backend connection changed; close outcome unknown; no automatic retry".into();
        }
        self.closing_id = None;
    }
    pub(super) fn close_selected(&mut self) {
        if self.close_task.is_some()
            || self.runtime.writing
            || (self.managed.target && self.managed.busy)
        {
            return;
        }
        let Some(Overlay::Connection(dialog)) = &mut self.overlay else {
            return;
        };
        if dialog.closed {
            dialog.result = Some("Already closed".into());
            return;
        }
        if !self.connected || !self.connections.source.fresh(Instant::now()) {
            dialog.result = Some("Connections unavailable; wait for a fresh snapshot".into());
            return;
        }
        let id = dialog.row.data.id.clone();
        if !self.connections.live.iter().any(|r| r.data.id == id) {
            dialog.closed = true;
            dialog.result = Some("Already closed".into());
            return;
        }
        let Some(backend) = self.target.clone() else {
            return;
        };
        dialog.result = Some("Closing…".into());
        dialog.yes = false;
        self.closing_id = Some(id.clone());
        let session = self.session;
        let epoch = self.epoch;
        let tx = self.job_tx.clone();
        self.close_task = Some(tokio::spawn(async move {
            let result = backend::close_connection(&backend, &id).await;
            let _ = tx
                .send(Job::Closed {
                    session,
                    epoch,
                    id,
                    result,
                })
                .await;
        }));
    }
    pub(super) fn close_result(&mut self, id: &str, result: CloseResult) {
        self.close_task = None;
        self.closing_id = None;
        let closed = matches!(result, CloseResult::Closed | CloseResult::AlreadyClosed);
        let message = match result {
            CloseResult::Closed => "Connection closed".into(),
            CloseResult::AlreadyClosed => "Already closed".into(),
            CloseResult::StillOpen => "Close acknowledged; connection is still active".into(),
            CloseResult::Rejected(e) => format!("Close failed: {e}"),
            CloseResult::Unknown(e) => format!("Close outcome unknown: {e}; no automatic retry"),
            CloseResult::SyncFailed(e) => format!("Close acknowledged; state sync failed: {e}"),
        };
        self.notice.clone_from(&message);
        if closed {
            self.connections.remove(id);
        }
        if let Some(Overlay::Connection(dialog)) = &mut self.overlay {
            if dialog.row.data.id == id {
                dialog.closed |= closed;
                dialog.result = Some(message);
            }
        }
    }
    pub(super) fn activity_key(&mut self, code: K) {
        if self.focus != 2 || !self.visible[1] {
            self.g_prefix = None;
            return;
        }
        if code == K::Char('u') {
            match self.left_tab {
                Tab::Connections => self.connections.toggle_pause(),
                Tab::Logs => self.logs.toggle_pause(),
                _ => {}
            }
            self.g_prefix = None;
            return;
        }
        if matches!(code, K::Enter | K::Char(' ' | 'i')) {
            self.g_prefix = None;
            match self.left_tab {
                Tab::Connections => {
                    if let Some(row) = self
                        .connection_rows()
                        .into_iter()
                        .find(|r| Some(&r.data.id) == self.connections.selected.as_ref())
                        .cloned()
                    {
                        let closed = self.connections.source.state == SourceState::Live
                            && !self
                                .connections
                                .live
                                .iter()
                                .any(|r| r.data.id == row.data.id);
                        self.overlay = Some(Overlay::Connection(Box::new(ConnectionDialog {
                            row,
                            yes: false,
                            scroll: 0,
                            result: None,
                            closed,
                        })));
                    }
                }
                Tab::Logs if matches!(code, K::Char(' ' | 'i')) => {
                    if let Some(entry) = self
                        .log_rows()
                        .into_iter()
                        .find(|r| Some(r.id) == self.logs.selected)
                        .cloned()
                    {
                        self.overlay = Some(Overlay::LogDetail(LogDetail { entry, scroll: 0 }));
                    }
                }
                _ => {}
            }
            return;
        }
        let (current, count) = if self.left_tab == Tab::Connections {
            (
                self.connection_rows()
                    .iter()
                    .position(|r| Some(&r.data.id) == self.connections.selected.as_ref())
                    .unwrap_or(0),
                self.connection_rows().len(),
            )
        } else {
            (
                self.log_rows()
                    .iter()
                    .position(|r| Some(r.id) == self.logs.selected)
                    .unwrap_or(0),
                self.log_rows().len(),
            )
        };
        let page = self.activity_page_size();
        let index = match code {
            K::Char('j') | K::Down => current.saturating_add(1),
            K::Char('k') | K::Up => current.saturating_sub(1),
            K::PageDown => current.saturating_add(page),
            K::PageUp => current.saturating_sub(page),
            K::Char('G') | K::End => count.saturating_sub(1),
            K::Home => 0,
            K::Char('g') => {
                if self
                    .g_prefix
                    .take()
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
                {
                    0
                } else {
                    self.g_prefix = Some(Instant::now());
                    return;
                }
            }
            _ => {
                self.g_prefix = None;
                return;
            }
        };
        self.g_prefix = None;
        if self.left_tab == Tab::Connections {
            self.connections.selected = self
                .connection_rows()
                .get(index.min(count.saturating_sub(1)))
                .map(|r| r.data.id.clone());
        } else {
            self.logs.follow = false;
            self.logs.selected = self
                .log_rows()
                .get(index.min(count.saturating_sub(1)))
                .map(|r| r.id);
            if matches!(code, K::Char('G') | K::End) {
                self.logs.follow = true;
            }
        }
    }
    pub(super) fn activity_page_size(&self) -> usize {
        // Mirrors the panel's row capacity; selection remains identity-based on resize.
        let (width, height) = self.size;
        let full = width >= 120 && height >= 36;
        let mut content = height.saturating_sub(3);
        if self.visible[0] {
            content = content.saturating_sub(if full { (content / 4).max(8) } else { 3 });
        }
        if self.visible[2] && !full {
            content = content * 44 / 100;
        }
        content.saturating_sub(4).max(1) as usize
    }
}
