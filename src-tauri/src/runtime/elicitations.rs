//! Elicitation surfacing and interactive MCP ask_user / plan publication.

use std::collections::HashMap;
use std::sync::Arc;

use serde::Serialize;

use crate::events::{Event, EventKind};
use crate::protocol::jsonrpc::RequestId;
use crate::protocol::types::{CreateElicitationParams, ElicitationAction};

use super::approvals::request_id_key;
use super::turn_loop::persist_event_batch;
use super::*;

pub(super) type McpElicitationSender =
    tokio::sync::oneshot::Sender<(ElicitationAction, Option<serde_json::Value>)>;

/// A surfaced elicitation awaiting the UI's answer.
#[derive(Debug)]
pub(super) struct PendingElicitation {
    pub(super) wire_id: RequestId,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ElicitationRequestPayload {
    pub run_id: String,
    pub request_id: String,
    pub message: String,
    /// Raw elicitation/create detail: mode, requestedSchema | url, scope.
    pub detail: serde_json::Value,
}

impl AgentRuntime {
    /// Pending elicitation surfaces, for resync after a listener gap.
    pub fn pending_elicitation_requests(&self) -> Vec<ElicitationRequestPayload> {
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .pending_elicitations
            .values()
            .cloned()
            .collect()
    }

    /// Route an elicitation answer (accept/decline/cancel + content).
    pub fn respond_elicitation(
        &self,
        run_id: &str,
        request_id: &str,
        action: ElicitationAction,
        content: Option<serde_json::Value>,
    ) -> Result<(), crate::PultError> {
        let mcp_waiter = {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            let key = (run_id.to_string(), request_id.to_string());
            if let Some(waiter) = inner.mcp_elicitations.remove(&key) {
                inner.pending_requests.remove(&key);
                inner.pending_elicitations.remove(&key);
                Some(waiter)
            } else {
                None
            }
        };
        if let Some((thread_id, tx)) = mcp_waiter {
            self.orchestrator.mark_child_status(&thread_id, "running");
            let _ = tx.send((action, content));
            return Ok(());
        }
        self.push_answer(
            run_id,
            request_id,
            AnswerPayload::Elicitation { action, content },
        )
    }

    /// Publishes an `update_plan` checklist from the built-in MCP server into
    /// the active run's persisted event log and live UI stream.
    pub fn publish_plan(
        self: &Arc<Self>,
        thread_id: &str,
        run_id: Option<&str>,
        entries: Vec<crate::events::PlanEntry>,
    ) -> Result<(), String> {
        // A plan is thread UI state, not turn state: a finishing update may
        // arrive after the run ended. Persist to the active run when the id is
        // still live, otherwise to the thread's newest run so the latest plan
        // keeps winning in `latestThreadPlan`.
        let active = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            run_id
                .filter(|id| {
                    inner.answer_queues.contains_key(*id) && !inner.cancelling_runs.contains(*id)
                })
                .map(str::to_string)
        };
        let target = match active {
            Some(id) => id,
            None => self
                .store
                .list_runs(thread_id)
                .map_err(|e| e.to_string())?
                .last()
                .map(|run| run.id.clone())
                .ok_or_else(|| "no run for this thread".to_string())?,
        };
        let seq = self.store.next_seq(&target).map_err(|e| e.to_string())?;
        let event = Event::new(target.clone(), seq, EventKind::Plan { entries });
        persist_event_batch(self, &target, vec![event]).map_err(|e| e.to_string())
    }

    /// Surfaces an interactive `ask_user` question over the standard elicitation
    /// UI channel and parks until the user answers or the run terminates.
    pub async fn ask_user_mcp(
        self: &Arc<Self>,
        thread_id: &str,
        run_id: &str,
        request_id: String,
        message: String,
        detail: serde_json::Value,
    ) -> Result<(ElicitationAction, Option<serde_json::Value>), String> {
        struct AskCleanupGuard {
            runtime: Arc<AgentRuntime>,
            key: (String, String),
        }
        impl Drop for AskCleanupGuard {
            fn drop(&mut self) {
                if let Ok(mut inner) = self.runtime.inner.lock() {
                    if inner.mcp_elicitations.remove(&self.key).is_some() {
                        inner.pending_requests.remove(&self.key);
                        inner.pending_elicitations.remove(&self.key);
                    }
                }
            }
        }

        let (tx, rx) = tokio::sync::oneshot::channel();
        let payload = ElicitationRequestPayload {
            run_id: run_id.to_string(),
            request_id: request_id.clone(),
            message: message.clone(),
            detail: detail.clone(),
        };
        let key = (run_id.to_string(), request_id);
        {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            if !inner.answer_queues.contains_key(run_id) || inner.cancelling_runs.contains(run_id) {
                return Err("run is no longer active".to_string());
            }
            inner.pending_requests.insert(key.clone());
            inner
                .pending_elicitations
                .insert(key.clone(), payload.clone());
            inner
                .mcp_elicitations
                .insert(key.clone(), (thread_id.to_string(), tx));
        }
        let _guard = AskCleanupGuard {
            runtime: Arc::clone(self),
            key,
        };
        self.orchestrator
            .mark_child_status(thread_id, "waiting_input");
        let seq = self.store.next_seq(run_id).map_err(|e| e.to_string())?;
        let event = Event::new(
            run_id.to_string(),
            seq,
            EventKind::ElicitationRequest { message, detail },
        );
        persist_event_batch(self, run_id, vec![event]).map_err(|e| e.to_string())?;
        self.emit("elicitation:request", &payload);
        notify_if_unfocused(self, "Agent needs input", "elicitation");
        rx.await
            .map_err(|_| "run ended before the user answered".to_string())
    }
}

/// Elicitation (В§5.5): surface for the modal; the run parks until answered.
pub(super) fn surface_elicitation(
    runtime: &AgentRuntime,
    run_id: &str,
    batcher: &mut crate::runtime::batch::EventBatcher,
    pending: &mut HashMap<String, PendingElicitation>,
    request_id: &RequestId,
    params: CreateElicitationParams,
) -> Result<(), crate::PultError> {
    let request_key = request_id_key(request_id);
    pending.insert(
        request_key.clone(),
        PendingElicitation {
            wire_id: request_id.clone(),
        },
    );
    runtime
        .inner
        .lock()
        .expect("runtime lock poisoned")
        .pending_requests
        .insert((run_id.to_string(), request_key.clone()));
    let payload = ElicitationRequestPayload {
        run_id: run_id.to_string(),
        request_id: request_key.clone(),
        message: params.message.clone(),
        detail: params.detail.clone(),
    };
    runtime
        .inner
        .lock()
        .expect("runtime lock poisoned")
        .pending_elicitations
        .insert((run_id.to_string(), request_key.clone()), payload.clone());
    let flushed = batcher.push(EventKind::ElicitationRequest {
        message: params.message.clone(),
        detail: params.detail.clone(),
    });
    persist_event_batch(runtime, run_id, flushed)?;
    runtime.emit("elicitation:request", &payload);
    notify_if_unfocused(runtime, "Agent needs input", "elicitation");
    Ok(())
}

/// OS notification when the window is not focused (В§5.5); the focus check
/// lives in the AppHandle EventSink impl.
pub(super) fn notify_if_unfocused(runtime: &AgentRuntime, title: &str, body: &str) {
    runtime.sink_notify(title, body);
}
