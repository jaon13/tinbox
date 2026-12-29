//! Background worker helpers for user-initiated OCI registry search, tags, and credentials.

use std::thread;

use tinbox::oci::auth::{
    list_logged_in_registries, remove_login, save_login, verify_registry_login, RegistryAuthEntry,
};
use tinbox::oci::search::{list_registry_tags, search_registry};

use crate::ops::{AsyncWorker, WorkerEvent};

const SEARCH_RESULT_LIMIT: usize = 25;
const TAG_LIST_LIMIT: usize = 40;

/// Loads redacted logged-in OCI registry accounts (never contains secrets).
#[must_use]
pub fn load_registry_accounts() -> Vec<RegistryAuthEntry> {
    list_logged_in_registries()
}

/// Runs an explicit, user-initiated OCI registry search off the UI thread.
pub fn action_search_registry(worker: &AsyncWorker, registry: String, query: String) {
    let tx = worker.sender();
    thread::spawn(move || {
        let result = search_registry(&registry, &query, SEARCH_RESULT_LIMIT);
        let ev = WorkerEvent::RegistrySearchFinished {
            registry,
            query,
            result,
        };
        if let Err(err) = tx.send(ev) {
            eprintln!("GUI registry search channel closed: {err}");
        }
    });
}

/// Fetches tags for an OCI repository on demand via Distribution v2 `/v2/<repo>/tags/list`.
pub fn action_list_tags(worker: &AsyncWorker, repo_key: String, image_ref: String) {
    let tx = worker.sender();
    thread::spawn(move || {
        let result = list_registry_tags(&image_ref, TAG_LIST_LIMIT);
        let ev = WorkerEvent::RegistryTagsFinished { repo_key, result };
        if let Err(err) = tx.send(ev) {
            eprintln!("GUI registry tags channel closed: {err}");
        }
    });
}

/// Verifies credentials against `GET https://<registry>/v2/` and persists them on success.
/// Never echoes, formats, or logs `secret`.
pub fn action_registry_login(
    worker: &AsyncWorker,
    registry: String,
    username: String,
    secret: String,
) {
    let tx = worker.sender();
    thread::spawn(move || {
        let reg = registry.trim().to_owned();
        let user = username.trim().to_owned();
        let ev = match verify_registry_login(&reg, &user, &secret) {
            Ok(()) => match save_login(&reg, &user, &secret) {
                Ok(_) => WorkerEvent::RegistryLoginFinished {
                    message: format!("Signed in to '{reg}' as '{user}'"),
                    is_error: false,
                    clear_password: true,
                    accounts: load_registry_accounts(),
                },
                Err(err) => WorkerEvent::RegistryLoginFinished {
                    message: err,
                    is_error: true,
                    clear_password: false,
                    accounts: load_registry_accounts(),
                },
            },
            Err(err) => WorkerEvent::RegistryLoginFinished {
                message: err,
                is_error: true,
                clear_password: false,
                accounts: load_registry_accounts(),
            },
        };
        drop(secret);
        if let Err(err) = tx.send(ev) {
            eprintln!("GUI registry login channel closed: {err}");
        }
    });
}

/// Removes a saved tinbox-managed OCI registry credential off the UI thread.
pub fn action_registry_logout(worker: &AsyncWorker, registry: String) {
    let tx = worker.sender();
    thread::spawn(move || {
        let ev = match remove_login(&registry) {
            Ok(true) => WorkerEvent::RegistryLoginFinished {
                message: format!("Signed out of '{registry}'"),
                is_error: false,
                clear_password: false,
                accounts: load_registry_accounts(),
            },
            Ok(false) => WorkerEvent::RegistryLoginFinished {
                message: format!("No saved tinbox login found for '{registry}'"),
                is_error: false,
                clear_password: false,
                accounts: load_registry_accounts(),
            },
            Err(err) => WorkerEvent::RegistryLoginFinished {
                message: err,
                is_error: true,
                clear_password: false,
                accounts: load_registry_accounts(),
            },
        };
        if let Err(err) = tx.send(ev) {
            eprintln!("GUI registry logout channel closed: {err}");
        }
    });
}
