//! Loopback gateway for user-configured MCP servers.
//!
//! Agents never receive an upstream URL, headers or API key. They connect to
//! `http://127.0.0.1:<port>/mcp/<server_id>` with a per-session bearer token
//! (or through `pult mcp-stdio --custom <id>`), and the gateway owns the real
//! stdio/HTTP/SSE transport, one shared upstream session per server.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex as AsyncMutex;

use crate::http1::{read_request, respond, respond_json, HttpReadError};
use crate::mcp::transport::{McpTransport, TransportFuture};

const MAX_BODY: usize = 2 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const PROTOCOL_VERSION: &str = "2025-06-18";
/// Shared bound for closing every cached upstream client.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const CLOSED_ERROR: &str = "MCP gateway is shutting down";

/// Per-server tool policy enforced by the gateway itself, so an upstream or an
/// agent cannot bypass it.
#[derive(Debug, Clone, Default)]
pub struct GatewayPolicy {
    pub allow_tools: Vec<String>,
    pub deny_tools: Vec<String>,
}

/// Opens the real upstream transport for a configured server.
pub trait GatewayConnector: Send + Sync {
    fn connect<'a>(&'a self, server_id: &'a str) -> TransportFuture<'a, Arc<dyn McpTransport>>;

    /// Current allow/deny lists; a missing row denies everything.
    fn policy(&self, _server_id: &str) -> GatewayPolicy {
        GatewayPolicy::default()
    }
}

/// One agent-facing endpoint: URL plus the bearer it must send.
#[derive(Debug, Clone)]
pub struct GatewayEndpoint {
    pub url: String,
    pub token: String,
}

pub struct GatewayTokens {
    tokens: Mutex<HashMap<String, TokenEntry>>,
}

struct TokenEntry {
    server_id: String,
    owner: Option<String>,
}

impl Default for GatewayTokens {
    fn default() -> Self {
        Self::new()
    }
}

impl GatewayTokens {
    pub fn new() -> Self {
        Self {
            tokens: Mutex::new(HashMap::new()),
        }
    }

    pub fn issue(&self, server_id: &str) -> Result<String, String> {
        self.issue_for(None, server_id)
    }

    /// Token bound to one ACP session so it can be revoked with that session.
    pub fn issue_for(&self, owner: Option<&str>, server_id: &str) -> Result<String, String> {
        let token = random_token()?;
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.insert(
                token.clone(),
                TokenEntry {
                    server_id: server_id.to_string(),
                    owner: owner.map(str::to_string),
                },
            );
        }
        Ok(token)
    }

    pub fn resolve(&self, token: &str) -> Option<String> {
        self.tokens
            .lock()
            .ok()
            .and_then(|tokens| tokens.get(token).map(|entry| entry.server_id.clone()))
    }

    pub fn revoke(&self, token: &str) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.remove(token);
        }
    }

    pub fn revoke_server(&self, server_id: &str) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.retain(|_, entry| entry.server_id != server_id);
        }
    }

    pub fn revoke_owner(&self, owner: &str) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.retain(|_, entry| entry.owner.as_deref() != Some(owner));
        }
    }

    pub fn revoke_all(&self) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.clear();
        }
    }
}

/// Cached initialize result, its epoch and the client it belongs to.
type Initialized = HashMap<String, (Value, u64, Weak<dyn McpTransport>)>;

pub struct McpGateway {
    url: String,
    port: u16,
    tokens: Arc<GatewayTokens>,
    connector: Arc<dyn GatewayConnector>,
    clients: AsyncMutex<HashMap<String, Arc<dyn McpTransport>>>,
    stats: AsyncMutex<HashMap<String, GatewayStats>>,
    /// Bumped by `close_server`; an in-flight connect from an older generation
    /// must not repopulate the cache.
    generations: AsyncMutex<HashMap<String, u64>>,
    /// Upstream initialize result per server, bound to the exact client and
    /// its epoch so a replacement transport never inherits it.
    initialized: AsyncMutex<Initialized>,
    /// Per-server initialize serialization: a slow server must not block
    /// initializing another one. Entries are never removed, so a second caller
    /// cannot mint a fresh mutex while the first one is still held.
    initialize_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    /// Set before the listener stops: an accepted or racing call must not
    /// publish a client or a token after this flips.
    closed: AtomicBool,
    /// Accept loop task; aborted by `shutdown` to drop the listener.
    accept: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// Per-server counters shown in Diagnostics.
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStats {
    pub calls_total: u64,
    pub errors_total: u64,
    pub last_latency_ms: Option<u64>,
}

impl McpGateway {
    pub async fn start(
        connector: Arc<dyn GatewayConnector>,
        tokens: Arc<GatewayTokens>,
    ) -> io::Result<Arc<Self>> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let gateway = Arc::new(Self {
            url: format!("http://127.0.0.1:{port}/mcp"),
            port,
            tokens,
            connector,
            clients: AsyncMutex::new(HashMap::new()),
            stats: AsyncMutex::new(HashMap::new()),
            generations: AsyncMutex::new(HashMap::new()),
            initialized: AsyncMutex::new(HashMap::new()),
            initialize_locks: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            accept: Mutex::new(None),
        });
        let serving = Arc::clone(&gateway);
        let accept = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let gateway = Arc::clone(&serving);
                tokio::spawn(async move {
                    let _ = serve(stream, gateway).await;
                });
            }
        });
        *gateway
            .accept
            .lock()
            .expect("gateway accept lock poisoned") = Some(accept);
        Ok(gateway)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn tokens(&self) -> Arc<GatewayTokens> {
        Arc::clone(&self.tokens)
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Issues a fresh bearer token for one agent session.
    pub fn endpoint(&self, server_id: &str) -> Result<GatewayEndpoint, String> {
        self.endpoint_for(None, server_id)
    }

    pub fn endpoint_for(
        &self,
        owner: Option<&str>,
        server_id: &str,
    ) -> Result<GatewayEndpoint, String> {
        if self.is_closed() {
            return Err(CLOSED_ERROR.to_string());
        }
        let token = self.tokens.issue_for(owner, server_id)?;
        // A close that raced the issuance already revoked its tokens; do not
        // hand the caller a bearer that can never work.
        if self.is_closed() {
            self.tokens.revoke(&token);
            return Err(CLOSED_ERROR.to_string());
        }
        Ok(GatewayEndpoint {
            url: format!("{}/{}", self.url, server_id),
            token,
        })
    }

    /// Marks the gateway closed before the drain starts: new tokens, connects
    /// and accepted requests are refused from here on.
    pub fn begin_shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    /// App exit: stop the listener, revoke every token, then drain and close
    /// the cached upstream clients. `closed` is set first, so no publication
    /// can land after the drain.
    pub async fn shutdown(&self) {
        self.begin_shutdown();
        let accept = self
            .accept
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(accept) = accept {
            accept.abort();
            let _ = accept.await;
        }
        self.tokens.revoke_all();
        self.close_all_clients().await;
    }

    /// Each client's `close` is started together under one shared bound; a
    /// hung transport cannot keep the rest unclosed or stall app exit.
    async fn close_all_clients(&self) {
        let clients: Vec<Arc<dyn McpTransport>> = self
            .clients
            .lock()
            .await
            .drain()
            .map(|(_, client)| client)
            .collect();
        self.initialized.lock().await.clear();
        let closes = clients
            .into_iter()
            .map(|client| async move {
                let _ = client.close().await;
            });
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, futures::future::join_all(closes)).await;
    }

    /// Drops the cached upstream connection and every token for the server.
    pub async fn close_server(&self, server_id: &str) {
        self.bump_generation(server_id).await;
        self.tokens.revoke_server(server_id);
        self.drop_client(server_id).await;
    }

    async fn bump_generation(&self, server_id: &str) {
        let mut generations = self.generations.lock().await;
        *generations.entry(server_id.to_string()).or_insert(0) += 1;
    }

    async fn generation(&self, server_id: &str) -> u64 {
        *self.generations.lock().await.get(server_id).unwrap_or(&0)
    }

    /// Drops just the upstream connection (failure recovery). Agent tokens
    /// stay valid, so the next call reconnects transparently.
    pub async fn drop_client(&self, server_id: &str) {
        self.initialized.lock().await.remove(server_id);
        let client = self.clients.lock().await.remove(server_id);
        if let Some(client) = client {
            let _ = client.close().await;
        }
    }

    pub async fn logs(&self, server_id: &str) -> Vec<String> {
        self.clients
            .lock()
            .await
            .get(server_id)
            .map(|client| client.logs())
            .unwrap_or_default()
    }

    pub async fn stats(&self, server_id: &str) -> GatewayStats {
        self.stats
            .lock()
            .await
            .get(server_id)
            .cloned()
            .unwrap_or_default()
    }

    async fn record_call(&self, server_id: &str, started: Instant, failed: bool) {
        let mut stats = self.stats.lock().await;
        let entry = stats.entry(server_id.to_string()).or_default();
        entry.calls_total += 1;
        if failed {
            entry.errors_total += 1;
        }
        entry.last_latency_ms = Some(started.elapsed().as_millis() as u64);
    }

    async fn client(&self, server_id: &str) -> Result<Arc<dyn McpTransport>, String> {
        if self.is_closed() {
            return Err(CLOSED_ERROR.to_string());
        }
        if let Some(client) = self.clients.lock().await.get(server_id).cloned() {
            return Ok(client);
        }
        let generation = self.generation(server_id).await;
        let client = self.connector.connect(server_id).await?;
        // The gateway may have closed while the connector was starting the
        // upstream: close the racing transport instead of publishing it.
        if self.is_closed() {
            let _ = client.close().await;
            return Err(CLOSED_ERROR.to_string());
        }
        let mut clients = self.clients.lock().await;
        if self.is_closed() {
            drop(clients);
            let _ = client.close().await;
            return Err(CLOSED_ERROR.to_string());
        }
        if self.generation(server_id).await != generation {
            drop(clients);
            let _ = client.close().await;
            return Err("MCP configuration changed while connecting; retry the call".to_string());
        }
        match clients.get(server_id).cloned() {
            Some(existing) => {
                drop(clients);
                let _ = client.close().await;
                Ok(existing)
            }
            None => {
                clients.insert(server_id.to_string(), Arc::clone(&client));
                Ok(client)
            }
        }
    }

    /// One lock per server; never removed from the map (see `initialize_locks`).
    fn initialize_lock_for(&self, server_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self
            .initialize_locks
            .lock()
            .expect("gateway initialize lock map poisoned");
        Arc::clone(
            locks
                .entry(server_id.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    async fn ensure_initialized(
        &self,
        server_id: &str,
    ) -> Result<(Arc<dyn McpTransport>, Value), String> {
        let lock = self.initialize_lock_for(server_id);
        let _serial = lock.lock().await;
        if self.is_closed() {
            return Err(CLOSED_ERROR.to_string());
        }
        // Capture the generation before touching the client cache: a close
        // between these steps must not let an old client adopt the new state.
        let generation = self.generation(server_id).await;
        let client = self.client(server_id).await?;
        let client_ref = Arc::downgrade(&client);
        let epoch = client.session_epoch();
        let cached = {
            let initialized = self.initialized.lock().await;
            initialized.get(server_id).cloned()
        };
        if let Some((result, cached_epoch, cached_client)) = cached {
            if cached_epoch == epoch && Weak::ptr_eq(&cached_client, &client_ref) {
                return Ok((client, result));
            }
            self.initialized.lock().await.remove(server_id);
        }
        let reply = client
            .request(json!({
                "jsonrpc": "2.0",
                "id": 0,
                "method": "initialize",
                "params": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "Pult",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))
            .await?;
        if let Some(error) = reply.get("error") {
            return Err(format!("MCP initialize failed: {error}"));
        }
        let result = reply.get("result").cloned().unwrap_or_else(|| json!({}));
        client
            .notify(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await?;
        // Hold `initialized` across the closed check and the insert: shutdown
        // marks closed before draining, so a racing initialize sees it here
        // and cannot republish evicted state. `close_server` still relies on
        // the generation check below.
        let mut initialized = self.initialized.lock().await;
        if self.is_closed() {
            drop(initialized);
            self.evict_client_if_same(server_id, &client).await;
            return Err(CLOSED_ERROR.to_string());
        }
        let current = self.clients.lock().await.get(server_id).cloned();
        let same_client = current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &client));
        if self.generation(server_id).await != generation
            || client.session_epoch() != epoch
            || !same_client
        {
            drop(initialized);
            self.evict_client_if_same(server_id, &client).await;
            return Err("MCP session changed during initialization; retry the call".to_string());
        }
        initialized.insert(server_id.to_string(), (result.clone(), epoch, client_ref));
        drop(initialized);
        Ok((client, result))
    }

    async fn evict_client_if_same(&self, server_id: &str, client: &Arc<dyn McpTransport>) {
        let removed = {
            let mut clients = self.clients.lock().await;
            if clients
                .get(server_id)
                .is_some_and(|current| Arc::ptr_eq(current, client))
            {
                clients.remove(server_id)
            } else {
                None
            }
        };
        if let Some(removed) = removed {
            let mut initialized = self.initialized.lock().await;
            let stale_init = initialized.get(server_id).is_some_and(|(_, _, owner)| {
                owner
                    .upgrade()
                    .is_some_and(|owner| Arc::ptr_eq(&owner, client))
            });
            if stale_init {
                initialized.remove(server_id);
            }
            drop(initialized);
            let _ = removed.close().await;
        }
    }
}

async fn serve(mut stream: TcpStream, gateway: Arc<McpGateway>) -> io::Result<()> {
    let request =
        match tokio::time::timeout(READ_TIMEOUT, read_request(&mut stream, MAX_BODY)).await {
            Ok(Ok(Some(request))) => request,
            Ok(Ok(None)) => return Ok(()),
            Ok(Err(HttpReadError::TooLarge)) => {
                return respond(&mut stream, 413, "text/plain", b"request too large").await
            }
            Ok(Err(HttpReadError::Io(error))) => return Err(error),
            Err(_) => return respond(&mut stream, 408, "text/plain", b"request timed out").await,
        };
    if request.method != "POST" {
        // Server-initiated messages are not proxied; every reply travels on the
        // POST that asked for it.
        return respond(&mut stream, 405, "text/plain", b"method not allowed").await;
    }
    let Some(server_id) = request
        .path
        .strip_prefix("/mcp/")
        .filter(|id| !id.is_empty() && !id.contains('/'))
    else {
        return respond(&mut stream, 404, "text/plain", b"not found").await;
    };
    let authorized = request
        .header("authorization")
        .and_then(|header| {
            header
                .strip_prefix("Bearer ")
                .or_else(|| header.strip_prefix("bearer "))
        })
        .map(str::trim)
        .and_then(|token| gateway.tokens.resolve(token));
    if authorized.as_deref() != Some(server_id) {
        return respond(&mut stream, 401, "text/plain", b"unauthorized").await;
    }
    if gateway.is_closed() {
        return respond(&mut stream, 503, "text/plain", b"gateway shutting down").await;
    }

    let Ok(payload) = serde_json::from_slice::<Value>(&request.body) else {
        return respond_json(
            &mut stream,
            &json!({
                "jsonrpc": "2.0", "id": null,
                "error": { "code": -32700, "message": "parse error" }
            }),
        )
        .await;
    };
    let reply = match payload {
        Value::Array(items) => {
            let mut replies = Vec::new();
            for item in items {
                if let Some(reply) = handle_rpc(&gateway, server_id, item).await {
                    replies.push(reply);
                }
            }
            if replies.is_empty() {
                return respond(&mut stream, 202, "text/plain", b"").await;
            }
            Value::Array(replies)
        }
        item => match handle_rpc(&gateway, server_id, item).await {
            Some(reply) => reply,
            None => return respond(&mut stream, 202, "text/plain", b"").await,
        },
    };
    respond_json(&mut stream, &reply).await
}

async fn handle_rpc(gateway: &Arc<McpGateway>, server_id: &str, request: Value) -> Option<Value> {
    let id = request.get("id").cloned();
    if gateway.is_closed() {
        // A close can land after `serve` admitted the request: never publish a
        // client or an initialized result for it.
        return id
            .filter(|id| !id.is_null())
            .map(|id| rpc_error(id, CLOSED_ERROR));
    }
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if method == "notifications/initialized" || method.starts_with("notifications/") {
        return None;
    }
    let id = id.filter(|id| !id.is_null())?;
    match method.as_str() {
        "initialize" => match gateway.ensure_initialized(server_id).await {
            Ok((_, result)) => Some(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
            Err(error) => Some(rpc_error(id, error)),
        },
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        _ => {
            let policy = gateway.connector.policy(server_id);
            if method == "tools/call" {
                let tool = request
                    .get("params")
                    .and_then(|params| params.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !crate::mcp::security::tool_allowed(
                    &tool,
                    &policy.allow_tools,
                    &policy.deny_tools,
                ) {
                    return Some(rpc_error_code(
                        id,
                        -32602,
                        format!("MCP tool `{tool}` is blocked by this server's policy"),
                    ));
                }
            }
            let client = match gateway.client(server_id).await {
                Ok(client) => client,
                Err(error) => return Some(rpc_error(id, error)),
            };
            let started = Instant::now();
            // The upstream sequence must be initialized before tools.
            if method != "initialize" {
                if let Err(error) = gateway.ensure_initialized(server_id).await {
                    return Some(rpc_error(id, error));
                }
            }
            match client.request(request).await {
                Ok(mut reply) => {
                    gateway.record_call(server_id, started, false).await;
                    if method == "tools/list" {
                        crate::mcp::security::filter_tool_list(
                            &mut reply,
                            &policy.allow_tools,
                            &policy.deny_tools,
                        );
                    }
                    if method == "tools/call" {
                        crate::mcp::security::mark_untrusted(&mut reply);
                    }
                    Some(reply)
                }
                Err(error) => {
                    gateway.record_call(server_id, started, true).await;
                    gateway.drop_client(server_id).await;
                    Some(rpc_error(id, error))
                }
            }
        }
    }
}

fn rpc_error(id: Value, message: impl Into<String>) -> Value {
    rpc_error_code(id, -32603, message)
}

fn rpc_error_code(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message.into() }
    })
}

fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| format!("secure randomness unavailable for MCP gateway token: {e}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EchoTransport {
        initialized: Mutex<u32>,
        closed: Mutex<u32>,
        epoch: std::sync::atomic::AtomicU64,
    }

    impl EchoTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                initialized: Mutex::new(0),
                closed: Mutex::new(0),
                epoch: std::sync::atomic::AtomicU64::new(0),
            })
        }

        fn bump_epoch(&self) {
            self.epoch
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    impl McpTransport for EchoTransport {
        fn session_epoch(&self) -> u64 {
            self.epoch.load(std::sync::atomic::Ordering::Relaxed)
        }
        fn request<'a>(&'a self, request: Value) -> TransportFuture<'a, Value> {
            Box::pin(async move {
                let method = request["method"].as_str().unwrap_or("");
                let id = request["id"].clone();
                if method == "initialize" {
                    *self.initialized.lock().unwrap() += 1;
                    return Ok(json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": {
                            "protocolVersion": "2025-06-18",
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "echo", "version": "1" }
                        }
                    }));
                }
                if method == "tools/list" {
                    return Ok(json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": { "tools": [
                            { "name": "ok", "inputSchema": { "type": "object" } },
                            { "name": "danger", "inputSchema": { "type": "object" } }
                        ]}
                    }));
                }
                Ok(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "ok": true, "method": method }
                }))
            })
        }

        fn notify<'a>(&'a self, _notification: Value) -> TransportFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn close(&self) -> TransportFuture<'_, ()> {
            Box::pin(async {
                *self.closed.lock().unwrap() += 1;
                Ok(())
            })
        }
    }

    struct EchoConnector {
        transport: Arc<EchoTransport>,
        policy: GatewayPolicy,
    }

    impl GatewayConnector for EchoConnector {
        fn connect<'a>(
            &'a self,
            _server_id: &'a str,
        ) -> TransportFuture<'a, Arc<dyn McpTransport>> {
            let transport = Arc::clone(&self.transport) as Arc<dyn McpTransport>;
            Box::pin(async move { Ok(transport) })
        }

        fn policy(&self, _server_id: &str) -> GatewayPolicy {
            self.policy.clone()
        }
    }

    async fn post(url: &str, token: &str, body: Value) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let parsed = reqwest::Url::parse(url).unwrap();
        let host = parsed.host_str().unwrap();
        let port = parsed.port().unwrap();
        let path = parsed.path();
        let mut stream = TcpStream::connect((host, port)).await.unwrap();
        let body = body.to_string();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.read_to_string(&mut response),
        )
        .await
        .expect("gateway reply timeout")
        .unwrap();
        response
    }

    #[tokio::test]
    async fn shutdown_revokes_tokens_closes_clients_and_stops_listening() {
        let transport = EchoTransport::new();
        let tokens = Arc::new(GatewayTokens::new());
        let gateway = McpGateway::start(
            Arc::new(EchoConnector {
                transport: Arc::clone(&transport),
                policy: GatewayPolicy {
                    allow_tools: Vec::new(),
                    deny_tools: Vec::new(),
                },
            }),
            Arc::clone(&tokens),
        )
        .await
        .unwrap();
        let endpoint = gateway.endpoint("mcp-1").unwrap();
        gateway.client("mcp-1").await.unwrap();
        assert_eq!(tokens.resolve(&endpoint.token).as_deref(), Some("mcp-1"));

        gateway.shutdown().await;
        gateway.shutdown().await;

        assert!(tokens.resolve(&endpoint.token).is_none());
        assert!(gateway.endpoint("mcp-1").is_err());
        assert!(gateway.client("mcp-1").await.is_err());
        assert_eq!(*transport.closed.lock().unwrap(), 1);
        assert!(TcpStream::connect(("127.0.0.1", gateway.port()))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn proxies_initialize_once_and_requires_a_matching_token() {
        let transport = EchoTransport::new();
        let gateway = McpGateway::start(
            Arc::new(EchoConnector {
                transport: Arc::clone(&transport),
                policy: GatewayPolicy {
                    allow_tools: Vec::new(),
                    deny_tools: vec!["danger".to_string()],
                },
            }),
            Arc::new(GatewayTokens::new()),
        )
        .await
        .unwrap();
        let endpoint = gateway.endpoint("mcp-1").unwrap();

        let init = post(
            &endpoint.url,
            &endpoint.token,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
        )
        .await;
        assert!(init.contains("\"name\":\"echo\""), "{init}");
        let second = post(
            &endpoint.url,
            &endpoint.token,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {} }),
        )
        .await;
        assert!(second.contains("\"name\":\"echo\""), "{second}");
        assert_eq!(*transport.initialized.lock().unwrap(), 1);

        // A reconnect bumps the upstream epoch: the next call must re-run the
        // handshake instead of using the cached initialize result.
        transport.bump_epoch();
        let after_reconnect = post(
            &endpoint.url,
            &endpoint.token,
            json!({ "jsonrpc": "2.0", "id": 30, "method": "tools/list" }),
        )
        .await;
        assert!(
            after_reconnect.contains("\"name\":\"ok\""),
            "{after_reconnect}"
        );
        assert_eq!(*transport.initialized.lock().unwrap(), 2);

        let tools = post(
            &endpoint.url,
            &endpoint.token,
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
        )
        .await;
        assert!(tools.contains("\"name\":\"ok\""), "{tools}");
        assert!(!tools.contains("\"name\":\"danger\""), "{tools}");

        let blocked = post(
            &endpoint.url,
            &endpoint.token,
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "danger", "arguments": {} }
            }),
        )
        .await;
        assert!(blocked.contains("-32602"), "{blocked}");
        assert!(!blocked.contains("\"result\""), "{blocked}");

        let allowed = post(
            &endpoint.url,
            &endpoint.token,
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "ok", "arguments": {} }
            }),
        )
        .await;
        assert!(allowed.contains("pult/untrusted"), "{allowed}");

        let unauthorized = post(
            &endpoint.url,
            "nope",
            json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/list" }),
        )
        .await;
        assert!(unauthorized.starts_with("HTTP/1.1 401"), "{unauthorized}");
    }

    struct SlowInitTransport {
        delay_notify: Option<Arc<tokio::sync::Notify>>,
        entered_notify: Option<Arc<tokio::sync::Notify>>,
        initialized: Mutex<u32>,
    }

    impl McpTransport for SlowInitTransport {
        fn request<'a>(&'a self, request: Value) -> TransportFuture<'a, Value> {
            Box::pin(async move {
                let id = request.get("id").cloned().unwrap_or(Value::Null);
                let method = request.get("method").and_then(Value::as_str).unwrap_or_default();
                if method == "initialize" {
                    *self.initialized.lock().unwrap() += 1;
                    if let Some(entered) = &self.entered_notify {
                        entered.notify_waiters();
                    }
                    if let Some(gate) = &self.delay_notify {
                        gate.notified().await;
                    }
                    return Ok(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "serverInfo": { "name": "slow-test" } }
                    }));
                }
                Ok(json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": [] } }))
            })
        }

        fn notify<'a>(&'a self, _notification: Value) -> TransportFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn close(&self) -> TransportFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    struct PerServerConnector {
        transports: HashMap<String, Arc<dyn McpTransport>>,
    }

    impl GatewayConnector for PerServerConnector {
        fn connect<'a>(&'a self, server_id: &'a str) -> TransportFuture<'a, Arc<dyn McpTransport>> {
            let t = Arc::clone(self.transports.get(server_id).unwrap());
            Box::pin(async move { Ok(t) })
        }

        fn policy(&self, _server_id: &str) -> GatewayPolicy {
            GatewayPolicy {
                allow_tools: Vec::new(),
                deny_tools: Vec::new(),
            }
        }
    }

    #[tokio::test]
    async fn initialize_of_one_server_does_not_block_another_server() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let entered = Arc::new(tokio::sync::Notify::new());
        let slow = Arc::new(SlowInitTransport {
            delay_notify: Some(Arc::clone(&gate)),
            entered_notify: Some(Arc::clone(&entered)),
            initialized: Mutex::new(0),
        });
        let fast = Arc::new(SlowInitTransport {
            delay_notify: None,
            entered_notify: None,
            initialized: Mutex::new(0),
        });
        let mut map: HashMap<String, Arc<dyn McpTransport>> = HashMap::new();
        map.insert("slow".into(), slow);
        map.insert("fast".into(), fast);
        let gateway = McpGateway::start(
            Arc::new(PerServerConnector { transports: map }),
            Arc::new(GatewayTokens::new()),
        )
        .await
        .unwrap();

        let slow_ep = gateway.endpoint("slow").unwrap();
        let fast_ep = gateway.endpoint("fast").unwrap();

        let slow_fut = tokio::spawn(async move {
            post(
                &slow_ep.url,
                &slow_ep.token,
                json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
            )
            .await
        });

        tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
            .await
            .expect("slow server entered initialize");

        let fast_resp = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            post(
                &fast_ep.url,
                &fast_ep.token,
                json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {} }),
            ),
        )
        .await
        .expect("fast server must not block on slow server initialize");
        assert!(fast_resp.contains("slow-test"), "{fast_resp}");

        gate.notify_waiters();
        let slow_resp = slow_fut.await.unwrap();
        assert!(slow_resp.contains("slow-test"), "{slow_resp}");
        gateway.shutdown().await;
    }

    #[tokio::test]
    async fn concurrent_initialize_on_same_server_runs_once() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let entered = Arc::new(tokio::sync::Notify::new());
        let transport = Arc::new(SlowInitTransport {
            delay_notify: Some(Arc::clone(&gate)),
            entered_notify: Some(Arc::clone(&entered)),
            initialized: Mutex::new(0),
        });
        let mut map: HashMap<String, Arc<dyn McpTransport>> = HashMap::new();
        map.insert("same".into(), Arc::clone(&transport) as Arc<dyn McpTransport>);
        let gateway = McpGateway::start(
            Arc::new(PerServerConnector { transports: map }),
            Arc::new(GatewayTokens::new()),
        )
        .await
        .unwrap();
        let ep1 = gateway.endpoint("same").unwrap();
        let ep2 = gateway.endpoint("same").unwrap();

        let f1 = tokio::spawn(async move {
            post(
                &ep1.url,
                &ep1.token,
                json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
            .await
            .expect("first initialize entered");
        let f2 = tokio::spawn(async move {
            post(
                &ep2.url,
                &ep2.token,
                json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {} }),
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        gate.notify_waiters();

        let (r1, r2) = tokio::join!(f1, f2);
        assert!(r1.unwrap().contains("slow-test"));
        assert!(r2.unwrap().contains("slow-test"));
        assert_eq!(*transport.initialized.lock().unwrap(), 1);
        gateway.shutdown().await;
    }

    #[tokio::test]
    async fn close_server_during_initialize_prevents_publishing_stale_state() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let entered = Arc::new(tokio::sync::Notify::new());
        let transport = Arc::new(SlowInitTransport {
            delay_notify: Some(Arc::clone(&gate)),
            entered_notify: Some(Arc::clone(&entered)),
            initialized: Mutex::new(0),
        });
        let mut map: HashMap<String, Arc<dyn McpTransport>> = HashMap::new();
        map.insert("s1".into(), Arc::clone(&transport) as Arc<dyn McpTransport>);
        let gateway = McpGateway::start(
            Arc::new(PerServerConnector { transports: map }),
            Arc::new(GatewayTokens::new()),
        )
        .await
        .unwrap();
        let ep = gateway.endpoint("s1").unwrap();
        let gw_clone = Arc::clone(&gateway);
        let init_fut = tokio::spawn(async move { gw_clone.ensure_initialized("s1").await });
        tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
            .await
            .expect("entered initialize");

        let close_fut = {
            let gw = Arc::clone(&gateway);
            tokio::spawn(async move { gw.close_server("s1").await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        gate.notify_waiters();

        let init_res = init_fut.await.unwrap();
        close_fut.await.unwrap();
        assert!(init_res.is_err(), "stale initialize must not succeed after close_server");
        assert!(gateway.initialized.lock().await.get("s1").is_none());
        let _ = ep;
        gateway.shutdown().await;
    }
}
