//! Pure-Rust Docker Compose parser & stack orchestrator (zero external YAML crate).
//!
//! Parses standard `compose.yaml` (`services:`, `image:`, `command:`, `ports:`, `volumes:`,
//! `environment:`, `working_dir:`, `cpus:`, `mem_limit:`, `x-backend:`/`backend:`), launches
//! services via [`crate::container::ContainerStore`] / [`crate::container::start_detached_container`],
//! and persists stack state under `.cache/stacks/<project>.json` so CLI, TUI, and GUI share exact
//! stack definitions.

mod compose_shared;
pub mod env_file;
pub mod health;
mod lifecycle;
mod mesh;
mod parser;
mod types;
mod up_helpers;

pub use env_file::{load_env_file, merge_env_vars, parse_env_file_content, resolve_service_env};
pub use health::{
    parse_depends_on_condition, parse_duration, poll_healthcheck, DependsOnCondition,
    HealthcheckConfig, HealthcheckTest,
};
pub use lifecycle::{compose_down, compose_logs, compose_ps, compose_up, compose_up_with_options};
pub use mesh::topo_sort_services;
pub use parser::parse_compose_yaml;
pub use types::{
    parse_mem_limit_mib, resolve_compose_file, sanitize_project_name, ComposeBuildConfig,
    ComposeFile, ComposePsEntry, ComposeService, ComposeUpOptions, StackServiceState, StackState,
    StackStore,
};
pub use up_helpers::{
    effective_service_image_tag, ensure_compose_volumes, filter_services_by_profiles,
    service_matches_profiles,
};
