//! Bounded in-memory container lifecycle event buffer and `GET /events` handler.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::docker_api::{HttpRequest, HttpResponse as Resp};

use super::{e400, ApiRes};

const MAX_EVENTS: usize = 512;

#[derive(Debug, Clone)]
struct DockerEvent {
    event_type: &'static str,
    action: String,
    actor_id: String,
    attributes: HashMap<String, String>,
    time_sec: i64,
    time_nano: i64,
}

static EVENT_RING: OnceLock<Mutex<VecDeque<DockerEvent>>> = OnceLock::new();

fn ring() -> &'static Mutex<VecDeque<DockerEvent>> {
    EVENT_RING.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_EVENTS)))
}

fn now_sec_nano() -> (i64, i64) {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.as_nanos() as i64),
        Err(_) => (0, 0),
    }
}

/// Records a container lifecycle event (`create`, `start`, `stop`, `die`, `destroy`).
pub(super) fn record_container_event(
    action: &str,
    id: &str,
    name: &str,
    image: &str,
    exit_code: Option<i32>,
) {
    let mut attributes = HashMap::new();
    if !name.is_empty() {
        attributes.insert("name".to_owned(), name.to_owned());
    }
    if !image.is_empty() {
        attributes.insert("image".to_owned(), image.to_owned());
    }
    if let Some(code) = exit_code {
        attributes.insert("exitCode".to_owned(), code.to_string());
    }
    let (time_sec, time_nano) = now_sec_nano();
    let event = DockerEvent {
        event_type: "container",
        action: action.to_owned(),
        actor_id: id.to_owned(),
        attributes,
        time_sec,
        time_nano,
    };
    let mut guard = ring().lock().unwrap_or_else(PoisonError::into_inner);
    if guard.len() >= MAX_EVENTS {
        guard.pop_front();
    }
    guard.push_back(event);
}

fn parse_optional_ts(req: &HttpRequest, key: &str) -> Result<Option<i64>, Resp> {
    let Some(raw) = req.query.get(key).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<i64>()
        .map(Some)
        .map_err(|_| e400(format!("Invalid '{key}' timestamp: {raw}")))
}

/// Handles `GET /events` with optional `since` / `until` Unix second filters.
///
/// Returns a non-blocking newline-delimited JSON snapshot so HTTP clients and
/// automated tests never hang waiting for a long-lived stream to close.
pub(super) fn handle_events(req: &HttpRequest) -> ApiRes {
    let since = parse_optional_ts(req, "since")?;
    let until = parse_optional_ts(req, "until")?;
    let snapshot: Vec<DockerEvent> = {
        let guard = ring().lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .iter()
            .filter(|ev| since.is_none_or(|s| ev.time_sec >= s))
            .filter(|ev| until.is_none_or(|u| ev.time_sec <= u))
            .cloned()
            .collect()
    };
    let mut out = String::new();
    for ev in snapshot {
        let val = json!({
            "Type": ev.event_type,
            "Action": ev.action,
            "Actor": {
                "ID": ev.actor_id,
                "Attributes": ev.attributes,
            },
            "scope": "local",
            "time": ev.time_sec,
            "timeNano": ev.time_nano,
        });
        if let Ok(line) = serde_json::to_string(&val) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    Ok(Resp::text(200, "OK", "application/json", out))
}
