//! Pure-Rust Docker Compose parser & stack orchestrator (zero external YAML crate).
//!
//! Parses standard `compose.yaml` (`services:`, `image:`, `command:`, `ports:`, `volumes:`,
//! `environment:`, `working_dir:`, `cpus:`, `mem_limit:`, `x-backend:`/`backend:`), launches
//! services via [`crate::container::ContainerStore`] / [`crate::container::start_detached_container`],
//! and persists stack state under `.cache/stacks/<project>.json` so CLI, TUI, and GUI share exact
//! stack definitions.

mod compose_shared;
mod lifecycle;
mod mesh;
mod parser;
mod types;

pub use lifecycle::{compose_down, compose_logs, compose_ps, compose_up};
pub use mesh::topo_sort_services;
pub use parser::parse_compose_yaml;
pub use types::{
    parse_mem_limit_mib, resolve_compose_file, sanitize_project_name, ComposeFile, ComposePsEntry,
    ComposeService, StackServiceState, StackState, StackStore,
};
