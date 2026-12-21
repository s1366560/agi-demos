use super::ImagePullPolicy;

#[test]
fn image_pull_policy_parses_deployment_values() {
    for raw in ["never", "false", "0", "off", "no"] {
        assert_eq!(ImagePullPolicy::parse(raw), Some(ImagePullPolicy::Never));
    }
    for raw in [
        "missing",
        "if-missing",
        "if_missing",
        "true",
        "1",
        "on",
        "yes",
    ] {
        assert_eq!(
            ImagePullPolicy::parse(raw),
            Some(ImagePullPolicy::IfMissing)
        );
    }
    assert_eq!(
        ImagePullPolicy::parse("ALWAYS"),
        Some(ImagePullPolicy::Always)
    );
}

#[test]
fn image_pull_policy_rejects_unknown_values() {
    assert_eq!(ImagePullPolicy::parse(""), None);
    assert_eq!(ImagePullPolicy::parse("sometimes"), None);
}

#[test]
fn container_config_enforces_hardened_defaults() {
    use agistack_core::ports::{ContainerSpec, PortBinding};

    let spec = ContainerSpec {
        image: "agistack/execd:latest".to_string(),
        ports: vec![PortBinding {
            container_port: 9000,
            host_port: 0,
            host_ip: None,
        }],
        ..Default::default()
    };
    let cfg = super::build_container_config(&spec).expect("hardened config");
    let hc = cfg.host_config.expect("host_config must always be set");
    assert_eq!(hc.cap_drop, Some(vec!["ALL".to_string()]));
    assert_eq!(hc.pids_limit, Some(super::DEFAULT_PIDS_LIMIT));
    assert!(hc
        .security_opt
        .expect("security_opt")
        .contains(&"no-new-privileges:true".to_string()));
    let bindings = hc
        .port_bindings
        .expect("port_bindings")
        .get("9000/tcp")
        .and_then(|v| v.as_ref())
        .expect("9000/tcp binding")
        .clone();
    assert_eq!(bindings[0].host_ip.as_deref(), Some("127.0.0.1"));
}

#[test]
fn container_config_wires_network_memory_cpu_and_readonly_rootfs() {
    use agistack_core::ports::ContainerSpec;

    let spec = ContainerSpec {
        image: "agistack/execd:latest".to_string(),
        network_mode: Some("none".to_string()),
        memory_bytes: Some(512 * 1024 * 1024),
        nano_cpus: Some(2_000_000_000),
        readonly_rootfs: true,
        ..Default::default()
    };
    let cfg = super::build_container_config(&spec).expect("hardened config");
    assert_eq!(cfg.network_disabled, Some(true));
    let hc = cfg.host_config.expect("host_config");
    assert_eq!(hc.network_mode.as_deref(), Some("none"));
    assert_eq!(hc.memory, Some(512 * 1024 * 1024));
    assert_eq!(hc.memory_swap, Some(512 * 1024 * 1024));
    assert_eq!(hc.nano_cpus, Some(2_000_000_000));
    assert_eq!(hc.readonly_rootfs, Some(true));
    let tmpfs = hc.tmpfs.expect("readonly_rootfs must mount /tmp tmpfs");
    assert!(tmpfs.contains_key("/tmp"));

    let bridge_spec = ContainerSpec {
        network_mode: Some("bridge".to_string()),
        readonly_rootfs: false,
        ..spec.clone()
    };
    let bridge_cfg = super::build_container_config(&bridge_spec).expect("bridge config");
    assert_eq!(bridge_cfg.network_disabled, None);
    let bridge_hc = bridge_cfg.host_config.expect("bridge host_config");
    assert_eq!(bridge_hc.network_mode.as_deref(), Some("bridge"));
    assert_eq!(bridge_hc.readonly_rootfs, Some(false));
    assert!(bridge_hc.tmpfs.is_none());

    let low_mem = ContainerSpec {
        memory_bytes: Some(8 * 1024 * 1024),
        ..spec.clone()
    };
    assert!(super::build_container_config(&low_mem).is_err());

    let low_cpu = ContainerSpec {
        nano_cpus: Some(500_000),
        ..spec
    };
    assert!(super::build_container_config(&low_cpu).is_err());
}

#[test]
fn hardening_policy_rejects_non_loopback_port_binds_and_out_of_range_pids() {
    use agistack_core::ports::{ContainerSpec, PortBinding};

    let policy = super::DockerHardeningPolicy::default();
    assert_eq!(policy.pids_limit, 512);
    assert!(policy.bind_loopback_only);

    let exposed_spec = ContainerSpec {
        image: "agistack/execd:latest".to_string(),
        ports: vec![PortBinding {
            container_port: 9000,
            host_port: 9000,
            host_ip: Some("0.0.0.0".to_string()),
        }],
        ..Default::default()
    };
    let err = super::build_container_config_with_policy(&exposed_spec, &policy).unwrap_err();
    assert!(err.to_string().contains("bind_loopback_only"));

    let ipv6_loopback_spec = ContainerSpec {
        ports: vec![PortBinding {
            container_port: 9000,
            host_port: 9000,
            host_ip: Some("::1".to_string()),
        }],
        ..exposed_spec.clone()
    };
    assert!(super::build_container_config_with_policy(&ipv6_loopback_spec, &policy).is_ok());

    let mut relaxed = policy.clone();
    relaxed.bind_loopback_only = false;
    assert!(super::build_container_config_with_policy(&exposed_spec, &relaxed).is_ok());

    let mut bad_pids = policy.clone();
    bad_pids.pids_limit = 8;
    assert!(super::build_container_config_with_policy(&ipv6_loopback_spec, &bad_pids).is_err());

    // G1-FIX-9: strictly canonical numeric loopback IP parsing (reject localhost & malformed brackets).
    for rejected in [
        "localhost",
        "LOCALHOST",
        "[[127.0.0.1]]",
        "[127.0.0.1]",
        "[[::1]]",
        "0.0.0.0",
        "::",
        "10.0.0.1",
    ] {
        let bad_spec = ContainerSpec {
            ports: vec![PortBinding {
                container_port: 9000,
                host_port: 9000,
                host_ip: Some(rejected.to_string()),
            }],
            ..exposed_spec.clone()
        };
        assert!(
            super::build_container_config_with_policy(&bad_spec, &policy).is_err(),
            "expected bind_loopback_only to reject '{rejected}'"
        );
    }

    for (raw, expected) in [
        ("[::1]", "::1"),
        (" 127.0.0.1 ", "127.0.0.1"),
        ("", "127.0.0.1"),
        ("127.0.0.2", "127.0.0.2"),
    ] {
        let ok_spec = ContainerSpec {
            ports: vec![PortBinding {
                container_port: 9000,
                host_port: 9000,
                host_ip: Some(raw.to_string()),
            }],
            ..exposed_spec.clone()
        };
        let built = super::build_container_config_with_policy(&ok_spec, &policy)
            .unwrap_or_else(|e| panic!("expected '{raw}' to be accepted: {e}"));
        let emitted = built
            .host_config
            .unwrap()
            .port_bindings
            .unwrap()
            .get("9000/tcp")
            .and_then(|v| v.as_ref())
            .unwrap()[0]
            .host_ip
            .clone();
        assert_eq!(emitted.as_deref(), Some(expected));
    }
}
