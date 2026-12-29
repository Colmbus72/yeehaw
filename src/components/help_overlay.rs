use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear, Padding, Paragraph};

use crate::harness::HarnessKey;

const BRAND_COLOR: Color = Color::Rgb(212, 160, 32);

/// Columns the key column is right-aligned in, before its 2 spaces either side.
const KEY_COL: usize = 12;

/// Border on both sides plus [`Padding::new`]'s 2 columns on each — the columns
/// an overlay spends before a single character of content.
const CHROME_W: usize = 2 + 4;
/// The same vertically: one border row each side, one padding row each side.
const CHROME_H: usize = 2 + 2;

/// Narrowest the box is allowed to get. Nothing needs it — the widest row of
/// the widest scope is 45 columns — but a scope with two short bindings in a box
/// hugging them looks like a rendering accident rather than a help panel.
const MIN_W: u16 = 50;

const FOOTER: &str = "Press ? or Esc to close";

struct HotkeyGroup {
    title: &'static str,
    /// Owned because the agent rows are built from the configured keys.
    keys: Vec<(String, String)>,
}

fn owned(keys: &[(&str, &str)]) -> Vec<(String, String)> {
    keys.iter().map(|(k, d)| (k.to_string(), d.to_string())).collect()
}

/// One row per configured agent key, `describe` saying what it does there.
///
/// From the keys actually on offer, so the overlay names the letter the user
/// picked on the Harnesses page and drops a harness that is off or missing.
fn agent_rows(agents: &[HarnessKey], describe: impl Fn(&HarnessKey) -> String) -> Vec<(String, String)> {
    agents.iter().map(|k| (k.key.to_string(), describe(k))).collect()
}

/// Insert `rows` into `keys` right after the row whose key is `after`.
fn insert_after(keys: &mut Vec<(String, String)>, after: &str, rows: Vec<(String, String)>) {
    let at = keys.iter().position(|(k, _)| k == after).map_or(0, |i| i + 1);
    keys.splice(at..at, rows);
}

/// Columns the widest row of these groups needs.
///
/// Derived rather than declared, and that is the point. This overlay has been
/// clipped silently twice: once vertically, when a row was added past the fixed
/// 22 usable lines and `q`/`Q`/`?` simply stopped being drawn, and once
/// horizontally, where `Open Claude / connect to barn` had been rendering as
/// `...connect to bar` for as long as the string has existed — one column over a
/// hardcoded 50. A `Paragraph` inside a `Block` reports neither. Sizing the box
/// from the text means the next long description grows the box instead.
fn content_width(groups: &[HotkeyGroup]) -> usize {
    let mut w = FOOTER.chars().count();
    for group in groups {
        w = w.max(group.title.chars().count());
        for (key, desc) in &group.keys {
            w = w.max(2 + key.chars().count().max(KEY_COL) + 2 + desc.chars().count());
        }
    }
    w
}

pub fn render_help_overlay(frame: &mut Frame, area: Rect, scope: &str, agents: &[HarnessKey]) {
    // Build the content first: both dimensions of the box come from it.
    let groups = get_hotkey_groups(scope, agents);

    let mut lines: Vec<Line> = Vec::new();

    for group in &groups {
        // Section header
        lines.push(Line::from(Span::styled(
            group.title,
            Style::default().fg(BRAND_COLOR).add_modifier(Modifier::BOLD),
        )));

        for (key, desc) in &group.keys {
            let padded_key = format!("  {:>width$}  ", key, width = KEY_COL);
            lines.push(Line::from(vec![
                Span::styled(padded_key, Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
                Span::styled(desc.as_str(), Style::default().fg(Color::DarkGray)),
            ]));
        }

        lines.push(Line::from("")); // spacing
    }

    // Footer
    lines.push(Line::from(Span::styled(
        FOOTER,
        Style::default().fg(Color::DarkGray),
    )));

    // Centered overlay, sized to what it is about to draw. The `min` against the
    // area is the only clipping left, and it takes a terminal too small to hold
    // the list at all.
    let overlay_width = ((content_width(&groups) + CHROME_W) as u16)
        .max(MIN_W)
        .min(area.width.saturating_sub(4));
    let overlay_height = ((lines.len() + CHROME_H) as u16).min(area.height.saturating_sub(4));
    let x = area.x + (area.width.saturating_sub(overlay_width)) / 2;
    let y = area.y + (area.height.saturating_sub(overlay_height)) / 2;

    let overlay_area = Rect::new(x, y, overlay_width, overlay_height);

    // Clear the area behind the overlay
    frame.render_widget(Clear, overlay_area);

    // Draw bordered box
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Double)
        .border_style(Style::default().fg(BRAND_COLOR))
        .title(Span::styled(" Keyboard Shortcuts ", Style::default().fg(BRAND_COLOR).add_modifier(Modifier::BOLD)))
        .padding(Padding::new(2, 2, 1, 1));

    let inner = block.inner(overlay_area);
    frame.render_widget(block, overlay_area);

    let text = Paragraph::new(lines);
    frame.render_widget(text, inner);
}

fn get_hotkey_groups(scope: &str, agents: &[HarnessKey]) -> Vec<HotkeyGroup> {
    let mut groups = Vec::new();

    // Navigation (always present for non-global)
    //
    // The grid is excluded because it is not a list: `j`/`k`/`Tab` reach only
    // the filter panel, and `g`/`G` reach nothing at all. It brings its own
    // sections below.
    if scope != "global" && scope != "sessiongrid" {
        groups.push(HotkeyGroup {
            title: "Navigation",
            keys: owned(&[
                ("j / ↓", "Move down"),
                ("k / ↑", "Move up"),
                ("g", "Go to top"),
                ("G", "Go to bottom"),
                ("Tab", "Switch panel"),
                ("Enter", "Select item"),
                ("/", "Filter the focused list"),
                ("Esc", "Clear filter / go back"),
            ]),
        });
    }

    match scope {
        "global" => {
            groups.push(HotkeyGroup {
                title: "Navigation",
                keys: owned(&[
                    ("j / ↓", "Move down"),
                    ("k / ↑", "Move up"),
                    ("Tab", "Switch panel"),
                    ("Enter", "Select item"),
                    ("/", "Filter the focused list (Esc clears)"),
                    ("1-9", "Switch to a session on this machine"),
                    // Two namespaces, deliberately: a barn waking up must never
                    // renumber a local session under the user's fingers.
                    ("A-Z", "Jump to a session on a connected barn"),
                ]),
            });
            let mut keys = agent_rows(agents, |k| format!("Open {} in project", k.harness.label()));
            // `c` on the Barns panel connects, whatever the agents use. Folded
            // into the agent row when that is also `c`, as it is by default.
            match keys.iter_mut().find(|(k, _)| k == "c") {
                Some(row) => row.1.push_str(" / connect to barn"),
                None => keys.push(("c".into(), "Connect to barn".into())),
            }
            keys.extend(owned(&[
                ("C-d", "Disconnect from barn"),
                ("s", "SSH to barn / open shell"),
                ("n", "Create new item"),
                ("d", "Delete item"),
                ("v", "Live session grid"),
                ("C-s", "Sync with connected barns"),
                ("a", "Agents: which key opens which harness"),
            ]));
            groups.push(HotkeyGroup { title: "Actions", keys });
            groups.push(HotkeyGroup {
                title: "System",
                keys: owned(&[
                    ("C-r", "Restart Yeehaw"),
                    ("q", "Detach session"),
                    ("Q", "Quit & kill session"),
                    ("?", "Toggle help"),
                ]),
            });
        }
        "project" => {
            groups.push(HotkeyGroup {
                title: "Actions",
                keys: owned(&[
                    ("1-9", "Switch to that session"),
                    ("s", "Open shell for livestock"),
                    ("w", "Open wiki"),
                    ("i", "Open issues"),
                    ("e", "Edit project"),
                    ("v", "Live session grid"),
                ]),
            });
            let rows = agent_rows(agents, |k| format!("Open {} for livestock", k.harness.label()));
            insert_after(&mut groups.last_mut().expect("just pushed").keys, "1-9", rows);
        }
        "barn" => {
            groups.push(HotkeyGroup {
                title: "Actions",
                keys: owned(&[
                    ("c", "Connect to barn"),
                    ("C-d", "Disconnect from barn"),
                    ("s", "SSH to barn"),
                    ("e", "Edit barn"),
                    ("v", "Live session grid"),
                ]),
            });
        }
        "worm" => {
            groups.push(HotkeyGroup {
                title: "Actions",
                keys: owned(&[
                    ("t", "Toggle worm enabled/disabled"),
                    ("r", "Run worm now"),
                    ("e", "Edit worm"),
                    ("d", "Delete worm"),
                ]),
            });
        }
        // The live session grid. Every key here is answered by
        // `session_grid::handle_input`, `handle_filter_input`, or the global
        // pre-view handler in `app::run` — nothing aspirational.
        //
        // `l` is why this section exists: it has been bound since the sources
        // filter shipped and was named in no overlay, no header and no bottom
        // bar, which makes it a feature only its author knows about.
        "sessiongrid" => {
            groups.push(HotkeyGroup {
                title: "Session Grid",
                keys: owned(&[
                    ("1-9", "Jump to that session"),
                    ("c", "Agent sessions only (Claude, Codex, Grok)"),
                    ("l", "Local sessions only"),
                    ("f", "Open the filter"),
                    ("v / Esc", "Back"),
                ]),
            });
            groups.push(HotkeyGroup {
                title: "Filter",
                keys: owned(&[
                    ("j / k", "Move"),
                    ("Space", "Toggle row"),
                    ("Esc / f", "Close filter"),
                ]),
            });
            groups.push(HotkeyGroup {
                title: "System",
                keys: owned(&[
                    ("C-r", "Restart Yeehaw"),
                    ("?", "Toggle help"),
                ]),
            });
        }
        "livestock" => {
            groups.push(HotkeyGroup {
                title: "Actions",
                keys: owned(&[
                    ("1-9", "Switch to that session"),
                    ("s", "Open shell"),
                    ("l", "View logs"),
                    ("e", "Edit livestock"),
                ]),
            });
            let rows = agent_rows(agents, |k| format!("Open {}", k.harness.label()));
            insert_after(&mut groups.last_mut().expect("just pushed").keys, "1-9", rows);
        }
        _ => {
            // Generic scope
            groups.push(HotkeyGroup {
                title: "Actions",
                keys: owned(&[
                    ("Esc", "Go back"),
                ]),
            });
        }
    }

    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every scope string `app::help_scope` can hand this overlay.
    ///
    /// Mirrored by hand rather than derived, because the mapping lives in a
    /// match on `AppView` that this module cannot see. `app::tests::
    /// every_view_asks_for_a_scope_this_overlay_knows` is the other half:
    /// it walks the views and checks each one lands on a name in here.
    const SCOPES: &[&str] = &[
        "global",
        "project",
        "barn",
        "worm",
        "livestock",
        "vault",
        "sessiongrid",
        "general",
    ];

    /// Draw the overlay over a `w`x`h` terminal and read the screen back, one
    /// string per row.
    ///
    /// A real `TestBackend` and not a line count, because the failure this
    /// guards is silent: a `Paragraph` inside a `Block` that runs out of room
    /// simply stops drawing. The rows still look right in the source and the
    /// binding is just gone from the screen.
    fn screen(scope: &str, w: u16, h: u16) -> Vec<String> {
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h))
            .expect("test terminal");
        terminal
            .draw(|f| {
                let area = f.area();
                render_help_overlay(f, area, scope, &crate::harness::default_keys());
            })
            .expect("draw");
        let buf = terminal.backend().buffer().clone();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| {
                        buf.cell((x, y))
                            .map(|c| c.symbol().to_string())
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn the_help_overlay_shows_every_binding_without_clipping() {
        // Key and description are asserted as one string, exactly as the
        // renderer lays them out. Searching for them separately would pass on a
        // row that drew the key and clipped the description off the right edge —
        // and would also match the letter `c` in any word on the screen.
        for scope in SCOPES {
            let rows = screen(scope, 120, 40);
            for group in get_hotkey_groups(scope, &crate::harness::default_keys()) {
                assert!(
                    rows.iter().any(|r| r.contains(group.title)),
                    "scope {scope:?} lost the {:?} heading off the overlay:\n{}",
                    group.title,
                    rows.join("\n")
                );
                for (key, desc) in &group.keys {
                    let needle = format!("{:>12}  {}", key, desc);
                    assert!(
                        rows.iter().any(|r| r.contains(&needle)),
                        "scope {scope:?} clipped {key:?} / {desc:?}:\n{}",
                        rows.join("\n")
                    );
                }
            }
            assert!(
                rows.iter().any(|r| r.contains("Press ? or Esc to close")),
                "scope {scope:?} clipped the last row of the overlay:\n{}",
                rows.join("\n")
            );
        }
    }

    /// The sessions panel lists the whole ranch now, and the two halves are
    /// reached by two different namespaces. A capital letter that opens a barn's
    /// session is a key nobody would ever guess.
    #[test]
    fn the_dashboard_help_names_both_session_namespaces() {
        let rows = screen("global", 120, 40);
        let text = rows.join("\n");
        for key in ["1-9", "A-Z"] {
            let needle = format!("{:>12}  ", key);
            assert!(
                rows.iter().any(|r| r.contains(&needle)),
                "the dashboard's help never mentions {key:?}:\n{text}"
            );
        }
    }

    #[test]
    fn the_session_grid_help_lists_every_key_the_grid_answers() {
        // Enumerated from `session_grid::handle_input` and
        // `handle_filter_input`. `l` is the one this task exists for — it has
        // been bound since the sources filter shipped and named nowhere at all —
        // but a section that lists only the new key is no more discoverable than
        // no section, so the whole set is asserted.
        let rows = screen("sessiongrid", 120, 40);
        let text = rows.join("\n");
        for key in ["1-9", "c", "l", "f", "Space", "?"] {
            let needle = format!("{:>12}  ", key);
            assert!(
                rows.iter().any(|r| r.contains(&needle)),
                "the grid's help never mentions {key:?}:\n{text}"
            );
        }
        assert!(
            text.contains("Local sessions only"),
            "`l` is listed without saying what it does:\n{text}"
        );
    }

    /// The overlay names the keys the user chose, not the defaults: give
    /// Codex `b` and the help says `b`; switch Claude off and it says nothing
    /// about Claude.
    #[test]
    fn the_help_names_the_configured_agent_keys() {
        use crate::harness::{Harness, HarnessKey};
        let agents = [HarnessKey { key: 'b', harness: Harness::Codex, model: None }];
        let row = |scope: &str, key: &str| -> Option<String> {
            get_hotkey_groups(scope, &agents)
                .into_iter()
                .flat_map(|g| g.keys)
                .find(|(k, _)| k == key)
                .map(|(_, d)| d)
        };
        assert_eq!(row("global", "b").as_deref(), Some("Open Codex in project"));
        assert_eq!(row("global", "c").as_deref(), Some("Connect to barn"), "c still connects");
        assert_eq!(row("project", "b").as_deref(), Some("Open Codex for livestock"));
        assert_eq!(row("livestock", "b").as_deref(), Some("Open Codex"));
        assert!(row("global", "o").is_none(), "no hard-coded o");
        for scope in ["global", "project", "livestock"] {
            let all: Vec<String> = get_hotkey_groups(scope, &agents).into_iter().flat_map(|g| g.keys).map(|(_, d)| d).collect();
            assert!(!all.iter().any(|d| d.contains("Claude")), "{scope}: Claude is off: {all:?}");
        }
        assert_eq!(
            get_hotkey_groups("global", &crate::harness::default_keys())
                .into_iter()
                .flat_map(|g| g.keys)
                .find(|(k, _)| k == "c")
                .map(|(_, d)| d)
                .as_deref(),
            Some("Open Claude in project / connect to barn"),
        );
    }
}
