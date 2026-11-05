mod palette;
use palette::Theme;
mod routing;
mod settings;
use crate::app::{Application, Hit, Overlay, Sample, SourceState, Tab};
use ratatui::{prelude::*, widgets::*};
use tui_bar_graph::{BarGraph, BarStyle, ColorMode};

fn key(theme: Theme, value: &str) -> Span<'_> {
    Span::styled(value, Style::default().fg(theme.shortcut).bold())
}
fn border<'a>(theme: Theme, title: impl Into<Line<'a>>, focused: bool) -> Block<'a> {
    Block::bordered()
        .style(Style::default().fg(theme.text).bg(theme.canvas))
        .title(title)
        .title_style(Style::default().fg(theme.text))
        .border_style(Style::default().fg(if focused { theme.focus } else { theme.border }))
}
fn text(f: &mut Frame, area: Rect, value: impl Into<Text<'static>>) {
    f.render_widget(Paragraph::new(value), area);
}
fn row(area: Rect, offset: u16) -> Rect {
    Rect::new(area.x, area.y + offset, area.width, 1)
}

pub fn draw(f: &mut Frame, a: &Application) -> Vec<(Rect, Hit)> {
    let theme = Theme::from(a.color_scheme());
    let area = f.area();
    f.render_widget(
        Block::default().style(Style::default().fg(theme.text).bg(theme.canvas)),
        area,
    );
    let mut hits = Vec::new();
    if area.width < 80 || area.height < 24 {
        let value = vec![
            Line::from("Terminal too small"),
            Line::from(format!(
                "{} × {} · minimum 80 × 24",
                area.width, area.height
            )),
            Line::from(""),
            Line::from("Enlarge to resume. Hidden actions are suspended."),
            shortcuts(theme, "<Esc>/<q> back or quit · <Ctrl+C> quit"),
        ];
        f.render_widget(
            Paragraph::new(value)
                .wrap(Wrap { trim: false })
                .block(border(theme, " clash-shell ", false)),
            area,
        );
        return hits;
    }
    let outer = Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).split(area);
    let full = area.width >= 120 && area.height >= 36;
    let mut content = outer[0];
    if a.visible[0] {
        let height = if !a.visible[1] && !a.visible[2] {
            content.height
        } else if full {
            (content.height / 4).max(8)
        } else {
            3
        };
        let split =
            Layout::vertical([Constraint::Length(height), Constraint::Min(0)]).split(content);
        overview(theme, f, a, split[0], full);
        hits.push((Rect::new(split[0].x + 1, split[0].y, 3, 1), Hit::Toggle(0)));
        content = split[1];
    }
    match (a.visible[1], a.visible[2]) {
        (true, true) => {
            let split = if full {
                Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)])
                    .split(content)
            } else {
                Layout::vertical([Constraint::Percentage(44), Constraint::Percentage(56)])
                    .split(content)
            };
            panel(theme, f, a, split[0], 2, &mut hits);
            panel(theme, f, a, split[1], 3, &mut hits);
        }
        (true, false) => panel(theme, f, a, content, 2, &mut hits),
        (false, true) => panel(theme, f, a, content, 3, &mut hits),
        _ => {
            if !a.visible[0] {
                text(
                    f,
                    row(content, content.height / 2),
                    shortcuts(theme, "All panels hidden · <1>/<2>/<3> to reopen").centered(),
                );
            }
        }
    }
    footer(theme, f, a, outer[1]);
    if a.overlay.is_some() {
        hits.clear();
        overlay(theme, f, a, area, &mut hits);
    }
    hits
}

fn panel(
    theme: Theme,
    f: &mut Frame,
    a: &Application,
    area: Rect,
    panel: u8,
    hits: &mut Vec<(Rect, Hit)>,
) {
    let (tab, title) = if panel == 2 {
        (
            a.left_tab,
            Line::from(vec![
                Span::raw(" "),
                key(theme, "2"),
                Span::raw(" "),
                key(theme, "c"),
                Span::raw("onnections"),
                Span::styled(
                    if a.connections.frozen.is_some() {
                        " [PAUSE]"
                    } else {
                        ""
                    },
                    Style::default().bold().fg(theme.warning),
                ),
                Span::raw(" / l"),
                key(theme, "o"),
                Span::raw("gs"),
                Span::styled(
                    if a.logs.paused { " [PAUSE] " } else { " " },
                    Style::default().bold().fg(theme.warning),
                ),
            ]),
        )
    } else {
        (
            a.right_tab,
            Line::from(vec![
                Span::raw(" "),
                key(theme, "3"),
                Span::raw(" "),
                key(theme, "p"),
                Span::raw("roxy / "),
                key(theme, "r"),
                Span::raw("ules "),
            ]),
        )
    };
    hits.push((area, Hit::Focus(panel)));
    let b = border(theme, title, a.focus == panel).title_bottom(panel_shortcuts(theme, a, panel));
    let inner = b.inner(area);
    f.render_widget(b, area);
    if panel == 2 {
        activity(theme, f, a, inner, hits);
    } else {
        if tab == Tab::Proxy {
            routing::proxy(theme, f, a, inner, hits);
        } else {
            routing::rules(theme, f, a, inner, hits);
        }
    }
    hits.push((
        Rect::new(area.x + 1, area.y, 3, 1),
        Hit::Toggle(panel as usize - 1),
    ));
    if panel == 2 {
        hits.push((
            Rect::new(area.x + 4, area.y, 11, 1),
            Hit::Tab(Tab::Connections),
        ));
        hits.push((
            Rect::new(
                area.x + 18 + if a.connections.frozen.is_some() { 8 } else { 0 },
                area.y,
                4,
                1,
            ),
            Hit::Tab(Tab::Logs),
        ));
    } else {
        hits.push((Rect::new(area.x + 4, area.y, 5, 1), Hit::Tab(Tab::Proxy)));
        hits.push((Rect::new(area.x + 12, area.y, 5, 1), Hit::Tab(Tab::Rules)));
    }
}

pub fn bytes(value: f64) -> String {
    let mut value = value.max(0.0);
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut i = 0;
    while value >= 1024.0 && i < units.len() - 1 {
        value /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{value:.0} {}", units[i])
    } else {
        format!("{value:.2} {}", units[i])
    }
}
fn optional_bytes(value: Option<u64>) -> String {
    value
        .map(|v| bytes(v as f64))
        .unwrap_or_else(|| "--".into())
}
fn ceiling(values: &[Option<f64>], floor: f64) -> f64 {
    let max = values.iter().flatten().copied().fold(floor, f64::max);
    2.0_f64.powf(max.log2().ceil())
}
fn window(a: &Application, extract: fn(&Sample) -> Option<f64>) -> Vec<Option<f64>> {
    let mut samples = a.history.iter().peekable();
    let mut latest = None;
    (0..120)
        .rev()
        .map(|age| {
            let at = a.now.checked_sub(std::time::Duration::from_secs(age))?;
            while samples.peek().is_some_and(|sample| sample.at <= at) {
                latest = samples.next();
            }
            // A gauge holds between samples; explicit None and genuine stale intervals remain gaps.
            latest
                .filter(|sample| {
                    at.saturating_duration_since(sample.at) < std::time::Duration::from_secs(2)
                })
                .and_then(extract)
        })
        .collect()
}

fn overview(theme: Theme, f: &mut Frame, a: &Application, area: Rect, full: bool) {
    let b = border(theme, shortcuts(theme, " <1> Overview "), false);
    let inner = b.inner(area);
    f.render_widget(b, area);
    let traffic = a.traffic.value;
    let down = optional_bytes(traffic.map(|v| v.down));
    let up = optional_bytes(traffic.map(|v| v.up));
    let memory = optional_bytes(a.memory.value.map(|v| v.inuse));
    if !full || inner.height < 5 {
        text(
            f,
            inner,
            Line::from(vec![
                Span::styled(format!(" ↓ {down}/s"), Style::default().fg(theme.download)),
                Span::styled(format!("  ↑ {up}/s"), Style::default().fg(theme.upload)),
                Span::styled(
                    format!("  Memory {memory}"),
                    Style::default().fg(theme.memory),
                ),
                Span::styled(
                    metric_warning("Traffic", &a.traffic.state),
                    Style::default().fg(theme.source(&a.traffic.state)),
                ),
                Span::styled(
                    metric_warning("Memory", &a.memory.state),
                    Style::default().fg(theme.source(&a.memory.state)),
                ),
            ]),
        );
        return;
    }
    let parts =
        Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)]).split(inner);
    let left = Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).split(parts[0]);
    f.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    format!(" ↓ {down}/s"),
                    Style::default().fg(theme.download).bold(),
                ),
                Span::styled(
                    metric_warning("Traffic", &a.traffic.state),
                    Style::default().fg(theme.source(&a.traffic.state)),
                ),
            ]),
            Line::styled(
                format!(" ↑ {up}/s"),
                Style::default().fg(theme.upload).bold(),
            ),
        ]),
        left[0],
    );
    let mem_data = window(a, |s| s.memory);
    let mem_max = ceiling(&mem_data, 1024.0 * 1024.0);
    text(
        f,
        row(left[1], 0),
        Line::from(vec![
            Span::styled(
                format!(" Memory {memory}"),
                Style::default().fg(theme.memory),
            ),
            Span::styled(
                metric_warning("Memory", &a.memory.state),
                Style::default().fg(theme.source(&a.memory.state)),
            ),
        ]),
    );
    waveform(
        theme,
        f,
        Rect::new(
            left[1].x,
            left[1].y + 1,
            left[1].width.saturating_sub(1),
            left[1].height.saturating_sub(1),
        ),
        &mem_data,
        mem_max,
        theme.memory,
    );
    let right = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(parts[1]);
    text(
        f,
        right[0],
        Line::from(vec![
            Span::styled("Total ", Style::default().fg(theme.muted)),
            Span::styled(
                format!("↓ {}", optional_bytes(traffic.and_then(|v| v.down_total))),
                Style::default().fg(theme.download),
            ),
            Span::raw("   "),
            Span::styled(
                format!("↑ {}", optional_bytes(traffic.and_then(|v| v.up_total))),
                Style::default().fg(theme.upload),
            ),
        ]),
    );
    text(
        f,
        right[1],
        Line::styled("Traffic · last 120s", Style::default().fg(theme.muted)),
    );
    let bands =
        Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)]).split(right[2]);
    for (band, data, arrow, color) in [
        (bands[0], window(a, |s| s.down), "↓", theme.download),
        (bands[1], window(a, |s| s.up), "↑", theme.upload),
    ] {
        let max = ceiling(&data, 1024.0);
        let label = format!("{arrow} {}/s", bytes(max));
        let width = (Span::raw(&label).width() + 1) as u16;
        text(
            f,
            Rect::new(band.x, band.y, width, 1),
            Line::styled(label, Style::default().fg(color)),
        );
        waveform(
            theme,
            f,
            Rect::new(
                band.x + width,
                band.y,
                band.width.saturating_sub(width),
                band.height,
            ),
            &data,
            max,
            color,
        );
    }
}

fn waveform(
    theme: Theme,
    f: &mut Frame,
    area: Rect,
    values: &[Option<f64>],
    max: f64,
    color: Color,
) {
    if area.is_empty() {
        return;
    }
    let dots = area.width as usize * 2;
    let data = (0..dots)
        .map(|x| {
            let start = x * values.len() / dots;
            let end = ((x + 1) * values.len()).div_ceil(dots).min(values.len());
            let bucket = &values[start..end];
            // Valid zero has a one-dot baseline; missing time has none.
            if bucket.iter().any(Option::is_none) {
                0.0
            } else {
                let value = bucket
                    .iter()
                    .flatten()
                    .copied()
                    .fold(0.0, f64::max)
                    .clamp(0.0, max)
                    / max;
                // Keep low values visible below Braille's half-dot rounding threshold.
                value.max(1.0 / (f64::from(area.height) * 4.0))
            }
        })
        .collect();
    let gradient = theme.gradient(color);
    f.render_widget(
        BarGraph::new(data)
            .with_min(0.0)
            .with_max(1.0)
            .with_bar_style(BarStyle::Braille)
            .with_color_mode(ColorMode::VerticalGradient)
            .with_gradient(gradient),
        area,
    );
}

fn shortcuts(theme: Theme, value: &'static str) -> Line<'static> {
    let mut spans = vec![];
    let mut rest = value;
    while let Some((before, after)) = rest.split_once('<') {
        spans.push(Span::raw(before));
        if let Some((label, tail)) = after.split_once('>') {
            spans.push(key(theme, label));
            rest = tail;
        } else {
            rest = after;
            break;
        }
    }
    spans.push(Span::raw(rest));
    Line::from(spans).style(Style::default().fg(theme.text))
}
fn border_shortcuts(theme: Theme, items: &[&'static str]) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("──", Style::default().fg(theme.border)));
        }
        spans.push(Span::raw(" "));
        spans.extend(shortcuts(theme, item).spans);
        spans.push(Span::raw(" "));
    }
    Line::from(spans).style(Style::default().fg(theme.text))
}
fn panel_shortcuts(theme: Theme, a: &Application, panel: u8) -> Line<'static> {
    if panel == 2 {
        return border_shortcuts(theme, &["<i>nfo", "pa<u>se", "<↑> select <↓>"]);
    }
    if a.right_tab == Tab::Rules {
        return border_shortcuts(
            theme,
            &[
                if a.routing.rules_column == 0 {
                    "<␣> refresh"
                } else {
                    "<␣> toggle"
                },
                "<i>nfo",
                "<↑> select <↓>",
                "<←> move <→>",
            ],
        );
    }
    if a.routing.expanded {
        border_shortcuts(
            theme,
            &[
                "<␣> select/open",
                "t<e>st",
                "<i>nfo",
                "<Esc> back",
                "<↑> select <↓>",
                "<←> move <→>",
            ],
        )
    } else {
        border_shortcuts(
            theme,
            &[
                "<␣> expand",
                "t<e>st",
                "<i>nfo",
                "<↑> select <↓>",
                "<←> move <→>",
            ],
        )
    }
}
fn overlay_shortcuts(theme: Theme, overlay: &Overlay) -> Line<'static> {
    border_shortcuts(
        theme,
        match overlay {
            Overlay::Managed(f) if f.edit.is_some() => {
                &["<Tab> field", "<↵> submit", "<Esc> cancel"]
            }
            Overlay::Managed(f) if f.confirm.is_some() => {
                &["<←> Yes/No <→>", "<↵> confirm", "<Esc> cancel"]
            }
            Overlay::Managed(_) => &[
                "<←> tab <→>",
                "<↵> choose",
                "<u>pdate",
                "<d>elete",
                "<r>efresh",
                "<Esc> close",
            ],
            Overlay::Palette(_) => &["<←> tab <→>", "<↑> preview <↓>", "<↵> save", "<Esc> close"],
            Overlay::Runtime(f) if f.confirm => &["<←> Yes/No <→>", "<↵> confirm", "<Esc> cancel"],
            Overlay::Runtime(f) if f.editing => &["<↵> save", "<Esc> cancel"],
            Overlay::Runtime(_) => &["<←> tab <→>", "<↑> item <↓>", "<↵> edit", "<Esc> close"],
            Overlay::Profiles(_) => &[
                "<n> new",
                "<e> edit",
                "<↵> connect",
                "<↑> select <↓>",
                "<←> tab <→>",
                "<Esc> close",
            ],
            Overlay::Form(f) if f.editing => &["<↵> accept", "<Esc> cancel", "<Ctrl+u> clear"],
            Overlay::Form(_) => &["<Tab> select", "<↵> edit/connect", "<Esc> close"],
            Overlay::RoutingSettings(f) if f.editing => {
                &["<↵> save", "<Esc> cancel", "<Ctrl+u> clear"]
            }
            Overlay::RoutingSettings(_) => {
                &["<←> tab <→>", "<↑> item <↓>", "<↵> edit", "<Esc> close"]
            }
            Overlay::ProxyProviders => &[
                "<␣> refresh",
                "h<e>alth",
                "<U>/<E> all",
                "<i>nfo",
                "<←> tab <→>",
                "<Esc> close",
            ],
            Overlay::Connection(_) => &[
                "<←> Yes/No <→>",
                "<↵> confirm",
                "<↑> scroll <↓>",
                "<Esc> close",
            ],
            Overlay::LogSettings(_) => &["<←> tab <→>", "<↑> item <↓>", "<↵> save", "<Esc> close"],
            _ => &["<↑> scroll <↓>", "<Ctrl+u>/<Ctrl+d> page", "<Esc> close"],
        },
    )
}
fn metric_warning(name: &str, state: &SourceState) -> String {
    if *state == SourceState::Live {
        String::new()
    } else {
        format!(" · {name} {}", state.label())
    }
}
fn footer(theme: Theme, f: &mut Frame, a: &Application, area: Rect) {
    let editing = matches!(&a.overlay,Some(Overlay::Form(form)) if form.editing)
        || matches!(&a.overlay,Some(Overlay::RoutingSettings(form)) if form.editing)
        || matches!(&a.overlay,Some(Overlay::Runtime(form)) if form.editing)
        || matches!(&a.overlay,Some(Overlay::Managed(form)) if form.edit.is_some());
    let notice = if editing {
        "Editing".to_string()
    } else if !a.notice.is_empty() {
        a.notice.clone()
    } else if let Some(error) = &a.connection_error {
        format!("{error} · reconnecting")
    } else {
        match (&a.traffic.state, &a.memory.state) {
            (SourceState::Stale(e), _) => format!("Traffic: {e}"),
            (_, SourceState::Stale(e)) => format!("Memory: {e}"),
            _ => String::new(),
        }
    };
    if a.query.editing || !a.query.filter.is_empty() {
        let prefix = "Filter: ";
        let input = &a.query.filter;
        let suffix = if a.query.editing {
            "  ↵ apply · Esc cancel"
        } else if a.overlay.is_some() {
            "  / edit"
        } else {
            "  Esc clear"
        };
        let width = (area.width as usize)
            .saturating_sub(prefix.len() + suffix.len() + 1)
            .max(1);
        let (display, cursor) = if a.query.editing {
            input_view(input, a.query.cursor, width)
        } else {
            (input.clone(), 0)
        };
        let line = Line::from(vec![
            Span::raw(" "),
            Span::styled(prefix, Style::default().fg(theme.text).bold()),
            Span::styled(display, Style::default().fg(theme.text)),
            Span::styled(suffix, Style::default().fg(theme.muted)),
        ]);
        text(f, row(area, 0), line);
        if a.query.editing {
            f.set_cursor_position((area.x + 1 + prefix.len() as u16 + cursor as u16, area.y));
        }
    } else {
        text(
            f,
            row(area, 0),
            Line::styled(
                format!(" {notice}"),
                Style::default().fg(if a.notice.is_empty() && a.connection_error.is_some() {
                    theme.error
                } else {
                    theme.text
                }),
            ),
        );
    }
    let global = shortcuts(
        theme,
        if editing || a.query.editing {
            " <Ctrl+C> quit "
        } else if a.overlay.is_some() {
            " </> filter <?> help <,> settings <q> back "
        } else {
            " <[><]> focus </> filter <?> help <,> settings <q> quit "
        },
    );
    let width = global.width() as u16;
    text(
        f,
        Rect::new(area.x, area.y + 1, width.min(area.width), 1),
        global,
    );
    let (status, status_color) = if a.connected {
        ("● Connected", theme.success)
    } else if a.connection_error.is_some() {
        ("○ Disconnected", theme.error)
    } else if a.target.is_some() {
        ("◌ Connecting", theme.info)
    } else {
        ("○ No backend", theme.muted)
    };
    let version = a.core.as_ref().map(|c| c.version.as_str()).unwrap_or("");
    let address = a.target.as_ref().map(|b| b.address()).unwrap_or_default();
    let available = area.width.saturating_sub(width);
    let full = format!("MIHOMO {version} · {address} · {status}");
    let label = if Span::raw(&full).width() <= available as usize {
        full
    } else {
        let short = format!("{version} · {status}");
        if Span::raw(&short).width() <= available as usize {
            short
        } else {
            status.into()
        }
    };
    text(
        f,
        Rect::new(area.x + width.min(area.width), area.y + 1, available, 1),
        Line::from(vec![
            Span::styled(
                label.strip_suffix(status).unwrap_or("").to_owned(),
                Style::default().fg(theme.muted),
            ),
            Span::styled(status, Style::default().fg(status_color)),
        ])
        .right_aligned(),
    );
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width.saturating_sub(4));
    let height = height.min(area.height.saturating_sub(4));
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}
fn overlay(theme: Theme, f: &mut Frame, a: &Application, area: Rect, hits: &mut Vec<(Rect, Hit)>) {
    let rect = centered(area, 76, area.height.saturating_sub(6).min(28));
    let overlay = a.overlay.as_ref().unwrap();
    let title = match overlay {
        Overlay::Managed(_) => " Managed core / configurations ",
        Overlay::Palette(_) => " Color palette ",
        Overlay::Form(form) => {
            if form.temporary {
                " Temporary connection "
            } else {
                " Connect backend "
            }
        }
        Overlay::Runtime(_) => " Settings ",
        Overlay::Profiles(_) => " Backends ",
        Overlay::ProxyProviders => " Proxy Providers ",
        Overlay::RoutingSettings(_) => " Proxy test / related connections ",
        Overlay::RoutingDetail(d) => &d.title,
        Overlay::Help => " Keyboard help ",
        Overlay::Connection(_) => " Connection info ",
        Overlay::LogDetail(_) => " Log info ",
        Overlay::LogSettings(_) => " Log subscription ",
    };
    f.render_widget(Clear, rect);
    let b = border(theme, title, true).title_bottom(overlay_shortcuts(theme, overlay));
    let mut inner = b.inner(rect);
    f.render_widget(b, rect);
    if let Some(tab) = overlay.settings_tab() {
        settings::tabs(theme, f, tab, row(inner, 0), hits);
        inner.y += 2;
        inner.height = inner.height.saturating_sub(2);
    }
    match overlay {
        Overlay::Managed(form) => settings::managed(theme, f, a, form, inner, hits),
        Overlay::Palette(form) => settings::palette(theme, f, a, form, inner, hits),
        Overlay::ProxyProviders => routing::providers(theme, f, a, inner, hits),
        Overlay::RoutingSettings(form) => routing::settings(theme, f, a, form, inner, hits),
        Overlay::RoutingDetail(d) => detail(f, inner, d.text.clone(), d.scroll),
        Overlay::Form(form) => {
            let labels = ["Name", "Scheme", "Host", "Port", "Secret"];
            for (i, label) in labels.iter().enumerate() {
                let field = Rect::new(
                    inner.x + 1,
                    inner.y + 1 + i as u16 * 2,
                    inner.width.saturating_sub(2),
                    1,
                );
                let active = form.field == i;
                let value = if i == 4 {
                    "•".repeat(form.fields[i].chars().count())
                } else {
                    form.fields[i].clone()
                };
                let width = field.width.saturating_sub(10) as usize;
                let cursor = if !active || !form.editing {
                    0
                } else if i == 4 {
                    form.fields[i][..form.cursor].chars().count() * '•'.len_utf8()
                } else {
                    form.cursor
                };
                let (display, cursor_col) = if active && form.editing {
                    input_view(&value, cursor, width)
                } else {
                    (value, 0)
                };
                f.render_widget(
                    Paragraph::new(format!("{label:<9} {display}")).style(if active {
                        theme.selected()
                    } else {
                        Style::default()
                    }),
                    field,
                );
                if active && form.editing {
                    f.set_cursor_position((field.x + 10 + cursor_col as u16, field.y));
                }
                hits.push((field, Hit::FormField(i)));
            }
            let button = Rect::new(inner.x + 1, inner.y + 12, inner.width.saturating_sub(2), 1);
            f.render_widget(
                Paragraph::new(if form.busy {
                    "[ Connecting… ]"
                } else {
                    "[ Connect ]"
                })
                .alignment(Alignment::Center)
                .style(if form.field == 5 {
                    theme.selected()
                } else {
                    Style::default().fg(theme.text)
                }),
                button,
            );
            hits.push((button, Hit::Connect));
            if let Some(error) = &form.error {
                f.render_widget(
                    Paragraph::new(error.clone())
                        .wrap(Wrap { trim: false })
                        .style(Style::default().fg(theme.error)),
                    Rect::new(
                        inner.x + 1,
                        inner.y + 14,
                        inner.width.saturating_sub(2),
                        inner.height.saturating_sub(14),
                    ),
                );
            }
        }
        Overlay::Runtime(form) => settings::runtime(theme, f, a, form, inner, hits),
        Overlay::Profiles(index) => {
            if a.config.profiles.is_empty() {
                text(
                    f,
                    row(inner, 1),
                    shortcuts(theme, "No saved backends · <n> new"),
                );
            }
            let indices = a.setting_indices(5);
            let capacity = inner.height.saturating_sub(2) as usize;
            let position = indices.iter().position(|i| i == index).unwrap_or(0);
            let offset = position.saturating_sub(capacity.saturating_sub(1));
            for (position, &i) in indices.iter().enumerate().skip(offset).take(capacity) {
                let profile = &a.config.profiles[i];
                let rect = row(inner, 1 + (position - offset) as u16);
                f.render_widget(
                    Paragraph::new(format!(" {}  {}", profile.label, profile.backend.address()))
                        .style(if *index == i {
                            theme.selected()
                        } else {
                            Style::default()
                        }),
                    rect,
                );
                hits.push((rect, Hit::Profile(i)));
            }
        }
        Overlay::Connection(dialog) => {
            let parts = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(0),
                Constraint::Length(2),
                Constraint::Length(1),
            ])
            .split(inner);
            let state = if dialog.closed {
                "Closed"
            } else if a.connected && a.connections.source.state == SourceState::Live {
                "Active"
            } else {
                "Status unknown / stale"
            };
            text(
                f,
                parts[0],
                format!(
                    "{state} · {}",
                    crate::backend::display_text(
                        dialog.row.data.host(),
                        a.target.as_ref().map_or("", |b| b.secret.as_str())
                    )
                ),
            );
            detail(f, parts[1], a.detail_text(), dialog.scroll);
            f.render_widget(
                Paragraph::new(
                    dialog
                        .result
                        .clone()
                        .unwrap_or_else(|| "Close this connection?".into()),
                )
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(if dialog.result.is_some() {
                    theme.text
                } else {
                    theme.warning
                })),
                parts[2],
            );
            let buttons =
                Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .split(parts[3]);
            for (index, yes) in [true, false].into_iter().enumerate() {
                f.render_widget(
                    Paragraph::new(if yes { "[ Yes ]" } else { "[ No ]" })
                        .centered()
                        .style(if dialog.yes == yes {
                            theme.selected()
                        } else {
                            Style::default()
                        }),
                    buttons[index],
                );
                hits.push((buttons[index], Hit::CloseChoice(yes)));
            }
        }
        Overlay::LogDetail(detail_state) => detail(f, inner, a.detail_text(), detail_state.scroll),
        Overlay::LogSettings(form) => {
            text(f, row(inner, 0), "Receive this level and above".to_string());
            text(
                f,
                row(inner, 1),
                "Core log-level is unchanged; no history is fetched".to_string(),
            );
            for (position, index) in a.setting_indices(3).into_iter().enumerate() {
                let level = crate::config::LogLevel::ALL[index];
                let area = row(inner, position as u16 + 3);
                f.render_widget(
                    Paragraph::new(format!(" {}", level.as_str())).style(if form.index == index {
                        theme.selected()
                    } else {
                        Style::default()
                    }),
                    area,
                );
                hits.push((area, Hit::LogLevel(index)));
            }
            let status = form.error.clone().unwrap_or_else(|| {
                if form.busy {
                    "Saving…".into()
                } else {
                    "Subscription applies after saving".into()
                }
            });
            f.render_widget(
                Paragraph::new(status)
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(if form.error.is_some() {
                        theme.error
                    } else {
                        theme.muted
                    })),
                Rect::new(
                    inner.x,
                    inner.y + 9,
                    inner.width,
                    inner.height.saturating_sub(9),
                ),
            );
        }
        Overlay::Help => {
            let lines = help_lines(theme);
            f.render_widget(Paragraph::new(lines).scroll((a.help_scroll, 0)), inner);
        }
    }
}

fn input_view(value: &str, cursor: usize, width: usize) -> (String, usize) {
    let mut start = 0;
    for (index, c) in value[..cursor].char_indices() {
        if Span::raw(&value[start..cursor]).width() < width.max(1) {
            break;
        }
        start = index + c.len_utf8();
    }
    (
        value[start..].to_string(),
        Span::raw(&value[start..cursor]).width(),
    )
}
fn help_lines(theme: Theme) -> Vec<Line<'static>> {
    [
        ("1 / 2 / 3", "Toggle Overview / activity / routing panels"),
        ("c", "Open connections"),
        ("o", "Open logs"),
        ("p", "Open proxy"),
        ("r", "Open rules"),
        ("[", "Previous panel focus"),
        ("]", "Next panel focus"),
        ("/", "Filter all tabs; ↵ keeps it; Esc clears it"),
        ("?", "Keyboard help"),
        (",", "Settings: backends and preferences"),
        (
            "q",
            "Close current overlay; otherwise quit; text while editing",
        ),
        ("Ctrl+C", "Quit in any context"),
        ("Tab", "Next form field"),
        ("Shift+Tab", "Previous form field"),
        ("↵", "Edit / accept field or activate Connect"),
        ("Esc", "Cancel/edit/back; quit when no panel handles it"),
        ("Ctrl+u", "Clear the edited field"),
        ("←", "Move text cursor left"),
        ("→", "Move text cursor right"),
        ("Home", "Start of edited text"),
        ("End", "End of edited text"),
        ("h/l · ←/→", "Settings: switch tabs; j/k · ↑/↓: select item"),
        ("n", "Add backend in Backends"),
        ("e", "Edit selected backend in Backends"),
        ("␣", "Space: proxy expand/open/select; Rules refresh/toggle"),
        ("↵", "Never submits a proxy selection"),
        ("s", "Proxy: select subgroup for its parent"),
        ("e", "Proxy: test direct members; Providers: health check"),
        ("a", "Automatic proxy group: release manual pin"),
        ("i", "Connection / Log / Proxy / Rule / Provider details"),
        ("h/l", "Proxy: visual navigation; Rules: switch column"),
        ("↵", "Settings: edit, then save; Esc cancels an edit"),
        ("U / E", "In Providers: update / health-check all"),
        ("␣", "Space: connection / log details; activate Yes / No"),
        ("u", "Pause current connections / logs tab"),
        ("g g", "First row"),
        ("G", "Last row; resume log following without unpausing"),
        ("h", "Select Yes in connection details"),
        ("l", "Select No in confirmation dialogs"),
        ("j", "Next row / scroll down"),
        ("k", "Previous backend / scroll help up"),
        ("Ctrl+d", "Scroll help down"),
        ("Ctrl+u", "Scroll help up"),
    ]
    .into_iter()
    .map(|(k, description)| Line::from(vec![key(theme, k), Span::raw(format!("  {description}"))]))
    .collect()
}

fn detail(f: &mut Frame, area: Rect, value: String, scroll: u16) {
    let paragraph = Paragraph::new(value).wrap(Wrap { trim: false });
    let max = paragraph
        .line_count(area.width)
        .saturating_sub(area.height as usize)
        .min(u16::MAX as usize) as u16;
    f.render_widget(paragraph.scroll((scroll.min(max), 0)), area);
}

fn activity(theme: Theme, f: &mut Frame, a: &Application, area: Rect, hits: &mut Vec<(Rect, Hit)>) {
    if area.height < 3 {
        return;
    }
    let layout = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
    let capacity = layout[1].height.saturating_sub(1) as usize;
    let secret = a.target.as_ref().map_or("", |b| b.secret.as_str());
    let clean = |s: &str| crate::backend::display_text(s, secret).replace(['\n', '\t'], " ");
    if a.left_tab == Tab::Connections {
        let source = &a.connections.source;
        let status = match &source.state {
            SourceState::Stale(error) => format!("stale · {error}"),
            state => format!("{} · {} active", state.label(), a.connections.live.len()),
        };
        text(
            f,
            layout[0],
            Line::styled(status, Style::default().fg(theme.source(&source.state))),
        );
        let rows = a.connection_rows();
        let index = rows
            .iter()
            .position(|r| Some(&r.data.id) == a.connections.selected.as_ref())
            .unwrap_or(0);
        let offset = index.saturating_sub(capacity.saturating_sub(1));
        let table_rows = rows.iter().skip(offset).take(capacity).map(|row| {
            let rate = |v: Option<f64>| {
                v.map(|n| format!("{}/s", bytes(n)))
                    .unwrap_or_else(|| "—".into())
            };
            Row::new(vec![clean(row.data.host()), rate(row.down), rate(row.up)]).style(
                if a.focus == 2 && Some(&row.data.id) == a.connections.selected.as_ref() {
                    theme.selected()
                } else {
                    Style::default()
                },
            )
        });
        f.render_widget(
            Table::new(
                table_rows,
                [
                    Constraint::Min(8),
                    Constraint::Length(12),
                    Constraint::Length(12),
                ],
            )
            .column_spacing(1)
            .header(Row::new(["Host", "Download/s", "Upload/s"]).style(Style::default().bold())),
            layout[1],
        );
        if rows.is_empty() && source.state == SourceState::Live {
            text(
                f,
                row(layout[1], 1),
                if a.query.filter.is_empty() {
                    "No active connections"
                } else {
                    "No matching connections"
                }
                .to_string(),
            );
        }
        for (i, entry) in rows.iter().enumerate().skip(offset).take(capacity) {
            hits.push((
                row(layout[1], (i - offset + 1) as u16),
                Hit::ConnectionRow(entry.data.id.clone()),
            ));
        }
    } else {
        let source = &a.logs.source;
        let status = match &source.state {
            SourceState::Stale(error) => format!("stale · {error}"),
            state => format!(
                "{} · {} · {} kept · {}",
                state.label(),
                a.log_subscription().level.as_str(),
                a.logs.entries.len(),
                if a.logs.follow {
                    "Following"
                } else {
                    "Reading"
                }
            ),
        };
        text(
            f,
            layout[0],
            Line::styled(status, Style::default().fg(theme.source(&source.state))),
        );
        let entries = a.log_rows();
        let index = entries
            .iter()
            .position(|r| Some(r.id) == a.logs.selected)
            .unwrap_or(0);
        let offset = index.saturating_sub(capacity.saturating_sub(1));
        let rows = entries.iter().skip(offset).take(capacity).map(|entry| {
            let focused = a.focus == 2 && Some(entry.id) == a.logs.selected;
            Row::new(vec![
                Cell::from(entry.record.time.clone()).style(Style::default().fg(if focused {
                    theme.selection_fg
                } else {
                    theme.muted
                })),
                Cell::from(entry.record.level.as_str())
                    .style(theme.status(theme.log_level(entry.record.level))),
                Cell::from(clean(&entry.record.message)),
            ])
            .style(if focused {
                theme.selected()
            } else {
                Style::default()
            })
        });
        f.render_widget(
            Table::new(
                rows,
                [
                    Constraint::Length(8),
                    Constraint::Length(7),
                    Constraint::Min(5),
                ],
            )
            .column_spacing(1)
            .header(Row::new(["Time", "Level", "Message"]).style(Style::default().bold())),
            layout[1],
        );
        if a.logs.entries.is_empty() && source.state == SourceState::Live {
            text(
                f,
                row(layout[1], 1),
                if a.query.filter.is_empty() {
                    "Waiting for logs"
                } else {
                    "No matching logs"
                }
                .to_string(),
            );
        }
        for (i, entry) in entries.iter().enumerate().skip(offset).take(capacity) {
            hits.push((
                row(layout[1], (i - offset + 1) as u16),
                Hit::LogRow(entry.id),
            ));
        }
    }
}

pub(crate) fn routing_width(a: &Application) -> u16 {
    if a.visible[1] && a.visible[2] && a.size.0 >= 120 && a.size.1 >= 36 {
        Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)])
            .split(Rect::new(0, 0, a.size.0, 1))[1]
            .width
    } else {
        a.size.0
    }
}

#[cfg(test)]
mod regression {
    use super::*;
    use crate::{
        app::Options,
        backend::{Core, Event, Memory, Stream, Update},
        config::Store,
    };
    use tokio::time::{Duration, Instant};

    #[tokio::test]
    async fn memory_history_has_no_holes_from_scheduler_jitter() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = Application::new(
            Store::new(dir.path().join("config.json")),
            Options::default(),
        );
        let emit = |app: &mut Application, kind| {
            app.backend_event(Event {
                session: app.session,
                epoch: 1,
                kind,
            })
        };
        emit(
            &mut app,
            Update::Connected(Core {
                version: "fixture".into(),
                meta: Some(true),
                mode: None,
            }),
        );
        emit(&mut app, Update::StreamConnecting(Stream::Memory, 1));
        let start = Instant::now();
        for n in 0..150 {
            let at = start + Duration::from_millis(n * 1050);
            emit(
                &mut app,
                Update::Memory(1, Memory { inuse: 1024 * 1024 }, at),
            );
            app.tick(at);
        }
        assert!(app.history.iter().all(|sample| sample.memory.is_some()));
        let missing = window(&app, |s| s.memory)
            .iter()
            .filter(|s| s.is_none())
            .count();
        assert_eq!(
            missing, 0,
            "continuously fresh memory acquired artificial blank time buckets"
        );
    }
    #[tokio::test]
    async fn memory_history_preserves_explicit_outage_and_staleness() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Application::new(
            Store::new(dir.path().join("config.json")),
            Options::default(),
        );
        let start = Instant::now();
        for n in 0..120 {
            a.history.push_back(Sample {
                at: start + Duration::from_secs(n),
                memory: if n == 100 { None } else { Some(10.0) },
                down: None,
                up: None,
            });
        }
        a.now = start + Duration::from_secs(119);
        let values = window(&a, |s| s.memory);
        assert_eq!(values.iter().filter(|v| v.is_none()).count(), 1);
        assert_eq!(values[100], None);
        a.now += Duration::from_secs(3);
        let values = window(&a, |s| s.memory);
        assert!(values[118..].iter().all(Option::is_none));
    }
    #[test]
    fn traffic_low_samples_remain_visible_but_missing_samples_stay_blank() {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(12, 3)).unwrap();
        let mut values = vec![Some(16.0); 24];
        values[8] = None;
        values[9] = None;
        values[12] = Some(0.0);
        values[13] = Some(0.0);
        values[22] = Some(1024.0 * 1024.0);
        terminal
            .draw(|f| {
                waveform(
                    Theme::from(crate::config::ColorScheme::default()),
                    f,
                    f.area(),
                    &values,
                    1024.0 * 1024.0,
                    Theme::from(crate::config::ColorScheme::default()).download,
                )
            })
            .unwrap();
        let b = terminal.backend().buffer();
        assert_ne!(
            b[(0, 2)].symbol(),
            " ",
            "valid small traffic is rounded into a missing-looking gap"
        );
        assert_ne!(
            b[(6, 2)].symbol(),
            " ",
            "known zero needs a visible baseline"
        );
        assert_eq!(b[(4, 2)].symbol(), " ", "actual outage must remain blank");
    }
}
