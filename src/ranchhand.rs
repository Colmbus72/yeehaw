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

/// The `source` tag on anything a ranch hand produced, before its name.
pub const SOURCE_PREFIX: &str = "ranchhand:";

/// The barn that stands for a Kubernetes ranch hand's cluster: the one whose
/// connection names the same context.
pub fn cluster_barn(ranchhand: &RanchHand) -> Option<Barn> {
    let context = ranchhand_k8s::context_of(&ranchhand.config).ok()?;
    config::load_barns().into_iter().find(|barn| {
        barn.connection_type.as_deref() == Some("kubernetes")
            && barn
                .connection_config
                .as_ref()
                .is_some_and(|c| c.context == context && c.node.is_none())
    })
}

/// Gives a Kubernetes ranch hand's cluster a barn if it has none: one per
/// cluster, named after the first ranch hand to watch it. Written once and
/// the user's from then on — a sync never touches it.
///
/// `Ok(Some(name))` when it created one.
pub fn ensure_cluster_barn(ranchhand: &RanchHand) -> Result<Option<String>, String> {
    if ranchhand.rh_type != "kubernetes" || cluster_barn(ranchhand).is_some() {
        return Ok(None);
    }
    // No context yet means no cluster to stand for.
    let Ok(context) = ranchhand_k8s::context_of(&ranchhand.config) else {
        return Ok(None);
    };
    let mut barn = Barn {
        name: ranchhand.name.clone(),
        connection_type: Some("kubernetes".to_string()),
        connection_config: Some(K8sBarnConnectionConfig { context: context.to_string(), node: None }),
        // Reached with kubectl, never over ssh.
        connectable: Some(false),
        ..Default::default()
    };
    config::create_barn(&mut barn).map_err(|e| format!("{:#}", e))?;
    Ok(Some(barn.name))
}

/// An observed workload in the shape the livestock views take, so it opens,
/// tails and shells like any other. Built on the way to the screen and never
/// stored: `k8s_metadata.kind` is what says so.
pub fn as_livestock(ranchhand: &RanchHand, workload: &ObservedWorkload) -> Livestock {
    Livestock {
        name: workload.name.clone(),
        path: workload.image.clone(),
        barn: cluster_barn(ranchhand).map(|barn| barn.name),
        repo: None,
        branch: None,
        log_path: None,
        env_path: None,
        source: Some(format!("{}{}", SOURCE_PREFIX, ranchhand.name)),
        k8s_metadata: Some(K8sLivestockMetadata {
            namespace: workload.namespace.clone(),
            pod_name: String::new(),
            deployment: Some(workload.name.clone()),
            image: workload.image.clone(),
            image_tag: workload.image_tag.clone(),
            kind: Some(workload.kind.clone()),
        }),
        trails: vec![],
    }
}

/// The ranch hand behind a livestock built by [`as_livestock`], and `None` for
/// every livestock a person wrote.
pub fn observer_of(livestock: &Livestock) -> Option<RanchHand> {
    livestock.k8s_metadata.as_ref()?.kind.as_ref()?;
    let name = livestock.source.as_deref()?.strip_prefix(SOURCE_PREFIX)?;
    config::load_ranchhands().into_iter().find(|rh| rh.name == name)
}

/// The command that prints an observed livestock's last `lines` log lines.
/// `None` for a livestock that is not an observed one.
pub fn logs_command(livestock: &Livestock, lines: u32) -> Option<Result<String, String>> {
    let ranchhand = observer_of(livestock)?;
    Some(ranchhand_k8s::logs_command(&ranchhand.config, livestock.k8s_metadata.as_ref()?, lines))
}

/// The command that opens a shell in an observed livestock, as [`logs_command`].
pub fn shell_command(livestock: &Livestock) -> Option<Result<String, String>> {
    let ranchhand = observer_of(livestock)?;
    Some(ranchhand_k8s::exec_command(&ranchhand.config, livestock.k8s_metadata.as_ref()?))
}

/// Runs a read command and returns what it printed. A failure is its last
/// line of stderr; a non-zero exit that said nothing — `grep` matching no
/// line — is just no output.
pub fn run(command: &str) -> Result<String, String> {
    let output = std::process::Command::new("sh")
        .args(["-c", command])
        .output()
        .map_err(|e| format!("Could not run kubectl: {}", e))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && !stderr.trim().is_empty() {
        return Err(stderr.trim().lines().last().unwrap_or("").to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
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

    fn k8s_ranchhand(name: &str, context: &str) -> RanchHand {
        let mut rh: RanchHand = serde_yaml::from_str(&format!(
            "name: {name}\nproject: api\ntype: kubernetes\nconfig: {{context: {context}}}\n\
             sync_settings: {{auto_sync: false}}\nherd: staging\n"
        ))
        .unwrap();
        config::save_ranchhand(&mut rh).unwrap();
        rh
    }

    /// One barn per cluster: a second ranch hand on the same context shares
    /// the first one's, and asking twice creates nothing new.
    #[test]
    fn a_cluster_gets_one_barn_however_many_ranch_hands_watch_it() {
        let _ranch = crate::testing::temp_ranch();
        let web = k8s_ranchhand("staging-web", "staging");
        let workers = k8s_ranchhand("staging-workers", "staging");
        let prod = k8s_ranchhand("prod-web", "prod");

        assert_eq!(ensure_cluster_barn(&web).unwrap().as_deref(), Some("staging-web"));
        assert_eq!(ensure_cluster_barn(&web).unwrap(), None);
        assert_eq!(ensure_cluster_barn(&workers).unwrap(), None);
        assert_eq!(ensure_cluster_barn(&prod).unwrap().as_deref(), Some("prod-web"));

        assert_eq!(cluster_barn(&workers).unwrap().name, "staging-web");
        assert_eq!(config::load_barns().iter().filter(|b| !config::is_local_barn(b)).count(), 2);
        let barn = cluster_barn(&web).unwrap();
        assert_eq!(barn.connectable, Some(false), "a cluster is not reached over ssh");
        assert_eq!(barn.source, None, "the barn is the user's once written");
    }

    #[test]
    fn a_terraform_ranch_hand_or_one_with_no_context_gets_no_barn() {
        let _ranch = crate::testing::temp_ranch();
        let mut terraform = k8s_ranchhand("state", "ignored");
        terraform.rh_type = "terraform".into();
        assert_eq!(ensure_cluster_barn(&terraform).unwrap(), None);

        let mut blank = k8s_ranchhand("blank", "x");
        blank.config = serde_yaml::from_str("{}").unwrap();
        assert_eq!(ensure_cluster_barn(&blank).unwrap(), None);
        assert!(config::load_barns().iter().all(config::is_local_barn));
    }

    /// An observed workload reads as a livestock on its cluster's barn, and
    /// is told apart from one a person wrote — or an old import left behind.
    #[test]
    fn an_observed_workload_becomes_a_livestock_that_knows_its_observer() {
        let _ranch = crate::testing::temp_ranch();
        let rh = k8s_ranchhand("staging-web", "staging");
        ensure_cluster_barn(&rh).unwrap();

        let livestock = as_livestock(&rh, &workload("api", "registry.example.com/api:v1", 2));
        assert_eq!(livestock.barn.as_deref(), Some("staging-web"));
        assert_eq!(observer_of(&livestock).unwrap().name, "staging-web");
        assert_eq!(
            logs_command(&livestock, 20).unwrap().unwrap(),
            "kubectl --context='staging' --request-timeout=10s logs 'deployment/api' -n 'staging' --tail=20"
        );

        let mut written: Livestock = serde_yaml::from_str("name: web\npath: /srv/web\n").unwrap();
        assert!(observer_of(&written).is_none());
        assert!(logs_command(&written, 20).is_none());

        // What an old import stored: the tag, a pod, and no kind.
        written.source = Some("ranchhand:staging-web".into());
        written.k8s_metadata = Some(K8sLivestockMetadata {
            kind: None,
            pod_name: "api-5d4f-abcde".into(),
            ..livestock.k8s_metadata.clone().unwrap()
        });
        assert!(observer_of(&written).is_none());
    }

    #[test]
    fn a_failed_read_reports_its_last_line_and_a_silent_one_is_empty() {
        assert_eq!(run("printf 'a\\nb\\n'").unwrap(), "a\nb\n");
        assert_eq!(run("printf 'retry\\nboom\\n' >&2; exit 1").unwrap_err(), "boom");
        assert_eq!(run("printf 'x\\n' | grep nothing").unwrap(), "");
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
