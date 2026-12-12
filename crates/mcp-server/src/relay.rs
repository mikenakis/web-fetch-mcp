// [Claude] What the Durable Object Relay decides without touching the Workers runtime: its timeouts, its record of the
// [Claude] daemon on the browser machine, and what it says when the daemon is not connected. Pure, so that tests run on the host;
// [Claude] the Durable Object itself is in relay_object.rs.
// Relay and timeouts borrowed from GoldenGuts/voice-bridge-claude-code-oss (MIT), bridge/worker/index.ts.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use web_fetch_shared::{CALL_TIMEOUT_SECONDS, RESTART_HOLD_SECONDS, ToolResult};

/// [Claude] Is how long the Durable Object Relay waits for the answer of the daemon.
pub const CALL_TIMEOUT_MS: u64 = CALL_TIMEOUT_SECONDS * 1000;

/// [Claude] Is how long the Worker waits for the Durable Object Relay: a call held during a restart of the daemon, then
/// [Claude] the wait for its answer, with the margin of 10 s that Voice Control MCP gives.
pub const HARD_TIMEOUT_MS: u64 = (RESTART_HOLD_SECONDS + CALL_TIMEOUT_SECONDS) * 1000 + 10_000;

/// [Claude] Is how often a call held during the restart of the daemon looks again for its connection.
pub const RESTART_POLL_MS: u64 = 500;

/// [Claude] Is the tag of the WebSocket of the daemon, by which the Durable Object Relay finds it.
pub const DAEMON_TAG: &str = "daemon";

// [Claude] Cloudflare now and then resets a Durable Object: the call in flight fails with "Network connection lost",
// [Claude] and for a few seconds every new call fails with "internal error", until the daemon reconnects.
pub fn relay_restarting() -> ToolResult {
    ToolResult::error("Web Fetch MCP is restarting. Try again in a few seconds.")
}

pub fn late() -> ToolResult {
    ToolResult::error(format!("The browser machine didn't answer within {CALL_TIMEOUT_SECONDS} seconds."))
}

pub fn disconnected() -> ToolResult {
    ToolResult::error("The browser machine disconnected from Web Fetch MCP while loading the page. Try again in a few seconds.")
}

/// [Claude] Is the storage key of the record of the daemon.
pub const DAEMON_KEY: &str = "daemon";

/// [Claude] Represents what the Durable Object Relay knows about the daemon: when it was last seen connected, when it
/// [Claude] exited for a restart (if it has not connected again since), whether its Chrome runs, and its version.
/// [Claude] The times are milliseconds since 1970, as `Date.now()` gives them, kept as JavaScript numbers (`f64`),
/// [Claude] because storage gives back every number as one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonRecord {
    #[serde(default)]
    pub last_seen: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restarting_at: Option<f64>,
    #[serde(default)]
    pub chrome: bool,
    #[serde(default)]
    pub version: String,
}

/// [Claude] Returns the record of the daemon in `stored`, or an empty one when there is none or it does not fit.
pub fn record_from(stored: Option<Value>) -> DaemonRecord {
    stored.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

/// [Claude] Returns what Claude gets when the daemon is not connected, at the time `now`.
pub fn offline(record: &DaemonRecord, now: f64) -> ToolResult {
    let ago = if record.last_seen != 0.0 {
        let mins = ((now - record.last_seen) / 60_000.0).round().max(1.0) as i64;
        format!(" It was last connected {mins} minute{} ago.", if mins == 1 { "" } else { "s" })
    } else {
        String::new()
    };
    ToolResult::error(format!("The browser machine isn't connected to Web Fetch MCP right now, so no page can be loaded.{ago}"))
}

/// [Claude] Returns what /health tells about the daemon.
pub fn status(record: &DaemonRecord, connected: bool) -> Value {
    json!({
        "ok": true,
        "daemon": {
            "connected": connected,
            "lastSeen": (record.last_seen != 0.0).then_some(record.last_seen as i64),
            "chrome": connected && record.chrome,
            "version": (!record.version.is_empty()).then_some(record.version.as_str()),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_machine_is_not_connected() {
        assert_eq!(
            offline(&DaemonRecord::default(), 5.0).text,
            "The browser machine isn't connected to Web Fetch MCP right now, so no page can be loaded."
        );
        let seen = DaemonRecord { last_seen: 1_000.0, ..Default::default() };
        assert_eq!(
            offline(&seen, 151_000.0).text,
            "The browser machine isn't connected to Web Fetch MCP right now, so no page can be loaded. It was last connected 3 minutes ago."
        );
        assert!(offline(&seen, 11_000.0).text.ends_with("It was last connected 1 minute ago."));
    }

    #[test]
    fn the_record_and_health() {
        let record = record_from(Some(json!({"lastSeen": 5, "chrome": true, "version": "0.1.0", "other": 1})));
        assert_eq!(record, DaemonRecord { last_seen: 5.0, restarting_at: None, chrome: true, version: "0.1.0".into() });
        assert_eq!(record_from(Some(json!("junk"))), DaemonRecord::default());
        assert_eq!(
            status(&record, true).to_string(),
            r#"{"ok":true,"daemon":{"connected":true,"lastSeen":5,"chrome":true,"version":"0.1.0"}}"#
        );
        assert_eq!(
            status(&DaemonRecord::default(), false).to_string(),
            r#"{"ok":true,"daemon":{"connected":false,"lastSeen":null,"chrome":false,"version":null}}"#
        );
    }

    #[test]
    fn the_worker_waits_for_a_held_call_and_its_answer() {
        assert_eq!(CALL_TIMEOUT_MS, 90_000);
        assert_eq!(HARD_TIMEOUT_MS, 130_000);
    }
}
