use crossterm::event::KeyCode;
use ratatui::prelude::*;

use crate::components::herd_header;
use crate::components::list::{self, ListItem, ListState, ItemStatus, RowStyle};
use crate::components::panel::Panel;
use crate::ranchhand;
use crate::types::*;
use crate::views::livestock_detail::format_time_ago;

#[derive(Debug, Clone, Copy, PartialEq)]
enum FocusedPanel {
    Livestock,
    Critters,
}

pub enum HerdAction {
    None,
    SelectLivestock(usize),
    SelectCritter(usize),
    /// A workload one of the herd's ranch hands observed.
    OpenObserved { ranchhand: String, workload: ObservedWorkload },
}

/// What a row in either panel stands for.
#[derive(Debug, Clone, PartialEq)]
enum Row {
    /// A ranch hand's heading, or a managed service: nothing to open.
    Inert,
    /// The index of a hand-picked member in the herd's own list.
    Pinned(usize),
    Observed { ranchhand: String, workload: ObservedWorkload },
}

pub struct HerdDetailView {
    focused_panel: FocusedPanel,
    livestock_state: ListState,
    critters_state: ListState,
}

impl HerdDetailView {
    pub fn new() -> Self {
        Self {
            focused_panel: FocusedPanel::Livestock,
            livestock_state: ListState::new(),
            critters_state: ListState::new(),
        }
    }

    pub fn handle_input(
        &mut self,
        key: KeyCode,
        project: &Project,
        herd: &Herd,
    ) -> HerdAction {
        if key == KeyCode::Tab {
            self.focused_panel = match self.focused_panel {
                FocusedPanel::Livestock => FocusedPanel::Critters,
                FocusedPanel::Critters => FocusedPanel::Livestock,
            };
            return HerdAction::None;
        }

        let observed = ranchhand::observed_for_herd(&project.name, &herd.name);
        match self.focused_panel {
            FocusedPanel::Livestock => {
                let (items, data) = livestock_rows(project, herd, &observed);
                match key {
                    KeyCode::Char('j') | KeyCode::Down => self.livestock_state.select_next_selectable(&items),
                    KeyCode::Char('k') | KeyCode::Up => self.livestock_state.select_prev_selectable(&items),
                    KeyCode::Enter => {
                        match data.get(self.livestock_state.selected).cloned() {
                            Some(Row::Pinned(idx)) => return HerdAction::SelectLivestock(idx),
                            Some(Row::Observed { ranchhand, workload }) => {
                                return HerdAction::OpenObserved { ranchhand, workload };
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            FocusedPanel::Critters => {
                let (items, data) = critter_rows(herd, &observed);
                match key {
                    KeyCode::Char('j') | KeyCode::Down => self.critters_state.select_next_selectable(&items),
                    KeyCode::Char('k') | KeyCode::Up => self.critters_state.select_prev_selectable(&items),
                    KeyCode::Enter => {
                        match data.get(self.critters_state.selected).cloned() {
                            Some(Row::Pinned(idx)) => return HerdAction::SelectCritter(idx),
                            Some(Row::Observed { ranchhand, workload }) => {
                                return HerdAction::OpenObserved { ranchhand, workload };
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }

        HerdAction::None
    }

    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        project: &Project,
        herd: &Herd,
        _barns: &[Barn],
    ) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(10), // ASCII header with metadata
                Constraint::Min(1),     // content
            ])
            .split(area);

        let observed = ranchhand::observed_for_herd(&project.name, &herd.name);
        let (livestock_items, _) = livestock_rows(project, herd, &observed);
        let (critter_items, _) = critter_rows(herd, &observed);
        let count = |items: &[ListItem]| items.iter().filter(|i| i.selectable()).count();

        herd_header::render_herd_header(
            frame,
            chunks[0],
            herd,
            &project.name,
            count(&livestock_items),
            count(&critter_items),
        );

        // Two panels
        let panels = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(50),
                Constraint::Percentage(50),
            ])
            .margin(1)
            .split(chunks[1]);

        let livestock_panel = Panel {
            title: "Livestock",
            focused: self.focused_panel == FocusedPanel::Livestock,
            hints: None,
        };
        let livestock_inner = livestock_panel.render(frame, panels[0]);
        self.livestock_state.settle_on_selectable(&livestock_items);
        list::render_list(
            frame,
            livestock_inner,
            &livestock_items,
            &mut self.livestock_state,
            self.focused_panel == FocusedPanel::Livestock,
            Some(10),
        );

        let critters_panel = Panel {
            title: "Critters",
            focused: self.focused_panel == FocusedPanel::Critters,
            hints: None,
        };
        let critters_inner = critters_panel.render(frame, panels[1]);
        self.critters_state.settle_on_selectable(&critter_items);
        list::render_list(
            frame,
            critters_inner,
            &critter_items,
            &mut self.critters_state,
            self.focused_panel == FocusedPanel::Critters,
            Some(10),
        );
    }
}

/// The heading over one ranch hand's rows: who saw them, and how long ago.
fn observed_heading(observed: &Observed) -> ListItem {
    ListItem {
        id: format!("observed:{}", observed.ranchhand),
        label: format!("── {}, {} ──", observed.ranchhand, format_time_ago(&observed.observed_at)),
        style: RowStyle::Heading,
        ..Default::default()
    }
}

fn workload_item(workload: &ObservedWorkload) -> ListItem {
    let status = if workload.desired == 0 {
        ItemStatus::Inactive
    } else if workload.ready >= workload.desired {
        ItemStatus::Active
    } else {
        ItemStatus::Error
    };
    ListItem {
        id: format!("{}/{}", workload.namespace, workload.name),
        label: workload.name.clone(),
        status: Some(status),
        meta: Some(ranchhand::workload_meta(workload)),
        ..Default::default()
    }
}

/// The livestock panel's rows: what was put in the herd by hand, then — under
/// a heading per ranch hand — the user's own workloads each one observed. The
/// second list is what each row stands for.
fn livestock_rows(project: &Project, herd: &Herd, observed: &[Observed]) -> (Vec<ListItem>, Vec<Row>) {
    let mut items = Vec::new();
    let mut data = Vec::new();

    for (i, ls_name) in herd.livestock.iter().enumerate() {
        let ls = project.livestock.iter().find(|l| l.name == *ls_name);
        // `local` for anything on this machine, adoption's real barn name
        // included: see `config::barn_label`.
        let meta = ls.map(|l| crate::config::barn_label(l).to_string());
        items.push(ListItem {
            id: ls_name.clone(),
            label: ls_name.clone(),
            status: Some(ItemStatus::Active),
            meta,
            ..Default::default()
        });
        data.push(Row::Pinned(i));
    }

    for seen in observed {
        let workloads: Vec<&ObservedWorkload> = seen.workloads.iter().filter(|w| w.private).collect();
        if workloads.is_empty() {
            continue;
        }
        items.push(observed_heading(seen));
        data.push(Row::Inert);
        for workload in workloads {
            items.push(workload_item(workload));
            data.push(Row::Observed { ranchhand: seen.ranchhand.clone(), workload: workload.clone() });
        }
    }

    (items, data)
}

/// The critters panel's rows, as [`livestock_rows`]: hand-picked critters,
/// then each ranch hand's other workloads and managed services.
fn critter_rows(herd: &Herd, observed: &[Observed]) -> (Vec<ListItem>, Vec<Row>) {
    let mut items = Vec::new();
    let mut data = Vec::new();

    for (i, cr) in herd.critters.iter().enumerate() {
        items.push(ListItem {
            id: format!("{}:{}", cr.barn, cr.critter),
            label: cr.critter.clone(),
            status: Some(ItemStatus::Active),
            meta: Some(cr.barn.clone()),
            ..Default::default()
        });
        data.push(Row::Pinned(i));
    }

    for seen in observed {
        let workloads: Vec<&ObservedWorkload> = seen.workloads.iter().filter(|w| !w.private).collect();
        if workloads.is_empty() && seen.services.is_empty() {
            continue;
        }
        items.push(observed_heading(seen));
        data.push(Row::Inert);
        for workload in workloads {
            items.push(workload_item(workload));
            data.push(Row::Observed { ranchhand: seen.ranchhand.clone(), workload: workload.clone() });
        }
        for service in &seen.services {
            items.push(ListItem {
                id: service.resource.clone(),
                label: service.name.clone(),
                meta: Some(ranchhand::service_meta(service)),
                ..Default::default()
            });
            data.push(Row::Inert);
        }
    }

    (items, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn herd() -> Herd {
        serde_yaml::from_str(
            "name: staging\nlivestock: [web]\ncritters:\n- {barn: pi, critter: nginx}\n",
        )
        .unwrap()
    }

    fn project() -> Project {
        serde_yaml::from_str("name: api\npath: /srv/api\n").unwrap()
    }

    fn observed() -> Observed {
        serde_yaml::from_str(
            "ranchhand: cluster\nobserved_at: '2026-01-01T00:00:00+00:00'\n\
             workloads:\n\
             - {name: api, kind: Deployment, namespace: staging, image: 'registry.example.com/api:v1', image_tag: v1, ready: 2, desired: 2, private: true}\n\
             - {name: cache, kind: StatefulSet, namespace: staging, image: redis, image_tag: null, ready: 0, desired: 1, private: false}\n\
             services:\n\
             - {name: main-db, service: postgresql, resource: aws_db_instance.main, endpoint: db.example.com, port: 5432}\n",
        )
        .unwrap()
    }

    /// Hand-picked members come first and keep their index; what a ranch hand
    /// observed follows under its heading and maps to no herd entry.
    #[test]
    fn observed_rows_follow_the_hand_picked_ones_under_a_heading() {
        let (items, data) = livestock_rows(&project(), &herd(), &[observed()]);
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels[0], "web");
        assert!(labels[1].starts_with("── cluster, "), "{}", labels[1]);
        assert_eq!(labels[2], "api");
        assert_eq!(data[..2], [Row::Pinned(0), Row::Inert]);
        assert!(
            matches!(&data[2], Row::Observed { ranchhand, workload } if ranchhand == "cluster" && workload.name == "api"),
            "{:?}",
            data[2]
        );
        assert!(!items[1].selectable());
        assert_eq!(items[2].meta.as_deref(), Some("2/2 • v1"));
    }

    /// The user's own workloads are livestock; everything else a ranch hand
    /// saw is a critter, managed services included.
    #[test]
    fn other_workloads_and_services_are_critters() {
        let (items, data) = critter_rows(&herd(), &[observed()]);
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(&labels[..1], ["nginx"]);
        assert_eq!(&labels[2..], ["cache", "main-db"]);
        assert_eq!(data[..2], [Row::Pinned(0), Row::Inert]);
        assert!(matches!(&data[2], Row::Observed { workload, .. } if workload.name == "cache"));
        assert_eq!(data[3], Row::Inert, "a managed service has nothing to open");
        assert_eq!(items[2].status, Some(ItemStatus::Error), "nothing ready of one wanted");
        assert_eq!(items[3].meta.as_deref(), Some("postgresql • db.example.com:5432"));
    }

    /// A ranch hand with nothing for a panel adds no heading to it.
    #[test]
    fn a_snapshot_with_nothing_for_a_panel_adds_no_heading() {
        let mut seen = observed();
        seen.workloads.retain(|w| !w.private);
        let (items, _) = livestock_rows(&project(), &herd(), &[seen]);
        assert_eq!(items.len(), 1);
    }
}
