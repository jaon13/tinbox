//! Docker Engine API v1.45 `/volumes` handlers backed by [`VolumeStore`].

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use crate::docker_api::{HttpRequest, HttpResponse as Resp};
use crate::volume::{VolumeRecord, VolumeStore, DEFAULT_VOLUME_SIZE_MIB};

use super::{e400, e404, e409, e500, now_ms, ok_json, ApiRes};

static VOL_SEQ: AtomicU64 = AtomicU64::new(1);

/// Formats a Unix millisecond timestamp as an RFC 3339 UTC string without external crates.
pub(super) fn unix_ms_to_rfc3339(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn volume_to_docker_json(rec: &VolumeRecord) -> Value {
    let mut labels = BTreeMap::new();
    labels.insert("tinbox.fs_type".to_owned(), rec.fs_type.clone());
    labels.insert("tinbox.size_mib".to_owned(), rec.size_mib.to_string());
    if let Some(owner) = &rec.owner {
        labels.insert("tinbox.owner".to_owned(), owner.clone());
    }
    json!({
        "CreatedAt": unix_ms_to_rfc3339(rec.created_at_unix_ms),
        "Driver": "local",
        "Labels": labels,
        "Mountpoint": rec.path,
        "Name": rec.name,
        "Options": {},
        "Scope": "local",
    })
}

fn parse_size_mib(body: &Value) -> Result<u64, String> {
    let opts = &body["DriverOpts"];
    let raw = opts
        .get("size_mib")
        .or_else(|| opts.get("size"))
        .or_else(|| body["Labels"].get("tinbox.size_mib"));
    let Some(val) = raw else {
        return Ok(DEFAULT_VOLUME_SIZE_MIB);
    };
    if let Some(n) = val.as_u64() {
        return Ok(n);
    }
    let Some(s) = val.as_str() else {
        return Err("Invalid volume size option".to_owned());
    };
    let lower = s.trim().to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix("gb").or_else(|| lower.strip_suffix('g')) {
        return num
            .trim()
            .parse::<u64>()
            .map(|v| v.saturating_mul(1024))
            .map_err(|_| format!("Invalid volume size '{s}'"));
    }
    let num = lower
        .strip_suffix("mb")
        .or_else(|| lower.strip_suffix("mib"))
        .or_else(|| lower.strip_suffix('m'))
        .unwrap_or(lower.as_str());
    num.trim()
        .parse::<u64>()
        .map_err(|_| format!("Invalid volume size '{s}'"))
}

/// Handles `GET /volumes`.
pub(super) fn handle_volumes_list(root: &Path) -> ApiRes {
    let store = VolumeStore::from_engine_root(root);
    let vols: Vec<Value> = store
        .list()
        .map_err(e500)?
        .iter()
        .map(volume_to_docker_json)
        .collect();
    Ok(ok_json(&json!({
        "Volumes": vols,
        "Warnings": [],
    })))
}

/// Handles `POST /volumes/create`.
pub(super) fn handle_volume_create(root: &Path, req: &HttpRequest) -> ApiRes {
    let body: Value = if req.body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&req.body).map_err(|e| e400(format!("Bad JSON: {e}")))?
    };
    let name = body["Name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                let seq = VOL_SEQ.fetch_add(1, Ordering::Relaxed);
                format!(
                    "tinbox-vol-{:08x}{:04x}",
                    (now_ms() as u32).wrapping_add(seq as u32),
                    std::process::id() as u16
                )
            },
            str::to_owned,
        );
    VolumeStore::validate_name(&name).map_err(e400)?;
    let size_mib = parse_size_mib(&body).map_err(e400)?;
    let owner = body["DriverOpts"]["owner"]
        .as_str()
        .or_else(|| body["Labels"]["tinbox.owner"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let store = VolumeStore::from_engine_root(root);
    match store.create_with_owner(&name, size_mib, owner) {
        Ok(rec) => Ok(Resp::json(201, "Created", &volume_to_docker_json(&rec))),
        Err(e) if e.contains("already exists") => Err(e409(e)),
        Err(e) if e.contains("Invalid") => Err(e400(e)),
        Err(e) => Err(e500(e)),
    }
}

/// Handles `GET /volumes/{name}`.
pub(super) fn handle_volume_inspect(root: &Path, name: &str) -> ApiRes {
    let store = VolumeStore::from_engine_root(root);
    match store.find(name).map_err(e500)? {
        Some(rec) => Ok(ok_json(&volume_to_docker_json(&rec))),
        None => Err(e404(format!("get {name}: no such volume"))),
    }
}

/// Handles `DELETE /volumes/{name}`.
pub(super) fn handle_volume_delete(root: &Path, name: &str) -> ApiRes {
    let store = VolumeStore::from_engine_root(root);
    match store.remove(name) {
        Ok(_) => Ok(Resp::no_content()),
        Err(e) if e.contains("No such volume") => {
            Err(e404(format!("remove {name}: no such volume")))
        }
        Err(e) => Err(e500(e)),
    }
}
