//! Infrastructure adapter builders (Neo4j / Docker / in-memory fallbacks).

use std::sync::Arc;

use agistack_adapters_docker::{DockerContainerRuntime, ImagePullPolicy};
use agistack_adapters_mem::{InMemoryContainerRuntime, InMemoryGraphStore};
use agistack_adapters_neo4j::{connect as connect_neo4j, Neo4jGraphStore};
use agistack_core::ports::{ContainerRuntime, GraphStore};

pub(crate) async fn build_graph_store() -> Arc<dyn GraphStore> {
    match std::env::var("NEO4J_URI") {
        Ok(uri) if !uri.is_empty() => {
            let user = std::env::var("NEO4J_USER").unwrap_or_else(|_| "neo4j".into());
            let password = std::env::var("NEO4J_PASSWORD").unwrap_or_else(|_| "password".into());
            match connect_neo4j(&uri, &user, &password).await {
                Ok(graph) => {
                    eprintln!("[agistack] graph store: Neo4j via NEO4J_URI");
                    Arc::new(Neo4jGraphStore::new(graph))
                }
                Err(err) => {
                    eprintln!(
                        "[agistack] graph store: Neo4j unavailable ({err}); falling back to in-memory"
                    );
                    Arc::new(InMemoryGraphStore::new())
                }
            }
        }
        _ => {
            eprintln!("[agistack] graph store: in-memory (dev)");
            Arc::new(InMemoryGraphStore::new())
        }
    }
}

pub(crate) async fn build_container_runtime() -> Arc<dyn ContainerRuntime> {
    let runtime = std::env::var("AGISTACK_CONTAINER_RUNTIME")
        .ok()
        .or_else(|| std::env::var("AGISTACK_SANDBOX_RUNTIME").ok())
        .unwrap_or_else(|| "memory".to_string());
    let wants_docker = runtime.eq_ignore_ascii_case("docker")
        || std::env::var("AGISTACK_DOCKER_SANDBOX")
            .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

    if wants_docker {
        let raw_pull_policy = std::env::var("AGISTACK_SANDBOX_IMAGE_PULL").ok();
        let image_pull_policy = match raw_pull_policy.as_deref() {
            Some(raw) if !raw.trim().is_empty() => match ImagePullPolicy::parse(raw) {
                Some(policy) => policy,
                None => {
                    eprintln!(
                        "[agistack] invalid AGISTACK_SANDBOX_IMAGE_PULL={raw:?}; using if_missing"
                    );
                    ImagePullPolicy::IfMissing
                }
            },
            _ => ImagePullPolicy::IfMissing,
        };
        match DockerContainerRuntime::connect_with_image_pull_policy(image_pull_policy).await {
            Ok(runtime) => {
                eprintln!(
                    "[agistack] sandbox runtime: Docker via ContainerRuntime (image_pull={image_pull_policy})"
                );
                Arc::new(runtime)
            }
            Err(err) => {
                eprintln!(
                    "[agistack] sandbox runtime: Docker unavailable ({err}); falling back to in-memory"
                );
                Arc::new(InMemoryContainerRuntime::new())
            }
        }
    } else {
        eprintln!("[agistack] sandbox runtime: in-memory (dev)");
        Arc::new(InMemoryContainerRuntime::new())
    }
}
