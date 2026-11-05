use super::*;
use crate::{
    app::RuntimeForm,
    backend::settings::{value_text, Kind, ACTIONS},
};

pub(super) fn palette(
    theme: Theme,
    f: &mut Frame,
    a: &Application,
    form: &crate::app::settings::PaletteForm,
    area: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    text(
        f,
        row(area, 0),
        Line::styled(
            " Select a color scheme to preview · ↵ saves · Esc discards preview",
            Style::default().fg(theme.muted),
        ),
    );
    let indices = a.setting_indices(7);
    for (position, &i) in indices.iter().enumerate() {
        let scheme = crate::config::ColorScheme::ALL[i];
        let colors = Theme::from(scheme);
        let rect = row(area, position as u16 * 2 + 2);
        let mut spans = vec![Span::raw(format!(
            " {} {:<22}",
            if scheme == a.config.color_scheme {
                "✓"
            } else {
                " "
            },
            scheme.label()
        ))];
        for color in [
            colors.focus,
            colors.shortcut,
            colors.success,
            colors.warning,
            colors.error,
            colors.info,
        ] {
            spans.push(Span::styled(
                " ● ",
                Style::default().fg(color).bg(colors.canvas),
            ));
        }
        text(
            f,
            rect,
            Line::from(spans).style(if form.index == i {
                theme.selected()
            } else {
                Style::default().fg(theme.text)
            }),
        );
        hits.push((rect, Hit::Palette(i)));
    }
    if area.height >= 13 {
        text(
            f,
            row(area, 7),
            Line::styled(" Color preview", Style::default().fg(theme.muted)),
        );
        text(
            f,
            row(area, 8),
            Line::from(
                [
                    (" Focus ", theme.focus),
                    (" Keys ", theme.shortcut),
                    (" OK ", theme.success),
                    (" Warning ", theme.warning),
                    (" Error ", theme.error),
                    (" Info ", theme.info),
                ]
                .map(|(label, color)| Span::styled(label, Style::default().fg(color).bold()))
                .to_vec(),
            ),
        );
        text(
            f,
            row(area, 9),
            Line::from(
                [
                    (" ↓ Download ", theme.download),
                    (" ↑ Upload ", theme.upload),
                    (" Memory ", theme.memory),
                ]
                .map(|(label, color)| Span::styled(label, Style::default().fg(color)))
                .to_vec(),
            ),
        );
    }
    let status = if form.busy {
        "Saving…"
    } else if let Some(error) = &form.error {
        error
    } else if indices.is_empty() {
        "No matching color schemes · / edits Filter"
    } else {
        "✓ Saved scheme · Applies to panels, shortcuts, selections and graphs"
    };
    f.render_widget(
        Paragraph::new(status)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(if form.error.is_some() {
                theme.error
            } else {
                theme.muted
            })),
        Rect::new(
            area.x + 1,
            area.bottom().saturating_sub(3),
            area.width.saturating_sub(2),
            3,
        ),
    );
}

pub(super) fn tabs(
    theme: Theme,
    f: &mut Frame,
    tab: usize,
    area: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    let names = crate::app::settings::TABS;
    let mut start = 0;
    while start < tab
        && names[start..=tab]
            .iter()
            .map(|n| n.len() as u16 + 3)
            .sum::<u16>()
            > area.width
    {
        start += 1;
    }
    let mut x = area.x;
    for (i, name) in names.iter().enumerate().skip(start) {
        if x >= area.right() {
            break;
        }
        let width = name.len() as u16 + 3;
        let rect = Rect::new(x, area.y, width.min(area.right().saturating_sub(x)), 1);
        f.render_widget(
            Paragraph::new(format!(" {name} ")).style(if tab == i {
                theme.selected()
            } else {
                Style::default().fg(theme.text)
            }),
            rect,
        );
        hits.push((rect, Hit::Setting(i)));
        x += width;
    }
}
pub(super) fn runtime(
    theme: Theme,
    f: &mut Frame,
    a: &Application,
    form: &RuntimeForm,
    area: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(2),
        Constraint::Length(2),
    ])
    .split(area);
    text(
        f,
        parts[0],
        Line::styled(
            if form.tab == 6 {
                format!("Backend maintenance · {}/{}", form.field + 1, ACTIONS.len())
            } else {
                format!(
                    "{} configuration · {}/{} · r refreshes",
                    if a.managed.target {
                        "Persistent"
                    } else {
                        "Runtime"
                    },
                    form.field + 1,
                    form.fields().len()
                )
            },
            Style::default().fg(theme.muted),
        ),
    );
    let indices = a.setting_indices(form.tab);
    let capacity = parts[1].height as usize;
    let position = indices.iter().position(|i| *i == form.field).unwrap_or(0);
    let offset = position.saturating_sub(capacity.saturating_sub(1));
    for (position, &i) in indices.iter().enumerate().skip(offset).take(capacity) {
        let rect = row(parts[1], (position - offset) as u16);
        let (label, value, available) = if form.tab == 6 {
            (ACTIONS[i].label, String::new(), a.connected)
        } else {
            let field = form.fields()[i];
            let value = a
                .runtime
                .data
                .as_ref()
                .and_then(|d| d.pointer(field.path))
                .filter(|v| !v.is_null());
            let value_text = if form.editing && form.field == i {
                form.input.clone()
            } else {
                value
                    .map(value_text)
                    .unwrap_or_else(|| "Not exposed".into())
            };
            (field.label, value_text, value.is_some())
        };
        let style = if i == form.field {
            theme.selected()
        } else if available {
            Style::default().fg(theme.text)
        } else {
            Style::default().fg(theme.muted)
        };
        let label_width = 25;
        let value_width = rect.width.saturating_sub(label_width) as usize;
        let (display, cursor) = if form.editing
            && form.field == i
            && matches!(form.fields()[i].kind, Kind::Text | Kind::Port)
        {
            input_view(&value, form.cursor, value_width)
        } else {
            (value, 0)
        };
        let safe = crate::backend::display_text(
            &display,
            a.target.as_ref().map_or("", |b| b.secret.as_str()),
        )
        .replace(['\n', '\t'], " ");
        f.render_widget(
            Paragraph::new(format!(" {label:<23} {safe}")).style(style),
            rect,
        );
        if form.editing
            && form.field == i
            && matches!(form.fields()[i].kind, Kind::Text | Kind::Port)
        {
            f.set_cursor_position((rect.x + label_width + cursor as u16, rect.y));
        }
        hits.push((rect, Hit::RuntimeField(i)));
    }
    let hint = if indices.is_empty() {
        "No matching settings · / edits Filter".into()
    } else if form.tab == 6 {
        ACTIONS[form.field].warning.to_string()
    } else {
        let field = form.fields()[form.field];
        if form.editing {
            match field.kind {
                Kind::Toggle => "←/→ or h/l choose false / true · ↵ saves".into(),
                Kind::Choice(c) => format!("←/→ or h/l choose {} · ↵ saves", c.join(" / ")),
                _ => "↵ saves · Esc cancels · Ctrl+u clears".into(),
            }
        } else {
            field.hint.into()
        }
    };
    f.render_widget(
        Paragraph::new(hint)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(theme.muted)),
        parts[2],
    );
    let status = if form.confirm {
        format!(
            "Run {}?  {}",
            ACTIONS[form.field].label,
            if form.yes {
                "[ YES ]   No"
            } else {
                "Yes   [ NO ]"
            }
        )
    } else {
        a.runtime.status.clone()
    };
    f.render_widget(
        Paragraph::new(status)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(if form.confirm {
                theme.warning
            } else {
                theme.text
            })),
        parts[3],
    );
}

pub(super) fn backend(
    theme: Theme,
    f: &mut Frame,
    a: &Application,
    form: &crate::app::managed::BackendForm,
    area: Rect,
    hits: &mut Vec<(Rect, Hit)>,
) {
    text(
        f,
        row(area, 0),
        Line::styled(
            if a.managed.active {
                "Managed · core keeps running after this TUI closes"
            } else {
                "External · Connect to an existing core"
            },
            Style::default().fg(theme.muted),
        ),
    );
    if let Some(edit) = &form.edit {
        let labels = if edit.kind == 1 {
            vec!["Executable"]
        } else {
            vec!["Name", if edit.kind == 4 { "File path" } else { "URL" }]
        };
        for (i, label) in labels.iter().enumerate() {
            let rect = row(area, 2 + i as u16 * 2);
            let (display, cursor) = input_view(
                &edit.fields[i],
                if edit.field == i { edit.cursor } else { 0 },
                rect.width.saturating_sub(13) as usize,
            );
            text(
                f,
                rect,
                Line::styled(
                    format!(" {label:<11}{display}"),
                    if edit.field == i {
                        theme.selected()
                    } else {
                        Style::default().fg(theme.text)
                    },
                ),
            );
            hits.push((rect, Hit::BackendInput(i)));
            if edit.field == i {
                f.set_cursor_position((rect.x + 12 + cursor as u16, rect.y));
            }
        }
        text(
            f,
            row(area, 7),
            Line::styled(
                " Tab switches fields · ↵ submits · Esc cancels",
                Style::default().fg(theme.muted),
            ),
        );
    } else {
        let rows = a.backend_rows();
        let indices = a.setting_indices(5);
        let capacity = area.height.saturating_sub(5) as usize;
        let position = indices.iter().position(|i| *i == form.index).unwrap_or(0);
        let offset = position.saturating_sub(capacity.saturating_sub(1));
        for (position, &i) in indices.iter().enumerate().skip(offset).take(capacity) {
            let rect = row(area, 2 + (position - offset) as u16);
            text(
                f,
                rect,
                Line::styled(
                    format!(" {}", rows[i]),
                    if i == form.index {
                        theme.selected()
                    } else {
                        Style::default().fg(theme.text)
                    },
                ),
            );
            hits.push((rect, Hit::BackendRow(i)));
        }
    }
    let message = if form.confirm.is_some() {
        format!(
            "{}?  {}",
            if matches!(form.confirm, Some(crate::managed::Command::Stop)) {
                "Stop the managed core"
            } else {
                "Remove this configuration"
            },
            if form.yes {
                "[ YES ]   No"
            } else {
                "Yes   [ NO ]"
            }
        )
    } else if a.managed.busy {
        "Working…".into()
    } else if !a.managed.active {
        a.config_error
            .clone()
            .unwrap_or_else(|| "Select a connection · e edits its address and secret".into())
    } else if !a.managed.message.is_empty() {
        a.managed.message.clone()
    } else {
        format!("Directory: {}", a.managed.root.display())
    };
    f.render_widget(
        Paragraph::new(message)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(if form.confirm.is_some() {
                theme.warning
            } else {
                theme.text
            })),
        Rect::new(area.x, area.bottom().saturating_sub(2), area.width, 2),
    );
}
