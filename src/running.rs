use std::{collections::BTreeMap, sync::Mutex};

use serde::{Deserialize, Serialize};

use crate::tool::Access;

/// What a running call is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// A write tool is waiting for the user to allow it.
    Confirming,
    /// The tool is running.
    Running,
}

/// Progress a tool reported, the same shape as an MCP progress notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// Work done so far. Should grow with every report.
    pub progress: f64,
    /// Total amount of work, when it is known.
    #[serde(default)]
    pub total: Option<f64>,
    /// What the tool is doing, for example "Fetching app.log (3 of 5)".
    #[serde(default)]
    pub message: Option<String>,
}

/// A tool call that has not finished yet. Show these to tell the user that an
/// agent is using the app.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningCall {
    /// The same id as the [`ActivityEntry`](crate::ActivityEntry) written when the call ends.
    pub id: u64,
    pub tool: String,
    pub access: Access,
    /// Compact JSON of the arguments, cut to 200 characters.
    pub args: String,
    /// Name of the MCP client that made the call, for example "claude-code".
    pub client: Option<String>,
    pub phase: Phase,
    /// Unix time in milliseconds when the call arrived.
    pub started_ms: u64,
    pub progress: Option<Progress>,
}

/// The calls in flight, keyed by id so the list stays in arrival order.
#[derive(Default)]
pub(crate) struct RunningCalls {
    calls: Mutex<BTreeMap<u64, RunningCall>>,
}

impl RunningCalls {
    pub fn start(&self, call: RunningCall) -> Vec<RunningCall> {
        let mut calls = self.calls.lock().unwrap();
        calls.insert(call.id, call);
        calls.values().cloned().collect()
    }

    /// Returns `None` when nothing changed, for example after the call ended.
    pub fn update(
        &self,
        id: u64,
        change: impl FnOnce(&mut RunningCall),
    ) -> Option<Vec<RunningCall>> {
        let mut calls = self.calls.lock().unwrap();
        let call = calls.get_mut(&id)?;
        let before = call.clone();
        change(call);
        if *call == before {
            return None;
        }
        Some(calls.values().cloned().collect())
    }

    pub fn finish(&self, id: u64) -> Vec<RunningCall> {
        let mut calls = self.calls.lock().unwrap();
        calls.remove(&id);
        calls.values().cloned().collect()
    }

    pub fn snapshot(&self) -> Vec<RunningCall> {
        self.calls.lock().unwrap().values().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: u64) -> RunningCall {
        RunningCall {
            id,
            tool: format!("tool_{id}"),
            access: Access::Read,
            args: "{}".into(),
            client: None,
            phase: Phase::Running,
            started_ms: 0,
            progress: None,
        }
    }

    #[test]
    fn keeps_calls_in_arrival_order_until_they_finish() {
        let running = RunningCalls::default();
        running.start(call(2));
        let all = running.start(call(1));
        assert_eq!(all.iter().map(|c| c.id).collect::<Vec<_>>(), vec![1, 2]);
        let left = running.finish(1);
        assert_eq!(left.iter().map(|c| c.id).collect::<Vec<_>>(), vec![2]);
    }

    #[test]
    fn update_reports_only_real_changes() {
        let running = RunningCalls::default();
        running.start(call(1));
        let progress = Progress {
            progress: 1.0,
            total: Some(3.0),
            message: None,
        };
        let changed = running.update(1, |c| c.progress = Some(progress.clone()));
        assert_eq!(changed.unwrap()[0].progress, Some(progress.clone()));
        assert!(running.update(1, |c| c.progress = Some(progress)).is_none());
        running.finish(1);
        assert!(running.update(1, |c| c.phase = Phase::Confirming).is_none());
    }
}
