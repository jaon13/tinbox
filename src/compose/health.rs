//! Compose `healthcheck:` configuration, duration parsing, `depends_on` condition types,
//! and multi-backend exec polling for `condition: service_healthy`.

use std::thread;
use std::time::{Duration, Instant};

use tinbox_proto::ExecSpec;

use crate::exec::{exec_in_container, ExecOptions};
use crate::gpu::hvsock::exec_hvsock;
use crate::shared_vm::client::SharedVmClient;

use super::compose_shared::active_gpu_runtime_id;

/// Condition required before a dependent Compose service may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DependsOnCondition {
    #[default]
    ServiceStarted,
    ServiceHealthy,
}

/// Healthcheck probe command format from `compose.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthcheckTest {
    /// Healthcheck explicitly disabled (`["NONE"]`).
    None,
    /// Direct exec form (`["CMD", arg0, arg1, ...]`).
    Cmd(Vec<String>),
    /// Shell form (`["CMD-SHELL", "..."]` or plain string).
    CmdShell(String),
}

impl HealthcheckTest {
    /// Converts this test definition into an exec argv vector, or `None` if disabled.
    #[must_use]
    pub fn to_exec_cmd(&self) -> Option<Vec<String>> {
        match self {
            Self::None => None,
            Self::Cmd(args) => (!args.is_empty()).then(|| args.clone()),
            Self::CmdShell(script) => {
                let trimmed = script.trim();
                (!trimmed.is_empty())
                    .then(|| vec!["/bin/sh".to_owned(), "-c".to_owned(), trimmed.to_owned()])
            }
        }
    }
}

/// Parsed `healthcheck:` block for a Compose service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthcheckConfig {
    pub test: HealthcheckTest,
    pub interval: Duration,
    pub timeout: Duration,
    pub retries: u32,
    pub start_period: Duration,
}

impl Default for HealthcheckConfig {
    fn default() -> Self {
        Self {
            test: HealthcheckTest::None,
            interval: Duration::from_secs(30),
            timeout: Duration::from_secs(30),
            retries: 3,
            start_period: Duration::from_secs(0),
        }
    }
}

/// Backend execution target used to run a service's healthcheck command.
pub enum HealthTarget<'a> {
    Isolated { host_port: u16, token: &'a str },
    Shared { container_id: &'a str },
    Gpu { container_id: &'a str },
}

/// Parses a `depends_on.<service>.condition` value.
pub fn parse_depends_on_condition(raw: &str) -> Result<DependsOnCondition, String> {
    let cleaned = super::parser::unquote_yaml_scalar(raw);
    match cleaned.trim() {
        "service_started" => Ok(DependsOnCondition::ServiceStarted),
        "service_healthy" => Ok(DependsOnCondition::ServiceHealthy),
        other => Err(format!(
            "Invalid depends_on condition '{other}' (expected: service_started | service_healthy)"
        )),
    }
}

/// Parses a Compose `healthcheck.test` scalar string (`CMD-SHELL` semantics).
#[must_use]
pub fn parse_healthcheck_test_scalar(raw: &str) -> HealthcheckTest {
    let cleaned = super::parser::unquote_yaml_scalar(raw);
    if cleaned.trim().eq_ignore_ascii_case("NONE") {
        HealthcheckTest::None
    } else {
        HealthcheckTest::CmdShell(cleaned)
    }
}

/// Parses a Compose `healthcheck.test` list (`["NONE"]`, `["CMD", ...]`, `["CMD-SHELL", ...]`).
pub fn parse_healthcheck_test_list(items: &[String]) -> Result<HealthcheckTest, String> {
    let Some((first, rest)) = items.split_first() else {
        return Err("healthcheck.test list cannot be empty".to_owned());
    };
    match first.as_str() {
        "NONE" => Ok(HealthcheckTest::None),
        "CMD" => {
            if rest.is_empty() {
                return Err(
                    "healthcheck.test ['CMD', ...] requires at least one command".to_owned(),
                );
            }
            Ok(HealthcheckTest::Cmd(rest.to_vec()))
        }
        "CMD-SHELL" => {
            let Some(script) = rest.first() else {
                return Err(
                    "healthcheck.test ['CMD-SHELL', ...] requires a shell command string"
                        .to_owned(),
                );
            };
            if rest.len() > 1 {
                return Err(
                    "healthcheck.test ['CMD-SHELL', <cmd>] accepts only one command string"
                        .to_owned(),
                );
            }
            Ok(HealthcheckTest::CmdShell(script.clone()))
        }
        other => Err(format!(
            "Invalid healthcheck.test prefix '{other}' (expected: CMD | CMD-SHELL | NONE)"
        )),
    }
}

/// Parses Docker-style duration strings such as `500ms`, `5s`, `1m`, `1m30s`, `2h`.
pub fn parse_duration(raw: &str) -> Result<Duration, String> {
    let cleaned = super::parser::unquote_yaml_scalar(raw);
    let s = cleaned.trim();
    if s.is_empty() {
        return Err("Duration cannot be empty".to_owned());
    }
    let bytes = s.as_bytes();
    let mut pos = 0usize;
    let mut total_ms: u64 = 0;

    while pos < bytes.len() {
        let num_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == num_start {
            return Err(format!(
                "Invalid duration '{s}' (expected segments like 500ms, 5s, 1m, 1m30s)"
            ));
        }
        let val = s[num_start..pos]
            .parse::<u64>()
            .map_err(|_| format!("Invalid duration number in '{s}'"))?;
        let unit_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
            pos += 1;
        }
        let unit = &s[unit_start..pos];
        let mult_ms: u64 = match unit {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            _ => {
                return Err(format!(
                    "Invalid duration unit '{unit}' in '{s}' (expected: ms | s | m | h)"
                ));
            }
        };
        let seg_ms = val
            .checked_mul(mult_ms)
            .ok_or_else(|| format!("Duration overflow in '{s}'"))?;
        total_ms = total_ms
            .checked_add(seg_ms)
            .ok_or_else(|| format!("Duration overflow in '{s}'"))?;
    }

    Ok(Duration::from_millis(total_ms))
}

/// Polls a healthcheck callback honoring `start_period`, `interval`, and `retries`.
pub fn poll_healthcheck<F>(
    service_name: &str,
    cfg: &HealthcheckConfig,
    mut probe: F,
) -> Result<(), String>
where
    F: FnMut(&[String], Duration) -> Result<i32, String>,
{
    let Some(cmd) = cfg.test.to_exec_cmd() else {
        return Ok(());
    };
    let max_retries = cfg.retries.max(1);
    let start_deadline = Instant::now() + cfg.start_period;
    let poll_interval = cfg.interval.max(Duration::from_millis(10));
    let timeout = cfg.timeout.max(Duration::from_millis(250));

    let mut consecutive_failures: u32 = 0;

    loop {
        let last_reason = match probe(&cmd, timeout) {
            Ok(0) => return Ok(()),
            Ok(code) => format!("exit code {code}"),
            Err(err) => err,
        };

        if Instant::now() >= start_deadline {
            consecutive_failures += 1;
            if consecutive_failures >= max_retries {
                return Err(format!(
                    "Service '{service_name}' failed healthcheck after {max_retries} retries: {last_reason}"
                ));
            }
        }
        thread::sleep(poll_interval);
    }
}

fn build_guest_exec_spec(container_id: &str, cmd: &[String]) -> ExecSpec {
    ExecSpec {
        container_id: container_id.to_owned(),
        cmd: cmd.to_vec(),
        env: Vec::new(),
        workdir: None,
        user: None,
        tty: false,
        interactive: false,
        cols: 80,
        rows: 24,
    }
}

/// Polls `cfg` inside a running Isolated, Shared VM, or GPU VM container until healthy or
/// retries are exhausted.
pub fn wait_for_service_healthy(
    service_name: &str,
    target: HealthTarget<'_>,
    cfg: &HealthcheckConfig,
) -> Result<(), String> {
    poll_healthcheck(service_name, cfg, |cmd, timeout| match target {
        HealthTarget::Isolated { host_port, token } => exec_in_container(&ExecOptions {
            host_port,
            token: token.to_owned(),
            cmd: cmd.to_vec(),
            env: Vec::new(),
            workdir: None,
            interactive: false,
            tty: false,
            cols: 80,
            rows: 24,
            connect_timeout_ms: timeout.as_millis().min(u64::MAX as u128) as u64,
            stream_stdout: false,
        })
        .map(|o| o.exit_code),
        HealthTarget::Shared { container_id } => {
            if !SharedVmClient::is_running() {
                return Err("shared VM is not running".to_owned());
            }
            let spec = build_guest_exec_spec(container_id, cmd);
            SharedVmClient::exec_container(&spec, false, false).map(|o| o.exit_code)
        }
        HealthTarget::Gpu { container_id } => {
            let Some(runtime_id) = active_gpu_runtime_id() else {
                return Err("GPU VM is not running".to_owned());
            };
            let spec = build_guest_exec_spec(container_id, cmd);
            exec_hvsock(&runtime_id, &spec, false, false, timeout).map(|(_, code)| code)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_duration_strings_and_rejects_invalid_inputs() {
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("5s").unwrap(), Duration::from_secs(5));
        assert_eq!(parse_duration("1m").unwrap(), Duration::from_secs(60));
        assert_eq!(parse_duration("2h").unwrap(), Duration::from_secs(7_200));
        assert_eq!(parse_duration("1m30s").unwrap(), Duration::from_secs(90));
        assert_eq!(
            parse_duration("\"1s500ms\"").unwrap(),
            Duration::from_millis(1_500)
        );
        assert!(parse_duration("").is_err());
        assert!(parse_duration("5").is_err());
        assert!(parse_duration("5d").is_err());
        assert!(parse_duration("-5s").is_err());
    }

    #[test]
    fn parses_healthcheck_test_variants() {
        assert_eq!(
            parse_healthcheck_test_list(&["NONE".to_owned()]).unwrap(),
            HealthcheckTest::None
        );
        assert_eq!(HealthcheckTest::None.to_exec_cmd(), None);

        let cmd = parse_healthcheck_test_list(&[
            "CMD".to_owned(),
            "pg_isready".to_owned(),
            "-U".to_owned(),
            "postgres".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            cmd.to_exec_cmd().unwrap(),
            vec!["pg_isready", "-U", "postgres"]
        );

        let sh = parse_healthcheck_test_list(&[
            "CMD-SHELL".to_owned(),
            "wget -qO- http://127.0.0.1:8080/health || exit 1".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            sh.to_exec_cmd().unwrap(),
            vec![
                "/bin/sh",
                "-c",
                "wget -qO- http://127.0.0.1:8080/health || exit 1"
            ]
        );

        assert_eq!(
            parse_healthcheck_test_scalar("curl -f http://localhost"),
            HealthcheckTest::CmdShell("curl -f http://localhost".to_owned())
        );
        assert_eq!(parse_healthcheck_test_scalar("NONE"), HealthcheckTest::None);
        assert!(parse_healthcheck_test_list(&[]).is_err());
        assert!(parse_healthcheck_test_list(&["CMD".to_owned()]).is_err());
        assert!(parse_healthcheck_test_list(&["BOGUS".to_owned(), "x".to_owned()]).is_err());
    }

    #[test]
    fn poll_healthcheck_succeeds_after_retries_and_fails_when_exhausted() {
        let cfg = HealthcheckConfig {
            test: HealthcheckTest::Cmd(vec!["true".to_owned()]),
            interval: Duration::from_millis(10),
            timeout: Duration::from_millis(250),
            retries: 3,
            start_period: Duration::from_millis(0),
        };
        let mut attempts = 0u32;
        poll_healthcheck("db", &cfg, |_cmd, _to| {
            attempts += 1;
            if attempts < 3 {
                Ok(1)
            } else {
                Ok(0)
            }
        })
        .unwrap();
        assert_eq!(attempts, 3);

        let mut fail_attempts = 0u32;
        let err = poll_healthcheck("db", &cfg, |_cmd, _to| {
            fail_attempts += 1;
            Err("connection refused".to_owned())
        })
        .unwrap_err();
        assert_eq!(fail_attempts, 3);
        assert!(err.contains("failed healthcheck after 3 retries"));
        assert!(err.contains("connection refused"));
    }

    #[test]
    fn poll_healthcheck_ignores_failures_during_start_period() {
        let cfg = HealthcheckConfig {
            test: HealthcheckTest::CmdShell("exit 0".to_owned()),
            interval: Duration::from_millis(15),
            timeout: Duration::from_millis(250),
            retries: 1,
            start_period: Duration::from_millis(45),
        };
        let start = Instant::now();
        let mut calls = 0u32;
        poll_healthcheck("cache", &cfg, |_cmd, _to| {
            calls += 1;
            if start.elapsed() < Duration::from_millis(40) {
                Ok(1)
            } else {
                Ok(0)
            }
        })
        .unwrap();
        assert!(calls >= 2);
    }

    #[test]
    fn parses_depends_on_conditions() {
        assert_eq!(
            parse_depends_on_condition("service_started").unwrap(),
            DependsOnCondition::ServiceStarted
        );
        assert_eq!(
            parse_depends_on_condition("\"service_healthy\"").unwrap(),
            DependsOnCondition::ServiceHealthy
        );
        assert!(parse_depends_on_condition("service_completed_successfully").is_err());
    }
}
