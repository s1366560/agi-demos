//! Pure HorizontalPodAutoscaler and PodDisruptionBudget builders for `AgiStackCluster`.

use k8s_openapi::api::autoscaling::v2::{
    CrossVersionObjectReference, HPAScalingRules, HorizontalPodAutoscaler,
    HorizontalPodAutoscalerBehavior, HorizontalPodAutoscalerSpec, MetricIdentifier, MetricSpec,
    MetricTarget, PodsMetricSource, ResourceMetricSource,
};
use k8s_openapi::api::policy::v1::{PodDisruptionBudget, PodDisruptionBudgetSpec};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use kube::ResourceExt;

use crate::crd::AgiStackCluster;

use super::{
    cluster_resource_name, common_labels, controller_owner_refs, selector_labels, COMPONENT_HOST,
};

const ACTIVE_WS_METRIC_NAME: &str = "agistack_active_ws_connections";

/// Build the optional `autoscaling/v2 HorizontalPodAutoscaler` targeting the cluster's Deployment.
pub fn build_hpa(cluster: &AgiStackCluster) -> Option<HorizontalPodAutoscaler> {
    let hpa = &cluster.spec.autoscaling;
    if !hpa.enabled {
        return None;
    }

    let mut metrics = Vec::new();
    if let Some(cpu) = hpa.target_cpu_utilization_percentage {
        metrics.push(MetricSpec {
            type_: "Resource".to_string(),
            resource: Some(ResourceMetricSource {
                name: "cpu".to_string(),
                target: MetricTarget {
                    type_: "Utilization".to_string(),
                    average_utilization: Some(cpu),
                    ..Default::default()
                },
            }),
            ..Default::default()
        });
    }
    if let Some(mem) = hpa.target_memory_utilization_percentage {
        metrics.push(MetricSpec {
            type_: "Resource".to_string(),
            resource: Some(ResourceMetricSource {
                name: "memory".to_string(),
                target: MetricTarget {
                    type_: "Utilization".to_string(),
                    average_utilization: Some(mem),
                    ..Default::default()
                },
            }),
            ..Default::default()
        });
    }
    if let Some(ws) = hpa.target_active_ws_per_pod {
        metrics.push(MetricSpec {
            type_: "Pods".to_string(),
            pods: Some(PodsMetricSource {
                metric: MetricIdentifier {
                    name: ACTIVE_WS_METRIC_NAME.to_string(),
                    selector: None,
                },
                target: MetricTarget {
                    type_: "AverageValue".to_string(),
                    average_value: Some(Quantity(ws.to_string())),
                    ..Default::default()
                },
            }),
            ..Default::default()
        });
    }

    Some(HorizontalPodAutoscaler {
        metadata: ObjectMeta {
            name: Some(cluster_resource_name(cluster)),
            namespace: cluster.namespace(),
            labels: Some(common_labels(cluster, COMPONENT_HOST)),
            owner_references: controller_owner_refs(cluster),
            ..Default::default()
        },
        spec: Some(HorizontalPodAutoscalerSpec {
            scale_target_ref: CrossVersionObjectReference {
                api_version: Some("apps/v1".to_string()),
                kind: "Deployment".to_string(),
                name: cluster_resource_name(cluster),
            },
            min_replicas: Some(hpa.min_replicas),
            max_replicas: hpa.max_replicas,
            metrics: if metrics.is_empty() {
                None
            } else {
                Some(metrics)
            },
            behavior: Some(HorizontalPodAutoscalerBehavior {
                scale_down: Some(HPAScalingRules {
                    stabilization_window_seconds: Some(hpa.scale_down_stabilization_seconds),
                    ..Default::default()
                }),
                scale_up: None,
            }),
        }),
        status: None,
    })
}

/// Build the optional `policy/v1 PodDisruptionBudget` protecting multi-replica availability.
pub fn build_pdb(cluster: &AgiStackCluster) -> Option<PodDisruptionBudget> {
    let effective_replicas = if cluster.spec.autoscaling.enabled {
        cluster.spec.autoscaling.min_replicas
    } else {
        cluster.spec.replicas
    };
    let pdb = cluster.spec.pdb.clone().unwrap_or_default();
    if !pdb.is_enabled_for_replicas(effective_replicas) {
        return None;
    }

    let max_unavailable = pdb.effective_max_unavailable();

    Some(PodDisruptionBudget {
        metadata: ObjectMeta {
            name: Some(cluster_resource_name(cluster)),
            namespace: cluster.namespace(),
            labels: Some(common_labels(cluster, COMPONENT_HOST)),
            owner_references: controller_owner_refs(cluster),
            ..Default::default()
        },
        spec: Some(PodDisruptionBudgetSpec {
            selector: Some(LabelSelector {
                match_labels: Some(selector_labels(cluster)),
                ..Default::default()
            }),
            min_available: pdb.min_available,
            max_unavailable,
            unhealthy_pod_eviction_policy: None,
        }),
        status: None,
    })
}
