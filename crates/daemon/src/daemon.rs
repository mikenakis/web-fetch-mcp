//! [Claude] The daemon of Web Fetch MCP: keeps one Chrome running and loads the pages asked for, by the MCP server on
//! [Claude] Cloudflare over the WebSocket of the server link, and by the command line through an owner-only Unix socket
//! [Claude] in the state folder:
//!
//!   POST /fetch {url, raw}               opens the page at url: the answer of fetch_page, {text}, or {error}
//!   POST /fetch {page, startIndex, raw}  the answer of fetch_page for a piece of the open page
//!   POST /click {page, element, raw}     the answer of click_page
//!   GET  /health                         {chrome, server}: whether Chrome runs, and whether there is a server link
//!   POST /restarting                     closes the server link for a restart, so that the MCP server holds calls

use crate::address::AddressPolicy;
use crate::browser::{Browser, BrowserOptions};
use crate::fetcher::Fetcher;
use crate::ipc::{self, Caller, Reply, Request};
use crate::log_file::{self, Log};
use crate::page::LIMITS;
use crate::paths;
use crate::server_link::{ServerLink, ServerLinkOptions};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use web_fetch_shared::{RESTART_CLOSE_CODE, ToolResult};

/// [Claude] Is the environment variable that holds a command that prints the agent token, with which the daemon signs
/// [Claude] in to the MCP server; the service sets it to read the token from a password manager, so no token lives in a file.
pub const AGENT_TOKEN_COMMAND_VARIABLE: &str = "WEB_FETCH_AGENT_TOKEN_COMMAND";

/// [Claude] Is the environment variable that names the agent endpoint of the MCP server, for the test copy.
pub const SERVER_VARIABLE: &str = "WEB_FETCH_SERVER";

/// [Claude] Is the agent endpoint of the MCP server unless SERVER_VARIABLE names another.
pub const DEFAULT_SERVER: &str = "wss://web-fetch.example.com/agent";

/// [Claude] Returns the agent token, by running the command in AGENT_TOKEN_COMMAND_VARIABLE, or nothing when the
/// [Claude] variable is not set, in which case the daemon serves only the command line.
pub fn agent_token() -> Result<Option<String>, String> {
    let command = std::env::var(AGENT_TOKEN_COMMAND_VARIABLE).unwrap_or_default();
    if command.trim().is_empty() {
        return Ok(None);
    }
    let output = std::process::Command::new("sh")
        .args(["-c", &command])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("The agent token command can't be started ({command}): {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "The agent token command failed ({command}, {}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    // [Claude] Check the form of the token without showing it, because the message goes to the log.
    if token.chars().count() < 20 || token.chars().any(char::is_whitespace) {
        return Err(format!(
            "The agent token command ({command}) printed no agent token: an agent token is a single word of at least 20 characters."
        ));
    }
    Ok(Some(token))
}

/// [Claude] Keeps the server link of the daemon, if it has one, where the handler of the local socket can stop it.
type SharedLink = Arc<Mutex<Option<ServerLink>>>;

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
    let fetcher = Fetcher::new(browser.clone(), AddressPolicy::default(), LIMITS);
    let link: SharedLink = Arc::new(Mutex::new(None));
    let (handler_fetcher, handler_log, handler_link) = (fetcher.clone(), log.clone(), link.clone());
    ipc::serve(
        &socket,
        Arc::new(move |request, caller| handle(&handler_fetcher, &handler_log, &handler_link, request, caller)),
        log.clone(),
    )
    .map_err(|e| format!("The daemon can't listen on {socket}: {e}"))?;
    log(&format!("Web Fetch MCP daemon {} started; listening on {socket}", env!("CARGO_PKG_VERSION")));
    match agent_token() {
        Ok(Some(token)) => {
            let url = std::env::var(SERVER_VARIABLE).ok().filter(|u| !u.is_empty()).unwrap_or_else(|| DEFAULT_SERVER.to_string());
            let (tool_fetcher, chrome_fetcher) = (fetcher.clone(), fetcher.clone());
            *link.lock().unwrap() = Some(ServerLink::start(ServerLinkOptions {
                url,
                token,
                run_tool: Arc::new(move |args| match tool_fetcher.fetch(&args.url, args.start_index as usize, args.raw) {
                    Ok(text) => ToolResult::ok(text),
                    Err(error) => ToolResult::error(error),
                }),
                chrome_running: Arc::new(move || chrome_fetcher.browser().is_running()),
                log: log.clone(),
                ping: Duration::from_secs(30),
                pong: Duration::from_secs(10),
            }));
        }
        Ok(None) => log(&format!("{AGENT_TOKEN_COMMAND_VARIABLE} is not set, so the daemon serves only the command line.")),
        Err(error) => log(&format!("{error} The daemon serves only the command line.")),
    }
    if let Err(e) = browser.cdp() {
        log(&e);
    }
    loop {
        std::thread::park();
    }
}

fn handle(fetcher: &Fetcher, log: &Log, link: &SharedLink, request: Request, _caller: &Caller) -> Reply {
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/fetch") => {
            let body = &request.body;
            let start_index = body.get("startIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
            let raw = body.get("raw").and_then(Value::as_bool).unwrap_or(false);
            let (what, result) = match (body.get("page").and_then(Value::as_str), body.get("url").and_then(Value::as_str)) {
                (Some(page), _) => (format!("piece {start_index} of {page} (raw {raw})"), timed(|| fetcher.piece(page, start_index, raw))),
                (None, Some(_)) if start_index > 0 => {
                    return Reply::new(400, json!({ "error": "A later piece is asked for by the id of the page, not by its address." }));
                }
                (None, Some(url)) => (format!("opening {url} (raw {raw})"), timed(|| fetcher.open(url, raw))),
                (None, None) => return Reply::new(400, json!({ "error": "The call has neither a url nor a page." })),
            };
            reply(log, &what, result)
        }
        ("POST", "/click") => {
            let body = &request.body;
            let (Some(page), Some(element)) =
                (body.get("page").and_then(Value::as_str), body.get("element").and_then(Value::as_u64))
            else {
                return Reply::new(400, json!({ "error": "The call needs a page and the number of an element." }));
            };
            let raw = body.get("raw").and_then(Value::as_bool).unwrap_or(false);
            let result = timed(|| fetcher.click(page, element, raw));
            reply(log, &format!("clicking {element} on {page} (raw {raw})"), result)
        }
        ("GET", "/health") => {
            Reply::new(200, json!({ "chrome": fetcher.browser().is_running(), "server": link.lock().unwrap().is_some() }))
        }
        ("POST", "/restarting") => {
            if let Some(link) = link.lock().unwrap().take() {
                link.stop(RESTART_CLOSE_CODE, "restarting");
                log("server link closed for a restart");
            }
            Reply::new(200, json!({}))
        }
        _ => Reply::new(404, json!({ "error": format!("No such request: {} {}", request.method, request.path) })),
    }
}

fn timed(call: impl FnOnce() -> Result<String, String>) -> (Result<String, String>, f32) {
    let started = Instant::now();
    let result = call();
    (result, started.elapsed().as_secs_f32())
}

/// [Claude] Logs what a call did and how long it took, and returns its reply.
fn reply(log: &Log, what: &str, (result, seconds): (Result<String, String>, f32)) -> Reply {
    match result {
        Ok(text) => {
            log(&format!("{what}: done in {seconds:.1} s"));
            Reply::new(200, json!({ "text": text }))
        }
        Err(error) => {
            log(&format!("{what}: failed in {seconds:.1} s: {error}"));
            Reply::new(422, json!({ "error": error }))
        }
    }
}
