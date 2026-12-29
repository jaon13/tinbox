//! Modal form drafts, exec runner state, registry search/login state, and Compose stack editor.

use std::collections::BTreeMap;

use tinbox::oci::auth::RegistryAuthEntry;
use tinbox::oci::search::RegistrySearchHit;
use tinbox::vmm::VmmBackend;

/// Interactive exec runner state per UI session.
#[derive(Debug, Clone, Default)]
pub struct ExecTabState {
    pub command_input: String,
    pub last_output: String,
    pub last_exit_code: Option<i32>,
    pub last_rtt_ms: Option<f64>,
    pub last_container_id: String,
}

/// Form state for the `+ New Container` modal.
#[derive(Debug, Clone)]
pub struct NewContainerForm {
    pub open: bool,
    pub name: String,
    pub image: String,
    pub isolate: bool,
    pub backend: VmmBackend,
    pub cpus: u32,
    pub memory_mib: u64,
    pub ports: String,
    pub volumes: String,
    pub env: String,
    pub workdir: String,
    pub cmd: String,
    pub restart_policy: String,
    pub enable_net: bool,
}

impl Default for NewContainerForm {
    fn default() -> Self {
        Self {
            open: false,
            name: String::new(),
            image: "alpine:latest".to_owned(),
            isolate: false,
            backend: VmmBackend::Whpx,
            cpus: 1,
            memory_mib: 256,
            ports: String::new(),
            volumes: String::new(),
            env: String::new(),
            workdir: String::new(),
            cmd: String::new(),
            restart_policy: "no".to_owned(),
            enable_net: false,
        }
    }
}

/// UI state for explicit, user-initiated OCI Registry search and on-demand tag lookup.
#[derive(Debug, Clone)]
pub struct RegistrySearchState {
    pub registry: String,
    pub query: String,
    pub searching: bool,
    pub results: Vec<RegistrySearchHit>,
    pub error: Option<String>,
    pub tags_loading_repo: Option<String>,
    pub tags_cache: BTreeMap<String, Vec<String>>,
    pub selected_tag: BTreeMap<String, String>,
}

impl Default for RegistrySearchState {
    fn default() -> Self {
        Self {
            registry: "docker.io".to_owned(),
            query: String::new(),
            searching: false,
            results: Vec::new(),
            error: None,
            tags_loading_repo: None,
            tags_cache: BTreeMap::new(),
            selected_tag: BTreeMap::new(),
        }
    }
}

/// Form draft and redacted account list for Settings → OCI Registry Credentials.
#[derive(Debug, Clone)]
pub struct RegistryLoginDraft {
    pub registry: String,
    pub username: String,
    pub password: String,
    pub busy: bool,
    pub accounts: Vec<RegistryAuthEntry>,
}

impl Default for RegistryLoginDraft {
    fn default() -> Self {
        Self {
            registry: "docker.io".to_owned(),
            username: String::new(),
            password: String::new(),
            busy: false,
            accounts: Vec::new(),
        }
    }
}

/// Form state for the `Build Dockerfile` modal.
#[derive(Debug, Clone)]
pub struct BuildImageForm {
    pub open: bool,
    pub tag: String,
    pub context_dir: String,
    pub dockerfile_path: String,
    pub backend: VmmBackend,
}

impl Default for BuildImageForm {
    fn default() -> Self {
        Self {
            open: false,
            tag: "custom-app:latest".to_owned(),
            context_dir: ".".to_owned(),
            dockerfile_path: String::new(),
            backend: VmmBackend::Whpx,
        }
    }
}

/// Form state for external kernel configuration modals.
#[derive(Debug, Clone)]
pub struct KernelForm {
    pub open_fetch: bool,
    pub open_set: bool,
    pub profile: VmmBackend,
    pub manifest_url: String,
    pub pubkey_hex: String,
    pub local_path: String,
    pub expected_sha256: String,
}

impl Default for KernelForm {
    fn default() -> Self {
        Self {
            open_fetch: false,
            open_set: false,
            profile: VmmBackend::OpenVmm,
            manifest_url: String::new(),
            pubkey_hex: tinbox::kernel::DEFAULT_KERNEL_RELEASE_PUBKEY_HEX.to_owned(),
            local_path: String::new(),
            expected_sha256: String::new(),
        }
    }
}

/// Dockge-style Compose stack editor state.
#[derive(Debug, Clone, Default)]
pub struct StackEditorState {
    pub selected_project: Option<String>,
    pub draft_project: String,
    pub compose_path: String,
    pub yaml_text: String,
    pub dirty: bool,
    pub logs_text: String,
}
