use super::*;
use crate::backend::settings::{self as api, Kind, ACTIONS, CORE, TUN};
use crate::config::ColorScheme;
use serde_json::Value;

pub const TABS: &[&str] = &[
    "Core",
    "TUN",
    "Tests",
    "Logs",
    "Providers",
    "Backends",
    "Actions",
    "Palette",
    "Managed",
];
pub struct PaletteForm {
    pub index: usize,
    pub original: ColorScheme,
    pub busy: bool,
    pub error: Option<String>,
}
#[derive(Default)]
pub struct Runtime {
    pub data: Option<Value>,
    pub busy: bool,
    pub writing: bool,
    pub pending_action: Option<usize>,
    pub status: String,
    serial: u64,
    task: Option<JoinHandle<()>>,
}
impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}
#[derive(Default)]
pub struct RuntimeForm {
    pub tab: usize,
    pub field: usize,
    pub editing: bool,
    pub input: String,
    pub cursor: usize,
    pub confirm: bool,
    pub yes: bool,
}
impl RuntimeForm {
    pub fn fields(&self) -> &'static [api::Field] {
        if self.tab == 1 {
            TUN
        } else {
            CORE
        }
    }
}
impl Overlay {
    pub fn settings_tab(&self) -> Option<usize> {
        match self {
            Self::Runtime(f) => Some(f.tab),
            Self::RoutingSettings(_) => Some(2),
            Self::LogSettings(_) => Some(3),
            Self::ProxyProviders => Some(4),
            Self::Profiles(_) => Some(5),
            Self::Palette(_) => Some(7),
            Self::Managed(_) => Some(8),
            _ => None,
        }
    }
}
impl Application {
    pub(super) fn settings_busy(&self) -> bool {
        if matches!(&self.overlay, Some(Overlay::Managed(f)) if f.edit.is_some() || f.confirm.is_some())
        {
            return true;
        }
        matches!(&self.overlay, Some(Overlay::RoutingSettings(f)) if f.busy || f.editing)
            || matches!(&self.overlay, Some(Overlay::LogSettings(f)) if f.busy)
            || matches!(&self.overlay, Some(Overlay::Runtime(f)) if f.editing || f.confirm)
            || matches!(&self.overlay, Some(Overlay::Palette(f)) if f.busy)
    }
    pub(super) fn settings_tab(&mut self, tab: usize) {
        if self.settings_busy() {
            return;
        }
        match tab {
            0 | 1 | 6 => {
                self.overlay = Some(Overlay::Runtime(RuntimeForm {
                    tab,
                    ..Default::default()
                }));
                if tab != 6 {
                    self.refresh_runtime();
                }
            }
            2 => self.open_routing_settings(),
            3 => self.open_log_settings(),
            4 => {
                self.overlay = Some(Overlay::ProxyProviders);
                self.refresh_routing(true);
            }
            5 => self.profiles(),
            7 => self.open_palette(),
            8 => self.open_managed(),
            _ => {}
        }
        self.query_sync();
    }
    pub fn color_scheme(&self) -> ColorScheme {
        match &self.overlay {
            Some(Overlay::Palette(form)) => ColorScheme::ALL[form.index],
            _ => self.config.color_scheme,
        }
    }
    pub(super) fn open_palette(&mut self) {
        let error = match self.store.load() {
            Ok(config) => {
                self.config = config;
                self.sync_log_level();
                None
            }
            Err(error) => Some(error),
        };
        self.overlay = Some(Overlay::Palette(PaletteForm {
            index: ColorScheme::ALL
                .iter()
                .position(|s| *s == self.config.color_scheme)
                .unwrap_or(0),
            original: self.config.color_scheme,
            busy: false,
            error,
        }));
    }
    pub(super) fn palette_key(&mut self, key: K) {
        let Some(Overlay::Palette(form)) = &mut self.overlay else {
            return;
        };
        if form.busy {
            return;
        }
        match key {
            K::Esc => self.overlay = None,
            K::Down | K::Char('j') | K::Tab => {
                form.index = (form.index + 1).min(ColorScheme::ALL.len() - 1)
            }
            K::Up | K::Char('k') | K::BackTab => form.index = form.index.saturating_sub(1),
            K::Enter | K::Char(' ') => {
                let change = Change::ColorScheme {
                    original: form.original,
                    updated: ColorScheme::ALL[form.index],
                };
                form.busy = true;
                form.error = None;
                let store = self.store.clone();
                let tx = self.job_tx.clone();
                self.palette_task = Some(tokio::spawn(async move {
                    let result = tokio::task::spawn_blocking(move || store.save(change))
                        .await
                        .unwrap_or_else(|_| Err("Could not save color scheme".into()));
                    let _ = tx.send(Job::PaletteSaved { result }).await;
                }));
            }
            _ => {}
        }
    }
    pub(super) fn cancel_runtime(&mut self) {
        if let Some(task) = self.runtime.task.take() {
            task.abort();
        }
        self.runtime.serial += 1;
        self.runtime.status = if self.runtime.writing {
            "Backend changed/disconnected; outcome unknown; no retry".into()
        } else {
            "Disconnected; refresh after reconnecting".into()
        };
        self.runtime.busy = false;
        self.runtime.writing = false;
        self.runtime.pending_action = None;
        self.runtime.data = None;
        if let Some(Overlay::Runtime(f)) = &mut self.overlay {
            f.editing = false;
            f.confirm = false;
        }
    }
    fn runtime_start(
        &mut self,
        writing: bool,
    ) -> Option<(Backend, u64, u64, u64, mpsc::Sender<Job>)> {
        if self.runtime.busy || self.managed.busy {
            return None;
        }
        if !self.connected {
            self.runtime.status = "Backend disconnected".into();
            return None;
        }
        if writing && self.routing.busy.is_some() {
            self.runtime.status = "Wait for the current routing action".into();
            return None;
        }
        let b = self.target.clone()?;
        self.runtime.serial += 1;
        self.runtime.busy = true;
        self.runtime.writing = writing;
        self.runtime.status = if writing { "Applying…" } else { "Loading…" }.into();
        Some((
            b,
            self.session,
            self.epoch,
            self.runtime.serial,
            self.job_tx.clone(),
        ))
    }
    pub(super) fn refresh_runtime(&mut self) {
        let managed = self.managed.target;
        let Some((b, session, epoch, serial, tx)) = self.runtime_start(false) else {
            return;
        };
        self.runtime.task = Some(tokio::spawn(async move {
            let (data, message) = match api::fetch(&b).await {
                Ok(data) => (
                    Some(data),
                    if managed {
                        "Persistent · Saved to managed configuration"
                    } else {
                        "Runtime only · Changes may reset on core reload"
                    }
                    .into(),
                ),
                Err(e) => (None, e),
            };
            let _ = tx
                .send(Job::Runtime {
                    session,
                    epoch,
                    serial,
                    data,
                    message,
                })
                .await;
        }));
    }
    pub(super) fn runtime_result(&mut self, serial: u64, data: Option<Value>, message: String) {
        if serial != self.runtime.serial {
            return;
        }
        self.runtime.busy = false;
        self.runtime.writing = false;
        self.runtime.task = None;
        if let Some(data) = data {
            if let Some(core) = &mut self.core {
                core.mode = data.get("mode").and_then(Value::as_str).map(str::to_owned);
            }
            self.runtime.data = Some(data);
        }
        self.notice = message.clone();
        self.runtime.status = message;
        self.refresh_routing(true);
    }
    fn save_runtime(&mut self) {
        let Some(Overlay::Runtime(f)) = &mut self.overlay else {
            return;
        };
        let field = f.fields()[f.field];
        let value = match field.parse(&f.input) {
            Ok(v) => v,
            Err(e) => {
                self.runtime.status = e;
                return;
            }
        };
        let Some(expected) = self
            .runtime
            .data
            .as_ref()
            .and_then(|d| d.pointer(field.path))
            .cloned()
        else {
            return;
        };
        f.editing = false;
        let Some((b, session, epoch, serial, tx)) = self.runtime_start(true) else {
            return;
        };
        let managed = self
            .managed
            .target
            .then(|| self.managed.client.clone())
            .flatten();
        self.runtime.task = Some(tokio::spawn(async move {
            let (data, message) = if let Some(client) = managed {
                let message = match client
                    .request(crate::managed::Command::Setting {
                        path: field.path.into(),
                        expected,
                        value,
                    })
                    .await
                {
                    Ok(reply) => reply.error.unwrap_or(reply.status.message),
                    Err(e) => e,
                };
                (api::fetch(&b).await.ok(), message)
            } else {
                api::patch(&b, field, expected, value).await
            };
            let _ = tx
                .send(Job::Runtime {
                    session,
                    epoch,
                    serial,
                    data,
                    message,
                })
                .await;
        }));
    }
    fn run_core_action(&mut self, index: usize) {
        if self.managed.target {
            if index == 0 || index == 7 {
                self.managed_command(
                    if index == 0 {
                        crate::managed::Command::Reload
                    } else {
                        crate::managed::Command::Restart
                    },
                    true,
                );
                return;
            }
            if (4..=6).contains(&index) {
                self.runtime.status = "Managed executable is not overwritten; stop it and choose an updated binary in Managed".into();
                return;
            }
        }
        if !self.connected || self.runtime.busy {
            return;
        }
        self.routing.cancel_tests();
        self.runtime.pending_action = Some(index);
        self.runtime.busy = true;
        self.runtime.writing = true;
        self.runtime.status = "Waiting for active backend actions to finish…".into();
        self.try_core_action();
    }
    pub(super) fn try_core_action(&mut self) {
        if self.routing.busy.is_some() || self.closing_id.is_some() {
            return;
        }
        let Some(index) = self.runtime.pending_action.take() else {
            return;
        };
        self.runtime.busy = false;
        self.runtime.writing = false;
        let Some((b, session, epoch, serial, tx)) = self.runtime_start(true) else {
            return;
        };
        self.routing_disconnected();
        self.runtime.task = Some(tokio::spawn(async move {
            let message = api::action(&b, index).await;
            let data = api::fetch(&b).await.ok();
            let message = if data.is_none() {
                format!("{message}; waiting for core state; refresh after reconnecting")
            } else {
                message
            };
            let _ = tx
                .send(Job::Runtime {
                    session,
                    epoch,
                    serial,
                    data,
                    message,
                })
                .await;
        }));
    }
    pub(super) fn runtime_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Runtime(f)) = &mut self.overlay else {
            return;
        };
        if f.confirm {
            match key.code {
                K::Esc => f.confirm = false,
                K::Left | K::Char('h') => f.yes = true,
                K::Right | K::Char('l') => f.yes = false,
                K::Enter | K::Char(' ') => {
                    let run = f.yes;
                    let index = f.field;
                    f.confirm = false;
                    if run {
                        self.run_core_action(index);
                    }
                }
                _ => {}
            }
            return;
        }
        if f.editing {
            let field = f.fields()[f.field];
            match key.code {
                K::Esc => f.editing = false,
                K::Enter => self.save_runtime(),
                code => {
                    let choices = match field.kind {
                        Kind::Toggle => Some(&["false", "true"][..]),
                        Kind::Choice(c) => Some(c),
                        _ => None,
                    };
                    if let Some(choices) = choices {
                        let index = choices
                            .iter()
                            .position(|c| c.eq_ignore_ascii_case(&f.input))
                            .unwrap_or(0);
                        let next = match code {
                            K::Right | K::Down | K::Char('l' | 'j' | ' ') => {
                                Some((index + 1) % choices.len())
                            }
                            K::Left | K::Up | K::Char('h' | 'k') => {
                                Some((index + choices.len() - 1) % choices.len())
                            }
                            _ => None,
                        };
                        if let Some(next) = next {
                            f.input = choices[next].into();
                        }
                    } else {
                        super::edit_text(&mut f.input, &mut f.cursor, key);
                    }
                }
            }
            return;
        }
        let count = if f.tab == 6 {
            ACTIONS.len()
        } else {
            f.fields().len()
        };
        match key.code {
            K::Esc => self.overlay = None,
            K::Down | K::Char('j') | K::Tab => f.field = (f.field + 1) % count,
            K::Up | K::Char('k') | K::BackTab => f.field = (f.field + count - 1) % count,
            K::Char('r') if f.tab != 6 => self.refresh_runtime(),
            K::Enter | K::Char(' ') if !self.runtime.busy && self.connected => {
                if f.tab == 6 {
                    f.confirm = true;
                    f.yes = false;
                    return;
                }
                let field = f.fields()[f.field];
                if let Some(value) = self
                    .runtime
                    .data
                    .as_ref()
                    .and_then(|d| d.pointer(field.path))
                    .filter(|v| !v.is_null())
                {
                    f.input = api::value_text(value);
                    f.cursor = f.input.len();
                    f.editing = true;
                } else {
                    self.runtime.status = "Not exposed by this core".into();
                }
            }
            _ => {}
        }
    }
}
