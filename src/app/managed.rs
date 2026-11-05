use super::*;
use crate::managed::{self, Client, Command, Reply, Source, Status};

#[derive(Default)]
pub struct ManagedView {
    pub active: bool,
    pub target: bool,
    pub root: PathBuf,
    pub status: Option<Status>,
    pub message: String,
    pub busy: bool,
    pub client: Option<Client>,
    serial: u64,
    task: Option<JoinHandle<()>>,
}
impl Drop for ManagedView {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
#[derive(Default)]
pub struct BackendForm {
    pub index: usize,
    pub edit: Option<ManagedEdit>,
    pub confirm: Option<Command>,
    pub yes: bool,
}
pub struct ManagedEdit {
    pub kind: usize, // 1 binary, 4 file, 5 subscription
    pub fields: [String; 2],
    pub field: usize,
    pub cursor: usize,
}
pub(super) type ManagedResult = Result<(Client, Reply, Option<Config>), String>;
impl Application {
    pub fn backend_rows(&self) -> Vec<String> {
        if !self.managed.active {
            let mut rows = vec![
                "Mode                  External · ↵ use Managed".into(),
                "Add connection".into(),
            ];
            rows.extend(self.config.profiles.iter().map(|p| {
                format!(
                    "{} {}  {}",
                    if self.active_profile.as_ref().is_some_and(|a| a.id == p.id) {
                        "✓"
                    } else {
                        " "
                    },
                    p.label,
                    p.backend.address()
                )
            }));
            return rows;
        }
        let mut rows = vec![
            "Mode                  Managed · ↵ return to External".into(),
            format!(
                "Core executable       {}",
                self.managed
                    .status
                    .as_ref()
                    .map_or("mihomo", |s| s.binary.as_str())
            ),
            "Start / connect managed core".into(),
            "Stop managed core".into(),
            "Import configuration file".into(),
            "Subscribe configuration URL".into(),
            format!(
                "Start at login        {}",
                self.managed
                    .status
                    .as_ref()
                    .and_then(|s| s.autostart)
                    .map_or("Unavailable", |on| if on { "On" } else { "Off" })
            ),
        ];
        if let Some(status) = &self.managed.status {
            rows.extend(status.profiles.iter().map(|p| {
                format!(
                    "{} {} · {}",
                    if status.current.as_ref() == Some(&p.id) {
                        "✓"
                    } else {
                        " "
                    },
                    p.name,
                    if p.subscription {
                        "Subscription"
                    } else {
                        "Local file"
                    }
                )
            }));
        }
        rows
    }
    pub(super) fn open_backend(&mut self) {
        self.cancel_candidate();
        if !self.managed.active {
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
        }
        if self.managed.root.as_os_str().is_empty() {
            self.managed.root = managed::default_root().unwrap_or_default();
        }
        self.overlay = Some(Overlay::Backend(BackendForm::default()));
        if self.managed.active && !self.managed.busy {
            if self.managed.client.is_some() {
                self.managed_command(Command::Status, false);
            } else {
                self.enable_managed(self.managed.root.clone(), None);
            }
        }
    }
    pub(super) fn enable_managed(&mut self, root: PathBuf, binary: Option<String>) {
        if self.managed.busy {
            return;
        }
        let executable = match std::env::current_exe() {
            Ok(p) => p,
            Err(_) => {
                self.managed.message = "Cannot locate this executable".into();
                return;
            }
        };
        self.managed.busy = true;
        self.managed.serial += 1;
        self.managed.root = root.clone();
        self.managed.message = "Connecting managed controller…".into();
        let serial = self.managed.serial;
        let store = self.store.clone();
        let previous = self.config.managed_root.clone();
        let tx = self.job_tx.clone();
        self.managed.task = Some(tokio::spawn(async move {
            let result = async {
                let (client, mut status) = Client::connect(root, &executable).await?;
                if let Some(path) = binary {
                    let reply = client.request(Command::Binary { path }).await?;
                    if let Some(e) = reply.error {
                        return Err(e);
                    }
                    status = reply.status;
                }
                let updated = Some(client.root().to_owned());
                let config = tokio::task::spawn_blocking(move || {
                    store.save(Change::Managed {
                        original: previous,
                        updated,
                    })
                })
                .await
                .map_err(|_| "Could not save managed mode")??;
                Ok((
                    client,
                    Reply {
                        status,
                        error: None,
                    },
                    Some(config),
                ))
            }
            .await;
            let _ = tx
                .send(Job::Managed {
                    serial,
                    result,
                    connect: true,
                })
                .await;
        }));
    }
    pub(super) fn managed_command(&mut self, command: Command, connect: bool) {
        if self.managed.busy
            || self.runtime.writing
            || self.routing.busy.is_some()
            || self.closing_id.is_some()
        {
            self.managed.message = "Wait for the current operation to finish".into();
            return;
        }
        let Some(client) = self.managed.client.clone() else {
            self.managed.message = "Enable Managed mode first".into();
            return;
        };
        self.managed.busy = true;
        self.managed.serial += 1;
        let serial = self.managed.serial;
        let tx = self.job_tx.clone();
        self.managed.message = "Working…".into();
        self.managed.task = Some(tokio::spawn(async move {
            let result = client
                .request(command)
                .await
                .map(|reply| (client, reply, None));
            let _ = tx
                .send(Job::Managed {
                    serial,
                    result,
                    connect,
                })
                .await;
        }));
    }
    pub(super) fn managed_result(&mut self, serial: u64, result: ManagedResult, connect: bool) {
        if serial != self.managed.serial {
            return;
        }
        self.managed.busy = false;
        self.managed.task = None;
        match result {
            Err(error) => {
                self.managed.client = None;
                self.managed.message = error.clone();
                self.notice = error;
            }
            Ok((client, reply, config)) => {
                if let Some(config) = config {
                    self.config = config;
                    self.managed.active = true;
                }
                self.managed.root = client.root().to_owned();
                self.managed.client = Some(client);
                self.managed.message = reply.error.unwrap_or_else(|| reply.status.message.clone());
                let backend = reply.status.backend.clone();
                let inspect_startup = connect
                    && reply.status.autostart.is_none()
                    && reply.status.autostart_error.is_none()
                    && matches!(self.overlay, Some(Overlay::Backend(_)));
                self.managed.status = Some(reply.status);
                self.notice = self.managed.message.clone();
                if self.managed.active && connect {
                    if let Some(backend) = backend {
                        if !self.managed.target || self.target.as_ref() != Some(&backend) {
                            self.bind(backend, None, None);
                        }
                        self.managed.active = true;
                        self.managed.target = true;
                        self.target_label = "Managed".into();
                    } else {
                        self.unbind();
                    }
                }
                if inspect_startup {
                    self.managed_command(Command::Status, false);
                }
            }
        }
    }
    fn external_mode(&mut self) {
        if self.managed.busy {
            return;
        }
        self.managed.active = false;
        self.managed.target = false;
        self.managed.serial += 1;
        let previous = self.config.managed_root.clone();
        self.config.managed_root = None;
        let store = self.store.clone();
        let tx = self.job_tx.clone();
        self.selection_task = Some(tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                store.save(Change::Managed {
                    original: previous,
                    updated: None,
                })
            })
            .await
            .unwrap_or_else(|_| Err("Could not save external mode".into()));
            let _ = tx.send(Job::Selected { result }).await;
        }));
        if let Some(profile) = self.config.last().cloned() {
            self.bind(profile.backend.clone(), Some(profile), None);
        } else {
            self.unbind();
        }
        self.managed.message =
            "External mode · a running managed core continues until explicitly stopped".into();
    }
    pub(super) fn backend_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Backend(form)) = &mut self.overlay else {
            return;
        };
        if let Some(edit) = &mut form.edit {
            match key.code {
                K::Esc => {
                    form.edit = None;
                }
                K::Tab | K::BackTab if edit.kind != 1 => {
                    edit.field = 1 - edit.field;
                    edit.cursor = edit.fields[edit.field].len();
                }
                K::Enter => {
                    let command = if edit.kind == 1 {
                        Command::Binary {
                            path: edit.fields[0].clone(),
                        }
                    } else {
                        Command::Import {
                            name: edit.fields[0].clone(),
                            source: if edit.kind == 4 {
                                Source::File(absolute_file(&edit.fields[1]))
                            } else {
                                Source::Url(edit.fields[1].clone())
                            },
                        }
                    };
                    form.edit = None;
                    self.managed_command(command, false);
                }
                _ => super::edit_text(&mut edit.fields[edit.field], &mut edit.cursor, key),
            }
            return;
        }
        if let Some(command) = &form.confirm {
            match key.code {
                K::Esc => form.confirm = None,
                K::Left | K::Char('h') => form.yes = true,
                K::Right | K::Char('l') => form.yes = false,
                K::Enter | K::Char(' ') => {
                    let command = command.clone();
                    let yes = form.yes;
                    form.confirm = None;
                    if yes {
                        self.managed_command(command, true);
                    }
                }
                _ => {}
            }
            return;
        }
        if key.code == K::Esc {
            self.overlay = None;
            return;
        }
        if self.managed.busy {
            return;
        }
        let index = form.index;
        if !self.managed.active {
            let profile = index
                .checked_sub(2)
                .and_then(|i| self.config.profiles.get(i))
                .cloned();
            match key.code {
                K::Char('n') => {
                    self.overlay = Some(Overlay::Form(Form::new(None, Backend::default(), false)))
                }
                K::Char('e') => {
                    if let Some(p) = profile {
                        self.overlay =
                            Some(Overlay::Form(Form::new(Some(p.clone()), p.backend, false)));
                    }
                }
                K::Enter | K::Char(' ') => match index {
                    0 => self.enable_managed(self.managed.root.clone(), None),
                    1 => {
                        self.overlay =
                            Some(Overlay::Form(Form::new(None, Backend::default(), false)))
                    }
                    _ => self.select_profile(index - 2),
                },
                _ => {}
            }
            return;
        }
        let profile = self
            .managed
            .status
            .as_ref()
            .and_then(|s| index.checked_sub(7).and_then(|i| s.profiles.get(i)))
            .cloned();
        match key.code {
            K::Char('u') => {
                if let Some(p) = profile {
                    self.managed_command(Command::Refresh { id: p.id }, true);
                }
            }
            K::Char('d') => {
                if let Some(p) = profile {
                    form.confirm = Some(Command::Remove { id: p.id });
                    form.yes = false;
                }
            }
            K::Char('r') => self.managed_command(Command::Status, true),
            K::Enter | K::Char(' ') => match index {
                0 => self.external_mode(),
                1 | 4 | 5 => {
                    let value = if index == 1 {
                        self.managed
                            .status
                            .as_ref()
                            .map(|s| s.binary.clone())
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let cursor = value.len();
                    form.edit = Some(ManagedEdit {
                        kind: index,
                        fields: [value, String::new()],
                        field: 0,
                        cursor,
                    });
                }
                2 => self.managed_command(Command::Start, true),
                3 => {
                    form.confirm = Some(Command::Stop);
                    form.yes = false;
                }
                6 => {
                    if let Some(on) = self.managed.status.as_ref().and_then(|s| s.autostart) {
                        self.managed_command(Command::Autostart { enabled: !on }, false);
                    } else {
                        self.managed.message = self.managed.status.as_ref().and_then(|s| s.autostart_error.clone())
                            .unwrap_or_else(|| "Restart the managed controller after upgrading to configure login startup".into());
                    }
                }
                _ => {
                    if let Some(p) = profile {
                        self.managed_command(Command::Activate { id: p.id }, true);
                    }
                }
            },
            _ => {}
        }
    }
}

fn absolute_file(value: &str) -> PathBuf {
    let path = PathBuf::from(value.trim());
    if let Some(rest) = value.trim().strip_prefix("~/") {
        if let Some(dirs) = directories::BaseDirs::new() {
            return dirs.home_dir().join(rest);
        }
    }
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}
