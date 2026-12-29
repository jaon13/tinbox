//! Dockerfile builder public and internal data types.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Serialize;

use crate::oci::erofs_writer::ErofsBuilder;
use crate::vmm::VmmBackend;

/// Shell-form or JSON exec-form command in `RUN`, `CMD`, or `ENTRYPOINT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSpec {
    Shell(String),
    Exec(Vec<String>),
}

/// Parsed Dockerfile instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerfileInstruction {
    Arg {
        name: String,
        default: Option<String>,
    },
    From {
        image: String,
        alias: Option<String>,
    },
    Workdir(String),
    Env(Vec<(String, String)>),
    User(String),
    Copy {
        from: Option<String>,
        srcs: Vec<String>,
        dst: String,
    },
    Run(CommandSpec),
    Expose(String),
    Cmd(CommandSpec),
    Entrypoint(CommandSpec),
}

/// Build execution options for `tinbox build`.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub tag: String,
    pub dockerfile: Option<PathBuf>,
    pub context_dir: PathBuf,
    pub backend: VmmBackend,
    pub cpus: u32,
    pub memory_mib: u64,
    pub kernel_override: Option<PathBuf>,
    pub openvmm_bin: Option<PathBuf>,
    pub timeout_ms: u64,
    pub enable_net: bool,
    pub quiet: bool,
    pub build_args: Vec<(String, String)>,
    pub no_cache: bool,
}

/// Structured report returned after a successful image build.
#[derive(Debug, Clone, Serialize)]
pub struct BuildReport {
    pub succeeded: bool,
    pub tag: String,
    pub base_image: String,
    pub backend: String,
    pub stages_built: usize,
    pub steps_executed: usize,
    pub run_steps: usize,
    pub copy_steps: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub stage_timings_ms: BTreeMap<String, f64>,
    pub erofs_path: String,
    pub erofs_size_bytes: u64,
    pub erofs_sha256: String,
    pub inode_count: u64,
    pub block_count: u32,
    pub total_ms: f64,
}

#[derive(Debug, Clone)]
pub(super) struct StagePlan {
    pub(super) image: String,
    pub(super) alias: Option<String>,
    pub(super) instructions: Vec<DockerfileInstruction>,
}

#[derive(Debug, Clone)]
pub(super) struct CompletedStage {
    pub(super) alias: Option<String>,
    pub(super) base_ref: String,
    pub(super) base_layer_digests: Vec<String>,
    pub(super) builder: ErofsBuilder,
    pub(super) parent_digest: String,
    pub(super) workdir: String,
    pub(super) user: String,
    pub(super) env: Vec<String>,
    pub(super) entrypoint: Vec<String>,
    pub(super) cmd: Vec<String>,
    pub(super) exposed_ports: Vec<String>,
    pub(super) diff_tars: Vec<Vec<u8>>,
}

#[derive(Debug, Default)]
pub(super) struct BuildCounters {
    pub(super) steps_executed: usize,
    pub(super) run_steps: usize,
    pub(super) copy_steps: usize,
    pub(super) cache_hits: usize,
    pub(super) cache_misses: usize,
}

#[derive(Debug, Clone)]
pub(super) struct GlobalArgDecl {
    pub(super) name: String,
    pub(super) default: Option<String>,
}
