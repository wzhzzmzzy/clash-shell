pub mod routing;
pub mod settings;
use crate::config::{Backend, LogLevel};
use futures_util::{SinkExt, StreamExt};
use reqwest::{header, Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::time::Duration;
use tokio::{
    sync::{mpsc, watch},
    task::{JoinHandle, JoinSet},
    time::{self, Instant},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{self, client::IntoClientRequest, protocol::WebSocketConfig, Message},
};

// Provider catalogs include repeated nodes and delay histories across groups.
const MAX_HTTP_RESPONSE: usize = 16 * 1024 * 1024;
const MAX_WS_MESSAGE: usize = 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Deserialize)]
pub struct Core {
    pub version: String,
    #[serde(default)]
    pub meta: Option<bool>,
    #[serde(skip)]
    pub mode: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Traffic {
    pub up: u64,
    pub down: u64,
    #[serde(rename = "upTotal")]
    pub up_total: Option<u64>,
    #[serde(rename = "downTotal")]
    pub down_total: Option<u64>,
}
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Memory {
    pub inuse: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Connection {
    pub id: String,
    pub metadata: Map<String, Value>,
    pub upload: Option<u64>,
    pub download: Option<u64>,
    pub start: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
impl Connection {
    pub fn host(&self) -> &str {
        ["host", "sniffHost", "destinationIP"]
            .into_iter()
            .find_map(|key| self.metadata.get(key)?.as_str().filter(|s| !s.is_empty()))
            .unwrap_or("—")
    }
}
fn connections(value: Value) -> Result<Vec<Connection>, Failure> {
    let rows = value.get("connections").ok_or(Failure::InvalidData)?;
    let rows: Vec<Connection> = if rows.is_null() {
        Vec::new()
    } else {
        serde_json::from_value(rows.clone()).map_err(|_| Failure::InvalidData)?
    };
    let mut ids = std::collections::HashSet::new();
    if rows.iter().any(|c| {
        c.id.is_empty()
            || matches!(c.id.as_str(), "." | "..")
            || c.id.chars().any(char::is_control)
            || !ids.insert(&c.id)
    }) {
        return Err(Failure::InvalidData);
    }
    Ok(rows)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogSubscription {
    pub revision: u64,
    pub level: LogLevel,
}
#[derive(Clone, Debug)]
pub struct LogRecord {
    pub level: LogLevel,
    pub message: String,
    pub time: String,
    pub received: Instant,
}
// Escape terminal controls, preserving line breaks for the scrollable detail view.
pub fn display_text(value: &str, secret: &str) -> String {
    let value = if secret.is_empty() {
        value.to_owned()
    } else {
        value.replace(secret, "[redacted]")
    };
    value
        .chars()
        .flat_map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Traffic,
    Memory,
    Connections,
    Logs(LogSubscription),
}
impl Stream {
    pub fn path(self) -> &'static str {
        match self {
            Self::Traffic => "/traffic",
            Self::Memory => "/memory",
            Self::Connections => "/connections",
            Self::Logs(_) => "/logs",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Authentication,
    Permission,
    Unsupported,
    Redirect,
    Timeout,
    Transport,
    InvalidData,
    Http(u16),
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authentication => f.write_str("Authentication failed (401); check Secret"),
            Self::Permission => f.write_str("Permission denied (403)"),
            Self::Unsupported => f.write_str("Unsupported endpoint (404/405)"),
            Self::Redirect => f.write_str("Redirect rejected; enter the backend address directly"),
            Self::Timeout => f.write_str("Request timed out"),
            Self::Transport => f.write_str("Connection or TLS handshake failed"),
            Self::InvalidData => f.write_str("Invalid or oversized backend response"),
            Self::Http(code) => write!(f, "Backend returned HTTP {code}"),
        }
    }
}
fn status_failure(status: StatusCode) -> Failure {
    match status.as_u16() {
        401 => Failure::Authentication,
        403 => Failure::Permission,
        404 | 405 => Failure::Unsupported,
        300..=399 => Failure::Redirect,
        code => Failure::Http(code),
    }
}
fn http_failure(e: reqwest::Error) -> Failure {
    if e.is_timeout() {
        Failure::Timeout
    } else {
        Failure::Transport
    }
}

#[derive(Debug)]
pub struct Event {
    pub session: u64,
    pub epoch: u64,
    pub kind: Update,
}
#[derive(Debug)]
pub enum Update {
    Connected(Core),
    Disconnected(Failure),
    StreamConnecting(Stream, u64),
    StreamReady(Stream, u64),
    StreamFailed(Stream, u64, Failure),
    Traffic(u64, Traffic, Instant),
    Memory(u64, Memory, Instant),
    Connections(u64, Vec<Connection>, Instant),
    Log(u64, LogSubscription, LogRecord),
}

pub struct Session {
    task: JoinHandle<()>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Session {
    pub fn start(
        backend: Backend,
        session: u64,
        ready: Option<Core>,
        logs: watch::Receiver<LogSubscription>,
        tx: mpsc::Sender<Event>,
    ) -> Self {
        Self {
            task: tokio::spawn(run_session(backend, session, ready, logs, tx)),
        }
    }
}

fn client(backend: &Backend) -> Result<Client, Failure> {
    let mut headers = header::HeaderMap::new();
    if let Some(secret) = backend
        .authorization()
        .map_err(|_| Failure::Authentication)?
    {
        headers.insert(header::AUTHORIZATION, secret);
    }
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(READ_TIMEOUT)
        .default_headers(headers)
        .build()
        .map_err(|_| Failure::Transport)
}

async fn get(client: &Client, backend: &Backend, path: &str) -> Result<serde_json::Value, Failure> {
    let url = backend.url(path, false).map_err(|_| Failure::InvalidData)?;
    let response = client.get(url).send().await.map_err(http_failure)?;
    let data = body(response).await?;
    serde_json::from_slice(&data).map_err(|_| Failure::InvalidData)
}
async fn body(mut response: reqwest::Response) -> Result<Vec<u8>, Failure> {
    if !response.status().is_success() {
        return Err(status_failure(response.status()));
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(http_failure)? {
        if data.len().saturating_add(chunk.len()) > MAX_HTTP_RESPONSE {
            return Err(Failure::InvalidData);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

#[derive(Debug)]
pub enum CloseResult {
    Closed,
    AlreadyClosed,
    StillOpen,
    Rejected(Failure),
    Unknown(Failure),
    SyncFailed(Failure),
}
pub async fn close_connection(backend: &Backend, id: &str) -> CloseResult {
    let client = match client(backend) {
        Ok(c) => c,
        Err(e) => return CloseResult::Rejected(e),
    };
    close_connections(&client, backend, &[id.to_owned()])
        .await
        .remove(0)
}

pub(super) async fn close_connections(
    client: &Client,
    backend: &Backend,
    ids: &[String],
) -> Vec<CloseResult> {
    use futures_util::{stream, StreamExt};
    let read = || async { connections(get(client, backend, "/connections").await?) };
    let active = match read().await {
        Ok(rows) => rows
            .into_iter()
            .map(|c| c.id)
            .collect::<std::collections::HashSet<_>>(),
        Err(e) => {
            return ids
                .iter()
                .map(|_| CloseResult::Rejected(e.clone()))
                .collect()
        }
    };
    let results: Vec<_> = stream::iter(ids.iter().cloned().map(|id| {
        let active = &active;
        async move {
            if !active.contains(&id) {
                return CloseResult::AlreadyClosed;
            }
            match delete_connection(client, backend, &id).await {
                Ok(()) => CloseResult::Closed,
                Err(error)
                    if matches!(
                        error,
                        Failure::Timeout | Failure::Transport | Failure::InvalidData
                    ) =>
                {
                    CloseResult::Unknown(error)
                }
                Err(error) => CloseResult::Rejected(error),
            }
        }
    }))
    .buffered(5)
    .collect()
    .await;
    if !results.iter().any(|r| matches!(r, CloseResult::Closed)) {
        return results;
    }
    let after = read().await.map(|rows| {
        rows.into_iter()
            .map(|c| c.id)
            .collect::<std::collections::HashSet<_>>()
    });
    results
        .into_iter()
        .zip(ids)
        .map(|(result, id)| {
            if !matches!(result, CloseResult::Closed) {
                return result;
            }
            match &after {
                Ok(ids) if ids.contains(id) => CloseResult::StillOpen,
                Ok(_) => CloseResult::Closed,
                Err(error) => CloseResult::SyncFailed(error.clone()),
            }
        })
        .collect()
}

async fn delete_connection(client: &Client, backend: &Backend, id: &str) -> Result<(), Failure> {
    let mut url = backend
        .url("/connections", false)
        .map_err(|_| Failure::InvalidData)?;
    url.path_segments_mut()
        .map_err(|_| Failure::InvalidData)?
        .push(id);
    let response = client
        .delete(url)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(http_failure)?;
    body(response).await.map(|_| ())
}

async fn probe_with(client: &Client, backend: &Backend) -> Result<Core, Failure> {
    let (version, config) = tokio::try_join!(
        get(client, backend, "/version"),
        get(client, backend, "/configs")
    )?;
    let mut core: Core = serde_json::from_value(version).map_err(|_| Failure::InvalidData)?;
    if core.version.is_empty() || core.version.chars().any(char::is_control) || !config.is_object()
    {
        return Err(Failure::InvalidData);
    }
    // A compatibility core must not silently be presented as mihomo.
    if core.meta == Some(false) {
        return Err(Failure::Unsupported);
    }
    core.mode = config
        .get("mode")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    if core
        .mode
        .as_ref()
        .is_some_and(|mode| mode.chars().any(char::is_control))
    {
        return Err(Failure::InvalidData);
    }
    Ok(core)
}

pub async fn probe(backend: &Backend) -> Result<Core, Failure> {
    probe_with(&client(backend)?, backend).await
}

async fn emit(tx: &mpsc::Sender<Event>, session: u64, epoch: u64, kind: Update) -> bool {
    tx.send(Event {
        session,
        epoch,
        kind,
    })
    .await
    .is_ok()
}

async fn run_session(
    backend: Backend,
    session: u64,
    mut ready: Option<Core>,
    logs: watch::Receiver<LogSubscription>,
    tx: mpsc::Sender<Event>,
) {
    let client = match client(&backend) {
        Ok(c) => c,
        Err(e) => {
            emit(&tx, session, 0, Update::Disconnected(e)).await;
            return;
        }
    };
    let mut delay = Duration::from_secs(1);
    let mut epoch = 0;
    loop {
        epoch += 1;
        let result = match ready.take() {
            Some(core) => Ok(core),
            None => probe_with(&client, &backend).await,
        };
        match result {
            Ok(core) => {
                if !emit(&tx, session, epoch, Update::Connected(core)).await {
                    return;
                }
                delay = Duration::from_secs(1);
                // JoinSet drops abort subscriptions when this session is cancelled.
                let mut streams = JoinSet::new();
                for stream in [Stream::Traffic, Stream::Memory, Stream::Connections] {
                    streams.spawn(run_stream(
                        backend.clone(),
                        session,
                        epoch,
                        stream,
                        tx.clone(),
                    ));
                }
                streams.spawn(run_logs(
                    backend.clone(),
                    session,
                    epoch,
                    logs.clone(),
                    tx.clone(),
                ));
                loop {
                    time::sleep(Duration::from_secs(5)).await;
                    match probe_with(&client, &backend).await {
                        Ok(core) => {
                            if !emit(&tx, session, epoch, Update::Connected(core)).await {
                                return;
                            }
                        }
                        Err(error) => {
                            streams.abort_all();
                            if !emit(&tx, session, epoch, Update::Disconnected(error)).await {
                                return;
                            }
                            break;
                        }
                    }
                }
            }
            Err(error) => {
                if !emit(&tx, session, epoch, Update::Disconnected(error)).await {
                    return;
                }
            }
        }
        time::sleep(delay).await;
        delay = (delay.mul_f64(1.5)).min(Duration::from_secs(30));
    }
}

async fn run_logs(
    backend: Backend,
    session: u64,
    epoch: u64,
    mut subscription: watch::Receiver<LogSubscription>,
    tx: mpsc::Sender<Event>,
) {
    loop {
        let stream = Stream::Logs(*subscription.borrow_and_update());
        tokio::select! {
            _ = run_stream(backend.clone(), session, epoch, stream, tx.clone()) => {
                if subscription.changed().await.is_err() { return; }
            },
            changed = subscription.changed() => if changed.is_err() { return; },
        }
    }
}

async fn run_stream(
    backend: Backend,
    session: u64,
    epoch: u64,
    stream: Stream,
    tx: mpsc::Sender<Event>,
) {
    let mut generation = 0;
    let mut delay = Duration::from_secs(1);
    loop {
        generation += 1;
        if !emit(
            &tx,
            session,
            epoch,
            Update::StreamConnecting(stream, generation),
        )
        .await
        {
            return;
        }
        let result = consume_stream(&backend, session, epoch, stream, generation, &tx).await;
        let (failure, received) = match result {
            Ok(()) => return,
            Err(e) => e,
        };
        let unsupported = failure == Failure::Unsupported;
        if !emit(
            &tx,
            session,
            epoch,
            Update::StreamFailed(stream, generation, failure),
        )
        .await
        {
            return;
        }
        if unsupported {
            return;
        }
        if received {
            delay = Duration::from_secs(1);
        }
        time::sleep(delay).await;
        delay = delay.mul_f64(1.5).min(Duration::from_secs(30));
    }
}

async fn consume_stream(
    backend: &Backend,
    session: u64,
    epoch: u64,
    stream: Stream,
    generation: u64,
    tx: &mpsc::Sender<Event>,
) -> Result<(), (Failure, bool)> {
    let mut url = backend
        .url(stream.path(), true)
        .map_err(|_| (Failure::InvalidData, false))?;
    if let Stream::Logs(filter) = stream {
        url.query_pairs_mut()
            .append_pair("level", filter.level.as_str());
    }
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| (Failure::InvalidData, false))?;
    if let Some(secret) = backend
        .authorization()
        .map_err(|_| (Failure::Authentication, false))?
    {
        request.headers_mut().insert(header::AUTHORIZATION, secret);
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_WS_MESSAGE))
        .max_frame_size(Some(MAX_WS_MESSAGE));
    let (mut ws, _) = time::timeout(
        CONNECT_TIMEOUT,
        connect_async_with_config(request, Some(config), false),
    )
    .await
    .map_err(|_| (Failure::Timeout, false))?
    .map_err(|e| (ws_failure(e), false))?;
    if !emit(tx, session, epoch, Update::StreamReady(stream, generation)).await {
        return Ok(());
    }
    let mut received = false;
    let mut deadline = Instant::now() + IDLE_TIMEOUT;
    loop {
        let next = if matches!(stream, Stream::Logs(_)) {
            ws.next().await
        } else {
            time::timeout_at(deadline, ws.next())
                .await
                .map_err(|_| (Failure::Timeout, received))?
        };
        let message = next
            .ok_or((Failure::Transport, received))?
            .map_err(|e| (ws_failure(e), received))?;
        let payload = match message {
            Message::Text(text) => text.as_bytes().to_vec(),
            Message::Binary(data) => data.to_vec(),
            Message::Ping(data) => {
                time::timeout(CONNECT_TIMEOUT, ws.send(Message::Pong(data)))
                    .await
                    .map_err(|_| (Failure::Timeout, received))?
                    .map_err(|e| (ws_failure(e), received))?;
                continue;
            }
            Message::Close(_) => return Err((Failure::Transport, received)),
            _ => continue,
        };
        let now = Instant::now();
        let update = match stream {
            Stream::Traffic => Update::Traffic(
                generation,
                serde_json::from_slice(&payload).map_err(|_| (Failure::InvalidData, received))?,
                now,
            ),
            Stream::Memory => Update::Memory(
                generation,
                serde_json::from_slice(&payload).map_err(|_| (Failure::InvalidData, received))?,
                now,
            ),
            Stream::Connections => Update::Connections(
                generation,
                connections(
                    serde_json::from_slice(&payload)
                        .map_err(|_| (Failure::InvalidData, received))?,
                )
                .map_err(|e| (e, received))?,
                now,
            ),
            Stream::Logs(filter) => {
                #[derive(Deserialize)]
                struct Message {
                    r#type: String,
                    payload: String,
                }
                let log: Message = serde_json::from_slice(&payload)
                    .map_err(|_| (Failure::InvalidData, received))?;
                let level: LogLevel =
                    serde_json::from_value(Value::String(log.r#type.to_ascii_lowercase()))
                        .map_err(|_| (Failure::InvalidData, received))?;
                if level < filter.level || level == LogLevel::Silent {
                    continue;
                }
                Update::Log(
                    generation,
                    filter,
                    LogRecord {
                        level,
                        message: display_text(&log.payload, &backend.secret),
                        time: chrono::Local::now().format("%H:%M:%S").to_string(),
                        received: now,
                    },
                )
            }
        };
        received = true;
        deadline = now + IDLE_TIMEOUT;
        if !emit(tx, session, epoch, update).await {
            return Ok(());
        }
    }
}
fn ws_failure(error: tungstenite::Error) -> Failure {
    match error {
        tungstenite::Error::Http(response) => status_failure(response.status()),
        tungstenite::Error::Capacity(_) | tungstenite::Error::Utf8(_) => Failure::InvalidData,
        _ => Failure::Transport,
    }
}
