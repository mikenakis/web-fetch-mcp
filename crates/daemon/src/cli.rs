//! [Claude] web-fetch-mcp: the command-line tool of Web Fetch MCP.
//!
//!   web-fetch-mcp daemon                              run the daemon (systemd runs it as the service web-fetch-mcp)
//!   web-fetch-mcp fetch <url> [--raw]                 print what fetch_page would answer
//!   web-fetch-mcp fetch --tab <id> [--start N] [--raw]
//!   web-fetch-mcp click <tab> <element> [--raw]       print what click_page would answer
//!   web-fetch-mcp restart                             build the program and restart the service
//!   web-fetch-mcp deploy [options]                    deploy the MCP server to Cloudflare (see deploy.rs)

use crate::address::AddressPolicy;
use crate::browser::{Browser, BrowserOptions};
use crate::fetcher::Fetcher;
use crate::ipc::{self, CallError};
use crate::page::LIMITS;
use crate::paths;
use serde_json::json;
use std::process::Command;
use std::sync::Arc;

const USAGE: &str = "web-fetch-mcp daemon
    Runs the daemon: keeps one Chrome running on the screen in DISPLAY, with its own profile, and loads the pages
    asked for. systemd runs it as the user service web-fetch-mcp.

web-fetch-mcp fetch <url> [--raw]
    Prints what the tool fetch_page would answer for the page at <url>: a header with the id of the tab of the page,
    and up to 20,000 characters of the page as Markdown, with a number after each thing that can be clicked. With
    --raw, dialogs stay where they stand on the page instead of coming in a last section. The daemon keeps the tab
    open for 5 minutes after the last call.
    Uses the Chrome of the daemon when the daemon runs; otherwise starts a Chrome of its own with the same profile,
    on the screen in DISPLAY, or without a window when DISPLAY is not set, and closes the tab at once.

web-fetch-mcp fetch --tab <id> [--start <N>] [--raw]
    Prints the piece of the page in the open tab <id> that starts at character <N> (default 0), as the page was after
    the last call, without loading anything. Needs the daemon.

web-fetch-mcp click <tab> <element> [--raw]
    Prints what the tool click_page would answer: clicks the thing numbered <element> on the page in the open tab
    <tab>, waits for the page to settle, and prints the page as it is then, with new numbers. Needs the daemon.

web-fetch-mcp restart
    Builds the program (cargo build --release) and restarts the service web-fetch-mcp. The MCP server holds the calls
    that come in meanwhile, for up to 30 seconds.

web-fetch-mcp deploy [--script <NAME>] [--domain <DOMAIN>] [--dry-run]
    Builds the MCP server and deploys it to Cloudflare as the Worker <NAME> (default: web-fetch-mcp) on <DOMAIN>
    (default: web-fetch.example.com). Needs CLOUDFLARE_API_TOKEN, and CLOUDFLARE_ACCOUNT_ID or the file
    cloudflare-account-id in the state folder.

web-fetch-mcp deploy --secret <NAME> [--script <NAME>]
    Sets the secret <NAME> of the Worker to the first line of the standard input.

Environment:
  WEB_FETCH_STATE_DIR     The state folder (default: ~/.web-fetch-mcp): the log, and the socket of the daemon.
  WEB_FETCH_PROFILE_DIR   The profile of Chrome (default: ~/.local/share/web-fetch-mcp/chrome-profile).
  WEB_FETCH_CHROME        The program of Chrome (default: google-chrome).
  WEB_FETCH_AGENT_TOKEN_COMMAND
                          A command that prints the agent token, with which the daemon connects to the MCP server.
                          Without it, the daemon serves only the command line.
  WEB_FETCH_SERVER        The agent endpoint of the MCP server (default: wss://web-fetch.example.com/agent).";

/// [Claude] Runs the command line `args` and returns the exit code.
pub fn main(args: Vec<String>) -> i32 {
    let result = match args.first().map(String::as_str) {
        Some("daemon") => crate::daemon::run(),
        Some("fetch") => fetch(&args[1..]),
        Some("click") => click(&args[1..]),
        Some("restart") => restart(),
        Some("deploy") => crate::deploy::run(&args[1..]),
        Some("help" | "--help" | "-h") | None => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("Unknown command: {other}\n\n{USAGE}")),
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("{message}");
            1
        }
    }
}

fn fetch(args: &[String]) -> Result<(), String> {
    let mut url = None;
    let mut tab = None;
    let mut start_index = 0usize;
    let mut raw = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--raw" => raw = true,
            "--start" => {
                start_index = args
                    .next()
                    .and_then(|n| n.parse().ok())
                    .ok_or("--start needs a number of characters.")?;
            }
            "--tab" => tab = Some(args.next().ok_or("--tab needs the id of a tab.")?.clone()),
            _ if url.is_none() && !arg.starts_with("--") => url = Some(arg.clone()),
            _ => return Err(format!("Unexpected argument: {arg}")),
        }
    }
    let body = match (&tab, &url) {
        (Some(tab), None) => json!({ "tab": tab, "startIndex": start_index, "raw": raw }),
        (None, Some(url)) if start_index == 0 => json!({ "url": url, "raw": raw }),
        (None, Some(_)) => return Err("--start goes with --tab: a later piece is asked for by the id of the tab.".to_string()),
        (Some(_), Some(_)) => return Err("fetch takes either an address or --tab, not both.".to_string()),
        (None, None) => return Err("fetch needs the address of a page, or --tab.".to_string()),
    };
    let socket = paths::socket_path(&paths::state_dir());
    let text = match ipc::call(&socket, "POST", "/fetch", Some(&body)) {
        Ok(reply) => reply["text"].as_str().unwrap_or_default().to_string(),
        Err(CallError::Refused(_, message)) => return Err(message),
        Err(CallError::Io(e)) => return Err(format!("The daemon failed to answer: {e}")),
        Err(CallError::NotRunning) => match url {
            Some(url) => fetch_here(&url, raw)?,
            None => return Err("The daemon doesn't run, so there are no open tabs.".to_string()),
        },
    };
    println!("{text}");
    Ok(())
}

/// [Claude] Loads the page with a Chrome of this command, for when the daemon doesn't run.
fn fetch_here(url: &str, raw: bool) -> Result<String, String> {
    let log: crate::log_file::Log = Arc::new(|line: &str| eprintln!("{line}"));
    let browser = Browser::new(
        BrowserOptions {
            chrome: BrowserOptions::default_chrome(),
            profile_dir: paths::profile_dir(),
            headless: std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()),
            keep_running: false,
            chrome_log: None,
        },
        log,
    );
    let fetcher = Fetcher::new(browser.clone(), AddressPolicy::default(), LIMITS);
    let result = fetcher.open(url, raw);
    fetcher.close_all();
    browser.shutdown();
    result
}

fn click(args: &[String]) -> Result<(), String> {
    let mut raw = false;
    let mut words = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--raw" => raw = true,
            _ if !arg.starts_with("--") => words.push(arg.as_str()),
            _ => return Err(format!("Unexpected argument: {arg}")),
        }
    }
    let [tab, element] = words[..] else {
        return Err("click needs the id of a tab and the number of an element.".to_string());
    };
    let element: u64 = element.parse().map_err(|_| format!("{element} is not the number of an element."))?;
    let socket = paths::socket_path(&paths::state_dir());
    match ipc::call(&socket, "POST", "/click", Some(&json!({ "tab": tab, "element": element, "raw": raw }))) {
        Ok(reply) => {
            println!("{}", reply["text"].as_str().unwrap_or_default());
            Ok(())
        }
        Err(CallError::Refused(_, message)) => Err(message),
        Err(CallError::Io(e)) => Err(format!("The daemon failed to answer: {e}")),
        Err(CallError::NotRunning) => Err("The daemon doesn't run, so there are no open tabs.".to_string()),
    }
}

fn restart() -> Result<(), String> {
    let root = paths::repo_root();
    let built = Command::new("cargo")
        .args(["build", "--release"])
        .current_dir(&root)
        .status()
        .map_err(|e| format!("cargo can't be started: {e}"))?;
    if !built.success() {
        return Err("The build failed, so the service was not restarted.".to_string());
    }
    // [Claude] Close the server link of the running daemon with the close code of a restart first, so that the MCP
    // [Claude] server holds the calls that come in meanwhile instead of answering that the browser machine is not connected.
    // [Claude] A daemon that doesn't run has no link to close.
    let socket = paths::socket_path(&paths::state_dir());
    match ipc::call(&socket, "POST", "/restarting", None) {
        Ok(_) | Err(CallError::NotRunning) => {}
        Err(CallError::Refused(_, message)) => eprintln!("The daemon did not close its server link ({message}); restarting it anyway."),
        Err(CallError::Io(e)) => eprintln!("The daemon did not close its server link ({e}); restarting it anyway."),
    }
    let restarted = Command::new("systemctl")
        .args(["--user", "restart", "web-fetch-mcp"])
        .status()
        .map_err(|e| format!("systemctl can't be started: {e}"))?;
    if !restarted.success() {
        return Err("systemctl failed to restart the service web-fetch-mcp.".to_string());
    }
    Ok(())
}
