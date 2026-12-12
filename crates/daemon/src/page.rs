//! [Claude] Loads one page in a new tab of Chrome and turns it into Markdown: checks every document address the tab
//! [Claude] requests, waits for the page to settle, checks where its content came from, and extracts it.

use crate::address::AddressPolicy;
use crate::browser::Browser;
use crate::cdp::{self, Cdp, Event};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

/// [Claude] Represents the time limits of loading a page.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// [Claude] From the start of the navigation: a page that hasn't fired its load event by then fails, and a page
    /// [Claude] still changing then is taken as it is.
    pub page: Duration,
    /// [Claude] How long the text of the page must stay unchanged after the load event to count as settled.
    pub settled: Duration,
    /// [Claude] How often the text of the page is looked at while it settles.
    pub poll: Duration,
}

/// [Claude] The time limits of the daemon, chosen from measurements on a small home machine: pages fired their load
/// [Claude] event within 8 s, and stopped changing within 16 s, in steps a few seconds apart.
pub const LIMITS: Limits =
    Limits { page: Duration::from_secs(30), settled: Duration::from_secs(3), poll: Duration::from_millis(500) };

/// [Claude] The least text that Readability must find for its main content to be taken instead of the whole page.
pub const MIN_MAIN_CONTENT_CHARS: usize = 500;

/// [Claude] How long one command to Chrome may take, apart from the navigation.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

const READABILITY: &str = include_str!(concat!(env!("OUT_DIR"), "/readability.js"));
const TURNDOWN: &str = include_str!(concat!(env!("OUT_DIR"), "/turndown.js"));
const TURNDOWN_GFM: &str = include_str!(concat!(env!("OUT_DIR"), "/turndown-plugin-gfm.js"));
const EXTRACT: &str = include_str!("../js/extract.js");

/// [Claude] Represents a loaded page.
#[derive(Clone, Debug)]
pub struct LoadedPage {
    pub title: String,
    /// [Claude] The address of the page at the end, after redirects.
    pub address: String,
    /// [Claude] The HTTP status of the main document; absent when Chrome reported none.
    pub status: Option<u16>,
    pub markdown: String,
    /// [Claude] Whether the Markdown is the whole page rather than its main content.
    pub whole_page: bool,
}

/// [Claude] Loads `address` in a new tab and returns it as Markdown: its main content, or with `raw` the whole page.
pub fn load(browser: &Arc<Browser>, address: &str, raw: bool, policy: &AddressPolicy, limits: Limits) -> Result<LoadedPage, String> {
    policy.check_url(address)?;
    let _turn = browser.turn()?;
    let cdp = browser.cdp()?;
    let target = cdp
        .call(None, "Target.createTarget", json!({ "url": "about:blank", "background": true }), COMMAND_TIMEOUT)?
        .get("targetId")
        .and_then(Value::as_str)
        .ok_or("Chrome made a tab without an id")?
        .to_string();
    let mut tab = Tab { cdp: cdp.clone(), target: target.clone(), session: None };
    let session = cdp
        .call(None, "Target.attachToTarget", json!({ "targetId": target, "flatten": true }), COMMAND_TIMEOUT)?
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or("Chrome attached to the tab without a session")?
        .to_string();
    let events = cdp.subscribe(&session);
    tab.session = Some(session.clone());
    let mut loader = Loader { cdp: &cdp, session: &session, frame: &target, policy, events, refusal: None, document: None };
    loader.run(address, raw, limits)
}

/// [Claude] Represents an open tab, which is closed when this is dropped, whatever happened to the page.
struct Tab {
    cdp: Arc<Cdp>,
    target: String,
    session: Option<String>,
}

impl Drop for Tab {
    fn drop(&mut self) {
        if let Some(session) = &self.session {
            self.cdp.unsubscribe(session);
        }
        let _ = self.cdp.send(None, "Target.closeTarget", json!({ "targetId": self.target }));
    }
}

/// [Claude] Represents the response that the main document of the tab came with.
struct Document {
    status: Option<u16>,
    remote: Option<SocketAddr>,
    url: String,
}

struct Loader<'a> {
    cdp: &'a Cdp,
    session: &'a str,
    /// [Claude] The id of the main frame, which is the id of the tab.
    frame: &'a str,
    policy: &'a AddressPolicy,
    events: Receiver<Event>,
    /// [Claude] Why a document address of the main frame was refused, if one was.
    refusal: Option<String>,
    document: Option<Document>,
}

impl Loader<'_> {
    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.cdp.call(Some(self.session), method, params, COMMAND_TIMEOUT)
    }

    fn run(&mut self, address: &str, raw: bool, limits: Limits) -> Result<LoadedPage, String> {
        self.call("Page.enable", json!({}))?;
        self.call("Network.enable", json!({}))?;
        // [Claude] Pause every request for a document (the page, a frame, every redirect), so that each address is
        // [Claude] checked before Chrome sends the request.
        self.call(
            "Fetch.enable",
            json!({ "patterns": [{ "urlPattern": "*", "resourceType": "Document", "requestStage": "Request" }] }),
        )?;
        let start = Instant::now();
        let deadline = start + limits.page;
        let navigation = self.cdp.send(Some(self.session), "Page.navigate", json!({ "url": address }));
        let mut navigated = false;
        let mut loaded = false;
        while !loaded {
            let now = Instant::now();
            if now >= deadline {
                return Err(self.refusal.clone().unwrap_or_else(|| {
                    format!("The page did not load within {} seconds.", limits.page.as_secs())
                }));
            }
            if !navigated {
                match navigation.try_recv() {
                    Ok(reply) => {
                        let result = reply.map_err(|e| format!("Chrome failed to load the page: {e}."))?;
                        if let Some(error) = result.get("errorText").and_then(Value::as_str) {
                            return Err(self
                                .refusal
                                .clone()
                                .unwrap_or_else(|| format!("The page could not be loaded: {error}.")));
                        }
                        navigated = true;
                    }
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => return Err("Chrome has exited.".to_string()),
                }
            }
            match self.events.recv_timeout(Duration::from_millis(50).min(deadline - now)) {
                Ok(event) => {
                    // [Claude] Take the load event only once the navigation has committed, so that a late load event
                    // [Claude] of the blank tab doesn't count.
                    if event.method == "Page.loadEventFired" && navigated {
                        loaded = true;
                    }
                    self.handle(event);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err("Chrome has exited.".to_string()),
            }
        }
        self.settle(deadline, limits);
        if let Some(refusal) = &self.refusal {
            return Err(refusal.clone());
        }
        let document = self.document.as_ref().ok_or("Chrome reported no response for the page.")?;
        // [Claude] Check where the content came from, because Chrome may have resolved the host name to another address
        // [Claude] than the check before loading did (DNS rebinding).
        match document.remote {
            Some(remote) if self.policy.allows(remote) => {}
            Some(remote) => {
                return Err(format!(
                    "The page {} came from {}, which is not on the public internet, so it is not returned.",
                    document.url,
                    remote.ip()
                ));
            }
            None => {
                return Err(format!(
                    "Chrome didn't say where the page {} came from, so it is not returned.",
                    document.url
                ));
            }
        }
        let status = document.status;
        let extracted = self.evaluate(&extraction_script(raw), Duration::from_secs(20))?;
        let extracted: Value = serde_json::from_str(extracted.as_str().ok_or("The extraction returned no text.")?)
            .map_err(|e| format!("The extraction returned something unreadable: {e}"))?;
        Ok(LoadedPage {
            title: extracted["title"].as_str().unwrap_or_default().trim().to_string(),
            address: extracted["address"].as_str().unwrap_or_default().to_string(),
            status,
            markdown: extracted["markdown"].as_str().unwrap_or_default().to_string(),
            whole_page: extracted["wholePage"].as_bool().unwrap_or(true),
        })
    }

    /// [Claude] Waits until the text of the page has stayed the same for `limits.settled`, or until `deadline`,
    /// [Claude] handling the events of the tab meanwhile.
    fn settle(&mut self, deadline: Instant, limits: Limits) {
        let mut last_length: Option<i64> = None;
        let mut unchanged_since = Instant::now();
        loop {
            let now = Instant::now();
            if now >= deadline || now.duration_since(unchanged_since) >= limits.settled {
                return;
            }
            let next_poll = (now + limits.poll).min(deadline);
            while let Some(left) = next_poll.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
                match self.events.recv_timeout(left) {
                    Ok(event) => self.handle(event),
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            let length = self
                .evaluate("document.body ? document.body.innerText.length : 0", Duration::from_secs(5))
                .ok()
                .and_then(|v| v.as_i64());
            if length.is_none() || length != last_length {
                last_length = length;
                unchanged_since = Instant::now();
            }
        }
    }

    /// [Claude] Handles an event of the tab: checks paused document requests, dismisses dialogs, and notes the
    /// [Claude] response of the main document.
    fn handle(&mut self, event: Event) {
        let params = &event.params;
        match event.method.as_str() {
            "Fetch.requestPaused" => {
                let request = params["requestId"].as_str().unwrap_or_default();
                let url = params["request"]["url"].as_str().unwrap_or_default();
                match self.policy.check_url(url) {
                    Ok(_) => {
                        let _ = self.cdp.send(Some(self.session), "Fetch.continueRequest", json!({ "requestId": request }));
                    }
                    Err(why) => {
                        if params["frameId"].as_str() == Some(self.frame) && self.refusal.is_none() {
                            self.refusal = Some(why);
                        }
                        let _ = self.cdp.send(
                            Some(self.session),
                            "Fetch.failRequest",
                            json!({ "requestId": request, "errorReason": "BlockedByClient" }),
                        );
                    }
                }
            }
            "Page.javascriptDialogOpening" => {
                let _ = self.cdp.send(Some(self.session), "Page.handleJavaScriptDialog", json!({ "accept": false }));
            }
            "Network.responseReceived" if params["type"] == "Document" && params["frameId"].as_str() == Some(self.frame) => {
                let response = &params["response"];
                let remote = response["remoteIPAddress"].as_str().and_then(|ip| {
                    let ip: IpAddr = ip.trim_start_matches('[').trim_end_matches(']').parse().ok()?;
                    Some(SocketAddr::new(ip, response["remotePort"].as_u64().unwrap_or(0) as u16))
                });
                self.document = Some(Document {
                    status: response["status"].as_u64().map(|s| s as u16),
                    remote,
                    url: response["url"].as_str().unwrap_or_default().to_string(),
                });
            }
            _ => {}
        }
    }

    /// [Claude] Evaluates `expression` in an isolated world of the main frame and returns its value.
    /// [Claude] A new world is made each time, because a navigation of the page (a redirect by script) ends the old one.
    fn evaluate(&self, expression: &str, timeout: Duration) -> Result<Value, String> {
        let world = self.call("Page.createIsolatedWorld", json!({ "frameId": self.frame, "worldName": "web-fetch-mcp" }))?;
        let context = world["executionContextId"].as_i64().ok_or("Chrome made no isolated world")?;
        let reply = self.cdp.send(
            Some(self.session),
            "Runtime.evaluate",
            json!({ "expression": expression, "contextId": context, "returnByValue": true }),
        );
        let result = cdp::wait(&reply, "Runtime.evaluate", timeout)?;
        if let Some(exception) = result.get("exceptionDetails") {
            let text = exception["exception"]["description"].as_str().or(exception["text"].as_str()).unwrap_or("an error");
            return Err(format!("A script failed in the page: {text}"));
        }
        Ok(result["result"]["value"].clone())
    }
}

/// [Claude] Returns the script that extracts the page: Readability, Turndown and its plugin, and extract.js in one
/// [Claude] function, so that their names stay inside it.
fn extraction_script(raw: bool) -> String {
    format!(
        "(function () {{\n{READABILITY}\n{TURNDOWN}\n{TURNDOWN_GFM}\n{EXTRACT}\nreturn webFetchExtract({raw}, {MIN_MAIN_CONTENT_CHARS});\n}})()"
    )
}
