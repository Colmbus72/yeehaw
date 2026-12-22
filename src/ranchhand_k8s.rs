use std::process::Command;

use crate::tmux::shell_escape;
use crate::types::*;

// ============================================================================
// K8s API response types
// ============================================================================

#[derive(Debug, serde::Deserialize)]
struct K8sListResponse<T> {
    items: Vec<T>,
}

#[derive(Debug, serde::Deserialize)]
struct K8sNode {
    metadata: K8sNodeMeta,
    status: K8sNodeStatus,
}

#[derive(Debug, serde::Deserialize)]
struct K8sNodeMeta {
    name: String,
}

#[derive(Debug, serde::Deserialize)]
struct K8sNodeStatus {
    addresses: Vec<K8sAddress>,
}

#[derive(Debug, serde::Deserialize)]
struct K8sAddress {
    #[serde(rename = "type")]
    addr_type: String,
    address: String,
}

#[derive(Debug, serde::Deserialize)]
struct K8sNamespace {
    metadata: K8sNamespaceMeta,
}

#[derive(Debug, serde::Deserialize)]
struct K8sNamespaceMeta {
    name: String,
}

#[derive(Debug, serde::Deserialize)]
struct K8sPod {
    metadata: K8sPodMeta,
    spec: K8sPodSpec,
    status: K8sPodStatus,
}

#[derive(Debug, serde::Deserialize)]
struct K8sPodMeta {
    name: String,
    namespace: String,
    #[serde(default, rename = "ownerReferences")]
    owner_references: Vec<K8sOwnerRef>,
}

#[derive(Debug, serde::Deserialize)]
struct K8sOwnerRef {
    kind: String,
    name: String,
}

#[derive(Debug, serde::Deserialize)]
struct K8sPodSpec {
    containers: Vec<K8sContainer>,
}

#[derive(Debug, serde::Deserialize)]
struct K8sContainer {
    image: String,
}

#[derive(Debug, serde::Deserialize)]
struct K8sPodStatus {
    phase: String,
}

// ============================================================================
// Discovery result types
// ============================================================================

#[derive(Debug, Clone, serde::Serialize)]
pub struct K8sDiscoveryResult {
    pub namespaces: Vec<K8sNamespaceInfo>,
    pub nodes: Vec<K8sNodeInfo>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct K8sNamespaceInfo {
    pub name: String,
    pub livestock_count: usize,
    pub critter_count: usize,
    pub livestock: Vec<String>,
    pub critters: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct K8sNodeInfo {
    pub name: String,
    pub internal_ip: String,
    pub external_ip: Option<String>,
}

// ============================================================================
// Helper functions
// ============================================================================

fn kubectl<T: serde::de::DeserializeOwned>(
    context: &str,
    args: &str,
    kubeconfig_path: Option<&str>,
) -> Result<T, String> {
    let mut cmd_str = String::from("kubectl");
    if let Some(kp) = kubeconfig_path {
        cmd_str.push_str(&format!(" --kubeconfig={}", shell_escape(kp)));
    }
    // Bounded: an unreachable cluster otherwise holds the caller for the
    // minutes kubectl spends retrying.
    cmd_str.push_str(&format!(
        " --context={} --request-timeout={} {} -o json",
        shell_escape(context),
        REQUEST_TIMEOUT,
        args
    ));

    let output = Command::new("sh")
        .args(["-c", &cmd_str])
        .output()
        .map_err(|e| format!("kubectl command failed: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("kubectl command failed: {}", last_line(&stderr)));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(&stdout).map_err(|e| format!("Failed to parse kubectl output: {}", e))
}

/// How long one kubectl request may take before it is given up on.
const REQUEST_TIMEOUT: &str = "10s";

/// kubectl logs every retry before the line that says what went wrong; the
/// last line is the one worth showing.
fn last_line(stderr: &str) -> &str {
    stderr.trim().lines().last().unwrap_or("").trim()
}

fn is_private_image(image: &str, private_registries: &[String]) -> bool {
    private_registries.iter().any(|r| image.starts_with(r.as_str()))
}

fn get_deployment_name(pod: &K8sPod) -> Option<String> {
    let rs = pod.metadata.owner_references.iter().find(|r| r.kind == "ReplicaSet")?;
    let parts: Vec<&str> = rs.name.rsplitn(2, '-').collect();
    if parts.len() >= 2 {
        Some(parts[1].to_string())
    } else {
        None
    }
}

fn get_image_tag(image: &str) -> Option<String> {
    let parts: Vec<&str> = image.split(':').collect();
    if parts.len() > 1 {
        Some(parts.last().unwrap().to_string())
    } else {
        None
    }
}

// ============================================================================
// Public API
// ============================================================================

/// The kubectl context a ranch hand's config names. Required: falling back to
/// whatever context happens to be current would read some other cluster.
pub fn context_of(config: &serde_yaml::Value) -> Result<&str, String> {
    config["context"]
        .as_str()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| "This ranch hand has no kubectl context set".to_string())
}

/// Image prefixes that mark a workload as the user's own, from the config.
pub fn private_registries_of(config: &serde_yaml::Value) -> Vec<String> {
    config["private_registries"]
        .as_sequence()
        .map(|seq| seq.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default()
}

/// Discover available resources from a K8s cluster
pub fn discover_k8s_resources(
    context: &str,
    kubeconfig_path: Option<&str>,
    private_registries: &[String],
) -> Result<K8sDiscoveryResult, String> {
    let ns_response: K8sListResponse<K8sNamespace> =
        kubectl(context, "get namespaces", kubeconfig_path)?;

    let node_response: K8sListResponse<K8sNode> =
        kubectl(context, "get nodes", kubeconfig_path)?;

    let pod_response: K8sListResponse<K8sPod> =
        kubectl(context, "get pods --all-namespaces", kubeconfig_path)?;

    let nodes: Vec<K8sNodeInfo> = node_response.items.iter().map(|node| {
        let internal_ip = node.status.addresses.iter()
            .find(|a| a.addr_type == "InternalIP")
            .map(|a| a.address.clone())
            .unwrap_or_default();
        let external_ip = node.status.addresses.iter()
            .find(|a| a.addr_type == "ExternalIP")
            .map(|a| a.address.clone());
        K8sNodeInfo { name: node.metadata.name.clone(), internal_ip, external_ip }
    }).collect();

    let namespaces: Vec<K8sNamespaceInfo> = ns_response.items.iter().map(|ns| {
        let ns_pods: Vec<&K8sPod> = pod_response.items.iter()
            .filter(|p| p.metadata.namespace == ns.metadata.name && p.status.phase == "Running")
            .collect();

        let mut livestock = Vec::new();
        let mut critters = Vec::new();

        for pod in &ns_pods {
            if let Some(container) = pod.spec.containers.first() {
                let is_ls = is_private_image(&container.image, private_registries);
                let deployment_name = get_deployment_name(pod);
                let display_name = deployment_name.unwrap_or_else(|| pod.metadata.name.clone());

                if is_ls {
                    if !livestock.contains(&display_name) {
                        livestock.push(display_name);
                    }
                } else if !critters.contains(&display_name) {
                    critters.push(display_name);
                }
            }
        }

        K8sNamespaceInfo {
            name: ns.metadata.name.clone(),
            livestock_count: livestock.len(),
            critter_count: critters.len(),
            livestock,
            critters,
        }
    }).collect();

    Ok(K8sDiscoveryResult { namespaces, nodes })
}

/// The namespaces a ranch hand watches: `config.namespaces`, or failing that
/// the namespace that shares its herd's name, which is how a ranch hand was
/// pointed at one before it could list them.
pub fn namespaces_of(ranchhand: &RanchHand) -> Vec<String> {
    let listed: Vec<String> = ranchhand.config["namespaces"]
        .as_sequence()
        .map(|seq| seq.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    if listed.is_empty() && !ranchhand.herd.is_empty() {
        return vec![ranchhand.herd.clone()];
    }
    listed
}

/// The workloads running in the ranch hand's namespaces right now.
pub fn observe_workloads(ranchhand: &RanchHand) -> Result<Vec<ObservedWorkload>, String> {
    let config = &ranchhand.config;
    let context = context_of(config)?;
    let kubeconfig_path = config["kubeconfig_path"].as_str();
    let private_registries = private_registries_of(config);

    let namespaces = namespaces_of(ranchhand);
    if namespaces.is_empty() {
        return Err("This ranch hand has no namespaces set".to_string());
    }

    let mut workloads = Vec::new();
    for namespace in &namespaces {
        let ns = shell_escape(namespace);
        // Asked for by name first: listing workloads in a namespace that does
        // not exist succeeds with nothing, which would read as "all gone".
        kubectl::<serde_json::Value>(context, &format!("get namespace {}", ns), kubeconfig_path)?;
        let list: serde_json::Value = kubectl(
            context,
            &format!("get deployments,statefulsets,daemonsets -n {}", ns),
            kubeconfig_path,
        )?;
        workloads.extend(workloads_from(&list, &private_registries));
    }
    Ok(workloads)
}

/// Reads `kubectl get deployments,statefulsets,daemonsets -o json`.
fn workloads_from(list: &serde_json::Value, private_registries: &[String]) -> Vec<ObservedWorkload> {
    let count = |v: &serde_json::Value| v.as_u64().unwrap_or(0) as u32;
    list["items"]
        .as_array()
        .map(|items| items.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|item| {
            let kind = item["kind"].as_str().unwrap_or("").to_string();
            let status = &item["status"];
            // A DaemonSet has no replica count of its own: it wants one pod on
            // every node it is scheduled to.
            let (ready, desired) = if kind == "DaemonSet" {
                (count(&status["numberReady"]), count(&status["desiredNumberScheduled"]))
            } else {
                (count(&status["readyReplicas"]), count(&item["spec"]["replicas"]))
            };
            let image = item["spec"]["template"]["spec"]["containers"][0]["image"]
                .as_str()
                .unwrap_or("")
                .to_string();
            ObservedWorkload {
                name: item["metadata"]["name"].as_str().unwrap_or("").to_string(),
                kind,
                namespace: item["metadata"]["namespace"].as_str().unwrap_or("").to_string(),
                image_tag: get_image_tag(&image),
                private: is_private_image(&image, private_registries),
                image,
                ready,
                desired,
            }
        })
        .collect()
}

/// `kubectl` pointed at the ranch hand's cluster.
fn kubectl_prefix(config: &serde_yaml::Value) -> Result<String, String> {
    let mut cmd = String::from("kubectl");
    if let Some(kp) = config["kubeconfig_path"].as_str() {
        cmd.push_str(&format!(" --kubeconfig={}", shell_escape(kp)));
    }
    cmd.push_str(&format!(" --context={}", shell_escape(context_of(config)?)));
    Ok(cmd)
}

/// `<kind>/<name> -n <namespace>`: how kubectl is told which workload.
fn workload_target(meta: &K8sLivestockMetadata) -> Result<String, String> {
    match (&meta.kind, &meta.deployment) {
        (Some(kind), Some(name)) => Ok(format!(
            "{} -n {}",
            shell_escape(&format!("{}/{}", kind.to_lowercase(), name)),
            shell_escape(&meta.namespace)
        )),
        _ => Err("Not a workload a ranch hand observed".to_string()),
    }
}

/// The command that prints a workload's last `lines` log lines.
pub fn logs_command(config: &serde_yaml::Value, meta: &K8sLivestockMetadata, lines: u32) -> Result<String, String> {
    Ok(format!(
        "{} --request-timeout={} logs {} --tail={}",
        kubectl_prefix(config)?,
        REQUEST_TIMEOUT,
        workload_target(meta)?,
        lines
    ))
}

/// The command that opens a shell inside one of a workload's pods.
pub fn exec_command(config: &serde_yaml::Value, meta: &K8sLivestockMetadata) -> Result<String, String> {
    Ok(format!("{} exec -it {} -- sh", kubectl_prefix(config)?, workload_target(meta)?))
}

/// Get available kubectl contexts
pub fn get_kubectl_contexts(kubeconfig_path: Option<&str>) -> Result<Vec<String>, String> {
    let mut cmd_str = String::from("kubectl");
    if let Some(kp) = kubeconfig_path {
        cmd_str.push_str(&format!(" --kubeconfig={}", shell_escape(kp)));
    }
    cmd_str.push_str(" config get-contexts -o name");

    let output = Command::new("sh")
        .args(["-c", &cmd_str])
        .output()
        .map_err(|e| format!("Failed to get kubectl contexts: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Failed to get kubectl contexts: {}", stderr));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.trim().lines().filter(|l| !l.is_empty()).map(|l| l.to_string()).collect())
}

/// Get current kubectl context
pub fn get_current_kubectl_context(kubeconfig_path: Option<&str>) -> Option<String> {
    let mut cmd_str = String::from("kubectl");
    if let Some(kp) = kubeconfig_path {
        cmd_str.push_str(&format!(" --kubeconfig={}", shell_escape(kp)));
    }
    cmd_str.push_str(" config current-context");

    Command::new("sh")
        .args(["-c", &cmd_str])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(yaml: &str) -> serde_yaml::Value {
        serde_yaml::from_str(yaml).unwrap()
    }

    /// An unset context must not fall back to whichever cluster kubectl is
    /// currently pointed at.
    #[test]
    fn a_missing_or_blank_context_is_refused() {
        assert!(context_of(&config("{}")).is_err());
        assert!(context_of(&config("context: ''")).is_err());
        assert_eq!(context_of(&config("context: staging")).unwrap(), "staging");
    }

    fn ranchhand(yaml: &str) -> RanchHand {
        serde_yaml::from_str(&format!(
            "name: cluster\nproject: api\ntype: kubernetes\nsync_settings: {{auto_sync: false}}\n{yaml}"
        ))
        .unwrap()
    }

    #[test]
    fn namespaces_come_from_the_config_and_fall_back_to_the_herds_name() {
        let listed = ranchhand("herd: staging\nconfig: {namespaces: [web, workers]}");
        assert_eq!(namespaces_of(&listed), ["web", "workers"]);

        let unlisted = ranchhand("herd: staging\nconfig: {}");
        assert_eq!(namespaces_of(&unlisted), ["staging"]);

        let neither = ranchhand("herd: ''\nconfig: {}");
        assert!(namespaces_of(&neither).is_empty());
    }

    /// One entry per workload, however many pods it runs, with the image split
    /// into its tag and judged against the private registries.
    #[test]
    fn workloads_are_read_from_kubectl_output() {
        let list = serde_json::json!({"kind": "List", "items": [
            {
                "kind": "Deployment",
                "metadata": {"name": "api", "namespace": "staging"},
                "spec": {"replicas": 3, "template": {"spec": {"containers": [
                    {"image": "registry.example.com/api:abc123"},
                    {"image": "docker.io/library/envoy:1.30"}
                ]}}},
                "status": {"readyReplicas": 2}
            },
            {
                "kind": "StatefulSet",
                "metadata": {"name": "cache", "namespace": "staging"},
                "spec": {"replicas": 1, "template": {"spec": {"containers": [
                    {"image": "docker.io/library/redis"}
                ]}}},
                "status": {}
            },
            {
                "kind": "DaemonSet",
                "metadata": {"name": "logs", "namespace": "staging"},
                "spec": {"template": {"spec": {"containers": [
                    {"image": "docker.io/fluent/fluent-bit:3.0"}
                ]}}},
                "status": {"numberReady": 4, "desiredNumberScheduled": 5}
            }
        ]});

        let found = workloads_from(&list, &["registry.example.com".to_string()]);

        assert_eq!(found.len(), 3);
        assert_eq!(found[0], ObservedWorkload {
            name: "api".into(),
            kind: "Deployment".into(),
            namespace: "staging".into(),
            image: "registry.example.com/api:abc123".into(),
            image_tag: Some("abc123".into()),
            ready: 2,
            desired: 3,
            private: true,
        });
        assert_eq!((found[1].ready, found[1].desired, found[1].private), (0, 1, false));
        assert_eq!(found[1].image_tag, None);
        assert_eq!((found[2].ready, found[2].desired), (4, 5));
    }

    #[test]
    fn logs_and_shell_address_the_workload_not_a_pod() {
        let config = config("context: staging\nkubeconfig_path: /srv/kube/config");
        let meta = K8sLivestockMetadata {
            namespace: "web".into(),
            pod_name: String::new(),
            deployment: Some("api".into()),
            image: "registry.example.com/api:v1".into(),
            image_tag: Some("v1".into()),
            kind: Some("Deployment".into()),
        };
        assert_eq!(
            logs_command(&config, &meta, 50).unwrap(),
            "kubectl --kubeconfig='/srv/kube/config' --context='staging' --request-timeout=10s \
             logs 'deployment/api' -n 'web' --tail=50"
        );
        assert_eq!(
            exec_command(&config, &meta).unwrap(),
            "kubectl --kubeconfig='/srv/kube/config' --context='staging' exec -it 'deployment/api' -n 'web' -- sh"
        );

        // An entry an old import wrote names a pod and no kind: nothing to address.
        let old = K8sLivestockMetadata { kind: None, ..meta };
        assert!(logs_command(&config, &old, 50).is_err());
    }

    #[test]
    fn an_empty_listing_is_no_workloads() {
        assert!(workloads_from(&serde_json::json!({"items": []}), &[]).is_empty());
        assert!(workloads_from(&serde_json::json!({}), &[]).is_empty());
    }

    #[test]
    fn a_kubectl_failure_is_reported_by_its_last_line() {
        let stderr = "E1 retrying\nE2 retrying\nUnable to connect to the server: i/o timeout\n";
        assert_eq!(last_line(stderr), "Unable to connect to the server: i/o timeout");
        assert_eq!(last_line(""), "");
    }
}
