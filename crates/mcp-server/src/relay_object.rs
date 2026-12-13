//! [Claude] The Durable Object Relay: it holds the hibernatable WebSocket of the daemon on the browser machine and
//! [Claude] forwards each call of fetch_page and click_page to it.
//! [Claude] The Worker reaches it through `fetch` on its stub, at three internal paths:
//! [Claude]   /status   what /health tells about the daemon
//! [Claude]   /call     runs a call on the browser machine, POST ToolCall, answers a ToolResult
//! [Claude]   anything else: the WebSocket of the daemon, which /agent has already checked
//! Relay and timeouts borrowed from GoldenGuts/voice-bridge-claude-code-oss (MIT), bridge/worker/index.ts.

use crate::interop::{self, to_js};
use crate::relay::{
    CALL_TIMEOUT_MS, DAEMON_KEY, DAEMON_TAG, DaemonRecord, RESTART_POLL_MS, disconnected, late, offline, record_from,
    status,
};
use futures_channel::oneshot;
use futures_util::future::{Either, select};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;
use web_fetch_shared::{
    AgentToServer, REPLACED_CLOSE_CODE, RESTART_CLOSE_CODE, RESTART_HOLD_SECONDS, ServerToAgent, ToolCall, ToolResult,
};
use worker::{
    Delay, DurableObject, Env, Request, Response, Result, State, WebSocket, WebSocketIncomingMessage, WebSocketPair,
    durable_object,
};

#[durable_object(websocket)]
pub struct Relay {
    state: State,
    /// [Claude] The calls sent to the daemon and not answered yet, by call id.
    pending: RefCell<HashMap<String, oneshot::Sender<ToolResult>>>,
}

impl DurableObject for Relay {
    fn new(state: State, _env: Env) -> Self {
        // Answers the daemon's keep-alive without waking the object.
        match worker::worker_sys::WebSocketRequestResponsePair::new("ping", "pong") {
            Ok(pair) => state.set_websocket_auto_response(&pair),
            Err(error) => interop::log(&format!("The ping auto-response could not be set: {error:?}")),
        }
        Relay { state, pending: RefCell::new(HashMap::new()) }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        match req.path().as_str() {
            "/status" => Response::from_json(&status(&self.record().await?, self.daemon().is_some())),
            "/call" => {
                let call: ToolCall = req.json().await?;
                Response::from_json(&self.call(call).await?)
            }
            _ => self.accept().await,
        }
    }

    async fn websocket_message(&self, _ws: WebSocket, message: WebSocketIncomingMessage) -> Result<()> {
        let text = match message {
            WebSocketIncomingMessage::String(text) => text,
            WebSocketIncomingMessage::Binary(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        };
        let Ok(message) = serde_json::from_str::<AgentToServer>(&text) else { return Ok(()) };
        match message {
            AgentToServer::Result { id, text, is_error } => {
                let sender = self.pending.borrow_mut().remove(&id);
                if let Some(sender) = sender {
                    // [Claude] Ignore a call that timed out in the meantime: nobody waits for its result any more.
                    let _ = sender.send(ToolResult { text, is_error });
                }
            }
            AgentToServer::Hello { version, .. } => {
                self.update(|record| {
                    record.last_seen = interop::now();
                    record.version = version;
                })
                .await?;
            }
            AgentToServer::Chrome { running } => {
                self.update(|record| {
                    record.last_seen = interop::now();
                    record.chrome = running;
                })
                .await?;
            }
        }
        Ok(())
    }

    async fn websocket_close(&self, ws: WebSocket, code: usize, _reason: String, _was_clean: bool) -> Result<()> {
        // [Claude] Record nothing for an older connection that a newer one replaced, because the daemon is connected.
        if code != usize::from(REPLACED_CLOSE_CODE) {
            // [Claude] Answer the calls in flight at once, because their answers can no longer come.
            for (_, sender) in self.pending.borrow_mut().drain() {
                let _ = sender.send(disconnected());
            }
            let restarting = code == usize::from(RESTART_CLOSE_CODE);
            self.update(|record| {
                record.last_seen = interop::now();
                if restarting {
                    record.restarting_at = Some(interop::now());
                }
            })
            .await?;
        }
        // [Claude] Ignore the error of a socket that is already closed, or of a code that may not be sent.
        let _ = ws.close(u16::try_from(code).ok(), Some("closed"));
        Ok(())
    }
}

impl Relay {
    async fn record(&self) -> Result<DaemonRecord> {
        let stored: Option<Value> = self.state.storage().get(DAEMON_KEY).await?;
        Ok(record_from(stored))
    }

    async fn update(&self, change: impl FnOnce(&mut DaemonRecord)) -> Result<()> {
        let mut record = self.record().await?;
        change(&mut record);
        self.state.storage().put_raw(DAEMON_KEY, to_js(&record)).await
    }

    /// [Claude] Returns the newest open socket of the daemon.
    fn daemon(&self) -> Option<WebSocket> {
        self.state.get_websockets_with_tag(DAEMON_TAG).into_iter().rfind(is_open)
    }

    /// [Claude] Accepts the connection of the daemon, which /agent has already checked.
    async fn accept(&self) -> Result<Response> {
        // [Claude] Replace the old connection with the new one, so that a restarted daemon is never locked out by its
        // [Claude] own stale connection.
        for old in self.state.get_websockets_with_tag(DAEMON_TAG) {
            let _ = old.close(Some(REPLACED_CLOSE_CODE), Some("replaced"));
        }
        let pair = WebSocketPair::new()?;
        self.state.accept_websocket_with_tags(&pair.server, &[DAEMON_TAG]);
        self.update(|record| {
            record.last_seen = interop::now();
            record.restarting_at = None;
        })
        .await?;
        Response::from_websocket(pair.client)
    }

    /// [Claude] Returns the open socket of the daemon, waiting for it to connect again while it restarts (up to
    /// [Claude] RESTART_HOLD_SECONDS after it exited), so that a call made during a restart is held instead of refused.
    async fn daemon_after_restart(&self) -> Result<Option<WebSocket>> {
        let restarting_at = self.record().await?.restarting_at.unwrap_or(0.0);
        let until = restarting_at + (RESTART_HOLD_SECONDS * 1000) as f64;
        let mut ws = self.daemon();
        while ws.is_none() && interop::now() < until {
            Delay::from(Duration::from_millis(RESTART_POLL_MS)).await;
            ws = self.daemon();
        }
        Ok(ws)
    }

    async fn call(&self, call: ToolCall) -> Result<ToolResult> {
        let Some(ws) = self.daemon_after_restart().await? else {
            return Ok(offline(&self.record().await?, interop::now()));
        };
        let id = interop::random_uuid();
        let (sender, receiver) = oneshot::channel();
        self.pending.borrow_mut().insert(id.clone(), sender);
        let message = ServerToAgent::Call { id: id.clone(), call };
        let sent = serde_json::to_string(&message).map_err(worker::Error::from).and_then(|text| ws.send_with_str(text));
        if sent.is_err() {
            self.pending.borrow_mut().remove(&id);
            return Ok(offline(&self.record().await?, interop::now()));
        }
        let timeout = Delay::from(Duration::from_millis(CALL_TIMEOUT_MS));
        match select(receiver, timeout).await {
            Either::Left((Ok(result), _)) => Ok(result),
            _ => {
                self.pending.borrow_mut().remove(&id);
                Ok(late())
            }
        }
    }
}

fn is_open(ws: &WebSocket) -> bool {
    let socket: &web_sys::WebSocket = ws.as_ref();
    socket.ready_state() == web_sys::WebSocket::OPEN
}
