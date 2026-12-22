//! Pure Service, Ingress, NetworkPolicy, and ServiceMonitor builders for `AgiStackCluster`.

use k8s_openapi::api::core::v1::{Service, ServicePort, ServiceSpec};
use k8s_openapi::api::networking::v1::{
    HTTPIngressPath, HTTPIngressRuleValue, IPBlock, Ingress, IngressBackend, IngressRule,
    IngressServiceBackend, IngressSpec as K8sIngressSpec, NetworkPolicy, NetworkPolicyEgressRule,
    NetworkPolicyIngressRule, NetworkPolicyPeer, NetworkPolicyPort,
    NetworkPolicySpec as K8sNetworkPolicySpec, ServiceBackendPort,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::ResourceExt;
use serde_json::{json, Map, Value};

use crate::crd::{AgiStackCluster, NetworkPolicyEgressMode};

use super::{
    cluster_resource_name, common_labels, controller_owner_refs, selector_labels, trimmed_opt,
    COMPONENT_HOST, HTTP_PORT, HTTP_PORT_NAME, METRICS_PORT_NAME,
};

const DEFAULT_SCRAPE_INTERVAL: &str = "30s";

const RESTRICTED_EGRESS_BLOCKED_CIDRS: &[&str] = &[
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "169.254.169.254/32",
    "172.16.0.0/12",
    "192.168.0.0/16",
];

/// Build the internal `ClusterIP` Service exposing HTTP (`8000`) and internal metrics (`metricsPort`).
pub fn build_service(cluster: &AgiStackCluster) -> Service {
    let metrics_port = cluster.spec.monitoring.metrics_port;
    Service {
        metadata: ObjectMeta {
            name: Some(cluster_resource_name(cluster)),
            namespace: cluster.namespace(),
            labels: Some(common_labels(cluster, COMPONENT_HOST)),
            owner_references: controller_owner_refs(cluster),
            ..Default::default()
        },
        spec: Some(ServiceSpec {
            type_: Some("ClusterIP".to_string()),
            selector: Some(selector_labels(cluster)),
            ports: Some(vec![
                ServicePort {
                    name: Some(HTTP_PORT_NAME.to_string()),
                    port: HTTP_PORT,
                    target_port: Some(IntOrString::Int(HTTP_PORT)),
                    protocol: Some("TCP".to_string()),
                    ..Default::default()
                },
                ServicePort {
                    name: Some(METRICS_PORT_NAME.to_string()),
                    port: metrics_port,
                    target_port: Some(IntOrString::Int(metrics_port)),
                    protocol: Some("TCP".to_string()),
                    ..Default::default()
                },
            ]),
            ..Default::default()
        }),
        status: None,
    }
}

/// Build the optional `networking.k8s.io/v1 Ingress` routing strictly to HTTP port `8000` (never metrics).
pub fn build_ingress(cluster: &AgiStackCluster) -> Option<Ingress> {
    let ingress = cluster.spec.ingress.as_ref()?;
    if !ingress.enabled {
        return None;
    }

    let class_name = trimmed_opt(ingress.class_name.as_deref());
    let is_nginx = class_name
        .as_deref()
        .map(|c| c.to_ascii_lowercase().contains("nginx"))
        .unwrap_or(true);

    let mut annotations = ingress.annotations.clone();
    if is_nginx {
        annotations
            .entry("nginx.ingress.kubernetes.io/proxy-read-timeout".to_string())
            .or_insert_with(|| "3600".to_string());
        annotations
            .entry("nginx.ingress.kubernetes.io/proxy-send-timeout".to_string())
            .or_insert_with(|| "3600".to_string());
        annotations
            .entry("nginx.ingress.kubernetes.io/proxy-buffering".to_string())
            .or_insert_with(|| "off".to_string());
    }

    let svc_name = cluster_resource_name(cluster);
    let rules: Vec<IngressRule> = ingress
        .hosts
        .iter()
        .map(|h| h.trim())
        .filter(|h| !h.is_empty())
        .map(|host| IngressRule {
            host: Some(host.to_string()),
            http: Some(HTTPIngressRuleValue {
                paths: vec![HTTPIngressPath {
                    path: Some("/".to_string()),
                    path_type: "Prefix".to_string(),
                    backend: IngressBackend {
                        service: Some(IngressServiceBackend {
                            name: svc_name.clone(),
                            port: Some(ServiceBackendPort {
                                number: Some(HTTP_PORT),
                                name: None,
                            }),
                        }),
                        resource: None,
                    },
                }],
            }),
        })
        .collect();

    let tls = if ingress.tls.is_empty() {
        None
    } else {
        Some(ingress.tls.clone())
    };

    Some(Ingress {
        metadata: ObjectMeta {
            name: Some(cluster_resource_name(cluster)),
            namespace: cluster.namespace(),
            labels: Some(common_labels(cluster, COMPONENT_HOST)),
            annotations: if annotations.is_empty() {
                None
            } else {
                Some(annotations)
            },
            owner_references: controller_owner_refs(cluster),
            ..Default::default()
        },
        spec: Some(K8sIngressSpec {
            ingress_class_name: class_name,
            rules: Some(rules),
            tls,
            default_backend: None,
        }),
        status: None,
    })
}

/// Build the optional `networking.k8s.io/v1 NetworkPolicy` isolating ingress and egress traffic.
pub fn build_network_policy(cluster: &AgiStackCluster) -> Option<NetworkPolicy> {
    let np = &cluster.spec.network_policy;
    if !np.enabled {
        return None;
    }

    let http_from = if np.ingress_namespace_selector.is_some() || np.ingress_pod_selector.is_some()
    {
        Some(vec![NetworkPolicyPeer {
            namespace_selector: np.ingress_namespace_selector.clone(),
            pod_selector: np.ingress_pod_selector.clone(),
            ip_block: None,
        }])
    } else {
        None
    };

    let mut ingress_rules = vec![NetworkPolicyIngressRule {
        ports: Some(vec![tcp_port(HTTP_PORT)]),
        from: http_from,
    }];

    if let Some(ref mon_ns) = np.monitoring_namespace_selector {
        ingress_rules.push(NetworkPolicyIngressRule {
            ports: Some(vec![tcp_port(cluster.spec.monitoring.metrics_port)]),
            from: Some(vec![NetworkPolicyPeer {
                namespace_selector: Some(mon_ns.clone()),
                pod_selector: None,
                ip_block: None,
            }]),
        });
    } else if cluster.spec.monitoring.service_monitor.enabled {
        ingress_rules.push(NetworkPolicyIngressRule {
            ports: Some(vec![tcp_port(cluster.spec.monitoring.metrics_port)]),
            from: Some(vec![NetworkPolicyPeer {
                namespace_selector: None,
                pod_selector: Some(LabelSelector::default()),
                ip_block: None,
            }]),
        });
    }

    let mut egress_rules = vec![NetworkPolicyEgressRule {
        ports: Some(vec![
            NetworkPolicyPort {
                port: Some(IntOrString::Int(53)),
                protocol: Some("UDP".to_string()),
                end_port: None,
            },
            tcp_port(53),
        ]),
        to: None,
    }];

    if np.egress_mode == NetworkPolicyEgressMode::RestrictedPublicHttps {
        egress_rules.push(NetworkPolicyEgressRule {
            ports: Some(vec![tcp_port(443)]),
            to: Some(vec![NetworkPolicyPeer {
                ip_block: Some(IPBlock {
                    cidr: "0.0.0.0/0".to_string(),
                    except: Some(
                        RESTRICTED_EGRESS_BLOCKED_CIDRS
                            .iter()
                            .map(|cidr| (*cidr).to_string())
                            .collect(),
                    ),
                }),
                namespace_selector: None,
                pod_selector: None,
            }]),
        });
    }

    egress_rules.extend(np.extra_egress_rules.iter().cloned());

    Some(NetworkPolicy {
        metadata: ObjectMeta {
            name: Some(cluster_resource_name(cluster)),
            namespace: cluster.namespace(),
            labels: Some(common_labels(cluster, COMPONENT_HOST)),
            owner_references: controller_owner_refs(cluster),
            ..Default::default()
        },
        spec: Some(K8sNetworkPolicySpec {
            pod_selector: Some(LabelSelector {
                match_labels: Some(selector_labels(cluster)),
                ..Default::default()
            }),
            policy_types: Some(vec!["Ingress".to_string(), "Egress".to_string()]),
            ingress: Some(ingress_rules),
            egress: Some(egress_rules),
        }),
    })
}

/// Build an optional Prometheus Operator `monitoring.coreos.com/v1 ServiceMonitor` as unstructured JSON.
pub fn build_service_monitor(cluster: &AgiStackCluster) -> Option<Value> {
    let sm = &cluster.spec.monitoring.service_monitor;
    if !sm.enabled {
        return None;
    }

    let mut labels = std::collections::BTreeMap::new();
    for (k, v) in &sm.additional_labels {
        let key = k.trim();
        if !key.is_empty() {
            labels.insert(key.to_string(), v.clone());
        }
    }
    labels.extend(common_labels(cluster, COMPONENT_HOST));

    let mut metadata = Map::new();
    metadata.insert("name".to_string(), json!(cluster_resource_name(cluster)));
    if let Some(ns) = cluster.namespace() {
        metadata.insert("namespace".to_string(), json!(ns));
    }
    metadata.insert("labels".to_string(), json!(labels));
    if let Some(owners) = controller_owner_refs(cluster) {
        metadata.insert("ownerReferences".to_string(), json!(owners));
    }

    let interval =
        trimmed_opt(sm.interval.as_deref()).unwrap_or_else(|| DEFAULT_SCRAPE_INTERVAL.to_string());

    let mut spec = Map::new();
    spec.insert(
        "selector".to_string(),
        json!({ "matchLabels": selector_labels(cluster) }),
    );
    if let Some(ns) = cluster.namespace() {
        spec.insert(
            "namespaceSelector".to_string(),
            json!({ "matchNames": [ns] }),
        );
    }
    spec.insert(
        "endpoints".to_string(),
        json!([{
            "port": METRICS_PORT_NAME,
            "path": "/metrics",
            "scheme": "http",
            "interval": interval,
        }]),
    );

    Some(json!({
        "apiVersion": "monitoring.coreos.com/v1",
        "kind": "ServiceMonitor",
        "metadata": Value::Object(metadata),
        "spec": Value::Object(spec),
    }))
}

fn tcp_port(port: i32) -> NetworkPolicyPort {
    NetworkPolicyPort {
        port: Some(IntOrString::Int(port)),
        protocol: Some("TCP".to_string()),
        end_port: None,
    }
}
