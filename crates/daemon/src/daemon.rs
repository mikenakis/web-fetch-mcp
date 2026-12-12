//! [Claude] The daemon of Web Fetch MCP: keeps one Chrome running and loads the pages asked for, through an owner-only
//! [Claude] Unix socket in the state folder.
//!
//!   POST /fetch {url, startIndex, raw}   the answer of fetch_page: {text}, or {error}
//!   GET  /health                         {chrome}: whether Chrome runs

use crate::address::AddressPolicy;
use crate::browser::{Browser, BrowserOptions};
use crate::fetcher::Fetcher;
use crate::ipc::{self, Caller, Reply, Request};
use crate::log_file::{self, Log};
use crate::page::LIMITS;
use crate::paths;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Instant;

/// [Claude] Runs the daemon until it is stopped; returns only when it can't start.
pub fn run() -> Result<(), String> {
    let state_dir = paths::state_dir();
    std::fs::create_dir_all(&state_dir).map_err(|e| format!("The state folder can't be made ({}): {e}", state_dir.display()))?;
    let log = log_file::console_and_file(&state_dir.join("daemon.log"));
    let socket = paths::socket_path(&state_dir);
    if ipc::in_use(&socket) {
        return Err(format!("A daemon of Web Fetch MCP already runs (its socket is {socket})."));
    }
    let _ = std::fs::remove_file(&socket);
    let browser = Browser::new(
        BrowserOptions {
            chrome: BrowserOptions::default_chrome(),
            profile_dir: paths::profile_dir(),
            headless: false,
            keep_running: true,
            chrome_log: Some(state_dir.join("chrome.log")),
        },
        log.clone(),
    );
    let fetcher = Arc::new(Fetcher::new(browser.clone(), AddressPolicy::default(), LIMITS));
    let handler_fetcher = fetcher.clone();
    let handler_log = log.clone();
    ipc::serve(&socket, Arc::new(move |request, caller| handle(&handler_fetcher, &handler_log, request, caller)), log.clone())
        .map_err(|e| format!("The daemon can't listen on {socket}: {e}"))?;
    log(&format!("Web Fetch MCP daemon {} started; listening on {socket}", env!("CARGO_PKG_VERSION")));
    if let Err(e) = browser.cdp() {
        log(&e);
    }
    loop {
        std::thread::park();
    }
}

fn handle(fetcher: &Fetcher, log: &Log, request: Request, _caller: &Caller) -> Reply {
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/fetch") => {
            let Some(url) = request.body.get("url").and_then(Value::as_str) else {
                return Reply::new(400, json!({ "error": "The call has no url." }));
            };
            let start_index = request.body.get("startIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
            let raw = request.body.get("raw").and_then(Value::as_bool).unwrap_or(false);
            let started = Instant::now();
            let result = fetcher.fetch(url, start_index, raw);
            let seconds = started.elapsed().as_secs_f32();
            match result {
                Ok(text) => {
                    log(&format!("fetched {url} (start {start_index}, raw {raw}) in {seconds:.1} s"));
                    Reply::new(200, json!({ "text": text }))
                }
                Err(error) => {
                    log(&format!("fetching {url} (start {start_index}, raw {raw}) failed in {seconds:.1} s: {error}"));
                    Reply::new(422, json!({ "error": error }))
                }
            }
        }
        ("GET", "/health") => Reply::new(200, json!({ "chrome": fetcher.browser().is_running() })),
        _ => Reply::new(404, json!({ "error": format!("No such request: {} {}", request.method, request.path) })),
    }
}
