use std::sync::mpsc::{self, Receiver, TryRecvError};

use crossterm::event::KeyCode;
use ratatui::prelude::*;
use ratatui::widgets::Paragraph;

use crate::components::list::{self, ListItem, ListState, ItemStatus};
use crate::components::panel::Panel;
use crate::components::ranchhand_header;
use crate::{ranchhand_k8s, ranchhand_terraform};
use crate::types::*;

#[derive(Debug, Clone)]
struct DiscoveredResource {
    id: String,
    label: String,
    meta: String,
}

type Discovery = Result<Vec<DiscoveredResource>, String>;

pub enum RanchHandAction {
    None,
    Back,
}

pub struct RanchHandDetailView {
    resources_state: ListState,
    resources: Vec<DiscoveredResource>,
    error: Option<String>,
    /// A discovery in flight. It shells out to kubectl or aws, so it runs on
    /// its own thread and `render` picks the answer up when it lands.
    pending: Option<Receiver<Discovery>>,
}

impl RanchHandDetailView {
    pub fn new() -> Self {
        Self {
            resources_state: ListState::new(),
            resources: Vec::new(),
            error: None,
            pending: None,
        }
    }

    pub fn enter(&mut self, ranchhand: &RanchHand) {
        self.resources.clear();
        self.resources_state = ListState::new();
        self.discover(ranchhand);
    }

    fn discover(&mut self, ranchhand: &RanchHand) {
        self.error = None;
        let (tx, rx) = mpsc::channel();
        let ranchhand = ranchhand.clone();
        std::thread::spawn(move || {
            let _ = tx.send(discover(&ranchhand));
        });
        self.pending = Some(rx);
    }

    /// Takes a finished discovery, if one has landed.
    fn poll(&mut self) {
        let Some(rx) = &self.pending else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("discovery stopped unexpectedly".to_string()),
        };
        self.pending = None;
        match result {
            Ok(resources) => self.resources = resources,
            Err(e) => {
                self.resources.clear();
                self.error = Some(e);
            }
        }
    }

    pub fn handle_input(&mut self, key: KeyCode, ranchhand: &RanchHand) -> RanchHandAction {
        match key {
            KeyCode::Esc => return RanchHandAction::Back,
            KeyCode::Char('r') => {
                if self.pending.is_none() {
                    self.discover(ranchhand);
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.resources_state.select_next(self.resources.len());
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.resources_state.select_prev();
            }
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
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(14), // ASCII header with metadata
                Constraint::Length(1),  // status line
                Constraint::Min(1),    // resources
            ])
            .split(area);

        ranchhand_header::render_ranchhand_header(frame, chunks[0], ranchhand);

        self.poll();

        // Status line
        if self.pending.is_some() {
            let status = Paragraph::new("  Discovering resources...")
                .style(Style::default().fg(Color::Yellow));
            frame.render_widget(status, chunks[1]);
        } else if let Some(msg) = &self.error {
            let status = Paragraph::new(format!("  Error: {}", msg))
                .style(Style::default().fg(Color::Red));
            frame.render_widget(status, chunks[1]);
        }

        // Resources panel
        let panel_title = if ranchhand.rh_type == "kubernetes" { "Resources" } else { "Terraform Resources" };
        let panel = Panel {
            title: panel_title,
            focused: true,
            hints: Some("[r] refresh"),
        };
        let inner = panel.render(frame, chunks[2]);

        if self.resources.is_empty() {
            let msg = if self.pending.is_some() {
                "Discovering..."
            } else {
                "No resources found. Press [r] to refresh."
            };
            let text = Paragraph::new(msg)
                .style(Style::default().fg(Color::DarkGray));
            frame.render_widget(text, inner);
        } else {
            let items: Vec<ListItem> = self.resources.iter().map(|r| {
                ListItem {
                    id: r.id.clone(),
                    label: r.label.clone(),
                    status: Some(ItemStatus::Active),
                    meta: Some(r.meta.clone()),
                    actions: vec![],
                    ..Default::default()
                }
            }).collect();

            list::render_list(
                frame, inner, &items,
                &mut self.resources_state,
                true,
                Some(20),
            );
        }
    }

}

/// What the ranch hand's cluster or state file holds right now, as rows.
fn discover(ranchhand: &RanchHand) -> Discovery {
    match ranchhand.rh_type.as_str() {
        "kubernetes" => {
            let found = ranchhand_k8s::discover_k8s_resources(
                ranchhand_k8s::context_of(&ranchhand.config)?,
                ranchhand.config["kubeconfig_path"].as_str(),
                &ranchhand_k8s::private_registries_of(&ranchhand.config),
            )?;
            let namespaces = found.namespaces.iter().map(|ns| DiscoveredResource {
                id: ns.name.clone(),
                label: ns.name.clone(),
                meta: format!("{} livestock, {} critters", ns.livestock_count, ns.critter_count),
            });
            let nodes = found.nodes.iter().map(|node| DiscoveredResource {
                id: format!("node:{}", node.name),
                label: format!("node: {}", node.name),
                meta: node.internal_ip.clone(),
            });
            Ok(namespaces.chain(nodes).collect())
        }
        "terraform" => {
            let found = ranchhand_terraform::discover_terraform_resources(&ranchhand.config, &[])?;
            Ok(found.resources.iter().map(|r| DiscoveredResource {
                id: r.id.clone(),
                label: r.display_name.clone(),
                meta: match &r.endpoint {
                    Some(endpoint) => format!("{} • {}", r.resource_type, endpoint),
                    None => r.resource_type.clone(),
                },
            }).collect())
        }
        other => Err(format!("Unknown type: {}", other)),
    }
}
