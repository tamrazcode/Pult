//! Elicitation surfacing.

use std::collections::HashMap;

use serde::Serialize;

use crate::events::EventKind;
use crate::protocol::jsonrpc::RequestId;
use crate::protocol::types::{CreateElicitationParams, ElicitationAction};

use super::approvals::request_id_key;
use super::turn_loop::persist_event_batch;
use super::*;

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
        self.push_answer(
            run_id,
            request_id,
            AnswerPayload::Elicitation { action, content },
        )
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
