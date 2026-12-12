//! [Claude] A small client of the Chrome DevTools Protocol (CDP) over the pipe of `--remote-debugging-pipe`: Chrome reads
//! [Claude] commands from its file descriptor 3 and writes replies and events to its file descriptor 4, each message a
//! [Claude] JSON text ended by a NUL byte.
//! [Claude] The tabs are reached as flat sessions (`Target.attachToTarget` with `flatten`), so that every message of
//! [Claude] every tab goes through the one pipe, marked with its `sessionId`.
//! [Claude] Events of the browser itself, which come without a `sessionId`, go to the subscription of the session
//! [Claude] `BROWSER_SESSION`.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// [Claude] Is the name under which the events of the browser itself, such as `Target.attachedToTarget`, are subscribed.
pub const BROWSER_SESSION: &str = "";

/// [Claude] Represents an event of a session, such as `Page.loadEventFired`.
#[derive(Clone, Debug)]
pub struct Event {
    /// [Claude] The session that the event came from; `BROWSER_SESSION` for events of the browser itself.
    pub session: String,
    pub method: String,
    pub params: Value,
}

/// [Claude] Represents the reply to one command: its result, or the message of its error.
pub type Reply = Result<Value, String>;

/// [Claude] Represents the connection to one running Chrome.
pub struct Cdp {
    writer: Mutex<File>,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, Sender<Reply>>>,
    sessions: Mutex<HashMap<String, Sender<Event>>>,
    closed: AtomicBool,
}

impl Cdp {
    /// [Claude] Starts reading the replies and events that Chrome writes to `from_chrome`, and returns the connection.
    pub fn new(to_chrome: File, from_chrome: File) -> Arc<Cdp> {
        let cdp = Arc::new(Cdp {
            writer: Mutex::new(to_chrome),
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
        });
        let reader = cdp.clone();
        std::thread::spawn(move || reader.read_all(from_chrome));
        cdp
    }

    /// [Claude] Returns whether the pipe has closed, which happens when Chrome exits.
    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn read_all(&self, from_chrome: File) {
        let mut reader = BufReader::new(from_chrome);
        let mut message = Vec::new();
        loop {
            message.clear();
            match reader.read_until(0, &mut message) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if message.last() == Some(&0) {
                message.pop();
            }
            if let Ok(value) = serde_json::from_slice::<Value>(&message) {
                self.dispatch(value);
            }
        }
        self.closed.store(true, Ordering::SeqCst);
        // [Claude] Drop the senders, so that every caller still waiting learns that Chrome is gone.
        self.pending.lock().unwrap().clear();
        self.sessions.lock().unwrap().clear();
    }

    fn dispatch(&self, message: Value) {
        if let Some(id) = message.get("id").and_then(Value::as_u64) {
            let Some(sender) = self.pending.lock().unwrap().remove(&id) else { return };
            let reply = match message.get("error") {
                Some(error) => Err(error.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_string()),
                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = sender.send(reply);
            return;
        }
        let Some(method) = message.get("method").and_then(Value::as_str) else { return };
        let session = message.get("sessionId").and_then(Value::as_str).unwrap_or(BROWSER_SESSION);
        if let Some(sender) = self.sessions.lock().unwrap().get(session) {
            let event = Event {
                session: session.to_string(),
                method: method.to_string(),
                params: message.get("params").cloned().unwrap_or(Value::Null),
            };
            let _ = sender.send(event);
        }
    }

    /// [Claude] Sends a command and returns where its reply will arrive, without waiting for it, because some commands
    /// [Claude] (`Page.navigate`) are answered only after the caller has handled events of the same session.
    pub fn send(&self, session: Option<&str>, method: &str, params: Value) -> Receiver<Reply> {
        let (sender, receiver) = channel();
        if self.closed() {
            let _ = sender.send(Err("Chrome has exited".to_string()));
            return receiver;
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        self.pending.lock().unwrap().insert(id, sender);
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        let written = {
            let mut writer = self.writer.lock().unwrap();
            writer.write_all(&bytes).and_then(|_| writer.flush())
        };
        if let Err(e) = written
            && let Some(sender) = self.pending.lock().unwrap().remove(&id)
        {
            let _ = sender.send(Err(format!("the pipe to Chrome failed: {e}")));
        }
        receiver
    }

    /// [Claude] Sends a command and waits up to `timeout` for its reply.
    pub fn call(&self, session: Option<&str>, method: &str, params: Value, timeout: Duration) -> Reply {
        wait(&self.send(session, method, params), method, timeout)
    }

    /// [Claude] Returns where the events of `session` will arrive, until `unsubscribe`.
    pub fn subscribe(&self, session: &str) -> Receiver<Event> {
        let (sender, receiver) = channel();
        self.subscribe_into(session, sender);
        receiver
    }

    /// [Claude] Sends the events of `session` to `sender`, until `unsubscribe`, so that the events of several sessions
    /// [Claude] can arrive in one place.
    pub fn subscribe_into(&self, session: &str, sender: Sender<Event>) {
        self.sessions.lock().unwrap().insert(session.to_string(), sender);
    }

    pub fn unsubscribe(&self, session: &str) {
        self.sessions.lock().unwrap().remove(session);
    }
}

/// [Claude] Waits up to `timeout` for the reply to the command `method`.
pub fn wait(receiver: &Receiver<Reply>, method: &str, timeout: Duration) -> Reply {
    match receiver.recv_timeout(timeout) {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(message)) => Err(format!("{method} failed: {message}")),
        Err(RecvTimeoutError::Timeout) => Err(format!("{method} got no reply within {} s", timeout.as_secs())),
        Err(RecvTimeoutError::Disconnected) => Err("Chrome has exited".to_string()),
    }
}
