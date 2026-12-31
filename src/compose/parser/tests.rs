use std::path::Path;
use std::time::Duration;

use super::parse_compose_yaml;
use crate::compose::health::{DependsOnCondition, HealthcheckTest};
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::VmmBackend;

#[test]
fn parses_standard_compose_yaml_with_two_services() {
    let yaml = r#"
# Stage 10 compose test
services:
  web:
    image: alpine:latest
    x-backend: openvmm
    cpus: 2
    mem_limit: 512m
    working_dir: /tmp
    ports:
      - "18090:8080"
    volumes:
      - "./html:/srv/www"
    environment:
      APP_MODE: prod
      GREETING: "hello world"
    command: "busybox httpd -f -p 8080 -h /srv/www"
  worker:
    image: alpine:latest
    backend: whpx
    environment:
      - ROLE=worker
    command: ["/bin/sh", "-c", "sleep 60"]
"#;
    let parsed = parse_compose_yaml(yaml, Path::new(r"C:\proj")).unwrap();
    assert_eq!(parsed.services.len(), 2);

    let web = &parsed.services["web"];
    assert_eq!(web.image, "alpine:latest");
    assert_eq!(web.backend, Some(VmmBackend::OpenVmm));
    assert_eq!(web.cpus, Some(2));
    assert_eq!(web.memory_mib, Some(512));
    assert_eq!(web.working_dir.as_deref(), Some("/tmp"));
    assert_eq!(
        web.ports,
        vec![PortForwardRule {
            host_port: 18090,
            guest_port: 8080
        }]
    );
    assert_eq!(web.volumes.len(), 1);
    assert_eq!(web.volumes[0].1, "/srv/www");
    assert_eq!(
        web.environment,
        vec!["APP_MODE=prod", "GREETING=hello world"]
    );
    assert_eq!(
        web.command,
        vec!["/bin/sh", "-c", "busybox httpd -f -p 8080 -h /srv/www"]
    );

    let worker = &parsed.services["worker"];
    assert_eq!(worker.backend, Some(VmmBackend::Whpx));
    assert_eq!(worker.environment, vec!["ROLE=worker"]);
    assert_eq!(worker.command, vec!["/bin/sh", "-c", "sleep 60"]);
}

#[test]
fn parses_restart_policies_and_rejects_invalid_values() {
    let yaml = r#"
services:
  web:
    image: alpine:latest
    restart: unless-stopped
  worker:
    image: alpine:latest
    restart: on-failure:3
  batch:
    image: alpine:latest
"#;
    let parsed = parse_compose_yaml(yaml, Path::new(".")).unwrap();
    assert_eq!(parsed.services["web"].restart, "unless-stopped");
    assert_eq!(parsed.services["worker"].restart, "on-failure:3");
    assert_eq!(parsed.services["batch"].restart, "no");

    let bad_yaml = "services:\n  web:\n    image: alpine:latest\n    restart: never-ever\n";
    assert!(parse_compose_yaml(bad_yaml, Path::new("."))
        .unwrap_err()
        .contains("Invalid restart policy"));

    let bad_neg = "services:\n  web:\n    image: alpine:latest\n    restart: on-failure:-2\n";
    assert!(parse_compose_yaml(bad_neg, Path::new("."))
        .unwrap_err()
        .contains("Invalid restart policy"));
}

#[test]
fn parses_gpu_flags_and_deploy_device_reservations() {
    let yaml = r#"
services:
  by_bool:
    image: nvidia/cuda:12.4-base
    gpu: true
  by_gpus:
    image: nvidia/cuda:12.4-base
    gpus: all
  by_gpus_none:
    image: alpine:latest
    gpus: none
  by_deploy_caps:
    image: nvidia/cuda:12.4-base
    deploy:
      resources:
        limits:
          cpus: "2"
        reservations:
          devices:
            - capabilities: [gpu]
  by_deploy_multiline:
    image: nvidia/cuda:12.4-base
    deploy:
      resources:
        reservations:
          devices:
            - count: all
              capabilities:
                - utility
                - gpu
  by_deploy_driver:
    image: nvidia/cuda:12.4-base
    deploy:
      resources:
        reservations:
          devices:
            - driver: nvidia
  non_gpu_deploy:
    image: alpine:latest
    deploy:
      resources:
        reservations:
          devices:
            - driver: amd
              capabilities: [compute]
"#;
    let parsed = parse_compose_yaml(yaml, Path::new(".")).unwrap();
    assert!(parsed.services["by_bool"].gpu);
    assert!(parsed.services["by_gpus"].gpu);
    assert!(!parsed.services["by_gpus_none"].gpu);
    assert!(parsed.services["by_deploy_caps"].gpu);
    assert!(parsed.services["by_deploy_multiline"].gpu);
    assert!(parsed.services["by_deploy_driver"].gpu);
    assert!(!parsed.services["non_gpu_deploy"].gpu);

    let bad = "services:\n  x:\n    image: alpine:latest\n    gpus: device=0\n";
    assert!(parse_compose_yaml(bad, Path::new("."))
        .unwrap_err()
        .contains("Invalid gpus"));
}

#[test]
fn parses_build_shorthand_and_mapping_forms() {
    let yaml = r#"
services:
  short:
    build: ./app
  mapped:
    image: my/app:v1
    build:
      context: ./svc
      dockerfile: Dockerfile.dev
      args:
        RUST_VER: "1.82"
        MODE: release
  inline_map:
    build: { context: ./inline, dockerfile: df.alt, args: { A: "1" } }
  df_before_ctx:
    build:
      dockerfile: custom.Dockerfile
      context: ./ordered
      args:
        - FOO=bar
"#;
    let base = Path::new(r"C:\proj");
    let parsed = parse_compose_yaml(yaml, base).unwrap();

    let short = parsed.services["short"].build.as_ref().unwrap();
    assert_eq!(short.context, base.join("./app"));
    assert_eq!(short.dockerfile, None);
    assert!(short.args.is_empty());

    let mapped = parsed.services["mapped"].build.as_ref().unwrap();
    assert_eq!(parsed.services["mapped"].image, "my/app:v1");
    assert_eq!(mapped.context, base.join("./svc"));
    assert_eq!(
        mapped.dockerfile.as_deref(),
        Some(base.join("./svc").join("Dockerfile.dev").as_path())
    );
    assert_eq!(
        mapped.args,
        vec![
            ("RUST_VER".to_owned(), "1.82".to_owned()),
            ("MODE".to_owned(), "release".to_owned()),
        ]
    );

    let inline = parsed.services["inline_map"].build.as_ref().unwrap();
    assert_eq!(inline.context, base.join("./inline"));
    assert_eq!(
        inline.dockerfile.as_deref(),
        Some(base.join("./inline").join("df.alt").as_path())
    );
    assert_eq!(inline.args, vec![("A".to_owned(), "1".to_owned())]);

    let ordered = parsed.services["df_before_ctx"].build.as_ref().unwrap();
    assert_eq!(ordered.context, base.join("./ordered"));
    assert_eq!(
        ordered.dockerfile.as_deref(),
        Some(base.join("./ordered").join("custom.Dockerfile").as_path())
    );
    assert_eq!(ordered.args, vec![("FOO".to_owned(), "bar".to_owned())]);

    let missing_both = "services:\n  empty:\n    ports: [\"80:80\"]\n";
    let err = parse_compose_yaml(missing_both, base).unwrap_err();
    assert!(err.contains("missing required `image:` or `build:`"));
}

#[test]
fn parses_env_file_profiles_and_top_level_volumes() {
    let yaml = r#"
services:
  api:
    image: alpine:latest
    env_file: .env
    profiles: [dev, debug]
  worker:
    image: alpine:latest
    env_file: [.env, .env.local]
    profiles:
      - worker
  batch:
    image: alpine:latest
    env_file:
      - base.env
      - override.env
volumes:
  db_data:
  redis_data:
    driver: local
  cache_vol: {}
"#;
    let base = Path::new(r"C:\proj");
    let parsed = parse_compose_yaml(yaml, base).unwrap();

    assert_eq!(parsed.services["api"].env_files, vec![base.join(".env")]);
    assert_eq!(parsed.services["api"].profiles, vec!["dev", "debug"]);
    assert_eq!(
        parsed.services["worker"].env_files,
        vec![base.join(".env"), base.join(".env.local")]
    );
    assert_eq!(parsed.services["worker"].profiles, vec!["worker"]);
    assert_eq!(
        parsed.services["batch"].env_files,
        vec![base.join("base.env"), base.join("override.env")]
    );
    assert_eq!(parsed.volumes, vec!["db_data", "redis_data", "cache_vol"]);
}

#[test]
fn parses_healthcheck_and_long_form_depends_on() {
    let yaml = r#"
services:
  db:
    image: postgres:16
    healthcheck:
      test: ["CMD", "pg_isready", "-U", "postgres"]
      interval: 5s
      timeout: 500ms
      retries: 4
      start_period: 1m
  cache:
    image: redis:7
    healthcheck:
      test: "redis-cli ping | grep PONG"
      interval: 2s
  disabled:
    image: alpine:latest
    healthcheck:
      test: ["NONE"]
  block_test:
    image: alpine:latest
    healthcheck:
      test:
        - CMD-SHELL
        - "test -f /tmp/ready"
      interval: 10s
  api:
    image: alpine:latest
    depends_on:
      db:
        condition: service_healthy
      cache: { condition: service_started }
      block_test:
        condition: service_healthy
"#;
    let parsed = parse_compose_yaml(yaml, Path::new(".")).unwrap();

    let db_hc = parsed.services["db"].healthcheck.as_ref().unwrap();
    assert_eq!(
        db_hc.test,
        HealthcheckTest::Cmd(vec![
            "pg_isready".to_owned(),
            "-U".to_owned(),
            "postgres".to_owned(),
        ])
    );
    assert_eq!(db_hc.interval, Duration::from_secs(5));
    assert_eq!(db_hc.timeout, Duration::from_millis(500));
    assert_eq!(db_hc.retries, 4);
    assert_eq!(db_hc.start_period, Duration::from_secs(60));

    let cache_hc = parsed.services["cache"].healthcheck.as_ref().unwrap();
    assert_eq!(
        cache_hc.test,
        HealthcheckTest::CmdShell("redis-cli ping | grep PONG".to_owned())
    );
    assert_eq!(cache_hc.interval, Duration::from_secs(2));

    let disabled_hc = parsed.services["disabled"].healthcheck.as_ref().unwrap();
    assert_eq!(disabled_hc.test, HealthcheckTest::None);

    let block_hc = parsed.services["block_test"].healthcheck.as_ref().unwrap();
    assert_eq!(
        block_hc.test,
        HealthcheckTest::CmdShell("test -f /tmp/ready".to_owned())
    );
    assert_eq!(block_hc.interval, Duration::from_secs(10));

    let api = &parsed.services["api"];
    assert_eq!(api.depends_on, vec!["db", "cache", "block_test"]);
    assert_eq!(
        api.depends_on_condition("db"),
        DependsOnCondition::ServiceHealthy
    );
    assert_eq!(
        api.depends_on_condition("cache"),
        DependsOnCondition::ServiceStarted
    );
    assert_eq!(
        api.depends_on_condition("block_test"),
        DependsOnCondition::ServiceHealthy
    );

    let bad_cond = r#"
services:
  db:
    image: alpine:latest
  api:
    image: alpine:latest
    depends_on:
      db:
        condition: service_unknown
"#;
    assert!(parse_compose_yaml(bad_cond, Path::new("."))
        .unwrap_err()
        .contains("Invalid depends_on condition"));
}
