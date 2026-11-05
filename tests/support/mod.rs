#![allow(dead_code)]
pub mod routing;
use axum::{
    body::{Body, Bytes},
    extract::{
        ws::{Message, WebSocketUpgrade},
        OriginalUri, Path as RequestPath, Query, State,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
    Json, Router,
};
use clash_shell::{
    app::{Application, Options},
    config::{Backend, Store},
    ui,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures_util::StreamExt;
use ratatui::{backend::TestBackend, Terminal};
use std::{
    convert::Infallible,
    net::SocketAddr,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU16, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{broadcast, Notify},
    task::JoinHandle,
};

#[derive(Clone, Debug)]
pub enum Frame {
    Text(String),
    Close,
}
pub struct Data {
    pub routing: Mutex<routing::RoutingData>,
    pub secret: String,
    pub requests: Mutex<Vec<(String, Option<String>)>>,
    pub changed: Notify,
    pub action_release: Notify,
    pub traffic: broadcast::Sender<Frame>,
    pub memory: broadcast::Sender<Frame>,
    pub initial_traffic: Mutex<String>,
    pub initial_memory: Mutex<String>,
    pub version_status: AtomicU16,
    pub version_text: Mutex<String>,
    pub mode_text: Mutex<String>,
    pub core_config: Mutex<serde_json::Value>,
    pub core_writes: Mutex<Vec<(String, serde_json::Value)>>,
    pub patch_status: AtomicU16,
    pub ignore_patch: AtomicBool,
    pub stall_patch: AtomicBool,
    pub memory_status: AtomicU16,
    pub stall_version: AtomicBool,
    pub connections: broadcast::Sender<Frame>,
    pub logs: broadcast::Sender<Frame>,
    pub snapshot: Mutex<serde_json::Value>,
    pub connections_status: AtomicU16,
    pub logs_status: AtomicU16,
    pub close_status: AtomicU16,
    pub close_responses: Mutex<std::collections::HashMap<String, u16>>,
    pub fail_connections_after_close: AtomicBool,
    pub stall_close: AtomicBool,
    pub deleted: Mutex<Vec<String>>,
    pub log_levels: Mutex<Vec<String>>,
}
impl Data {
    pub fn set_connections(&self, rows: Vec<serde_json::Value>) {
        let snapshot = serde_json::json!({"connections":rows});
        *self.snapshot.lock().unwrap() = snapshot.clone();
        let _ = self.connections.send(Frame::Text(snapshot.to_string()));
    }
    pub fn log(&self, level: &str, message: &str) {
        let _ = self.logs.send(Frame::Text(
            serde_json::json!({"type":level,"payload":message}).to_string(),
        ));
    }
    pub async fn requested(&self, path: &str) {
        loop {
            let notified = self.changed.notified();
            if self.requests.lock().unwrap().iter().any(|(p, _)| p == path) {
                return;
            }
            notified.await;
        }
    }
}
pub struct Fake {
    pub backend: Backend,
    pub data: Arc<Data>,
    pub address: SocketAddr,
    task: Option<JoinHandle<()>>,
}
impl Fake {
    pub async fn start(secret: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let data = Arc::new(Data {
            routing: Mutex::new(routing::RoutingData::default()),
            secret: secret.into(),
            requests: Mutex::new(Vec::new()),
            changed: Notify::new(),
            action_release: Notify::new(),
            traffic: broadcast::channel(16).0,
            memory: broadcast::channel(16).0,
            initial_traffic: Mutex::new(
                r#"{"up":2048,"down":4096,"upTotal":777,"downTotal":888,"unknown":"ignored"}"#
                    .into(),
            ),
            initial_memory: Mutex::new(r#"{"inuse":33554432,"oslimit":0}"#.into()),
            version_status: AtomicU16::new(200),
            version_text: Mutex::new("test-core".into()),
            mode_text: Mutex::new("rule".into()),
            core_config: Mutex::new(
                serde_json::json!({"mode":"rule", "mixed-port":0, "port":0, "socks-port":0, "allow-lan":false, "log-level":"info", "ipv6":false, "bind-address":"*", "tun":{"enable":true,"stack":"system","device":"utun99","auto-route":true}, "interface-name":""}),
            ),
            core_writes: Mutex::new(Vec::new()),
            patch_status: AtomicU16::new(204),
            ignore_patch: AtomicBool::new(false),
            stall_patch: AtomicBool::new(false),
            memory_status: AtomicU16::new(200),
            stall_version: AtomicBool::new(false),
            connections: broadcast::channel(64).0,
            logs: broadcast::channel(4096).0,
            snapshot: Mutex::new(serde_json::json!({"connections":[]})),
            connections_status: AtomicU16::new(200),
            logs_status: AtomicU16::new(200),
            close_status: AtomicU16::new(204),
            close_responses: Mutex::new(std::collections::HashMap::new()),
            fail_connections_after_close: AtomicBool::new(false),
            stall_close: AtomicBool::new(false),
            deleted: Mutex::new(Vec::new()),
            log_levels: Mutex::new(Vec::new()),
        });
        let task = Some(serve(listener, data.clone()));
        Self {
            backend: Backend {
                host: address.ip().to_string(),
                port: address.port(),
                secret: secret.into(),
                ..Backend::default()
            },
            data,
            address,
            task,
        }
    }
    pub async fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
        let _ = self.data.traffic.send(Frame::Close);
        let _ = self.data.memory.send(Frame::Close);
        let _ = self.data.connections.send(Frame::Close);
        let _ = self.data.logs.send(Frame::Close);
    }
    pub async fn restart(&mut self) {
        let listener = TcpListener::bind(self.address).await.unwrap();
        self.task = Some(serve(listener, self.data.clone()));
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let _ = self.data.traffic.send(Frame::Close);
        let _ = self.data.memory.send(Frame::Close);
        let _ = self.data.connections.send(Frame::Close);
        let _ = self.data.logs.send(Frame::Close);
    }
}
fn serve(listener: TcpListener, data: Arc<Data>) -> JoinHandle<()> {
    let router = Router::new()
        .route("/proxies", get(routing::handle))
        .route(
            "/proxies/{name}",
            get(routing::handle)
                .put(routing::handle)
                .delete(routing::handle),
        )
        .route("/proxies/{name}/delay", get(routing::handle))
        .route("/providers/proxies", get(routing::handle))
        .route(
            "/providers/proxies/{provider}",
            get(routing::handle).put(routing::handle),
        )
        .route(
            "/providers/proxies/{provider}/healthcheck",
            get(routing::handle),
        )
        .route(
            "/providers/proxies/{provider}/{name}/healthcheck",
            get(routing::handle),
        )
        .route("/rules", get(routing::handle))
        .route("/rules/disable", axum::routing::patch(routing::handle))
        .route("/providers/rules", get(routing::handle))
        .route(
            "/providers/rules/{provider}",
            axum::routing::put(routing::handle),
        )
        .route("/version", get(version))
        .route("/configs", get(configs).patch(core_write).put(core_write))
        .route("/restart", axum::routing::post(core_write))
        .route("/upgrade", axum::routing::post(core_write))
        .route("/upgrade/geo", axum::routing::post(core_write))
        .route("/upgrade/ui", axum::routing::post(core_write))
        .route("/cache/fakeip/flush", axum::routing::post(core_write))
        .route("/traffic", get(traffic))
        .route("/memory", get(memory))
        .route("/connections", get(connections))
        .route("/connections/{id}", delete(close_connection))
        .route("/logs", get(logs))
        .with_state(data);
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    })
}
fn guard(data: &Data, headers: &HeaderMap, path: &str) -> Result<(), (StatusCode, String)> {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    data.requests
        .lock()
        .unwrap()
        .push((path.into(), auth.clone()));
    data.changed.notify_waiters();
    let expected = if data.secret.is_empty() {
        None
    } else {
        Some(format!("Bearer {}", data.secret))
    };
    if auth != expected {
        return Err((
            StatusCode::UNAUTHORIZED,
            format!("server error echoes {}", data.secret),
        ));
    }
    Ok(())
}
async fn version(State(data): State<Arc<Data>>, headers: HeaderMap) -> Response {
    if let Err(response) = guard(&data, &headers, "/version") {
        return response.into_response();
    }
    let code = data.version_status.load(Ordering::SeqCst);
    if code != 200 {
        return StatusCode::from_u16(code).unwrap().into_response();
    }
    if data.stall_version.load(Ordering::SeqCst) {
        let stream =
            futures_util::stream::once(async { Ok::<_, Infallible>(Bytes::from_static(b"{")) })
                .chain(futures_util::stream::pending());
        return Response::new(Body::from_stream(stream));
    }
    Json(serde_json::json!({"meta":true,"version":*data.version_text.lock().unwrap()}))
        .into_response()
}
async fn configs(State(data): State<Arc<Data>>, headers: HeaderMap) -> Response {
    if let Err(response) = guard(&data, &headers, "/configs") {
        return response.into_response();
    }
    let mut value = data.core_config.lock().unwrap().clone();
    value["mode"] = serde_json::json!(*data.mode_text.lock().unwrap());
    Json(value).into_response()
}
async fn traffic(
    State(data): State<Arc<Data>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(response) = guard(&data, &headers, "/traffic") {
        return response.into_response();
    }
    stream(data, false, ws)
}
async fn memory(
    State(data): State<Arc<Data>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(response) = guard(&data, &headers, "/memory") {
        return response.into_response();
    }
    let code = data.memory_status.load(Ordering::SeqCst);
    if code != 200 {
        return StatusCode::from_u16(code).unwrap().into_response();
    }
    stream(data, true, ws)
}
fn stream(data: Arc<Data>, memory: bool, ws: WebSocketUpgrade) -> Response {
    let rx = if memory {
        data.memory.subscribe()
    } else {
        data.traffic.subscribe()
    };
    let initial = if memory {
        data.initial_memory.lock().unwrap().clone()
    } else {
        data.initial_traffic.lock().unwrap().clone()
    };
    stream_frames(rx, Some(initial), ws)
}
fn stream_frames(
    mut rx: broadcast::Receiver<Frame>,
    initial: Option<String>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |mut socket|async move {
        if let Some(initial) = initial { if socket.send(Message::Text(initial.into())).await.is_err(){return;} }
        loop {tokio::select!{
            frame=rx.recv()=>match frame {
                Ok(Frame::Text(text))=>if socket.send(Message::Text(text.into())).await.is_err(){break;},
                _=>{let _=socket.send(Message::Close(None)).await;break;}
            },
            incoming=socket.next()=>match incoming {None|Some(Err(_))|Some(Ok(Message::Close(_)))=>break,_=>{}}
        }}
    }).into_response()
}

async fn connections(
    State(data): State<Arc<Data>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    if let Err(e) = guard(&data, &headers, "/connections") {
        return e.into_response();
    }
    let code = data.connections_status.load(Ordering::SeqCst);
    if code != 200 {
        return StatusCode::from_u16(code).unwrap().into_response();
    }
    let snapshot = data.snapshot.lock().unwrap().clone();
    if let Ok(ws) = ws {
        stream_frames(data.connections.subscribe(), Some(snapshot.to_string()), ws)
    } else {
        Json(snapshot).into_response()
    }
}
async fn logs(
    State(data): State<Arc<Data>>,
    headers: HeaderMap,
    Query(query): Query<std::collections::HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(e) = guard(&data, &headers, "/logs") {
        return e.into_response();
    }
    data.log_levels
        .lock()
        .unwrap()
        .push(query.get("level").cloned().unwrap_or_default());
    let code = data.logs_status.load(Ordering::SeqCst);
    if code != 200 {
        return StatusCode::from_u16(code).unwrap().into_response();
    }
    stream_frames(data.logs.subscribe(), None, ws)
}
async fn close_connection(
    State(data): State<Arc<Data>>,
    headers: HeaderMap,
    RequestPath(id): RequestPath<String>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    if let Err(e) = guard(&data, &headers, &format!("DELETE {}", uri.path())) {
        return e.into_response();
    }
    data.deleted.lock().unwrap().push(id.clone());
    let code = data
        .close_responses
        .lock()
        .unwrap()
        .get(&id)
        .copied()
        .unwrap_or_else(|| data.close_status.load(Ordering::SeqCst));
    if code == 204 {
        let snapshot = {
            let mut snapshot = data.snapshot.lock().unwrap();
            if let Some(rows) = snapshot["connections"].as_array_mut() {
                rows.retain(|c| c["id"].as_str() != Some(&id));
            }
            snapshot.clone()
        };
        let _ = data.connections.send(Frame::Text(snapshot.to_string()));
    }
    if data.stall_close.load(Ordering::SeqCst) {
        std::future::pending::<()>().await;
    }
    if data.fail_connections_after_close.load(Ordering::SeqCst) {
        data.connections_status.store(503, Ordering::SeqCst);
    }
    (StatusCode::from_u16(code).unwrap(), "untrusted server body").into_response()
}

pub fn app(path: &Path, backend: &Backend) -> Application {
    Application::new(
        Store::new(path.to_path_buf()),
        Options {
            host: Some(backend.host.clone()),
            port: Some(backend.port),
            scheme: Some(backend.scheme.clone()),
            secret: Some(backend.secret.clone()),
            config: None,
            ..Options::default()
        },
    )
}
pub fn press(app: &mut Application, key: KeyCode) {
    app.key(KeyEvent::new(key, KeyModifiers::NONE));
}
pub fn text(app: &mut Application, value: &str) {
    for c in value.chars() {
        press(app, KeyCode::Char(c));
    }
}
pub fn fill_form(app: &mut Application, backend: &Backend, label: &str) {
    // Newly opened forms focus Connect; Tab cycles through the five editable fields.
    for value in [
        label.to_string(),
        backend.scheme.clone(),
        backend.host.clone(),
        backend.port.to_string(),
        backend.secret.clone(),
    ] {
        press(app, KeyCode::Tab);
        press(app, KeyCode::Enter);
        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        text(app, &value);
        press(app, KeyCode::Enter);
    }
    press(app, KeyCode::Tab);
}
pub async fn until(app: &mut Application, predicate: impl Fn(&Application) -> bool) {
    tokio::time::timeout(Duration::from_secs(8), async {
        while !predicate(app) {
            app.next_update().await;
            app.tick(tokio::time::Instant::now());
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "condition not reached; terminal:\n{}",
            snapshot(app, 120, 36)
        )
    });
}
pub fn snapshot(app: &Application, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| {
            ui::draw(f, app);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < width {
                let symbol = buffer[(x, y)].symbol();
                row.push_str(symbol);
                x += ratatui::text::Span::raw(symbol).width().max(1) as u16;
            }
            row.trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn settings_tab(app: &mut Application, index: usize) {
    press(app, KeyCode::Char(','));
    for _ in 0..index {
        press(app, KeyCode::Right);
    }
}

async fn core_write(
    State(data): State<Arc<Data>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    method: axum::http::Method,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let path = format!("{} {}", method, uri);
    if let Err(response) = guard(&data, &headers, &path) {
        return response.into_response();
    }
    data.core_writes.lock().unwrap().push((path, body.clone()));
    if data.stall_patch.load(Ordering::Relaxed) {
        std::future::pending::<()>().await;
    }
    let status = StatusCode::from_u16(data.patch_status.load(Ordering::Relaxed)).unwrap();
    if status.is_success()
        && method == axum::http::Method::PATCH
        && !data.ignore_patch.load(Ordering::Relaxed)
    {
        let mut config = data.core_config.lock().unwrap();
        for (key, value) in body.as_object().unwrap() {
            if key == "mode" {
                *data.mode_text.lock().unwrap() = value.as_str().unwrap().to_owned();
            }
            if key == "tun" {
                // Mirrors the core's non-pointer enable field, including the omission trap.
                config["tun"]["enable"] = value
                    .get("enable")
                    .cloned()
                    .unwrap_or(serde_json::Value::Bool(false));
                for (k, v) in value.as_object().unwrap() {
                    config["tun"][k] = if k == "stack" {
                        serde_json::json!(match v.as_str().unwrap() {
                            "gvisor" => "gVisor",
                            "mixed" => "Mixed",
                            _ => "System",
                        })
                    } else {
                        v.clone()
                    };
                }
            } else {
                config[key] = value.clone();
            }
        }
    }
    status.into_response()
}

pub fn preview(app: &Application, name: &str, width: u16, height: u16) {
    if std::env::var_os("CLASH_SHELL_UI_PREVIEW").is_none() {
        return;
    }
    let mut t = Terminal::new(TestBackend::new(width, height)).unwrap();
    t.draw(|f| {
        ui::draw(f, app);
    })
    .unwrap();
    let b = t.backend().buffer();
    let cells:Vec<_>=(0..height).flat_map(|y|(0..width).map(move|x|{
        let c=&b[(x,y)];serde_json::json!({"x":x,"y":y,"s":c.symbol(),"fg":format!("{:?}",c.fg),"bg":format!("{:?}",c.bg),"bold":c.modifier.contains(ratatui::style::Modifier::BOLD)})
    })).collect();
    std::fs::write(
        format!("/private/tmp/clash-shell-{name}-{width}.json"),
        serde_json::to_vec(&serde_json::json!({"width":width,"height":height,"cells":cells}))
            .unwrap(),
    )
    .unwrap();
}
