//! Send a fixed tool result to a thread already loaded in the local Codex app server.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::UnixStream;
use tokio::runtime::{Builder, Runtime};
use tokio::time::timeout;
use tokio_tungstenite::{WebSocketStream, client_async, tungstenite::Message};

use crate::error::{Error, Res, invalid};

const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const UNAVAILABLE: &str = "Lalia could not reach a compatible local Codex app server. Check access to its default Unix socket and use a version that supports `turn/start.toolOutput`.";
const PEER_UNAVAILABLE: &str = "Lalia could not verify the owner of the local Codex app-server connection. Start the listener under the same OS account as Codex.";
const PROTOCOL_UNAVAILABLE: &str = "Lalia could not verify support for `turn/start.toolOutput`. Use a local Codex app server at version 0.151.0 or later.";
const THREAD_UNAVAILABLE: &str = "The local Codex app server does not have this thread open. Open the linked thread in that app server, then start `listen --codex-wake` again.";
const INBOX_HELP: &str = "Check the thread and run `lalia inbox` with your login before restarting the listener.";

pub(crate) struct Wake {
    thread: String,
    socket: PathBuf,
    runtime: Runtime,
    // Keep the lock for the lifetime of the listener, including between Codex connections.
    _lock: File,
}

impl Wake {
    pub(crate) fn open(lalia_home: &Path, thread: String) -> Res<Self> {
        if !super::thread_id(&thread) {
            return Err(invalid("The current Codex thread ID is unavailable."));
        }
        let lock = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(lalia_home.join(format!("codex-wake-{thread}.lock")))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(conflict("A Codex wake listener is already running for this thread.")),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let home = crate::agent_sessions::home();
        let socket = super::Codex::new(home.as_deref().unwrap_or(Path::new(""))).folder.join("app-server-control/app-server-control.sock");
        if !socket.is_absolute() {
            return Err(conflict(UNAVAILABLE));
        }
        let wake = Self { thread, socket, runtime: Builder::new_current_thread().enable_all().build()?, _lock: lock };
        wake.runtime.block_on(async {
            let mut server = AppServer::connect(&wake.socket).await?;
            // Only use a thread that this local app server already has loaded. Do not
            // resume another process's session or load a thread from disk.
            let answer = server.request(1, "thread/read", json!({ "threadId": wake.thread, "includeTurns": false })).await
                .map_err(|e| match e { RpcError::Rejected => conflict(THREAD_UNAVAILABLE), RpcError::Transport => conflict(UNAVAILABLE) })?;
            let loaded = answer["thread"]["id"] == wake.thread
                && matches!(answer["thread"]["status"]["type"].as_str(), Some("idle" | "active"));
            if !loaded {
                return Err(conflict(THREAD_UNAVAILABLE));
            }
            Ok(())
        })?;
        Ok(wake)
    }

    pub(crate) fn send(&self) -> Res<()> {
        self.runtime.block_on(async {
            // The app server may stream turn events here. Drop the connection
            // after its reply so it does not sit unread between batches.
            let mut server = AppServer::connect(&self.socket).await?;
            let params = json!({
                "threadId": self.thread,
                "input": [],
                "toolOutput": {
                    "name": "Lalia",
                    "kind": "toolResult",
                    "output": "New Lalia notifications are available. Read your Lalia inbox.",
                    "retain": true,
                }
            });
            match server.request(1, "turn/start", params).await {
                Ok(result) if result["turn"]["id"].as_str().is_some_and(|id| !id.is_empty()) => Ok(()),
                Err(RpcError::Rejected) => Err(conflict(format!("Codex rejected the Lalia wake. Check that the linked thread is open in a compatible local app server. {INBOX_HELP}"))),
                _ => Err(conflict(format!("Lalia could not confirm that Codex accepted the wake. {INBOX_HELP}"))),
            }
        })
    }
}

fn conflict(message: impl Into<String>) -> Error {
    Error::new("CONFLICT", message)
}

enum RpcError {
    Rejected,
    Transport,
}

struct AppServer(WebSocketStream<UnixStream>);

impl AppServer {
    async fn connect(socket: &Path) -> Res<Self> {
        let mut server = timeout(RPC_TIMEOUT, async {
            let stream = Self::connect_unix(socket).await.map_err(|_| conflict(UNAVAILABLE))?;
            // SAFETY: geteuid only reads this process's effective UID.
            let uid = unsafe { libc::geteuid() };
            if !stream.peer_cred().is_ok_and(|peer| peer.uid() == uid) {
                return Err(conflict(PEER_UNAVAILABLE));
            }
            let (websocket, _) = client_async("ws://localhost", stream).await.map_err(|_| conflict(UNAVAILABLE))?;
            Ok(Self(websocket))
        }).await.map_err(|_| conflict(UNAVAILABLE))??;
        let initialized = server.request(0, "initialize", json!({
            "clientInfo": { "name": "lalia", "title": "Lalia", "version": crate::VERSION },
            "capabilities": { "experimentalApi": true },
        })).await.map_err(|_| conflict(UNAVAILABLE))?;
        if !supports_tool_output(&initialized) {
            return Err(conflict(PROTOCOL_UNAVAILABLE));
        }
        timeout(RPC_TIMEOUT, server.write(json!({ "method": "initialized" }))).await
            .map_err(|_| conflict(UNAVAILABLE))?.map_err(|_| conflict(UNAVAILABLE))?;
        Ok(server)
    }

    async fn connect_unix(socket: &Path) -> io::Result<UnixStream> {
        match UnixStream::connect(socket).await {
            // Codex can expose a long advertised path as an alias to a short socket.
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => UnixStream::connect(std::fs::canonicalize(socket)?).await,
            result => result,
        }
    }

    async fn write(&mut self, message: Value) -> Result<(), tokio_tungstenite::tungstenite::Error> {
        self.0.send(Message::Text(message.to_string().into())).await
    }

    async fn request(&mut self, id: u64, method: &str, params: Value) -> Result<Value, RpcError> {
        timeout(RPC_TIMEOUT, async {
            self.write(json!({ "id": id, "method": method, "params": params })).await.map_err(|_| RpcError::Transport)?;
            while let Some(frame) = self.0.next().await {
                let Message::Text(text) = frame.map_err(|_| RpcError::Transport)? else { continue };
                let mut message: Value = serde_json::from_str(text.as_str()).map_err(|_| RpcError::Transport)?;
                if message["id"] != id || message.get("method").is_some() {
                    continue;
                }
                if message["error"]["code"].is_i64() {
                    return Err(RpcError::Rejected);
                }
                if message["result"].is_object() {
                    return Ok(message["result"].take());
                }
                return Err(RpcError::Transport);
            }
            Err(RpcError::Transport)
        }).await.map_err(|_| RpcError::Transport)?
    }
}

fn supports_tool_output(initialized: &Value) -> bool {
    // An older server can ignore the toolOutput field and accept the empty input.
    // Codex added standalone tool output on turn/start in its 0.151 release.
    let version = initialized["userAgent"].as_str().and_then(|agent| agent.split_ascii_whitespace().next())
        .and_then(|product| product.rsplit_once('/')).map(|(_, version)| version);
    let Some(version) = version else { return false };
    let mut parts = version.split('.');
    let mut number = || parts.next().and_then(|part| part.parse::<u32>().ok());
    matches!((number(), number()), (Some(major), Some(minor)) if (major, minor) >= (0, 151))
}
