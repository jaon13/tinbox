//! AI agent fast code-execution sandbox (`tinbox sandbox` and MCP sandbox tools).

pub mod runner;
pub mod templates;

pub use runner::{
    build_ephemeral_argv, clamp_timeout_ms, run_sandbox, validate_ro_mount, warm_sandbox,
    SandboxNetwork, SandboxRunOptions, SandboxRunResult, DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS,
    MIN_TIMEOUT_MS,
};
pub use templates::{
    list_templates, load_template, remove_template, sandboxes_root, template_dir,
    template_snapshot_dir, validate_template_name, SandboxTemplate, SANDBOX_CACHE_SUBDIR,
    SNAPSHOT_SUBDIR, TEMPLATE_META_FILENAME,
};
