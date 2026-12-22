use std::sync::mpsc::{self, Receiver, TryRecvError};

use crossterm::event::KeyCode;
use ratatui::prelude::*;
use ratatui::widgets::Paragraph;

use crate::components::list::{self, ListItem, ListState};
use crate::components::panel::Panel;
use crate::components::ranchhand_header;
use crate::config;
use crate::ranchhand;
use crate::types::*;

pub enum RanchHandAction {
    None,
    Back,
}

/// A ranch hand and what it last observed. Opening it reads the stored
/// snapshot and nothing else, so it is instant and works with the cluster out
/// of reach; `s` goes and looks again.
pub struct RanchHandDetailView {
    resources_state: ListState,
    observed: Option<Observed>,
    /// The outcome of the last sync: what changed, or why it failed.
    status: Option<Result<String, String>>,
    /// A sync in flight. It shells out to kubectl or aws, so it runs on its
    /// own thread and `render` picks the answer up when it lands.
    pending: Option<Receiver<Result<String, String>>>,
}

impl RanchHandDetailView {
    pub fn new() -> Self {
        Self {
            resources_state: ListState::new(),
            observed: None,
            status: None,
            pending: None,
        }
    }

    pub fn enter(&mut self, ranchhand: &RanchHand) {
        self.resources_state = ListState::new();
        self.observed = config::load_observed(&ranchhand.name);
        self.status = None;
        self.pending = None;
    }

    fn sync(&mut self, ranchhand: &RanchHand) {
        let (tx, rx) = mpsc::channel();
        let ranchhand = ranchhand.clone();
        std::thread::spawn(move || {
            let _ = tx.send(ranchhand::sync(&ranchhand));
        });
        self.pending = Some(rx);
    }

    /// Takes a finished sync, if one has landed.
    fn poll(&mut self, ranchhand: &RanchHand) {
        let Some(rx) = &self.pending else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("sync stopped unexpectedly".to_string()),
        };
        self.pending = None;
        // On failure the old snapshot stays on screen: it is still the last
        // thing that was seen, and its age is in the header.
        self.observed = config::load_observed(&ranchhand.name);
        self.status = Some(result);
    }

    pub fn handle_input(&mut self, key: KeyCode, ranchhand: &RanchHand) -> RanchHandAction {
        let count = self.observed.as_ref().map(rows).map_or(0, |r| r.len());
        match key {
            KeyCode::Esc => return RanchHandAction::Back,
            KeyCode::Char('s') => {
                if self.pending.is_none() {
                    self.sync(ranchhand);
                }
            }
            KeyCode::Char('j') | KeyCode::Down => self.resources_state.select_next(count),
            KeyCode::Char('k') | KeyCode::Up => self.resources_state.select_prev(),
            _ => {}
        }
        RanchHandAction::None
    }

    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        ranchhand: &RanchHand,
    ) {
        self.poll(ranchhand);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(14), // ASCII header with metadata
                Constraint::Length(1),  // status line
                Constraint::Min(1),    // resources
            ])
            .split(area);

        ranchhand_header::render_ranchhand_header(
            frame,
            chunks[0],
            ranchhand,
            self.observed.as_ref().map(|o| o.observed_at.as_str()),
        );

        // Status line: one line, so a sync's summary shows its first.
        let (text, color) = if self.pending.is_some() {
            ("Syncing...".to_string(), Color::Yellow)
        } else {
            match &self.status {
                Some(Ok(summary)) => (summary.lines().next().unwrap_or("").to_string(), Color::Green),
                Some(Err(e)) => (format!("Error: {}", e), Color::Red),
                None => (String::new(), Color::Reset),
            }
        };
        frame.render_widget(Paragraph::new(format!("  {}", text)).style(Style::default().fg(color)), chunks[1]);

        let panel = Panel {
            title: "Observed",
            focused: true,
            hints: Some("[s] sync"),
        };
        let inner = panel.render(frame, chunks[2]);

        let items = self.observed.as_ref().map(rows).unwrap_or_default();
        if items.is_empty() {
            let msg = if self.observed.is_some() {
                "Nothing was there the last time this ranch hand looked."
            } else {
                "Not observed yet. Press [s] to sync."
            };
            frame.render_widget(Paragraph::new(msg).style(Style::default().fg(Color::DarkGray)), inner);
        } else {
            list::render_list(frame, inner, &items, &mut self.resources_state, true, Some(20));
        }
    }
}

/// Everything in a snapshot, one row each.
fn rows(observed: &Observed) -> Vec<ListItem> {
    let workloads = observed.workloads.iter().map(|w| ListItem {
        id: format!("{}/{}", w.namespace, w.name),
        label: format!("{}/{}", w.namespace, w.name),
        meta: Some(format!("{} • {}", w.kind, ranchhand::workload_meta(w))),
        ..Default::default()
    });
    let services = observed.services.iter().map(|s| ListItem {
        id: s.resource.clone(),
        label: s.name.clone(),
        meta: Some(ranchhand::service_meta(s)),
        ..Default::default()
    });
    workloads.chain(services).collect()
}
