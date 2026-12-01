//! Permission requests, permission modes and remembered grants.

use std::collections::HashMap;
use std::path::Path;

use serde::Serialize;

use crate::drivers::acp::permission_reply;
use crate::drivers::AgentConn;
use crate::events::{EventKind, PermissionOption as AppPermissionOption};
use crate::protocol::jsonrpc::RequestId;
use crate::protocol::types::RequestPermissionParams;
use crate::runtime::permissions::PermissionMode;

use super::elicitations::notify_if_unfocused;
use super::turn_loop::persist_event_batch;
use super::warmup::workspace_key;
use super::*;

/// Delegation lineage depth cap for the cold permission-mode lookup.
const MAX_PERMISSION_LINEAGE_DEPTH: u8 = 8;

/// A permission request parked in the pending set, awaiting the UI.
#[derive(Debug)]
pub(super) struct PendingPermission {
    pub(super) wire_id: RequestId,
    /// ACP ToolKind of the pending tool call (the remembered key class).
    pub(super) tool_kind: String,
    /// optionId в†’ ACP kind, for remembered-decision bookkeeping.
    pub(super) option_kinds: HashMap<String, String>,
    /// Locations the approved operation covers; becomes an allow grant for the
    /// matching ACP callback in this run.
    pub(super) paths: Vec<String>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequestPayload {
    pub run_id: String,
    pub request_id: String,
    pub title: String,
    pub options: Vec<AppPermissionOption>,
}

/// One persisted allow_always decision, scoped to a workspace.
#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RememberedPermission {
    pub workspace: String,
    pub instance_id: String,
    pub tool_kind: String,
    pub option_id: String,
}

impl AgentRuntime {
    /// Route a permission answer from the UI into the run's queue.
    pub fn respond_permission(
        &self,
        run_id: &str,
        request_id: &str,
        option_id: Option<String>,
    ) -> Result<(), crate::PultError> {
        self.push_answer(run_id, request_id, AnswerPayload::Permission { option_id })
    }

    pub(super) fn push_answer(
        &self,
        run_id: &str,
        request_id: &str,
        payload: AnswerPayload,
    ) -> Result<(), crate::PultError> {
        let (tx, pending) = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            (
                inner.answer_queues.get(run_id).cloned(),
                inner
                    .pending_requests
                    .contains(&(run_id.to_string(), request_id.to_string())),
            )
        };
        if !pending {
            // The agent already moved on (auto-resolve, timeout, or the run
            // finished): accepting the answer would clear the UI while the
            // run loop silently drops it.
            return Err(crate::PultError::with_code(
                "approval.expired",
                "this request is no longer pending",
            ));
        }
        match tx {
            Some(tx) => {
                tx.send((request_id.to_string(), payload)).map_err(|_| {
                    crate::PultError::with_code("run.finished", "run already finished")
                })?;
                Ok(())
            }
            None => Err(crate::PultError::internal(format!(
                "run {run_id} is not active"
            ))),
        }
    }

    /// Permission mode for a thread: override, else the settings default.
    pub fn permission_mode_for(&self, thread_id: &str) -> PermissionMode {
        self.permission_mode_at(thread_id, 0)
    }

    /// Cold lookups (e.g. after a restart, when `permission_modes` is empty)
    /// walk the delegation lineage: a child keeps the mode it was created
    /// with rather than inheriting a newer, wider global default. The
    /// depth cap stops a cyclic lineage from recursing forever.
    fn permission_mode_at(&self, thread_id: &str, depth: u8) -> PermissionMode {
        {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            if let Some(mode) = inner.permission_modes.get(thread_id) {
                return *mode;
            }
        }
        let global = self
            .store
            .get_setting("permission_mode")
            .ok()
            .flatten()
            .and_then(|v| PermissionMode::from_settings_value(&v))
            .unwrap_or_else(PermissionMode::default_mode);
        if depth >= MAX_PERMISSION_LINEAGE_DEPTH {
            return global;
        }
        let stored = self
            .store
            .find_delegated_task_by_child_thread(thread_id)
            .ok()
            .flatten()
            .and_then(|task| {
                PermissionMode::from_settings_value(&serde_json::Value::String(
                    task.permission_mode,
                ))
                .map(|mode| (mode, task.parent_thread_id))
            });
        let Some((stored, parent_thread_id)) = stored else {
            return global;
        };
        let mode = stored
            .min(self.permission_mode_at(&parent_thread_id, depth + 1))
            .min(global);
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .permission_modes
            .insert(thread_id.to_string(), mode);
        mode
    }

    /// Per-thread permission mode override ("pill" in the composer chrome).
    pub fn set_permission_mode(
        &self,
        thread_id: &str,
        mode: PermissionMode,
    ) -> Result<(), crate::PultError> {
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .permission_modes
            .insert(thread_id.to_string(), mode);
        // The chosen mode also becomes the default for new threads (В§5.7).
        self.store.set_setting(
            "permission_mode",
            &serde_json::to_value(mode).unwrap_or_default(),
        )?;
        Ok(())
    }

    /// Child-thread ceiling: does not touch the global default, so a subagent
    /// cannot silently change the user's mode for new chats.
    pub fn set_thread_permission_mode(&self, thread_id: &str, mode: PermissionMode) {
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .permission_modes
            .insert(thread_id.to_string(), mode);
    }

    /// Remembered allow_always decision per (workspace, instance, tool class)
    /// (В§5.5). A permission granted in one project must not leak into another;
    /// legacy unscoped entries are ignored (they fall back to asking).
    pub(super) fn remembered_for(
        &self,
        workspace: &str,
        instance_id: &str,
        tool_kind: &str,
    ) -> Option<String> {
        let value = self
            .store
            .get_setting("remembered_permissions")
            .ok()
            .flatten()?;
        Some(
            value
                .get(workspace)?
                .get(instance_id)?
                .get(tool_kind)?
                .as_str()?
                .to_string(),
        )
    }

    pub(super) fn remember_decision(
        &self,
        workspace: &str,
        instance_id: &str,
        tool_kind: &str,
        option_id: &str,
    ) {
        let _guard = self
            .remembered_permissions_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut map = self
            .store
            .get_setting("remembered_permissions")
            .ok()
            .flatten()
            .unwrap_or(serde_json::json!({}));
        map[workspace][instance_id][tool_kind] = serde_json::Value::String(option_id.to_string());
        if let Err(err) = self.store.set_setting("remembered_permissions", &map) {
            tracing::warn!(target: "pult::runtime", error = %err, "remembered decision not saved");
        }
    }

    /// Flat view for Settings в–ё General (revoke list).
    pub fn list_remembered_permissions(&self) -> Vec<RememberedPermission> {
        let Some(value) = self
            .store
            .get_setting("remembered_permissions")
            .ok()
            .flatten()
        else {
            return Vec::new();
        };
        let Some(workspaces) = value.as_object() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (workspace, instances) in workspaces {
            let Some(instances) = instances.as_object() else {
                continue;
            };
            for (instance_id, kinds) in instances {
                let Some(kinds) = kinds.as_object() else {
                    continue;
                };
                for (tool_kind, option_id) in kinds {
                    let Some(option_id) = option_id.as_str() else {
                        continue;
                    };
                    out.push(RememberedPermission {
                        workspace: workspace.clone(),
                        instance_id: instance_id.clone(),
                        tool_kind: tool_kind.clone(),
                        option_id: option_id.to_string(),
                    });
                }
            }
        }
        out
    }

    /// Revokes remembered decisions matching the filters; `None` matches all.
    pub fn clear_remembered_permission(
        &self,
        workspace: Option<&str>,
        instance_id: Option<&str>,
        tool_kind: Option<&str>,
    ) -> Result<(), crate::PultError> {
        let _guard = self
            .remembered_permissions_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(value) = self.store.get_setting("remembered_permissions")? else {
            return Ok(());
        };
        let Some(workspaces) = value.as_object() else {
            return Ok(());
        };
        // Delete the leaves that match ALL given filters; keep everything else.
        // Filters are hierarchical: a tool-kind filter never reaches another
        // workspace or instance.
        let mut next = serde_json::Map::new();
        for (ws, instances) in workspaces {
            if workspace.is_some_and(|wanted| wanted != ws) {
                next.insert(ws.clone(), instances.clone());
                continue;
            }
            let Some(instances) = instances.as_object() else {
                continue;
            };
            let mut next_instances = serde_json::Map::new();
            for (instance, kinds) in instances {
                if instance_id.is_some_and(|wanted| wanted != instance) {
                    next_instances.insert(instance.clone(), kinds.clone());
                    continue;
                }
                let Some(kinds) = kinds.as_object() else {
                    continue;
                };
                let mut next_kinds = serde_json::Map::new();
                for (kind, option) in kinds {
                    if tool_kind.is_some_and(|wanted| wanted != kind) {
                        next_kinds.insert(kind.clone(), option.clone());
                    }
                }
                if !next_kinds.is_empty() {
                    next_instances.insert(instance.clone(), serde_json::Value::Object(next_kinds));
                }
            }
            if !next_instances.is_empty() {
                next.insert(ws.clone(), serde_json::Value::Object(next_instances));
            }
        }
        self.store
            .set_setting("remembered_permissions", &serde_json::Value::Object(next))
    }
}

/// Permission policy + surfacing (В§5.5): the mode may auto-resolve before
/// the UI ever sees the request; every auto resolution is traced (never
/// silent). Surfaced requests park in `pending_permissions`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_permission_request(
    runtime: &AgentRuntime,
    conn: &AgentConn,
    run_id: &str,
    thread_id: &str,
    instance_id: &str,
    root: &Path,
    batcher: &mut crate::runtime::batch::EventBatcher,
    pending: &mut HashMap<String, PendingPermission>,
    request_id: &RequestId,
    params: RequestPermissionParams,
) -> Result<(), crate::PultError> {
    let request_key = request_id_key(request_id);
    let tool_kind: String = params
        .tool_call
        .kind
        .map(crate::drivers::acp::tool_kind_str)
        .unwrap_or("other")
        .to_string();
    let paths: Vec<String> = params
        .tool_call
        .locations
        .iter()
        .flatten()
        .map(|l| l.path.clone())
        .collect();
    let options: Vec<crate::runtime::permissions::PolicyOption> = params
        .options
        .iter()
        .map(|o| crate::runtime::permissions::PolicyOption {
            option_id: o.option_id.clone(),
            kind: o.kind.clone(),
        })
        .collect();
    let remembered = runtime.remembered_for(&workspace_key(root), instance_id, &tool_kind);
    let decision = crate::runtime::permissions::resolve(
        runtime.permission_mode_for(thread_id),
        root,
        &crate::runtime::permissions::PolicyRequest {
            tool_kind: &tool_kind,
            paths: &paths,
            options: &options,
            remembered: remembered.as_deref(),
        },
    );
    if let crate::runtime::permissions::PolicyDecision::AutoResolve(option_id) = decision {
        // Trace row in the event log: never silent (В§5.5).
        let flushed = batcher.push(EventKind::ApprovalResponse {
            request_id: request_key,
            option_id: Some(option_id.clone()),
            auto: true,
        });
        persist_event_batch(runtime, run_id, flushed)?;
        let _ = conn
            .respond_client(request_id.clone(), permission_reply(Some(option_id)))
            .await;
        return Ok(());
    }
    surface_permission(runtime, run_id, batcher, pending, request_id, params)
}

/// ACP ToolKind string of the permission's tool call (""other"" when absent).
pub(super) fn tool_kind_from_call(params: &RequestPermissionParams) -> String {
    params
        .tool_call
        .kind
        .map(crate::drivers::acp::tool_kind_str)
        .unwrap_or("other")
        .to_string()
}

/// Surface a permission request to the UI: transcript event + fan-out.
fn surface_permission(
    runtime: &AgentRuntime,
    run_id: &str,
    batcher: &mut crate::runtime::batch::EventBatcher,
    pending: &mut HashMap<String, PendingPermission>,
    request_id: &RequestId,
    params: RequestPermissionParams,
) -> Result<(), crate::PultError> {
    let request_key = request_id_key(request_id);
    let mut option_kinds = HashMap::new();
    for option in &params.options {
        option_kinds.insert(option.option_id.clone(), option.kind.clone());
    }
    pending.insert(
        request_key.clone(),
        PendingPermission {
            wire_id: request_id.clone(),
            tool_kind: tool_kind_from_call(&params),
            option_kinds,
            paths: params
                .tool_call
                .locations
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|location| location.path.clone())
                .collect(),
        },
    );
    runtime
        .inner
        .lock()
        .expect("runtime lock poisoned")
        .pending_requests
        .insert((run_id.to_string(), request_key.clone()));

    let title = params
        .tool_call
        .title
        .clone()
        .unwrap_or_else(|| "Permission needed".to_string());
    let options: Vec<AppPermissionOption> = params
        .options
        .iter()
        .map(|o| AppPermissionOption {
            option_id: o.option_id.clone(),
            name: o.name.clone(),
            kind: o.kind.clone(),
        })
        .collect();
    let flushed = batcher.push(EventKind::ApprovalRequest {
        request_id: request_key.clone(),
        tool_call_id: Some(params.tool_call.tool_call_id.clone()),
        title: title.clone(),
        options: options.clone(),
    });
    persist_event_batch(runtime, run_id, flushed)?;
    runtime.emit(
        "permission:request",
        &PermissionRequestPayload {
            run_id: run_id.to_string(),
            request_id: request_key.clone(),
            title,
            options,
        },
    );
    notify_if_unfocused(runtime, "Approval needed", &request_key);
    Ok(())
}

pub(super) fn request_id_key(id: &RequestId) -> String {
    match id {
        RequestId::Num(n) => format!("n{n}"),
        RequestId::Str(s) => format!("s{s}"),
    }
}
