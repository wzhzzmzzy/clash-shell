mod activity;
pub mod managed;
pub mod query;
use query::Query;
mod routing;
pub mod settings;
use crate::{
    backend::{self, Core, Failure, Memory, Stream, Traffic, Update},
    config::{Backend, Change, Config, Profile, Store},
};
pub use activity::{ConnectionDialog, Connections, LogDetail, LogSettings, Logs};
use clap::Parser;
use crossterm::event::{
    KeyCode as K, KeyEvent, KeyModifiers as M, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
pub use routing::{Routing, RoutingDetail, RoutingSettings};
pub use settings::{Runtime, RuntimeForm};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{Duration, Instant},
};

#[derive(Parser, Default)]
#[command(version, about = "A terminal control panel for mihomo")]
pub struct Options {
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long)]
    pub port: Option<u16>,
    #[arg(long, value_parser = ["http", "https"])]
    pub scheme: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub secret: Option<String>,
    /// Use the optional, separately managed local core.
    #[arg(long, conflicts_with_all = ["host", "port", "scheme", "secret"])]
    pub managed: bool,
    /// Dedicated directory for managed profiles and core files.
    #[arg(long, requires = "managed")]
    pub managed_dir: Option<PathBuf>,
    /// Mihomo executable used by the managed core.
    #[arg(long, requires = "managed")]
    pub core_binary: Option<String>,
    #[arg(long, hide = true)]
    pub managed_daemon: Option<PathBuf>,
    /// Alternate local configuration file.
    #[arg(long)]
    pub config: Option<PathBuf>,
}
impl Options {
    fn has_overrides(&self) -> bool {
        self.host.is_some() || self.port.is_some() || self.scheme.is_some() || self.secret.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceState {
    Loading,
    Live,
    Stale(String),
    Unsupported,
}
impl SourceState {
    pub fn label(&self) -> &str {
        match self {
            Self::Loading => "Loading",
            Self::Live => "Live",
            Self::Stale(_) => "stale",
            Self::Unsupported => "Unsupported",
        }
    }
}
#[derive(Clone, Debug)]
pub struct Metric<T> {
    pub value: Option<T>,
    pub received: Option<Instant>,
    pub state: SourceState,
    generation: u64,
}
impl<T> Default for Metric<T> {
    fn default() -> Self {
        Self {
            value: None,
            received: None,
            state: SourceState::Loading,
            generation: 0,
        }
    }
}
impl<T> Metric<T> {
    fn connecting(&mut self, generation: u64) {
        self.generation = generation;
        self.state = if self.value.is_some() {
            SourceState::Stale("Reconnecting".into())
        } else {
            SourceState::Loading
        };
    }
    fn failed(&mut self, generation: u64, error: Failure) {
        if generation != self.generation {
            return;
        }
        self.state = if error == Failure::Unsupported {
            SourceState::Unsupported
        } else {
            SourceState::Stale(error.to_string())
        };
    }
    fn set(&mut self, generation: u64, value: T, at: Instant) {
        if generation != self.generation {
            return;
        }
        self.value = Some(value);
        self.received = Some(at);
        self.state = SourceState::Live;
    }
    fn fresh(&self, now: Instant) -> bool {
        self.state == SourceState::Live
            && self
                .received
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(2))
    }
}

#[derive(Clone, Debug)]
pub struct Sample {
    pub at: Instant,
    pub down: Option<f64>,
    pub up: Option<f64>,
    pub memory: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Connections,
    Logs,
    Proxy,
    Rules,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hit {
    Focus(u8),
    Toggle(usize),
    Tab(Tab),
    FormField(usize),
    Profile(usize),
    Connect,
    ConnectionRow(String),
    LogRow(u64),
    CloseChoice(bool),
    LogLevel(usize),
    ProxyGroup(String),
    ProxyMember(String),
    RuleRow(usize),
    ProviderRow { proxy: bool, name: String },
    RoutingField(usize),
    Setting(usize),
    RuntimeField(usize),
    Palette(usize),
    ManagedRow(usize),
    ManagedInput(usize),
}

pub struct Form {
    pub fields: [String; 5], // label, scheme, host, port, secret
    pub field: usize,
    pub editing: bool,
    pub cursor: usize,
    before_edit: String,
    pub original: Option<Profile>,
    pub temporary: bool,
    pub error: Option<String>,
    pub busy: bool,
    pub auto_recover: bool,
}
impl Form {
    fn new(profile: Option<Profile>, backend: Backend, temporary: bool) -> Box<Self> {
        let label = profile
            .as_ref()
            .map(|p| p.label.clone())
            .unwrap_or_else(|| "Local".into());
        Box::new(Self {
            fields: [
                label,
                backend.scheme,
                backend.host,
                backend.port.to_string(),
                backend.secret,
            ],
            field: 5,
            editing: false,
            cursor: 0,
            before_edit: String::new(),
            original: profile,
            temporary,
            error: None,
            busy: false,
            auto_recover: false,
        })
    }
    fn backend(&self) -> Result<Backend, String> {
        Backend {
            scheme: self.fields[1].clone(),
            host: self.fields[2].clone(),
            port: self.fields[3]
                .parse()
                .map_err(|_| "Port must be between 1 and 65535")?,
            secret: self.fields[4].clone(),
        }
        .normalized()
    }
    fn edit(&mut self) {
        self.editing = true;
        self.before_edit = self.fields[self.field].clone();
        self.cursor = self.fields[self.field].len();
        self.auto_recover = false;
    }
    fn input(&mut self, key: KeyEvent) {
        let text = &mut self.fields[self.field];
        match key.code {
            K::Esc => {
                *text = self.before_edit.clone();
                self.editing = false;
            }
            K::Enter => self.editing = false,
            K::Tab | K::BackTab => {
                self.editing = false;
                self.field = if key.code == K::Tab {
                    (self.field + 1) % 6
                } else {
                    (self.field + 5) % 6
                };
            }
            _ => edit_text(text, &mut self.cursor, key),
        }
    }
}

fn edit_text(text: &mut String, cursor: &mut usize, key: KeyEvent) {
    match key.code {
        K::Home => *cursor = 0,
        K::End => *cursor = text.len(),
        K::Left => {
            *cursor = text[..*cursor]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i)
        }
        K::Right => {
            if let Some(c) = text[*cursor..].chars().next() {
                *cursor += c.len_utf8();
            }
        }
        K::Backspace if *cursor > 0 => {
            let previous = text[..*cursor].char_indices().next_back().unwrap().0;
            text.drain(previous..*cursor);
            *cursor = previous;
        }
        K::Delete if *cursor < text.len() => {
            let end = *cursor + text[*cursor..].chars().next().unwrap().len_utf8();
            text.drain(*cursor..end);
        }
        K::Char('u') if key.modifiers.contains(M::CONTROL) => {
            text.clear();
            *cursor = 0;
        }
        K::Char(c) if !key.modifiers.intersects(M::CONTROL | M::ALT) && !c.is_control() => {
            text.insert(*cursor, c);
            *cursor += c.len_utf8();
        }
        _ => {}
    }
}

pub enum Overlay {
    Managed(managed::ManagedForm),
    Palette(settings::PaletteForm),
    Runtime(RuntimeForm),
    Form(Box<Form>),
    Profiles(usize),
    Help,
    Connection(Box<ConnectionDialog>),
    LogDetail(LogDetail),
    LogSettings(LogSettings),
    RoutingDetail(RoutingDetail),
    RoutingSettings(RoutingSettings),
    ProxyProviders,
}
struct Candidate {
    backend: Backend,
    profile: Option<Profile>,
    core: Core,
}
enum Job {
    Managed {
        serial: u64,
        result: managed::ManagedResult,
        connect: bool,
    },
    PaletteSaved {
        result: Result<Config, String>,
    },
    Runtime {
        session: u64,
        epoch: u64,
        serial: u64,
        data: Option<serde_json::Value>,
        message: String,
    },
    Routing {
        session: u64,
        epoch: u64,
        job: routing::RoutingJob,
    },
    RoutingSaved {
        result: Result<Config, String>,
    },
    Closed {
        session: u64,
        epoch: u64,
        id: String,
        result: backend::CloseResult,
    },
    LogLevel {
        result: Result<Config, String>,
    },
    Probed {
        attempt: u64,
        backend: Backend,
        profile: Option<Profile>,
        result: Result<Core, Failure>,
    },
    Saved {
        attempt: u64,
        candidate: Candidate,
        result: Result<Config, String>,
    },
    Selected {
        result: Result<Config, String>,
    },
}

pub struct Application {
    pub visible: [bool; 3],
    pub focus: u8,
    pub left_tab: Tab,
    pub right_tab: Tab,
    pub size: (u16, u16),
    pub overlay: Option<Overlay>,
    pub help_scroll: u16,
    pub notice: String,
    pub quit: bool,
    pub config: Config,
    pub config_error: Option<String>,
    pub target: Option<Backend>,
    pub target_label: String,
    pub core: Option<Core>,
    pub connected: bool,
    pub connection_error: Option<String>,
    pub traffic: Metric<Traffic>,
    pub memory: Metric<Memory>,
    pub connections: Connections,
    pub logs: Logs,
    pub closing_id: Option<String>,
    pub routing: Routing,
    pub runtime: Runtime,
    pub query: Query,
    pub managed: managed::ManagedView,
    pub history: VecDeque<Sample>,
    pub now: Instant,
    pub session: u64,
    pub epoch: u64,
    active_profile: Option<Profile>,
    store: Store,
    backend_tx: mpsc::Sender<backend::Event>,
    backend_rx: mpsc::Receiver<backend::Event>,
    job_tx: mpsc::Sender<Job>,
    job_rx: mpsc::Receiver<Job>,
    session_task: Option<backend::Session>,
    candidate_task: Option<JoinHandle<()>>,
    selection_task: Option<JoinHandle<()>>,
    attempt: u64,
    last_sample: Option<Instant>,
    break_history: bool,
    traffic_gap: bool,
    memory_gap: bool,
    candidate_cancel: Arc<AtomicBool>,
    log_tx: watch::Sender<backend::LogSubscription>,
    log_setting_task: Option<JoinHandle<()>>,
    palette_task: Option<JoinHandle<()>>,
    close_task: Option<JoinHandle<()>>,
    routing_setting_task: Option<JoinHandle<()>>,
    g_prefix: Option<Instant>,
}

impl Drop for Application {
    fn drop(&mut self) {
        self.candidate_cancel.store(true, Ordering::Release);
        if let Some(t) = &self.candidate_task {
            t.abort();
        }
        if let Some(t) = &self.selection_task {
            t.abort();
        }
        for task in [
            &self.log_setting_task,
            &self.palette_task,
            &self.close_task,
            &self.routing_setting_task,
        ]
        .into_iter()
        .flatten()
        {
            task.abort();
        }
    }
}

impl Application {
    pub fn new(store: Store, options: Options) -> Self {
        let (config, config_error) = match store.load() {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some(e)),
        };
        let (backend_tx, backend_rx) = mpsc::channel(32);
        let (job_tx, job_rx) = mpsc::channel(8);
        let (log_tx, _) = watch::channel(backend::LogSubscription {
            revision: 0,
            level: config.log_level,
        });
        let mut app = Self {
            visible: [true; 3],
            focus: 3,
            left_tab: Tab::Connections,
            right_tab: Tab::Proxy,
            size: (120, 36),
            overlay: None,
            help_scroll: 0,
            notice: config_error.clone().unwrap_or_default(),
            quit: false,
            config,
            config_error,
            target: None,
            target_label: String::new(),
            core: None,
            connected: false,
            connection_error: None,
            traffic: Metric::default(),
            memory: Metric::default(),
            connections: Connections::default(),
            logs: Logs::default(),
            closing_id: None,
            routing: Routing::default(),
            runtime: Runtime::default(),
            query: Query::default(),
            managed: managed::ManagedView::default(),
            history: VecDeque::new(),
            now: Instant::now(),
            session: 0,
            epoch: 0,
            active_profile: None,
            store,
            backend_tx,
            backend_rx,
            job_tx,
            job_rx,
            session_task: None,
            candidate_task: None,
            selection_task: None,
            attempt: 0,
            last_sample: None,
            break_history: false,
            traffic_gap: false,
            memory_gap: false,
            candidate_cancel: Arc::new(AtomicBool::new(false)),
            log_tx,
            log_setting_task: None,
            palette_task: None,
            close_task: None,
            routing_setting_task: None,
            g_prefix: None,
        };
        let managed_root = if options.has_overrides() {
            None
        } else if options.managed {
            Some(
                options
                    .managed_dir
                    .clone()
                    .map(Ok)
                    .unwrap_or_else(crate::managed::default_root),
            )
        } else {
            app.config.managed_root.clone().map(Ok)
        };
        if let Some(root) = managed_root {
            app.overlay = Some(Overlay::Managed(managed::ManagedForm::default()));
            match root {
                Ok(root) => app.enable_managed(root, options.core_binary.clone()),
                Err(e) => app.managed.message = e,
            }
            return app;
        }
        let last = app.config.last().cloned();
        let mut backend = last.as_ref().map(|p| p.backend.clone()).unwrap_or_default();
        if options.has_overrides() {
            if let Some(host) = options.host {
                backend.host = host;
            }
            if let Some(port) = options.port {
                backend.port = port;
            }
            if let Some(scheme) = options.scheme {
                backend.scheme = scheme;
            }
            let explicit_secret = options.secret.is_some();
            if let Some(secret) = options.secret {
                backend.secret = secret;
            }
            match backend.clone().normalized() {
                Ok(mut normalized) => {
                    let same = last
                        .as_ref()
                        .is_some_and(|p| p.backend.same_target(&normalized));
                    if !same && !explicit_secret {
                        normalized.secret.clear();
                        let mut form = Form::new(None, normalized, true);
                        form.error = Some(
                            "Confirm credentials for this temporary backend; Secret may be empty"
                                .into(),
                        );
                        app.overlay = Some(Overlay::Form(form));
                    } else {
                        app.bind(normalized, None, None);
                    }
                }
                Err(error) => {
                    if !explicit_secret {
                        backend.secret.clear();
                    }
                    let mut form = Form::new(None, backend, true);
                    form.error = Some(error);
                    app.overlay = Some(Overlay::Form(form));
                }
            }
        } else if let Some(profile) = last {
            app.bind(profile.backend.clone(), Some(profile), None);
        } else {
            let mut form = Form::new(None, backend, false);
            form.error = app.config_error.clone();
            app.overlay = Some(Overlay::Form(form));
        }
        app
    }

    fn cancel_candidate(&mut self) {
        self.candidate_cancel.store(true, Ordering::Release);
        self.candidate_cancel = Arc::new(AtomicBool::new(false));
        self.attempt += 1;
        if let Some(task) = self.candidate_task.take() {
            task.abort();
        }
    }
    fn bind(&mut self, backend: Backend, profile: Option<Profile>, core: Option<Core>) {
        self.managed.target = false;
        self.managed.active = false;
        self.cancel_close();
        if self.routing.busy.is_some() {
            self.notice="Previous backend action interrupted; outcome unknown; related closure cancelled; no retry".into();
        }
        self.cancel_runtime();
        self.routing = Routing::default();
        if matches!(
            self.overlay,
            Some(Overlay::Connection(_) | Overlay::LogDetail(_) | Overlay::RoutingDetail(_))
        ) {
            self.overlay = None;
        }
        self.session_task = None;
        self.session += 1;
        self.epoch = 0;
        self.target_label = profile
            .as_ref()
            .map(|p| p.label.clone())
            .unwrap_or_else(|| "Temporary".into());
        self.target = Some(backend.clone());
        self.active_profile = profile;
        self.core = None;
        self.connected = false;
        self.connection_error = None;
        self.traffic = Metric::default();
        self.memory = Metric::default();
        self.connections = Connections::default();
        self.logs = Logs::default();
        self.g_prefix = None;
        self.sync_log_level();
        self.history.clear();
        self.break_history = false;
        self.traffic_gap = false;
        self.memory_gap = false;
        self.last_sample = None;
        self.session_task = Some(backend::Session::start(
            backend,
            self.session,
            core,
            self.log_tx.subscribe(),
            self.backend_tx.clone(),
        ));
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        self.size = (width, height);
    }
    pub fn tab(&self) -> Tab {
        if self.focus == 2 {
            self.left_tab
        } else {
            self.right_tab
        }
    }
    pub fn tick(&mut self, now: Instant) {
        self.now = now;
        self.try_core_action();
        self.refresh_routing(false);
        if self
            .last_sample
            .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(1))
        {
            return;
        }
        self.last_sample = Some(now);
        let traffic =
            (self.connected && !self.break_history && !self.traffic_gap && self.traffic.fresh(now))
                .then_some(self.traffic.value)
                .flatten();
        let memory =
            (self.connected && !self.break_history && !self.memory_gap && self.memory.fresh(now))
                .then_some(self.memory.value)
                .flatten();
        self.history.push_back(Sample {
            at: now,
            down: traffic.map(|v| v.down as f64),
            up: traffic.map(|v| v.up as f64),
            memory: memory.map(|v| v.inuse as f64),
        });
        self.break_history = false;
        self.traffic_gap = false;
        self.memory_gap = false;
        while self
            .history
            .front()
            .is_some_and(|s| now.saturating_duration_since(s.at) >= Duration::from_secs(120))
        {
            self.history.pop_front();
        }
    }

    pub async fn next_update(&mut self) {
        tokio::select! {
            Some(event) = self.backend_rx.recv() => self.backend_event(event),
            Some(job) = self.job_rx.recv() => self.job(job),
        }
        self.query_sync();
    }

    pub fn backend_event(&mut self, event: backend::Event) {
        if event.session != self.session || event.epoch < self.epoch {
            return;
        }
        match event.kind {
            Update::Connected(core) => {
                if event.epoch > self.epoch {
                    self.cancel_close();
                    self.routing_disconnected();
                    self.cancel_runtime();
                    self.epoch = event.epoch;
                    self.traffic.connecting(0);
                    self.memory.connecting(0);
                    self.connections.source.connecting(0);
                    self.logs.source.connecting(0);
                }
                self.core = Some(core);
                self.connected = true;
                self.refresh_routing(false);
                self.connection_error = None;
                if matches!(&self.overlay, Some(Overlay::Form(f)) if f.auto_recover && !f.editing) {
                    self.overlay = None;
                }
            }
            Update::Disconnected(error) => {
                self.cancel_close();
                self.routing_disconnected();
                self.cancel_runtime();
                self.epoch = event.epoch;
                self.connected = false;
                self.connection_error = Some(error.to_string());
                self.break_history = true;
                self.traffic.state = SourceState::Stale("Backend disconnected".into());
                self.memory.state = SourceState::Stale("Backend disconnected".into());
                self.connections.source.state = SourceState::Stale("Backend disconnected".into());
                self.logs.source.state = SourceState::Stale("Backend disconnected".into());
                if self.core.is_none() && self.overlay.is_none() {
                    if let Some(backend) = &self.target {
                        let mut form = Form::new(
                            self.active_profile.clone(),
                            backend.clone(),
                            self.active_profile.is_none(),
                        );
                        form.error = Some(error.to_string());
                        form.auto_recover = true;
                        self.overlay = Some(Overlay::Form(form));
                    }
                }
            }
            update if event.epoch == self.epoch && self.connected => match update {
                Update::StreamConnecting(stream, generation) => match stream {
                    Stream::Traffic => self.traffic.connecting(generation),
                    Stream::Memory => self.memory.connecting(generation),
                    Stream::Connections => self.connections.source.connecting(generation),
                    Stream::Logs(filter) if filter == self.log_subscription() => {
                        self.logs.source.connecting(generation)
                    }
                    _ => {}
                },
                Update::StreamReady(Stream::Logs(filter), generation)
                    if filter == self.log_subscription() =>
                {
                    self.logs.source.set(generation, (), Instant::now());
                }
                Update::StreamFailed(stream, generation, error) => match stream {
                    Stream::Traffic => {
                        if generation == self.traffic.generation {
                            self.traffic_gap = true;
                        }
                        self.traffic.failed(generation, error);
                    }
                    Stream::Memory => {
                        if generation == self.memory.generation {
                            self.memory_gap = true;
                        }
                        self.memory.failed(generation, error);
                    }
                    Stream::Connections => self.connections.source.failed(generation, error),
                    Stream::Logs(filter) if filter == self.log_subscription() => {
                        self.logs.source.failed(generation, error)
                    }
                    _ => {}
                },
                Update::Traffic(generation, data, at) => {
                    if generation == self.traffic.generation {
                        if let Some(old) = self.traffic.value {
                            if old.up_total.zip(data.up_total).is_some_and(|(a, b)| b < a)
                                || old
                                    .down_total
                                    .zip(data.down_total)
                                    .is_some_and(|(a, b)| b < a)
                            {
                                self.break_history = true;
                                self.notice = "Core totals reset; history contains a gap".into();
                            }
                        }
                        self.traffic.set(generation, data, at);
                    }
                }
                Update::Memory(generation, data, at) => self.memory.set(generation, data, at),
                Update::Connections(generation, data, at) => {
                    self.connections.update(generation, data, at);
                    if let Some(Overlay::Connection(dialog)) = &mut self.overlay {
                        if self.connections.source.state == SourceState::Live
                            && !self
                                .connections
                                .live
                                .iter()
                                .any(|r| r.data.id == dialog.row.data.id)
                        {
                            dialog.closed = true;
                        }
                    }
                }
                Update::Log(generation, filter, record) if filter == self.log_subscription() => {
                    if self.logs.push(generation, record) {
                        self.notice = "Older logs expired".into();
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn submit(&mut self) {
        if self.managed.busy {
            self.notice = "Wait for the managed operation to finish".into();
            return;
        }
        let Some(Overlay::Form(form)) = &mut self.overlay else {
            return;
        };
        if form.busy {
            return;
        }
        let backend = match form.backend() {
            Ok(b) => b,
            Err(e) => {
                form.error = Some(e);
                return;
            }
        };
        if !form.temporary && form.fields[0].trim().is_empty() {
            form.error = Some("Profile name is required".into());
            return;
        }
        let profile = if form.temporary {
            None
        } else {
            Some(Profile {
                id: form
                    .original
                    .as_ref()
                    .map(|p| p.id.clone())
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                label: form.fields[0].trim().into(),
                backend: backend.clone(),
            })
        };
        form.busy = true;
        form.error = None;
        form.auto_recover = false;
        self.cancel_candidate();
        let attempt = self.attempt;
        let tx = self.job_tx.clone();
        self.candidate_task = Some(tokio::spawn(async move {
            let result = backend::probe(&backend).await;
            let _ = tx
                .send(Job::Probed {
                    attempt,
                    backend,
                    profile,
                    result,
                })
                .await;
        }));
    }

    fn job(&mut self, job: Job) {
        match job {
            Job::Managed {
                serial,
                result,
                connect,
            } => self.managed_result(serial, result, connect),
            Job::PaletteSaved { result } => {
                self.palette_task = None;
                match result {
                    Ok(config) => {
                        self.config = config;
                        self.sync_log_level();
                        self.notice = format!("{} saved", self.config.color_scheme.label());
                        self.open_palette();
                    }
                    Err(error) => {
                        if let Some(Overlay::Palette(form)) = &mut self.overlay {
                            form.busy = false;
                            form.error = Some(error);
                        }
                    }
                }
            }
            Job::Runtime {
                session,
                epoch,
                serial,
                data,
                message,
            } if session == self.session && epoch == self.epoch => {
                self.runtime_result(serial, data, message)
            }
            Job::Routing {
                session,
                epoch,
                job,
            } if session == self.session && epoch == self.epoch && self.connected => {
                self.routing_job(job)
            }
            Job::RoutingSaved { result } => {
                self.routing_setting_task = None;
                match result {
                    Ok(config) => {
                        self.config = config;
                        self.sync_log_level();
                        if let Some(Overlay::RoutingSettings(f)) = &self.overlay {
                            let field = f.field;
                            self.open_routing_settings();
                            if let Some(Overlay::RoutingSettings(f)) = &mut self.overlay {
                                f.field = field;
                            }
                        }
                    }
                    Err(e) => {
                        if let Some(Overlay::RoutingSettings(f)) = &mut self.overlay {
                            f.busy = false;
                            f.error = Some(e)
                        } else {
                            self.notice = e
                        }
                    }
                }
            }
            Job::Closed {
                session,
                epoch,
                id,
                result,
            } if session == self.session && epoch == self.epoch => self.close_result(&id, result),
            Job::LogLevel { result } => {
                self.log_setting_task = None;
                match result {
                    Ok(config) => {
                        self.config = config;
                        self.sync_log_level();
                        if matches!(self.overlay, Some(Overlay::LogSettings(_))) {
                            self.open_log_settings();
                        }
                    }
                    Err(error) => {
                        if let Some(Overlay::LogSettings(form)) = &mut self.overlay {
                            form.busy = false;
                            form.error = Some(error);
                        } else {
                            self.notice = error;
                        }
                    }
                }
            }
            Job::Probed {
                attempt,
                backend,
                profile,
                result,
            } if attempt == self.attempt => {
                let core = match result {
                    Ok(c) => c,
                    Err(e) => {
                        self.form_error(e.to_string());
                        return;
                    }
                };
                if let Some(updated) = &profile {
                    let original = match &self.overlay {
                        Some(Overlay::Form(f)) => f.original.clone(),
                        _ => return,
                    };
                    let change = Change::Upsert {
                        original,
                        updated: (updated.clone()).into(),
                        previous_last: self.config.last_profile.clone(),
                    };
                    let store = self.store.clone();
                    let tx = self.job_tx.clone();
                    let cancelled = self.candidate_cancel.clone();
                    let validated = backend.clone();
                    let candidate = Candidate {
                        backend,
                        profile,
                        core,
                    };
                    self.candidate_task = Some(tokio::spawn(async move {
                        let result = tokio::task::spawn_blocking(move || {
                            store.save_guarded(change, Some(&validated), &cancelled)
                        })
                        .await
                        .unwrap_or_else(|_| {
                            Err("Configuration save failed; draft preserved".into())
                        });
                        let _ = tx
                            .send(Job::Saved {
                                attempt,
                                candidate,
                                result,
                            })
                            .await;
                    }));
                } else {
                    self.overlay = None;
                    self.bind(backend, None, Some(core));
                }
            }
            Job::Saved {
                attempt,
                candidate,
                result,
            } if attempt == self.attempt => match result {
                Ok(config) => {
                    // Concurrent changes to untouched fields must also be reflected in the bound backend.
                    let saved = candidate
                        .profile
                        .as_ref()
                        .and_then(|p| config.profiles.iter().find(|v| v.id == p.id))
                        .cloned();
                    let backend = saved
                        .as_ref()
                        .map(|p| p.backend.clone())
                        .unwrap_or(candidate.backend);
                    let ready = saved
                        .as_ref()
                        .filter(|p| {
                            candidate
                                .profile
                                .as_ref()
                                .is_some_and(|c| c.backend == p.backend)
                        })
                        .map(|_| candidate.core);
                    self.config = config;
                    self.config_error = None;
                    self.overlay = None;
                    self.bind(backend, saved, ready);
                }
                Err(error) => self.form_error(error),
            },
            Job::Selected { result } => match result {
                Ok(config) => {
                    self.config = config;
                    self.sync_log_level();
                }
                Err(e) => self.notice = format!("Backend selected; last target was not saved: {e}"),
            },
            _ => {}
        }
    }
    fn form_error(&mut self, error: String) {
        if let Some(Overlay::Form(form)) = &mut self.overlay {
            form.busy = false;
            form.error = Some(error);
        }
    }

    fn profiles(&mut self) {
        self.cancel_candidate();
        // Reopen against the latest configuration so a reported conflict is recoverable.
        match self.store.load() {
            Ok(config) => {
                self.config = config;
                self.config_error = None;
                self.sync_log_level();
            }
            Err(error) => {
                self.notice = error.clone();
                self.config_error = Some(error);
            }
        }
        self.overlay = Some(Overlay::Profiles(0));
    }
    fn select_profile(&mut self, index: usize) {
        if self.managed.busy {
            self.notice = "Wait for the managed operation to finish".into();
            return;
        }
        let Some(profile) = self.config.profiles.get(index).cloned() else {
            return;
        };
        self.cancel_candidate();
        self.overlay = None;
        self.bind(profile.backend.clone(), Some(profile.clone()), None);
        // Selection changes immediately; persistence failures do not roll back the active target.
        let change = Change::Select {
            original: self.config.last_profile.clone(),
            id: profile.id,
        };
        let store = self.store.clone();
        let tx = self.job_tx.clone();
        self.selection_task = Some(tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || store.save(change))
                .await
                .unwrap_or_else(|_| Err("Could not save last target".into()));
            let _ = tx.send(Job::Selected { result }).await;
        }));
    }

    fn settings(&mut self) {
        self.settings_tab(0);
    }
    pub fn key(&mut self, mut key: KeyEvent) {
        if key.modifiers.contains(M::CONTROL) && key.code == K::Char('c') {
            self.quit = true;
            return;
        }
        if self.size.0 < 80 || self.size.1 < 24 {
            let editing = self.query.editing
                || matches!(&self.overlay, Some(Overlay::Form(f)) if f.editing)
                || matches!(&self.overlay, Some(Overlay::RoutingSettings(f)) if f.editing)
                || matches!(&self.overlay, Some(Overlay::Runtime(f)) if f.editing)
                || matches!(&self.overlay, Some(Overlay::Managed(f)) if f.edit.is_some());
            match shortcut_code(key.code) {
                K::Esc => {}
                K::Char('q') if !editing => {}
                _ => return,
            }
        }
        if matches!(&self.overlay, Some(Overlay::Managed(f)) if f.edit.is_some()) {
            self.managed_key(key);
            return;
        }
        if self.query.editing {
            self.query_key(key);
            return;
        }
        self.query_sync();
        if let Some(Overlay::Form(form)) = &mut self.overlay {
            if form.editing {
                form.input(key);
                return;
            }
        }
        if matches!(&self.overlay, Some(Overlay::RoutingSettings(f)) if f.editing) {
            self.routing_settings_key(key);
            return;
        }
        if matches!(&self.overlay, Some(Overlay::Runtime(f)) if f.editing) {
            self.runtime_key(key);
            return;
        }
        key.code = shortcut_code(key.code);
        if key.modifiers.contains(M::CONTROL) {
            key.code = match key.code {
                K::Char('d') => K::PageDown,
                K::Char('u') => K::PageUp,
                _ => return,
            };
        } else if matches!(key.code, K::PageDown | K::PageUp) {
            return;
        }
        if self.overlay.is_some() && key.code == K::Char('q') {
            key.code = K::Esc;
        }
        if matches!(&self.overlay, Some(Overlay::Managed(f)) if f.confirm.is_some()) {
            self.managed_key(key);
            return;
        }
        if matches!(&self.overlay, Some(Overlay::Runtime(f)) if f.confirm) {
            self.runtime_key(key);
            return;
        }
        if self.query_key(key) {
            return;
        }
        if let Some(tab) = self.overlay.as_ref().and_then(Overlay::settings_tab) {
            let next = match key.code {
                K::Left | K::Char('h') => {
                    Some((tab + settings::TABS.len() - 1) % settings::TABS.len())
                }
                K::Right | K::Char('l') => Some((tab + 1) % settings::TABS.len()),
                _ => None,
            };
            if let Some(next) = next {
                self.settings_tab(next);
                return;
            }
        }
        if key.code == K::Char('?') && !self.settings_busy() {
            self.help_scroll = 0;
            self.overlay = Some(Overlay::Help);
            return;
        }
        if key.code == K::Char('q') {
            self.quit = true;
            return;
        }
        if key.code == K::Char(',') {
            if self.settings_busy() {
                return;
            }
            if matches!(&self.overlay, Some(Overlay::RoutingSettings(f)) if f.busy) {
                return;
            }
            if matches!(&self.overlay, Some(Overlay::LogSettings(form)) if form.busy) {
                return;
            }
            self.settings();
            return;
        }
        if key.code != K::Char('g') {
            self.g_prefix = None;
        }
        if matches!(&self.overlay, Some(Overlay::Form(form)) if form.busy && form.field < 5 && key.code == K::Enter)
        {
            self.cancel_candidate();
            if let Some(Overlay::Form(form)) = &mut self.overlay {
                form.busy = false;
            }
        }
        let scroll_limit = if matches!(
            self.overlay,
            Some(Overlay::Connection(_) | Overlay::LogDetail(_) | Overlay::RoutingDetail(_))
        ) {
            self.detail_scroll_limit()
        } else {
            0
        };
        match &mut self.overlay {
            Some(Overlay::Managed(_)) => self.managed_key(key),
            Some(Overlay::Palette(_)) => self.palette_key(key.code),
            Some(Overlay::Runtime(_)) => self.runtime_key(key),
            Some(Overlay::Form(form)) => match key.code {
                K::Esc => {
                    self.cancel_candidate();
                    self.overlay = None;
                }
                K::Tab | K::Down | K::Char('j') => form.field = (form.field + 1) % 6,
                K::BackTab | K::Up | K::Char('k') => form.field = (form.field + 5) % 6,
                K::Enter if form.field < 5 => form.edit(),
                K::Enter | K::Char(' ') if form.field == 5 => self.submit(),
                _ => {}
            },
            Some(Overlay::Profiles(index)) => match key.code {
                K::Esc => self.overlay = None,
                K::Down | K::Char('j') => {
                    *index = (*index + 1).min(self.config.profiles.len().saturating_sub(1))
                }
                K::Up | K::Char('k') => *index = index.saturating_sub(1),
                K::Char('n') => {
                    self.overlay = Some(Overlay::Form(Form::new(None, Backend::default(), false)))
                }
                K::Char('e') => {
                    if let Some(p) = self.config.profiles.get(*index).cloned() {
                        self.overlay =
                            Some(Overlay::Form(Form::new(Some(p.clone()), p.backend, false)));
                    }
                }
                K::Enter | K::Char(' ') => {
                    let i = *index;
                    self.select_profile(i);
                }
                _ => {}
            },
            Some(Overlay::RoutingSettings(_)) => self.routing_settings_key(key),
            Some(Overlay::ProxyProviders) => self.proxy_providers_key(key.code),
            Some(Overlay::RoutingDetail(detail)) => match key.code {
                K::Esc => {
                    self.overlay = if detail.providers_back {
                        Some(Overlay::ProxyProviders)
                    } else {
                        None
                    }
                }
                K::Char('j') | K::Down => {
                    detail.scroll = detail.scroll.saturating_add(1).min(scroll_limit)
                }
                K::Char('k') | K::Up => detail.scroll = detail.scroll.saturating_sub(1),
                K::PageDown => detail.scroll = detail.scroll.saturating_add(10).min(scroll_limit),
                K::PageUp => detail.scroll = detail.scroll.saturating_sub(10),
                K::Home => detail.scroll = 0,
                K::End | K::Char('G') => detail.scroll = scroll_limit,
                _ => {}
            },
            Some(Overlay::Help) => match key.code {
                K::Esc => self.overlay = None,
                K::Char('j') | K::Down => self.help_scroll = (self.help_scroll + 1).min(55),
                K::Char('k') | K::Up => self.help_scroll = self.help_scroll.saturating_sub(1),
                K::PageDown => self.help_scroll = (self.help_scroll + 10).min(55),
                K::PageUp => self.help_scroll = self.help_scroll.saturating_sub(10),
                _ => {}
            },
            Some(Overlay::Connection(dialog)) => match key.code {
                K::Esc => self.overlay = None,
                K::Left | K::Char('h') => dialog.yes = true,
                K::Right | K::Char('l') => dialog.yes = false,
                K::Char('j') | K::Down => {
                    dialog.scroll = dialog.scroll.saturating_add(1).min(scroll_limit)
                }
                K::Char('k') | K::Up => dialog.scroll = dialog.scroll.saturating_sub(1),
                K::PageDown => dialog.scroll = dialog.scroll.saturating_add(10).min(scroll_limit),
                K::PageUp => dialog.scroll = dialog.scroll.saturating_sub(10),
                K::Home | K::Char('g') => dialog.scroll = 0,
                K::End | K::Char('G') => dialog.scroll = scroll_limit,
                K::Enter | K::Char(' ') if dialog.yes => self.close_selected(),
                K::Enter | K::Char(' ') => self.overlay = None,
                _ => {}
            },
            Some(Overlay::LogDetail(detail)) => match key.code {
                K::Esc => self.overlay = None,
                K::Char('j') | K::Down => {
                    detail.scroll = detail.scroll.saturating_add(1).min(scroll_limit)
                }
                K::Char('k') | K::Up => detail.scroll = detail.scroll.saturating_sub(1),
                K::PageDown => detail.scroll = detail.scroll.saturating_add(10).min(scroll_limit),
                K::PageUp => detail.scroll = detail.scroll.saturating_sub(10),
                K::Home | K::Char('g') => detail.scroll = 0,
                K::End | K::Char('G') => detail.scroll = scroll_limit,
                _ => {}
            },
            Some(Overlay::LogSettings(form)) => match key.code {
                K::Esc if !form.busy => self.overlay = None,
                K::Down | K::Char('j') | K::Tab if !form.busy => {
                    form.index = (form.index + 1).min(4)
                }
                K::Up | K::Char('k') | K::BackTab if !form.busy => {
                    form.index = form.index.saturating_sub(1)
                }
                K::Enter | K::Char(' ') => self.save_log_level(),
                _ => {}
            },
            None => match key.code {
                K::Char(c @ '1'..='3') => self.toggle(c as usize - '1' as usize),
                K::Esc => {
                    if self.visible[2] && self.right_tab == Tab::Proxy && self.routing.expanded {
                        self.routing_back();
                    } else {
                        self.quit = true;
                    }
                }
                K::Char('c') => self.open_tab(Tab::Connections),
                K::Char('o') => self.open_tab(Tab::Logs),
                K::Char('p') => self.open_tab(Tab::Proxy),
                K::Char('r') => self.open_tab(Tab::Rules),
                K::Char('[' | ']') | K::Tab | K::BackTab => {
                    self.focus = match (self.visible[1], self.visible[2]) {
                        (true, true) => {
                            if self.focus == 2 {
                                3
                            } else {
                                2
                            }
                        }
                        (true, false) => 2,
                        (false, true) => 3,
                        _ => 0,
                    };
                }
                _ => {
                    if self.focus == 3 {
                        self.routing_key(key.code)
                    } else {
                        self.activity_key(key.code)
                    }
                }
            },
        }
    }
    fn toggle(&mut self, index: usize) {
        self.g_prefix = None;
        self.visible[index] = !self.visible[index];
        if self.focus > 0 && !self.visible[self.focus as usize - 1] || self.focus == 0 {
            self.focus = if self.visible[2] {
                3
            } else if self.visible[1] {
                2
            } else {
                0
            };
        }
    }
    fn open_tab(&mut self, tab: Tab) {
        self.g_prefix = None;
        match tab {
            Tab::Connections | Tab::Logs => {
                self.left_tab = tab;
                self.focus = 2;
                self.visible[1] = true;
            }
            _ => {
                self.right_tab = tab;
                self.focus = 3;
                self.visible[2] = true;
            }
        }
    }
    pub fn mouse(&mut self, mouse: MouseEvent, hits: &[(Rect, Hit)]) {
        if self.query.editing {
            return;
        }
        self.query_sync();
        if self.size.0 < 80 || self.size.1 < 24 {
            return;
        }
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            if self.overlay.is_none() {
                let panel = hits.iter().find_map(|(area, hit)| {
                    if area.contains((mouse.column, mouse.row).into()) {
                        if let Hit::Focus(focus) = hit {
                            return Some(*focus);
                        }
                    }
                    None
                });
                if !matches!(panel, Some(2 | 3)) {
                    return;
                }
                self.focus = panel.unwrap();
            }
            self.key(KeyEvent::new(
                if mouse.kind == MouseEventKind::ScrollUp {
                    K::Up
                } else {
                    K::Down
                },
                M::NONE,
            ));
            return;
        }
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return;
        }
        let Some((_, hit)) = hits
            .iter()
            .rev()
            .find(|(area, _)| area.contains((mouse.column, mouse.row).into()))
        else {
            return;
        };
        if matches!(*hit, Hit::FormField(_))
            && matches!(&self.overlay, Some(Overlay::Form(form)) if form.busy)
        {
            self.cancel_candidate();
            if let Some(Overlay::Form(form)) = &mut self.overlay {
                form.busy = false;
            }
        }
        match hit.clone() {
            Hit::ManagedRow(index) => {
                if let Some(Overlay::Managed(f)) = &mut self.overlay {
                    if f.edit.is_none() && f.confirm.is_none() {
                        f.index = index;
                    }
                }
            }
            Hit::ManagedInput(index) => {
                if let Some(Overlay::Managed(f)) = &mut self.overlay {
                    if let Some(edit) = &mut f.edit {
                        edit.field = index;
                        edit.cursor = edit.fields[index].len();
                    }
                }
            }
            Hit::Palette(index) => {
                if let Some(Overlay::Palette(form)) = &mut self.overlay {
                    if !form.busy {
                        form.index = index;
                    }
                }
            }
            Hit::Setting(index)
                if self
                    .overlay
                    .as_ref()
                    .and_then(Overlay::settings_tab)
                    .is_some() =>
            {
                self.settings_tab(index)
            }
            Hit::RuntimeField(field) => {
                if let Some(Overlay::Runtime(f)) = &mut self.overlay {
                    if !f.editing && !f.confirm && !self.runtime.busy {
                        f.field = field;
                    }
                }
            }
            Hit::ProxyGroup(name) if self.overlay.is_none() => {
                self.focus = 3;
                self.routing.choose_group(name);
            }
            Hit::ProxyMember(name) if self.overlay.is_none() => {
                self.focus = 3;
                self.routing.member = Some(name);
            }
            Hit::RuleRow(index) if self.overlay.is_none() => {
                self.focus = 3;
                self.routing.rules_column = 1;
                self.routing.rule = index;
            }
            Hit::ProviderRow { proxy: false, name } if self.overlay.is_none() => {
                self.focus = 3;
                self.routing.rules_column = 0;
                self.routing.rule_provider = Some(name);
            }
            Hit::ProviderRow { proxy: true, name }
                if matches!(self.overlay, Some(Overlay::ProxyProviders)) =>
            {
                self.routing.proxy_provider = Some(name);
            }
            Hit::RoutingField(field) => {
                if let Some(Overlay::RoutingSettings(f)) = &mut self.overlay {
                    if !f.busy && !f.editing {
                        f.field = field;
                        self.routing_settings_key(KeyEvent::new(K::Enter, M::NONE));
                    }
                }
            }
            Hit::FormField(field) => {
                if let Some(Overlay::Form(form)) = &mut self.overlay {
                    form.editing = false;
                    form.field = field;
                    if field < 5 {
                        form.edit();
                    }
                }
            }
            Hit::Connect => self.submit(),
            Hit::Profile(index) => {
                if let Some(Overlay::Profiles(selected)) = &mut self.overlay {
                    *selected = index;
                }
            }
            Hit::ConnectionRow(id) if self.overlay.is_none() => {
                if let Some(index) = self.connections.rows().iter().position(|r| r.data.id == id) {
                    self.focus = 2;
                    self.connections.select(index);
                }
            }
            Hit::LogRow(id) if self.overlay.is_none() => {
                if let Some(index) = self.logs.entries.iter().position(|r| r.id == id) {
                    self.focus = 2;
                    self.logs.select(index);
                }
            }
            Hit::CloseChoice(yes) => {
                if let Some(Overlay::Connection(dialog)) = &mut self.overlay {
                    dialog.yes = yes;
                    self.key(KeyEvent::new(K::Enter, M::NONE));
                }
            }
            Hit::LogLevel(index) => {
                if let Some(Overlay::LogSettings(form)) = &mut self.overlay {
                    if !form.busy {
                        form.index = index;
                    }
                }
            }
            Hit::Toggle(index) if self.overlay.is_none() => self.toggle(index),
            Hit::Focus(focus) if self.overlay.is_none() => {
                self.focus = focus;
            }
            Hit::Tab(tab) if self.overlay.is_none() => self.open_tab(tab),
            _ => {}
        }
        self.query_sync();
    }
}

// Normalize shortcuts only; text fields retain the user's original Unicode.
fn shortcut_code(code: K) -> K {
    match code {
        K::Char(c @ '\u{ff01}'..='\u{ff5e}') => K::Char(char::from_u32(c as u32 - 0xfee0).unwrap()),
        K::Char('。') => K::Char('.'),
        K::Char('【' | '「') => K::Char('['),
        K::Char('】' | '」') => K::Char(']'),
        K::Char('、') => K::Char('/'),
        K::Char('　') => K::Char(' '),
        other => other,
    }
}
