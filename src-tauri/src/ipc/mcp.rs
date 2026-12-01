//! User MCP server IPC commands.

use std::sync::Arc;

use crate::runtime::AgentRuntime;
use crate::PultError;

use super::run_blocking;

// ---- user MCP servers -------------------------------------------------------

#[tauri::command]
pub async fn mcp_list_servers(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
) -> Result<Vec<crate::mcp::config::CustomMcpServerView>, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("mcp_list_servers", move || {
        crate::mcp::config::list(runtime.store())
    })
    .await
}

#[tauri::command]
pub async fn mcp_get_server(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    id: String,
) -> Result<crate::mcp::config::CustomMcpServerView, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("mcp_get_server", move || {
        crate::mcp::config::get(runtime.store(), &id)
    })
    .await
}

#[tauri::command]
pub async fn mcp_create_server(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    input: crate::mcp::config::CustomMcpServerInput,
) -> Result<crate::mcp::config::CustomMcpServerView, PultError> {
    let runtime = runtime.inner().clone();
    let server = crate::mcp::config::create(runtime.store(), input)?;
    runtime.custom_mcp_changed(&server.id).await;
    Ok(server)
}

#[tauri::command]
pub async fn mcp_update_server(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    id: String,
    input: crate::mcp::config::CustomMcpServerInput,
) -> Result<crate::mcp::config::CustomMcpServerView, PultError> {
    let runtime = runtime.inner().clone();
    let server = crate::mcp::config::update(runtime.store(), &id, input)?;
    runtime.custom_mcp_changed(&server.id).await;
    Ok(server)
}

#[tauri::command]
pub async fn mcp_delete_server(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    id: String,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    crate::mcp::config::delete(runtime.store(), &id)?;
    runtime.custom_mcp_changed(&id).await;
    Ok(())
}

#[tauri::command]
pub async fn mcp_set_server_enabled(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    id: String,
    enabled: bool,
) -> Result<crate::mcp::config::CustomMcpServerView, PultError> {
    let runtime = runtime.inner().clone();
    let server = crate::mcp::config::set_enabled(runtime.store(), &id, enabled)?;
    runtime.custom_mcp_changed(&id).await;
    Ok(server)
}

#[tauri::command]
pub async fn mcp_test_connection(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    id: String,
) -> Result<crate::mcp::probe::ProbeResult, PultError> {
    let runtime = runtime.inner().clone();
    let server = runtime.store().get_custom_mcp_server(&id)?;
    let result = crate::mcp::probe::test_connection(runtime.store(), &server).await;
    if !result.ok {
        if let Some(gateway) = runtime.gateway.get() {
            gateway.drop_client(&id).await;
        }
    }
    Ok(result)
}

/// Drops the cached upstream (tokens stay valid for live sessions) and probes
/// a fresh connection, so Diagnostics can recover a crashed server.
#[tauri::command]
pub async fn mcp_reconnect_server(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    id: String,
) -> Result<crate::mcp::probe::ProbeResult, PultError> {
    let runtime = runtime.inner().clone();
    let server = runtime.store().get_custom_mcp_server(&id)?;
    if let Some(gateway) = runtime.gateway.get() {
        gateway.drop_client(&id).await;
    }
    let result = crate::mcp::probe::test_connection(runtime.store(), &server).await;
    if !result.ok {
        if let Some(gateway) = runtime.gateway.get() {
            gateway.drop_client(&id).await;
        }
    }
    Ok(result)
}

#[tauri::command]
pub async fn mcp_server_logs(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    id: String,
) -> Result<Vec<String>, PultError> {
    Ok(match runtime.gateway.get() {
        Some(gateway) => gateway.logs(&id).await,
        None => Vec::new(),
    })
}

#[tauri::command]
pub async fn mcp_server_stats(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    id: String,
) -> Result<crate::mcp::gateway::GatewayStats, PultError> {
    Ok(match runtime.gateway.get() {
        Some(gateway) => gateway.stats(&id).await,
        None => Default::default(),
    })
}

#[tauri::command]
pub async fn mcp_check_all(runtime: tauri::State<'_, Arc<AgentRuntime>>) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    crate::mcp::manager::check_all(Arc::clone(runtime.store())).await;
    Ok(())
}

#[tauri::command]
pub async fn mcp_import_json(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    json: String,
) -> Result<Vec<crate::mcp::import_export::ImportOutcome>, PultError> {
    let runtime = runtime.inner().clone();
    let outcomes = crate::mcp::import_export::import_json(runtime.store(), &json).await?;
    if outcomes.iter().any(|outcome| outcome.status == "imported") {
        runtime.bump_mcp_generation();
    }
    Ok(outcomes)
}

#[tauri::command]
pub async fn mcp_export_json(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    ids: Vec<String>,
) -> Result<String, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("mcp_export_json", move || {
        crate::mcp::import_export::export_json(runtime.store(), &ids)
    })
    .await
}

#[tauri::command]
pub async fn mcp_list_bindings(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    scope_type: String,
    scope_id: String,
) -> Result<Vec<crate::store::McpBinding>, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("mcp_list_bindings", move || {
        runtime.store().list_mcp_bindings(&scope_type, &scope_id)
    })
    .await
}

#[tauri::command]
pub async fn mcp_set_binding(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    scope_type: String,
    scope_id: String,
    server_id: String,
    mode: Option<String>,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    runtime
        .store()
        .set_mcp_binding(&scope_type, &scope_id, &server_id, mode.as_deref())?;
    runtime.custom_mcp_changed(&server_id).await;
    Ok(())
}

#[tauri::command]
pub async fn mcp_active_for_thread(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    instance_id: String,
) -> Result<Vec<crate::mcp::config::CustomMcpServerView>, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("mcp_active_for_thread", move || {
        let store = runtime.store();
        let thread = store.get_thread(&thread_id)?;
        let servers = crate::mcp::resolve::resolve_for_thread(store, &thread, &instance_id)?;
        servers
            .iter()
            .map(|server| crate::mcp::config::view(store, server))
            .collect()
    })
    .await
}
