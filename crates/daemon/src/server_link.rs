//! The link of the daemon to the MCP server on Cloudflare: one outbound WebSocket, kept open. It reconnects on its
//! own (1 s, doubling to 60 s) and pings every 30 s; no pong within 10 s means the link is dead.
//! [Claude] The MCP server sends calls of fetch_page; each is run on a thread of its own and its result sent back.
//! [Claude] Copied from Voice Control MCP (crates/daemon/src/server_link.rs), without the headers that
//! [Claude] describe a machine, because Web Fetch MCP has one machine only.

use crate::log_file::Log;
use serde_json::Value;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};
use web_fetch_shared::{AgentToServer, FetchArgs, ServerToAgent, ToolResult};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub type RunTool = Arc<dyn Fn(&FetchArgs) -> ToolResult + Send + Sync>;

pub struct ServerLinkOptions {
    /// [Claude] The agent endpoint of the MCP server, e.g. wss://web-fetch.example.com/agent.
    pub url: String,
    pub token: String,
    pub run_tool: RunTool,
    /// [Claude] Returns whether Chrome runs, which the link reports to the MCP server whenever it changes.
    pub chrome_running: Arc<dyn Fn() -> bool + Send + Sync>,
    pub log: Log,
    pub ping: Duration,
    pub pong: Duration,
}

/// [Claude] Represents what the thread of the link is asked to do from outside.
enum Command {
    Send(String),
    Stop(u16, String, Sender<()>),
}

pub struct ServerLink {
    commands: Sender<Command>,
}

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

/// [Claude] How long a read of the socket waits before the thread looks at its other duties (pings, results, stop).
const READ_SLICE: Duration = Duration::from_millis(200);

impl ServerLink {
    /// [Claude] Starts the link on a thread of its own.
    pub fn start(o: ServerLinkOptions) -> ServerLink {
        crate::http::install_crypto();
        let (commands, inbox) = channel();
        let link = ServerLink { commands: commands.clone() };
        std::thread::spawn(move || run(o, inbox, commands));
        link
    }

    /// [Claude] Closes the connection to the MCP server with `code`, and returns once the MCP server has acknowledged
    /// [Claude] the close, or after a second, so that the MCP server learns the code even when the process exits right
    /// [Claude] after.
    /// [Claude] The link does not connect again afterwards.
    pub fn stop(&self, code: u16, reason: &str) {
        let (done, wait) = channel();
        if self.commands.send(Command::Stop(code, reason.to_string(), done)).is_ok() {
            let _ = wait.recv_timeout(Duration::from_millis(1500));
        }
    }
}

/// [Claude] Represents why a connection ended, as the log says it.
fn closed_text(frame: Option<&CloseFrame>) -> String {
    match frame {
        Some(f) if !f.reason.is_empty() => format!("closed {} {}", u16::from(f.code), f.reason),
        Some(f) => format!("closed {}", u16::from(f.code)),
        None => "closed 1005".to_string(),
    }
}

fn run(o: ServerLinkOptions, inbox: Receiver<Command>, outbox: Sender<Command>) {
    let mut retry = Duration::from_secs(1);
    // [Claude] Whether the current streak of failed attempts to connect has been logged; a streak is logged only once,
    // [Claude] because the attempts go on every minute.
    let mut failure_logged = false;
    loop {
        match connect(&o) {
            Ok(mut ws) => {
                failure_logged = false;
                retry = Duration::from_secs(1);
                (o.log)(&format!("server link connected to {}", o.url));
                let hello = AgentToServer::Hello { version: VERSION.into(), host: host_name() };
                let _ = ws.send(Message::text(serde_json::to_string(&hello).expect("a message always serializes")));
                match serve(&o, &mut ws, &inbox, &outbox) {
                    Ended::Stopped(done) => {
                        let _ = done.send(());
                        return;
                    }
                    Ended::Closed(why) => (o.log)(&format!("server link {why}")),
                }
            }
            Err(why) => {
                if !failure_logged {
                    failure_logged = true;
                    (o.log)(&format!("server link can't connect to {} (connection error): {why}; trying again until it connects", o.url));
                }
            }
        }
        // [Claude] Wait before the next attempt, still answering a stop.
        let until = Instant::now() + retry;
        retry = (retry * 2).min(Duration::from_secs(60));
        while Instant::now() < until {
            match inbox.recv_timeout(until - Instant::now()) {
                Ok(Command::Stop(_, _, done)) => {
                    let _ = done.send(());
                    return;
                }
                Ok(Command::Send(_)) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

fn host_name() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|h| h.trim().to_string()))
        .unwrap_or_default()
}

/// [Claude] Opens the WebSocket, or returns what the log says about the failure, with the HTTP status that the MCP
/// [Claude] server answers when it refuses the upgrade.
fn connect(o: &ServerLinkOptions) -> Result<Socket, String> {
    let mut request = o.url.as_str().into_client_request().map_err(|e| format!("the MCP server can't be reached ({e})"))?;
    if let Ok(value) = format!("Bearer {}", o.token).parse() {
        request.headers_mut().insert("Authorization", value);
    }
    match tungstenite::connect(request) {
        Ok((ws, _)) => {
            set_read_timeout(&ws, Some(READ_SLICE));
            Ok(ws)
        }
        Err(tungstenite::Error::Http(response)) => {
            let status = response.status().as_u16();
            let body = response.body().as_deref().map(String::from_utf8_lossy).unwrap_or_default();
            let body: String = body.trim().chars().take(200).collect();
            let shown = if body.is_empty() { String::new() } else { format!(" {}", Value::String(body)) };
            let refused = if status == 401 { ", so it refuses the agent token" } else { "" };
            Err(format!("the MCP server answers {status}{shown}{refused}"))
        }
        Err(e) => Err(format!("the MCP server can't be reached ({e})")),
    }
}

fn set_read_timeout(ws: &Socket, timeout: Option<Duration>) {
    let tcp = match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => &s.sock,
        _ => return,
    };
    let _ = tcp.set_read_timeout(timeout);
}

enum Ended {
    Closed(String),
    Stopped(Sender<()>),
}

/// [Claude] Serves an open connection until it ends: answers calls, pings, reports whether Chrome runs, and sends the
/// [Claude] results of finished calls.
fn serve(o: &ServerLinkOptions, ws: &mut Socket, inbox: &Receiver<Command>, outbox: &Sender<Command>) -> Ended {
    let mut next_ping = Instant::now() + o.ping;
    let mut pong_due: Option<Instant> = None;
    let mut chrome_reported: Option<bool> = None;
    loop {
        // [Claude] Send what the calls have finished, and take a request to stop.
        while let Ok(command) = inbox.try_recv() {
            match command {
                Command::Send(text) => {
                    let _ = ws.send(Message::text(text));
                }
                Command::Stop(code, reason, done) => {
                    let frame = CloseFrame { code: CloseCode::from(code), reason: reason.into() };
                    let _ = ws.close(Some(frame));
                    // [Claude] Wait up to a second for the MCP server to acknowledge the close.
                    let until = Instant::now() + Duration::from_secs(1);
                    while Instant::now() < until {
                        match ws.read() {
                            Err(tungstenite::Error::Io(e)) if is_timeout(&e) => {}
                            Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    return Ended::Stopped(done);
                }
            }
        }
        let chrome = (o.chrome_running)();
        if chrome_reported != Some(chrome) {
            let message = AgentToServer::Chrome { running: chrome };
            if ws.send(Message::text(serde_json::to_string(&message).expect("a message always serializes"))).is_ok() {
                chrome_reported = Some(chrome);
            }
        }
        let now = Instant::now();
        if pong_due.is_some_and(|due| now >= due) {
            (o.log)("server link: no pong, reconnecting");
            let _ = ws.close(Some(CloseFrame { code: CloseCode::from(4000), reason: "no pong".into() }));
            return Ended::Closed("no pong".into());
        }
        if now >= next_ping {
            next_ping = now + o.ping;
            if ws.send(Message::text("ping")).is_ok() {
                pong_due = Some(now + o.pong);
            }
        }
        match ws.read() {
            Ok(Message::Text(text)) => {
                let text = text.as_str();
                if text == "pong" {
                    pong_due = None;
                    continue;
                }
                match serde_json::from_str::<ServerToAgent>(text) {
                    Ok(ServerToAgent::Call { id, args }) => call(o, id, args, outbox.clone()),
                    Err(e) => (o.log)(&format!("server link: a message that is not a call ({e})")),
                }
            }
            Ok(Message::Close(frame)) => return Ended::Closed(closed_text(frame.as_ref())),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if is_timeout(&e) => {}
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => return Ended::Closed("closed 1006".into()),
            Err(_) => return Ended::Closed("connection error".into()),
        }
    }
}

fn is_timeout(e: &std::io::Error) -> bool {
    matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
}

/// [Claude] Runs a call on a thread of its own, because loading a page takes seconds while other calls go on.
/// [Claude] The log names the address, which stays on the browser machine, but not the page.
fn call(o: &ServerLinkOptions, id: String, args: FetchArgs, outbox: Sender<Command>) {
    let (run_tool, log) = (o.run_tool.clone(), o.log.clone());
    std::thread::spawn(move || {
        let t0 = Instant::now();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_tool(&args)))
            .unwrap_or_else(|_| ToolResult::error("Something went wrong on the browser machine: an internal error."));
        let outcome = if result.is_error { format!("failed: {}", result.text) } else { "done".to_string() };
        log(&format!(
            "server link call {id} for {} (start {}, raw {}) {outcome} in {:.1} s",
            args.url,
            args.start_index,
            args.raw,
            t0.elapsed().as_secs_f32()
        ));
        let message = AgentToServer::Result { id, text: result.text, is_error: result.is_error };
        let _ = outbox.send(Command::Send(serde_json::to_string(&message).expect("a message always serializes")));
    });
}
