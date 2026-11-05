// cargo run --release --locked --example render_benchmark
use clash_shell::{
    app::{Application, Options},
    backend::routing::Catalog,
    config::Store,
    ui,
};
use ratatui::{backend::TestBackend, Terminal};
use serde_json::json;
use std::time::Instant;
#[tokio::main]
async fn main() {
    let dir = tempfile::tempdir().unwrap();
    for count in [100, 1000, 5000] {
        let mut a = Application::new(Store::new(dir.path().join("c.json")), Options::default());
        a.overlay = None;
        a.visible = [false, false, true];
        let names: Vec<String> = (0..count).map(|i| format!("node-{i:05}")).collect();
        let nodes: Vec<_> = names
            .iter()
            .map(|n| json!({"name":n,"type":"Shadowsocks","history":[{"delay":10}]}))
            .collect();
        let proxies =
            json!({"group":{"name":"group","type":"Selector","all":names,"now":"node-00000"}});
        let providers =
            json!({"provider":{"name":"provider","vehicleType":"HTTP","proxies":nodes}});
        a.routing.catalog = Catalog::new(
            serde_json::from_value(proxies).unwrap(),
            serde_json::from_value(providers).unwrap(),
        );
        a.routing.group = Some("group".into());
        let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
        let start = Instant::now();
        for _ in 0..20 {
            terminal
                .draw(|f| {
                    ui::draw(f, &a);
                })
                .unwrap();
        }
        println!(
            "nodes={count}; average frame={:.2}ms",
            start.elapsed().as_secs_f64() * 1000.0 / 20.0
        );
    }
}
