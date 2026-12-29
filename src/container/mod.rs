//! Multi-container lifecycle management under `.cache/containers/<id>/`.
//!
//! Provides detached launch (`-d`, `--name`) via a background supervisor process
//! (`tinbox __supervise <id>`), Win32 PID reconciliation (`OpenProcess` + `GetExitCodeProcess`),
//! live log streaming (`logs [-f] [--tail N]`), graceful stop with hard-kill fallback (`stop`),
//! container listing (`ps [-a]`), and removal (`rm [-f]`).

mod lifecycle;
mod stop_logs;
mod store;
mod supervisor;
mod win_proc;

pub use lifecycle::{
    create_container, start_detached_container, start_existing_container, DEFAULT_EXEC_GUEST_PORT,
};
pub use stop_logs::{remove_container, stop_container, stream_container_logs};
pub use store::{
    ContainerMeta, ContainerStore, DetachedLaunchSpec, ShutdownTelemetry, StoredBlockVolumeMount,
    StoredPortForward, StoredVolumeMount,
};
pub use supervisor::run_supervisor;
pub use win_proc::{
    collect_container_stats, is_pid_alive, query_process_metrics, terminate_pid,
    ContainerStatsSnapshot, ProcessMetrics,
};
