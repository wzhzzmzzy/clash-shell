use super::*;
use crate::app::ResultKey;
use crate::backend::routing::{Provider, Proxy};

fn clean(a: &Application, s: &str) -> String {
    crate::backend::display_text(s, a.target.as_ref().map_or("", |b| b.secret.as_str()))
        .replace(['\n', '\t'], " ")
}
fn source_label(source: &crate::app::Metric<()>) -> String {
    match &source.state {
        SourceState::Stale(e) => format!("stale · {e}"),
        s => s.label().into(),
    }
}
fn delay(theme: Theme, a: &Application, name: &str) -> (String, Color) {
    match a.routing.catalog.resolve(name) {
        Ok(source) => {
            let result = a.routing.delays.get(&source);
            let ms = match result {
                Some(Ok(ms)) => Some(*ms),
                Some(Err(_)) => Some(0),
                None => a.routing.catalog.node(&source).and_then(Proxy::delay),
            };
            match ms {
                Some(0) => ("failed".into(), theme.muted),
                Some(ms) => (format!("{ms} ms"), delay_color(theme, ms)),
                None => (String::new(), theme.muted),
            }
        }
        Err(_) => ("unknown".into(), theme.warning),
    }
}
fn delay_color(theme: Theme, ms: u64) -> Color {
    match ms {
        1..=399 => theme.success,
        400..=799 => theme.warning,
        800.. => theme.error,
        _ => theme.muted,
    }
}
fn preview(theme: Theme, a: &Application, g: &Proxy, width: u16) -> Vec<Line<'static>> {
    let members = g.all.as_deref().unwrap_or_default();
    let per_row = (width.saturating_sub(2) / 2).max(1) as usize;
    if members.len() <= per_row * 2 {
        return members
            .chunks(per_row)
            .map(|chunk| {
                let mut spans = vec![Span::raw(" ")];
                spans.extend(chunk.iter().map(|n| {
                    Span::styled(
                        if Some(n) == g.now.as_ref() {
                            "◉ "
                        } else {
                            "● "
                        },
                        Style::default().fg(delay(theme, a, n).1),
                    )
                }));
                Line::from(spans)
            })
            .collect();
    }
    let mut bands = [0usize; 6];
    for n in members {
        let (label, c) = delay(theme, a, n);
        bands[if label.is_empty() {
            5
        } else if label == "unknown" {
            4
        } else if label == "failed" {
            3
        } else if c == theme.success {
            0
        } else if c == theme.warning {
            1
        } else if c == theme.error {
            2
        } else {
            3
        }] += 1;
    }
    let colors = [
        theme.success,
        theme.warning,
        theme.error,
        theme.muted,
        theme.warning,
        theme.muted,
    ];
    let mut spans = vec![Span::raw(" ")];
    let (mut total, mut used) = (0, 0);
    for (i, n) in bands.iter().enumerate() {
        total += n;
        let end = total * width.saturating_sub(2) as usize / members.len();
        spans.push(Span::styled(
            "▬".repeat(end - used),
            Style::default().fg(colors[i]),
        ));
        used = end;
    }
    let up = format!(" {} up", bands[..3].iter().sum::<usize>());
    let mut counts = Vec::new();
    if bands[3] > 0 {
        counts.push(format!("{} failed", bands[3]));
    }
    if bands[4] > 0 {
        counts.push(format!("{} unknown", bands[4]));
    }
    let summary = counts.join(" · ");
    if summary.len() > width as usize {
        return counts
            .into_iter()
            .map(|s| Line::styled(s, Style::default().fg(theme.muted)))
            .collect();
    }
    if !summary.is_empty() {
        spans.insert(
            0,
            Span::styled(up.clone(), Style::default().fg(theme.muted)),
        );
    }
    vec![
        Line::from(spans),
        Line::styled(
            if summary.is_empty() { up } else { summary },
            Style::default().fg(theme.muted),
        ),
    ]
}
fn card(
    theme: Theme,
    f: &mut Frame,
    a: &Application,
    g: &Proxy,
    area: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    let focused = a.focus == 3 && a.routing.group.as_ref() == Some(&g.name);
    let block = border(
        theme,
        format!(" {}{} ", if focused { "› " } else { "" }, clean(a, &g.name)),
        focused,
    );
    let block = if focused {
        block
            .border_type(BorderType::Thick)
            .title_style(Style::default().fg(theme.focus).bold())
    } else {
        block
    };
    let inner = block.inner(area);
    f.render_widget(block, area);
    let mode = if g.automatic() {
        match &g.fixed {
            Some(v) if v.is_empty() => "Auto",
            Some(_) => "Manual Pin",
            None => "Pin unknown",
        }
    } else {
        &g.kind
    };
    let mut lines = vec![
        Line::styled(
            format!(
                " {} · {}",
                clean(a, mode),
                g.all.as_ref().map_or(0, Vec::len)
            ),
            Style::default().fg(theme.muted),
        ),
        Line::styled(
            format!(" ✓ {}", clean(a, g.now.as_deref().unwrap_or("unknown"))),
            Style::default(),
        ),
    ];
    lines.extend(preview(theme, a, g, inner.width));
    if inner.height == 1 {
        lines = vec![Line::styled(
            format!(" ✓ {}", clean(a, g.now.as_deref().unwrap_or("unknown"))),
            Style::default(),
        )];
    }
    f.render_widget(
        Paragraph::new(lines).style(if focused {
            Style::default().fg(theme.focus).bold()
        } else {
            Style::default()
        }),
        inner,
    );
    hits.push((area, Hit::ProxyGroup(g.name.clone())));
}
pub(super) fn proxy(
    theme: Theme,
    f: &mut Frame,
    a: &Application,
    area: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    if area.height == 0 {
        return;
    }
    let mut status = Vec::new();
    for (name, source) in [
        ("Proxies", &a.routing.proxies),
        ("Providers", &a.routing.proxy_providers),
    ] {
        if source.state != SourceState::Live {
            status.push(format!("{name} {}", source_label(source)));
        }
    }
    if let Some(busy) = &a.routing.busy {
        status.push(format!("{busy}…"));
    }
    text(
        f,
        row(area, 0),
        Line::styled(status.join(" · "), Style::default().fg(theme.muted)),
    );
    let area = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    if area.height == 0 {
        return;
    }
    let groups = a.proxy_groups();
    if groups.is_empty() {
        text(
            f,
            row(area, 0),
            if a.routing.proxies.state == SourceState::Live {
                if a.query.filter.is_empty() {
                    "No proxy groups"
                } else {
                    "No matching groups"
                }
            } else {
                "Waiting for proxy groups"
            }
            .to_string(),
        );
        return;
    }
    let cols = (area.width / 24).clamp(1, 3) as usize;
    let width = area.width / cols as u16;
    let index = groups
        .iter()
        .position(|g| Some(&g.name) == a.routing.group.as_ref())
        .unwrap_or(0);
    if !a.routing.expanded {
        let height = 6.min(area.height);
        let rows = (area.height / height).max(1) as usize;
        let start = (index / cols).saturating_sub(rows - 1) * cols;
        for (i, g) in groups.iter().enumerate().skip(start).take(rows * cols) {
            card(
                theme,
                f,
                a,
                g,
                Rect::new(
                    area.x + (i % cols) as u16 * width,
                    area.y + ((i - start) / cols) as u16 * height,
                    width,
                    height,
                ),
                hits,
            );
        }
        return;
    }
    let height = if area.height >= 12 {
        6
    } else {
        3.min(area.height)
    };
    let start = index / cols * cols;
    for (i, g) in groups.iter().enumerate().skip(start).take(cols) {
        card(
            theme,
            f,
            a,
            g,
            Rect::new(area.x + (i - start) as u16 * width, area.y, width, height),
            hits,
        );
    }
    let Some(g) = a.routing.group() else { return };
    if area.height <= height {
        return;
    }
    text(
        f,
        row(area, height),
        Line::styled(
            format!(
                " {} · {} nodes{}",
                clean(a, &g.name),
                g.all.as_ref().map_or(0, Vec::len),
                if a.routing.testing.contains_key(&g.name) {
                    " · testing…"
                } else {
                    ""
                }
            ),
            Style::default().fg(theme.focus).bold(),
        ),
    );
    let grid = Rect::new(
        area.x,
        area.y + height + 1,
        area.width,
        area.height.saturating_sub(height + 1),
    );
    if grid.height == 0 {
        return;
    }
    let cols = (grid.width / 27).max(1) as usize;
    let height = 2.min(grid.height);
    let rows = (grid.height / height).max(1) as usize;
    let start = (a.routing.member_index() / cols).saturating_sub(rows - 1) * cols;
    let width = grid.width / cols as u16;
    for (i, n) in g
        .all
        .as_deref()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .skip(start)
        .take(rows * cols)
    {
        let focused = a.focus == 3 && a.routing.member.as_ref() == Some(n);
        let (delay, color) = delay(theme, a, n);
        let tag = if g.fixed.as_ref() == Some(n) {
            "PIN"
        } else if a
            .routing
            .catalog
            .proxies
            .get(n)
            .is_some_and(|p| p.all.is_some())
        {
            "GROUP"
        } else {
            ""
        };
        let source = a
            .routing
            .catalog
            .resolve(n)
            .ok()
            .and_then(|s| s.provider)
            .map(|p| format!(" · {}", clean(a, &p)))
            .unwrap_or_default();
        let lines = vec![
            Line::from(format!(
                " {} {}",
                if g.now.as_ref() == Some(n) {
                    "✓"
                } else {
                    " "
                },
                clean(a, n)
            )),
            Line::from(vec![
                Span::styled(
                    format!("   {delay}"),
                    Style::default().fg(if focused { theme.selection_fg } else { color }),
                ),
                Span::raw(format!(" {tag}{source}")),
            ]),
        ];
        let rect = Rect::new(
            grid.x + (i % cols) as u16 * width,
            grid.y + ((i - start) / cols) as u16 * height,
            width,
            height,
        );
        f.render_widget(
            Paragraph::new(lines).style(if focused {
                theme.selected()
            } else {
                Style::default()
            }),
            rect,
        );
        hits.push((rect, Hit::ProxyMember(n.clone())));
    }
}
pub(super) fn rules(
    theme: Theme,
    f: &mut Frame,
    a: &Application,
    area: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    if area.height < 3 {
        return;
    }
    let split = Layout::horizontal([
        Constraint::Percentage(27),
        Constraint::Length(3),
        Constraint::Min(0),
    ])
    .split(area);
    f.render_widget(
        Block::default()
            .borders(Borders::LEFT)
            .border_style(Style::default().fg(theme.border)),
        Rect::new(split[1].x + 1, split[1].y, 1, split[1].height),
    );
    let parts = [split[0], split[2]];
    let cap = area.height.saturating_sub(3) as usize;
    text(
        f,
        row(parts[0], 0),
        Line::styled(
            " Providers",
            Style::default().fg(if a.focus == 3 && a.routing.rules_column == 0 {
                theme.focus
            } else {
                theme.muted
            }),
        ),
    );
    text(
        f,
        row(parts[1], 0),
        Line::styled(
            " Global Rules · Runtime only",
            Style::default().fg(if a.focus == 3 && a.routing.rules_column == 1 {
                theme.focus
            } else {
                theme.muted
            }),
        ),
    );
    text(
        f,
        row(parts[0], 1),
        Line::styled(
            if a.routing.selection.as_ref().is_some_and(|s| s.column == 0) {
                format!("Select · {} selected", a.selected_rules().len())
            } else {
                source_label(&a.routing.rule_providers_source)
            },
            Style::default().fg(theme.source(&a.routing.rule_providers_source.state)),
        ),
    );
    text(
        f,
        row(parts[1], 1),
        Line::styled(
            if a.routing.selection.as_ref().is_some_and(|s| s.column == 1) {
                format!("Select · {} selected", a.selected_rules().len())
            } else {
                source_label(&a.routing.rules_source)
            },
            Style::default().fg(theme.source(&a.routing.rules_source.state)),
        ),
    );
    let provider_names = a.provider_names(false);
    let index = provider_names
        .iter()
        .position(|n| Some(n) == a.routing.rule_provider.as_ref())
        .unwrap_or(0);
    let offset = index.saturating_sub(cap.saturating_sub(1));
    for (i, n) in provider_names.iter().enumerate().skip(offset).take(cap) {
        let p = &a.routing.rule_providers[n];
        let rect = row(parts[0], (i - offset + 3) as u16);
        let selected = a
            .selected_rules()
            .contains(&ResultKey::RuleProvider(n.clone()));
        let value = format!(
            "{}{} {} {}",
            if a.routing.selection.is_some() && index == i {
                "›"
            } else {
                " "
            },
            clean(a, n),
            p.rule_count.map_or("—".into(), |n| n.to_string()),
            short_date(p.updated_at.as_deref())
        );
        f.render_widget(
            Paragraph::new(value).style(
                if a.focus == 3 && a.routing.rules_column == 0 && (index == i || selected) {
                    theme.selected()
                } else {
                    Style::default()
                },
            ),
            rect,
        );
        hits.push((
            rect,
            Hit::ProviderRow {
                proxy: false,
                name: n.clone(),
            },
        ));
    }
    let rule_indices = a.rule_indices();
    let selected_index = rule_indices
        .iter()
        .position(|i| *i == a.routing.rule)
        .unwrap_or(0);
    let offset = selected_index.saturating_sub(cap.saturating_sub(1));
    let rows = rule_indices.iter().skip(offset).take(cap).map(|&i| {
        let r = &a.routing.rules[i];
        let cursor = a.focus == 3 && a.routing.rules_column == 1 && a.routing.rule == i;
        let focused = cursor || a.selected_rules().contains(&ResultKey::rule(r));
        Row::new(vec![
            Cell::from(format!(
                "{}{}",
                if a.routing.selection.is_some() && cursor {
                    "›"
                } else {
                    ""
                },
                r.index
            ))
            .style(Style::default().fg(if focused {
                theme.selection_fg
            } else {
                theme.muted
            })),
            Cell::from(match r.disabled() {
                Some(true) => "OFF",
                Some(false) => "ON",
                None => "—",
            })
            .style(theme.status(match r.disabled() {
                Some(true) => theme.error,
                Some(false) => theme.success,
                None => theme.muted,
            })),
            Cell::from(clean(a, &r.kind)),
            Cell::from(clean(a, &r.payload)),
            Cell::from(clean(a, &r.proxy)),
        ])
        .style(if focused {
            theme.selected()
        } else {
            Style::default()
        })
    });
    let table = Rect::new(
        parts[1].x,
        parts[1].y + 2,
        parts[1].width,
        parts[1].height.saturating_sub(2),
    );
    f.render_widget(
        Table::new(
            rows,
            [
                Constraint::Length(3),
                Constraint::Length(6),
                Constraint::Length(10),
                Constraint::Min(8),
                Constraint::Length(10),
            ],
        )
        .column_spacing(1)
        .header(
            Row::new([
                Cell::from("#").style(Style::default().fg(theme.muted)),
                Cell::from("Status"),
                Cell::from("Type"),
                Cell::from("Content"),
                Cell::from("Target"),
            ])
            .style(Style::default().bold()),
        ),
        table,
    );
    for (position, &i) in rule_indices.iter().enumerate().skip(offset).take(cap) {
        hits.push((row(table, (position - offset + 1) as u16), Hit::RuleRow(i)));
    }
    if rule_indices.is_empty() && a.routing.rules_source.state == SourceState::Live {
        text(
            f,
            row(table, 1),
            if a.query.filter.is_empty() {
                "No global rules"
            } else {
                "No matching rules"
            }
            .to_string(),
        );
    }
    if provider_names.is_empty() && a.routing.rule_providers_source.state == SourceState::Live {
        text(f, row(parts[0], 3), "No providers".to_string());
    }
}
fn short_date(value: Option<&str>) -> String {
    value
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "—".into())
}
fn quota(p: &Provider) -> String {
    let Some(s) = &p.subscription else {
        return "Quota — · Expiry —".into();
    };
    let number = |k: &str| s.get(k).and_then(serde_json::Value::as_u64);
    let used = number("Upload")
        .zip(number("Download"))
        .map(|(u, d)| bytes(u.saturating_add(d) as f64))
        .unwrap_or_else(|| "—".into());
    let total = number("Total")
        .map(|n| bytes(n as f64))
        .unwrap_or_else(|| "—".into());
    let expire = number("Expire")
        .filter(|n| *n > 0)
        .and_then(|n| chrono::DateTime::from_timestamp(i64::try_from(n).ok()?, 0))
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "—".into());
    format!("Used {used} / {total} · Expiry {expire}")
}
pub(super) fn providers(
    theme: Theme,
    f: &mut Frame,
    a: &Application,
    inner: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    text(
        f,
        row(inner, 0),
        "Select a Provider to inspect or refresh".to_string(),
    );
    text(
        f,
        row(inner, 1),
        Line::styled(
            format!(
                "{}{}",
                source_label(&a.routing.proxy_providers),
                a.routing
                    .busy
                    .as_ref()
                    .map(|s| format!(" · {s}…"))
                    .unwrap_or_default()
            ),
            Style::default().fg(theme.muted),
        ),
    );
    let names = a.provider_names(true);
    let index = names
        .iter()
        .position(|n| Some(n) == a.routing.proxy_provider.as_ref())
        .unwrap_or(0);
    let cap = (inner.height.saturating_sub(3) / 3).max(1) as usize;
    let offset = index.saturating_sub(cap.saturating_sub(1));
    for (i, n) in names.iter().enumerate().skip(offset).take(cap) {
        let p = &a.routing.catalog.providers[n];
        let rect = Rect::new(
            inner.x,
            inner.y + 3 + (i - offset) as u16 * 3,
            inner.width,
            3,
        );
        let last = a
            .routing
            .results
            .get(&ResultKey::ProxyProvider(n.clone()))
            .map(|s| format!(" · {}", clean(a, s)))
            .unwrap_or_default();
        let lines = vec![
            Line::from(format!(
                "{} · {} nodes · {} · {}",
                clean(a, n),
                p.proxies.len(),
                clean(a, &p.vehicle),
                short_date(p.updated_at.as_deref())
            )),
            Line::from(quota(p)),
            Line::styled(
                last,
                Style::default().fg(if i == index {
                    theme.selection_fg
                } else {
                    theme.muted
                }),
            ),
        ];
        f.render_widget(
            Paragraph::new(lines).style(if i == index {
                theme.selected()
            } else {
                Style::default()
            }),
            rect,
        );
        hits.push((
            rect,
            Hit::ProviderRow {
                proxy: true,
                name: n.clone(),
            },
        ));
    }
    if names.is_empty() && a.routing.proxy_providers.state == SourceState::Live {
        text(f, row(inner, 3), "No proxy providers".to_string());
    }
}

pub(super) fn settings(
    theme: Theme,
    f: &mut Frame,
    a: &Application,
    form: &crate::app::RoutingSettings,
    inner: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    text(
        f,
        row(inner, 0),
        "Test direct members · concurrency 5 · batch timeout ≤ 2000 ms".to_string(),
    );
    text(
        f,
        row(inner, 1),
        "Preferences save automatically after submitting a field".to_string(),
    );
    for (position, i) in a.setting_indices(2).into_iter().enumerate() {
        let rect = row(inner, 3 + position as u16 * 2);
        let value = if i < 2 {
            let label = if i == 0 { "Test URL" } else { "Timeout " };
            let (display, cursor) = if form.editing && form.field == i {
                input_view(
                    &form.fields[i],
                    form.cursor,
                    rect.width.saturating_sub(10) as usize,
                )
            } else {
                (form.fields[i].clone(), 0)
            };
            if form.editing && form.field == i {
                f.set_cursor_position((rect.x + 10 + cursor as u16, rect.y));
            }
            format!("{label}  {display}")
        } else {
            format!(
                "Close pre-existing related connections  {}",
                if form.close_related { "On" } else { "Off" }
            )
        };
        f.render_widget(
            Paragraph::new(value).style(if form.field == i {
                theme.selected()
            } else {
                Style::default()
            }),
            rect,
        );
        hits.push((rect, Hit::RoutingField(i)));
    }
    if let Some(error) = &form.error {
        f.render_widget(
            Paragraph::new(error.clone())
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(theme.error)),
            Rect::new(
                inner.x,
                inner.y + 10,
                inner.width,
                inner.height.saturating_sub(10),
            ),
        );
    }
    if form.busy {
        text(f, row(inner, 9), "Saving…".to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::Options, backend::routing::Catalog, config::Store};
    use serde_json::json;

    #[tokio::test]
    async fn delay_labels_distinguish_failure_unknown_and_untested_even_in_narrow_cards() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Application::new(
            Store::new(dir.path().join("config.json")),
            Options::default(),
        );
        let mut names: Vec<_> = (0..30).map(|i| format!("node-{i}")).collect();
        let mut nodes: Vec<_> = names
            .iter()
            .map(|n| json!({"name":n,"type":"Direct","history":[{"delay":10}]}))
            .collect();
        nodes[0]["history"] = json!([{ "delay":0 }]);
        nodes[1]["history"] = json!([]);
        names.push("missing".into());
        a.routing.catalog = Catalog::new(
            serde_json::from_value(
                json!({"group":{"name":"group","type":"Selector","all":names,"now":"node-2"}}),
            )
            .unwrap(),
            serde_json::from_value(json!({"p":{"name":"p","vehicleType":"File","proxies":nodes}}))
                .unwrap(),
        );
        let theme = Theme::from(a.color_scheme());
        assert_eq!(delay(theme, &a, "node-0").0, "failed");
        assert_eq!(delay(theme, &a, "node-1").0, "");
        assert_eq!(delay(theme, &a, "missing").0, "unknown");
        let summary = preview(theme, &a, &a.routing.catalog.proxies["group"], 22)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            summary.contains("1 failed") && summary.contains("1 unknown"),
            "{summary}"
        );
        assert!(!summary.contains("untested"));
        a.routing.catalog.proxies.get_mut("group").unwrap().all = Some(vec!["node-2".into(); 30]);
        let summary = preview(theme, &a, &a.routing.catalog.proxies["group"], 22)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !summary.contains("failed") && !summary.contains("unknown"),
            "{summary}"
        );
    }
}
