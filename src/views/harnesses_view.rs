//! The Harnesses page: which key on a project or livestock row starts which
//! coding agent. `a` (agents) on the dashboard; drawn over it like the help
//! overlay.
//!
//! Deliberately small. One row per harness with its key, whether it is on,
//! whether its CLI is on PATH and its model if config.yaml sets one; switch a
//! harness on or off and change its key. Models are set in config.yaml.
//! Every change is written to config.yaml at once, so there is no save step to
//! forget.

use crossterm::event::KeyCode;
use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};

use crate::harness::{self, Harness, HarnessBinding};

const BRAND_COLOR: Color = Color::Rgb(212, 160, 32);

pub struct HarnessesView {
    /// The `harnesses:` list as it is in config.yaml, edited in place.
    bindings: Vec<HarnessBinding>,
    /// Index into [`Harness::ALL`].
    cursor: usize,
    /// `r` was pressed: the next letter is the row's new key.
    rebinding: bool,
    /// Why the last key did nothing, or what to do next.
    message: Option<String>,
    /// Per [`Harness::ALL`], read once when the page opens: a `which` per
    /// frame would be a subprocess per redraw.
    installed: Vec<bool>,
}

pub enum HarnessesAction {
    None,
    Close,
    /// The bindings changed; write them to config.yaml.
    Save(Vec<HarnessBinding>),
}

impl HarnessesView {
    pub fn new(bindings: Vec<HarnessBinding>) -> Self {
        let installed = Harness::ALL.iter().map(|h| harness::is_installed(*h)).collect();
        Self::with_installed(bindings, installed)
    }

    fn with_installed(bindings: Vec<HarnessBinding>, installed: Vec<bool>) -> Self {
        Self { bindings, cursor: 0, rebinding: false, message: None, installed }
    }

    fn selected(&self) -> Harness {
        Harness::ALL[self.cursor]
    }

    fn binding(&self, h: Harness) -> Option<&HarnessBinding> {
        self.bindings.iter().find(|b| b.harness == h)
    }

    /// The key a harness that is off would get if switched on: its default,
    /// or the first letter nothing else holds.
    fn free_key_for(&self, h: Harness) -> Option<char> {
        std::iter::once(h.default_key())
            .chain('a'..='z')
            .find(|c| harness::validate_key(&c.to_string(), h, &self.bindings).is_ok())
    }

    pub fn handle_key(&mut self, key: KeyCode) -> HarnessesAction {
        if self.rebinding {
            self.rebinding = false;
            return match key {
                KeyCode::Char(c) => self.set_key(c),
                _ => {
                    self.message = None;
                    HarnessesAction::None
                }
            };
        }
        self.message = None;
        match key {
            KeyCode::Esc | KeyCode::Char('a') | KeyCode::Char('q') => HarnessesAction::Close,
            KeyCode::Char('j') | KeyCode::Down => {
                self.cursor = (self.cursor + 1).min(Harness::ALL.len() - 1);
                HarnessesAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.cursor = self.cursor.saturating_sub(1);
                HarnessesAction::None
            }
            KeyCode::Char(' ') | KeyCode::Enter => self.toggle(),
            KeyCode::Char('r') => {
                self.rebinding = true;
                self.message = Some(format!("Press the new key for {}  (Esc cancels)", self.selected().label()));
                HarnessesAction::None
            }
            _ => HarnessesAction::None,
        }
    }

    fn toggle(&mut self) -> HarnessesAction {
        let h = self.selected();
        if self.binding(h).is_some() {
            self.bindings.retain(|b| b.harness != h);
            return HarnessesAction::Save(self.bindings.clone());
        }
        let Some(key) = self.free_key_for(h) else {
            self.message = Some("No free key left".into());
            return HarnessesAction::None;
        };
        self.bindings.push(HarnessBinding { key: key.to_string(), harness: h, model: None });
        if !self.installed[self.cursor] {
            self.message = Some(format!(
                "`{}` isn't on PATH; [{}] appears once it is",
                h.binary(),
                key
            ));
        }
        HarnessesAction::Save(self.bindings.clone())
    }

    /// Give the selected harness key `c`, switching it on if it was off.
    ///
    /// A key another harness holds is swapped rather than refused: giving
    /// Codex `c` hands Claude Codex's old key. Only a key no harness may have
    /// (reserved, or not a letter) is refused.
    fn set_key(&mut self, c: char) -> HarnessesAction {
        let h = self.selected();
        let key = match harness::check_key(&c.to_string()) {
            Ok(key) => key.to_string(),
            Err(e) => {
                self.message = Some(e);
                return HarnessesAction::None;
            }
        };
        let old = self.binding(h).map(|b| b.key.clone());
        if old.as_deref() == Some(key.as_str()) {
            return HarnessesAction::None;
        }
        if let Some(i) = self.bindings.iter().position(|b| b.harness != h && b.key == key) {
            let other = self.bindings[i].harness;
            // Off harnesses hold no key to swap with, so the displaced one
            // takes the first letter left once `key` is spoken for.
            let replacement = old.clone().or_else(|| {
                let mut taken = self.bindings.clone();
                taken.push(HarnessBinding { key: key.clone(), harness: h, model: None });
                ('a'..='z')
                    .find(|c| harness::validate_key(&c.to_string(), other, &taken).is_ok())
                    .map(|c| c.to_string())
            });
            let Some(replacement) = replacement else {
                self.message = Some("No free key left".into());
                return HarnessesAction::None;
            };
            self.message = Some(format!(
                "Swapped: {} is now {}, {} is now {}",
                h.label(),
                key,
                other.label(),
                replacement
            ));
            self.bindings[i].key = replacement;
        }
        match self.bindings.iter_mut().find(|b| b.harness == h) {
            Some(b) => b.key = key,
            None => self.bindings.push(HarnessBinding { key, harness: h, model: None }),
        }
        HarnessesAction::Save(self.bindings.clone())
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let dim = Style::default().fg(Color::DarkGray);
        let mut lines: Vec<Line> = vec![
            Line::from(Span::styled("Which key opens which coding agent on a project or livestock row.", dim)),
            Line::from(""),
            Line::from(Span::styled(
                format!("    {:<5}{:<10}{:<6}{:<12}{}", "key", "harness", "", "installed", "model"),
                dim,
            )),
        ];
        for (i, h) in Harness::ALL.iter().enumerate() {
            let binding = self.binding(*h);
            let key = binding
                .and_then(|b| b.key.chars().next())
                .or_else(|| self.free_key_for(*h))
                .unwrap_or(' ');
            let on = binding.is_some();
            let row_style = if on { Style::default().fg(Color::White) } else { dim };
            let pointer = if i == self.cursor { "›" } else { " " };
            lines.push(Line::from(vec![
                Span::styled(format!(" {}  ", pointer), Style::default().fg(BRAND_COLOR)),
                Span::styled(format!("{:<5}", key), row_style.add_modifier(Modifier::BOLD)),
                Span::styled(format!("{:<10}", h.label()), row_style),
                Span::styled(
                    format!("{:<6}", if on { "on" } else { "off" }),
                    if on { Style::default().fg(Color::Green) } else { dim },
                ),
                Span::styled(format!("{:<12}", if self.installed[i] { "yes" } else { "not on PATH" }), dim),
                Span::styled(
                    binding.and_then(|b| b.model.clone()).unwrap_or_else(|| "default".into()),
                    dim,
                ),
            ]));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Accounts stay with each CLI: sign in with `codex login` or `grok login`, not here.",
            dim,
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled("[space]", Style::default().fg(BRAND_COLOR)),
            Span::styled(" on/off  ", dim),
            Span::styled("[r]", Style::default().fg(BRAND_COLOR)),
            Span::styled(" change key  ", dim),
            Span::styled("[esc]", Style::default().fg(BRAND_COLOR)),
            Span::styled(" close", dim),
        ]));
        if let Some(msg) = &self.message {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(msg.clone(), Style::default().fg(BRAND_COLOR))));
        }

        let content_w = lines.iter().map(|l| l.width()).max().unwrap_or(0) as u16;
        let w = (content_w + 6).min(area.width.saturating_sub(4));
        let h = (lines.len() as u16 + 4).min(area.height.saturating_sub(2));
        let rect = Rect::new(
            area.x + area.width.saturating_sub(w) / 2,
            area.y + area.height.saturating_sub(h) / 2,
            w,
            h,
        );
        frame.render_widget(Clear, rect);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Double)
            .border_style(Style::default().fg(BRAND_COLOR))
            .title(Span::styled(" Harnesses ", Style::default().fg(BRAND_COLOR).add_modifier(Modifier::BOLD)))
            .padding(Padding::new(2, 2, 1, 1));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(action: HarnessesAction) -> Vec<(String, Harness)> {
        match action {
            HarnessesAction::Save(b) => b.into_iter().map(|b| (b.key, b.harness)).collect(),
            _ => panic!("expected a save"),
        }
    }

    #[test]
    fn switching_codex_on_gives_it_o_and_off_removes_it() {
        let mut v = HarnessesView::with_installed(harness::default_bindings(), vec![true, true, true]);
        v.handle_key(KeyCode::Char('j'));
        assert_eq!(
            saved(v.handle_key(KeyCode::Char(' '))),
            vec![("c".into(), Harness::Claude), ("o".into(), Harness::Codex)],
        );
        assert_eq!(saved(v.handle_key(KeyCode::Char(' '))), vec![("c".into(), Harness::Claude)]);
    }

    #[test]
    fn any_free_letter_can_be_chosen_and_a_reserved_one_cannot() {
        let mut v = HarnessesView::with_installed(harness::default_bindings(), vec![true, true, true]);
        v.handle_key(KeyCode::Char('j'));
        v.handle_key(KeyCode::Char(' ')); // codex on, at o

        v.handle_key(KeyCode::Char('r'));
        assert!(matches!(v.handle_key(KeyCode::Char('s')), HarnessesAction::None), "s is shell");
        assert!(v.message.as_deref().unwrap_or("").contains("already does something"));
        v.handle_key(KeyCode::Char('r'));
        assert!(matches!(v.handle_key(KeyCode::Char('1')), HarnessesAction::None));
        v.handle_key(KeyCode::Char('r'));
        assert_eq!(
            saved(v.handle_key(KeyCode::Char('b'))),
            vec![("c".into(), Harness::Claude), ("b".into(), Harness::Codex)],
        );
    }

    /// Giving Codex `c` swaps: Claude takes Codex's old key.
    #[test]
    fn taking_another_harness_key_swaps_the_two() {
        let mut v = HarnessesView::with_installed(harness::default_bindings(), vec![true, true, true]);
        v.handle_key(KeyCode::Char('j'));
        v.handle_key(KeyCode::Char(' ')); // codex on, at o
        v.handle_key(KeyCode::Char('r'));
        assert_eq!(
            saved(v.handle_key(KeyCode::Char('c'))),
            vec![("o".into(), Harness::Claude), ("c".into(), Harness::Codex)],
        );
        assert!(v.message.as_deref().unwrap_or("").contains("Swapped"));
    }

    /// A harness that is off has no key to swap, so the displaced one moves
    /// to the first free letter.
    #[test]
    fn an_off_harness_taking_a_key_moves_the_holder_to_a_free_one() {
        let mut v = HarnessesView::with_installed(harness::default_bindings(), vec![true, true, true]);
        v.handle_key(KeyCode::Char('j')); // codex, off
        v.handle_key(KeyCode::Char('r'));
        assert_eq!(
            saved(v.handle_key(KeyCode::Char('c'))),
            vec![("b".into(), Harness::Claude), ("c".into(), Harness::Codex)],
        );
    }

    #[test]
    fn a_configured_model_is_shown() {
        let mut bindings = harness::default_bindings();
        bindings.push(HarnessBinding { key: "o".into(), harness: Harness::Codex, model: Some("example-model".into()) });
        let v = HarnessesView::with_installed(bindings, vec![true, true, true]);
        assert!(screen(&v).contains("example-model"));
    }

    #[test]
    fn a_harness_off_path_can_be_switched_on_and_says_why_it_is_not_offered() {
        let mut v = HarnessesView::with_installed(harness::default_bindings(), vec![true, false, false]);
        v.handle_key(KeyCode::Char('j'));
        assert_eq!(saved(v.handle_key(KeyCode::Enter)).len(), 2);
        assert!(v.message.as_deref().unwrap_or("").contains("PATH"));
    }

    fn screen(v: &HarnessesView) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| v.render(f, f.area())).unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..30)
            .map(|y| (0..100).map(|x| buf.cell((x, y)).unwrap().symbol().to_string()).collect::<String>() + "\n")
            .collect()
    }

    #[test]
    fn the_page_draws_every_harness() {
        let v = HarnessesView::with_installed(harness::default_bindings(), vec![true, false, false]);
        let screen = screen(&v);
        assert!(screen.contains("Claude"), "{screen}");
        assert!(screen.contains("Codex"), "{screen}");
        assert!(screen.contains("Grok"), "{screen}");
        assert!(screen.contains("not on PATH"), "{screen}");
    }
}
