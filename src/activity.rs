use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use serde_json::Value;

use crate::tool::Access;

const ARGS_PREVIEW_CHARS: usize = 200;

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Ok,
    Error,
    /// The user declined a write tool, or did not answer in time.
    Denied,
}

/// One tool call made by an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityEntry {
    /// Increases by one per call while the app runs.
    pub id: u64,
    pub tool: String,
    /// `None` when the agent called a tool that does not exist.
    pub access: Option<Access>,
    /// Compact JSON of the arguments, cut to 200 characters.
    pub args: String,
    pub duration_ms: u64,
    pub outcome: Outcome,
    pub error: Option<String>,
    /// Unix time in milliseconds when the call finished.
    pub timestamp_ms: u64,
}

/// Fixed-size ring buffer of recent calls.
pub(crate) struct ActivityLog {
    capacity: usize,
    state: Mutex<(u64, VecDeque<ActivityEntry>)>,
}

pub(crate) struct NewEntry {
    pub tool: String,
    pub access: Option<Access>,
    pub args: String,
    pub duration: Duration,
    pub outcome: Outcome,
    pub error: Option<String>,
}

impl ActivityLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::new((0, VecDeque::new())),
        }
    }

    pub fn push(&self, entry: NewEntry) -> ActivityEntry {
        let mut state = self.state.lock().unwrap();
        state.0 += 1;
        let entry = ActivityEntry {
            id: state.0,
            tool: entry.tool,
            access: entry.access,
            args: entry.args,
            duration_ms: entry.duration.as_millis() as u64,
            outcome: entry.outcome,
            error: entry.error,
            timestamp_ms: now_ms(),
        };
        if state.1.len() == self.capacity {
            state.1.pop_front();
        }
        state.1.push_back(entry.clone());
        entry
    }

    /// Oldest first.
    pub fn entries(&self) -> Vec<ActivityEntry> {
        self.state.lock().unwrap().1.iter().cloned().collect()
    }
}

pub(crate) fn args_preview(args: &Value) -> String {
    let compact = args.to_string();
    if compact.chars().count() <= ARGS_PREVIEW_CHARS {
        return compact;
    }
    let mut preview: String = compact.chars().take(ARGS_PREVIEW_CHARS).collect();
    preview.push_str("...");
    preview
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(tool: &str) -> NewEntry {
        NewEntry {
            tool: tool.into(),
            access: Some(Access::Read),
            args: "{}".into(),
            duration: Duration::from_millis(5),
            outcome: Outcome::Ok,
            error: None,
        }
    }

    #[test]
    fn ring_buffer_keeps_the_newest_entries() {
        let log = ActivityLog::new(2);
        log.push(entry("a"));
        log.push(entry("b"));
        let last = log.push(entry("c"));
        assert_eq!(last.id, 3);
        let tools: Vec<_> = log.entries().into_iter().map(|e| e.tool).collect();
        assert_eq!(tools, vec!["b", "c"]);
    }

    #[test]
    fn long_args_are_shortened() {
        let preview = args_preview(&json!({ "text": "y".repeat(500) }));
        assert_eq!(preview.chars().count(), ARGS_PREVIEW_CHARS + 3);
        assert!(preview.ends_with("..."));
        assert_eq!(args_preview(&json!({"a": 1})), r#"{"a":1}"#);
    }
}
