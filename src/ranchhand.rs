//! What a ranch hand does: look at a cluster or a Terraform state and record
//! what is there.
//!
//! A ranch hand observes; it does not import. A sync writes one file — the
//! ranch hand's own snapshot under `observed/` — and nothing else. Projects,
//! barns and herds are what a person wrote and stay that way, so the two can
//! never disagree about the same field, and a snapshot is replaced whole, so
//! nothing in it outlives the thing it describes.
//!
//! A herd shows what its ranch hands observed next to what was put in it by
//! hand. The link is the ranch hand's `herd` field, read at display time:
//! nothing observed is ever stored in the herd.

use crate::config;
use crate::ranchhand_k8s;
use crate::ranchhand_terraform;
use crate::types::*;

/// Looks, without recording anything.
pub fn observe(ranchhand: &RanchHand) -> Result<Observed, String> {
    let (workloads, services) = match ranchhand.rh_type.as_str() {
        "kubernetes" => (ranchhand_k8s::observe_workloads(ranchhand)?, vec![]),
        "terraform" => (vec![], ranchhand_terraform::observe_services(&ranchhand.config)?),
        other => return Err(format!("Unknown ranchhand type: {}", other)),
    };
    Ok(Observed {
        ranchhand: ranchhand.name.clone(),
        observed_at: chrono::Utc::now().to_rfc3339(),
        workloads,
        services,
    })
}

/// Looks, replaces the ranch hand's snapshot, and says what changed since the
/// one before.
pub fn sync(ranchhand: &RanchHand) -> Result<String, String> {
    let before = config::load_observed(&ranchhand.name);
    let after = observe(ranchhand)?;
    config::save_observed(&after).map_err(|e| format!("Failed to save what was observed: {:#}", e))?;
    Ok(summary(before.as_ref(), &after))
}

/// Every snapshot feeding a herd: one per ranch hand of the project that names
/// it and has synced on this machine.
pub fn observed_for_herd(project: &str, herd: &str) -> Vec<Observed> {
    config::load_ranchhands_for_project(project)
        .iter()
        .filter(|rh| rh.herd == herd)
        .filter_map(|rh| config::load_observed(&rh.name))
        .collect()
}

/// `2/3` replicas and the image tag, cut short when it is a commit hash.
pub fn workload_meta(workload: &ObservedWorkload) -> String {
    let tag: String = workload.image_tag.as_deref().unwrap_or("latest").chars().take(12).collect();
    format!("{}/{} • {}", workload.ready, workload.desired, tag)
}

/// `postgresql • host:5432`, or as much of that as is known.
pub fn service_meta(service: &ObservedService) -> String {
    match (&service.endpoint, service.port) {
        (Some(endpoint), Some(port)) => format!("{} • {}:{}", service.service, endpoint, port),
        (Some(endpoint), None) => format!("{} • {}", service.service, endpoint),
        _ => service.service.clone(),
    }
}

fn summary(before: Option<&Observed>, after: &Observed) -> String {
    let mut lines = vec![format!(
        "Observed {} workloads and {} services.",
        after.workloads.len(),
        after.services.len()
    )];
    match before {
        None => lines.push("First observation, so there is nothing to compare it with.".to_string()),
        Some(before) => {
            let changed = changes(before, after);
            if changed.is_empty() {
                lines.push("No change since the last observation.".to_string());
            } else {
                lines.push("Since the last observation:".to_string());
                lines.extend(changed);
            }
        }
    }
    lines.join("\n")
}

/// What differs between two snapshots, one line each. Replica counts are left
/// out: they move during every deploy and are not a change to what runs.
fn changes(before: &Observed, after: &Observed) -> Vec<String> {
    let workload_key = |w: &ObservedWorkload| format!("{}/{} ({})", w.namespace, w.name, w.kind);
    let mut lines = Vec::new();

    for now in &after.workloads {
        match before.workloads.iter().find(|w| workload_key(w) == workload_key(now)) {
            None => lines.push(format!("+ {} at {}", workload_key(now), now.image)),
            Some(was) if was.image != now.image => {
                lines.push(format!("~ {}: {} -> {}", workload_key(now), was.image, now.image))
            }
            Some(_) => {}
        }
    }
    for was in &before.workloads {
        if !after.workloads.iter().any(|w| workload_key(w) == workload_key(was)) {
            lines.push(format!("- {}", workload_key(was)));
        }
    }

    for now in &after.services {
        match before.services.iter().find(|s| s.resource == now.resource && s.name == now.name) {
            None => lines.push(format!("+ {} ({})", now.name, now.resource)),
            Some(was) if was.endpoint != now.endpoint || was.port != now.port => {
                lines.push(format!("~ {}: endpoint is now {}", now.name, service_meta(now)))
            }
            Some(_) => {}
        }
    }
    for was in &before.services {
        if !after.services.iter().any(|s| s.resource == was.resource && s.name == was.name) {
            lines.push(format!("- {} ({})", was.name, was.resource));
        }
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workload(name: &str, image: &str, ready: u32) -> ObservedWorkload {
        ObservedWorkload {
            name: name.into(),
            kind: "Deployment".into(),
            namespace: "staging".into(),
            image: image.into(),
            image_tag: image.split_once(':').map(|(_, tag)| tag.to_string()),
            ready,
            desired: 2,
            private: true,
        }
    }

    fn service(name: &str, endpoint: &str) -> ObservedService {
        ObservedService {
            name: name.into(),
            service: "postgresql".into(),
            resource: format!("aws_db_instance.{name}"),
            endpoint: Some(endpoint.into()),
            port: Some(5432),
        }
    }

    fn observed(workloads: Vec<ObservedWorkload>, services: Vec<ObservedService>) -> Observed {
        Observed {
            ranchhand: "cluster".into(),
            observed_at: "2026-01-01T00:00:00+00:00".into(),
            workloads,
            services,
        }
    }

    #[test]
    fn changes_name_what_was_added_removed_and_redeployed() {
        let before = observed(
            vec![workload("api", "registry.example.com/api:v1", 2), workload("old", "registry.example.com/old:v1", 2)],
            vec![service("main", "db.example.com"), service("gone", "gone.example.com")],
        );
        let after = observed(
            vec![workload("api", "registry.example.com/api:v2", 2), workload("new", "registry.example.com/new:v1", 2)],
            vec![service("main", "db2.example.com"), service("fresh", "fresh.example.com")],
        );

        assert_eq!(changes(&before, &after), [
            "~ staging/api (Deployment): registry.example.com/api:v1 -> registry.example.com/api:v2",
            "+ staging/new (Deployment) at registry.example.com/new:v1",
            "- staging/old (Deployment)",
            "~ main: endpoint is now postgresql • db2.example.com:5432",
            "+ fresh (aws_db_instance.fresh)",
            "- gone (aws_db_instance.gone)",
        ]);
    }

    /// Pods coming and going mid-deploy is not a change to what runs.
    #[test]
    fn a_replica_count_alone_is_not_a_change() {
        let before = observed(vec![workload("api", "registry.example.com/api:v1", 2)], vec![]);
        let after = observed(vec![workload("api", "registry.example.com/api:v1", 1)], vec![]);
        assert!(changes(&before, &after).is_empty());
        assert!(summary(Some(&before), &after).contains("No change"));
    }

    #[test]
    fn a_first_observation_has_nothing_to_compare_with() {
        let after = observed(vec![workload("api", "registry.example.com/api:v1", 2)], vec![]);
        let text = summary(None, &after);
        assert!(text.starts_with("Observed 1 workloads and 0 services."), "{text}");
        assert!(text.contains("First observation"), "{text}");
    }

    #[test]
    fn a_long_tag_is_cut_and_a_missing_one_reads_latest() {
        let hash = workload("api", "registry.example.com/api:0123456789abcdef0123", 1);
        assert_eq!(workload_meta(&hash), "1/2 • 0123456789ab");
        let untagged = workload("api", "registry.example.com/api", 2);
        assert_eq!(workload_meta(&untagged), "2/2 • latest");
    }

    /// A herd is fed by the ranch hands of its own project that name it, and
    /// only by those that have observed something on this machine.
    #[test]
    fn a_herd_shows_what_its_own_ranch_hands_observed() {
        let _ranch = crate::testing::temp_ranch();
        let ranchhand = |name: &str, project: &str, herd: &str| {
            let mut rh: RanchHand = serde_yaml::from_str(&format!(
                "name: {name}\nproject: {project}\ntype: kubernetes\nconfig: {{}}\n\
                 sync_settings: {{auto_sync: false}}\nherd: {herd}\n"
            ))
            .unwrap();
            config::save_ranchhand(&mut rh).unwrap();
        };
        ranchhand("staging-cluster", "api", "staging");
        ranchhand("staging-db", "api", "staging");
        ranchhand("prod-cluster", "api", "prod");
        ranchhand("other-staging", "web", "staging");
        ranchhand("never-synced", "api", "staging");

        for name in ["staging-cluster", "staging-db", "prod-cluster", "other-staging"] {
            let mut seen = observed(vec![], vec![]);
            seen.ranchhand = name.into();
            config::save_observed(&seen).unwrap();
        }

        let mut names: Vec<String> =
            observed_for_herd("api", "staging").into_iter().map(|o| o.ranchhand).collect();
        names.sort();
        assert_eq!(names, ["staging-cluster", "staging-db"]);
    }

    #[test]
    fn deleting_a_ranch_hand_removes_what_it_observed() {
        let _ranch = crate::testing::temp_ranch();
        let mut rh: RanchHand = serde_yaml::from_str(
            "name: cluster\nproject: api\ntype: kubernetes\nconfig: {}\n\
             sync_settings: {auto_sync: false}\nherd: staging\n",
        )
        .unwrap();
        config::save_ranchhand(&mut rh).unwrap();
        config::save_observed(&observed(vec![], vec![])).unwrap();
        assert!(config::load_observed("cluster").is_some());

        assert!(config::delete_ranchhand("cluster").unwrap());
        assert!(config::load_observed("cluster").is_none());
    }
}
