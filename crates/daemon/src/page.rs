//! [Claude] An open page: a tab of Chrome that loads one address and stays open, so that Claude can click things on it.
//! [Claude] Every document address the tab requests is checked, for as long as the tab is open, by a thread of the page
//! [Claude] that handles the events of its tab; the calls of the page wait for the page to settle, check where its
//! [Claude] content came from, extract it as Markdown with numbered clickable things, and click.

use crate::address::AddressPolicy;
use crate::browser::{Browser, NEW_TAB_EVENT};
use crate::cdp::{self, Cdp, Event};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use std::ops::Range;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// [Claude] Represents the time limits of loading a page.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// [Claude] From the start of the navigation, or of the click: a page that hasn't fired its load event by then
    /// [Claude] fails, and a page still changing then is taken as it is.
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

/// [Claude] The message of Chrome when an isolated world is gone, because the page has gone to another document.
const NO_CONTEXT: &str = "Cannot find context with specified id";

/// [Claude] Represents a page as extracted at one moment.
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

/// [Claude] Represents the response that the main document of the tab came with.
#[derive(Clone)]
struct Document {
    status: Option<u16>,
    remote: Option<SocketAddr>,
    url: String,
}

/// [Claude] Represents what the thread of the events of the tab knows about the page.
struct State {
    /// [Claude] The id of the tab, which is also the id of its main frame.
    target: String,
    session: String,
    /// [Claude] The loader of the document that the main frame shows now, and of every document it has shown.
    loaders: Vec<String>,
    /// [Claude] Whether the document that the main frame shows now has fired its load event.
    loaded: bool,
    /// [Claude] Whether the main frame has requested another document that it doesn't show yet.
    navigating: bool,
    /// [Claude] Why a document address of the main frame was refused, if one was; the page is of no more use then.
    refusal: Option<String>,
    document: Option<Document>,
    /// [Claude] The isolated world of the daemon in the document that the main frame shows now.
    world: Option<i64>,
    /// [Claude] Whether the tab is gone, or Chrome is.
    gone: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

/// [Claude] Represents the latest state of the page that Claude got: its Markdown and the numbers of its clickable
/// [Claude] things.
struct View {
    latest: Option<Arc<LoadedPage>>,
    raw: bool,
    /// [Claude] The numbers of the clickable things of the latest state; those of earlier states are lower.
    numbers: Range<u64>,
    /// [Claude] The isolated world that holds the clickable things of the latest state.
    elements_world: Option<i64>,
    last_used: Instant,
}

/// [Claude] Represents an open page, whose tab is closed when this is dropped.
pub struct OpenPage {
    browser: Arc<Browser>,
    cdp: Arc<Cdp>,
    policy: AddressPolicy,
    limits: Limits,
    shared: Arc<Shared>,
    view: Mutex<View>,
    /// [Claude] Held for the whole of each call of the page, so that the calls of one page take turns, and so that a
    /// [Claude] page is not closed for being idle in the middle of a call.
    busy: Mutex<()>,
}

/// [Claude] Represents why a call of a page failed, and whether the page is of no more use.
#[derive(Debug)]
pub struct PageError {
    pub message: String,
    pub fatal: bool,
}

impl PageError {
    fn fatal(message: impl Into<String>) -> PageError {
        PageError { message: message.into(), fatal: true }
    }

    fn mild(message: impl Into<String>) -> PageError {
        PageError { message: message.into(), fatal: false }
    }
}

impl From<String> for PageError {
    fn from(message: String) -> PageError {
        PageError::fatal(message)
    }
}

impl From<&str> for PageError {
    fn from(message: &str) -> PageError {
        PageError::fatal(message)
    }
}

impl OpenPage {
    /// [Claude] Opens `address` in a new tab and waits for it to settle; the page then waits for `extract`.
    /// [Claude] Every document address of the tab is checked against `policy` from before the first request.
    pub fn open(browser: &Arc<Browser>, address: &str, policy: &AddressPolicy, limits: Limits) -> Result<OpenPage, String> {
        policy.check_url(address)?;
        let cdp = browser.cdp()?;
        let target = cdp
            .call(None, "Target.createTarget", json!({ "url": "about:blank", "background": true }), COMMAND_TIMEOUT)?
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or("Chrome made a tab without an id")?
            .to_string();
        let attached = cdp.call(None, "Target.attachToTarget", json!({ "targetId": target, "flatten": true }), COMMAND_TIMEOUT);
        let session = match attached.as_ref().ok().and_then(|a| a.get("sessionId")).and_then(Value::as_str) {
            Some(session) => session.to_string(),
            None => {
                let _ = cdp.send(None, "Target.closeTarget", json!({ "targetId": target }));
                return Err(attached.err().unwrap_or_else(|| "Chrome attached to the tab without a session".to_string()));
            }
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                target: target.clone(),
                session: session.clone(),
                loaders: Vec::new(),
                loaded: false,
                navigating: false,
                refusal: None,
                document: None,
                world: None,
                gone: false,
            }),
            changed: Condvar::new(),
        });
        let (sender, events) = channel();
        cdp.subscribe_into(&session, sender.clone());
        browser.watch_opener(&target, sender.clone());
        let page = OpenPage {
            browser: browser.clone(),
            cdp: cdp.clone(),
            policy: policy.clone(),
            limits,
            shared: shared.clone(),
            view: Mutex::new(View {
                latest: None,
                raw: false,
                numbers: 0..0,
                elements_world: None,
                last_used: Instant::now(),
            }),
            busy: Mutex::new(()),
        };
        let watcher = Watcher { browser: browser.clone(), cdp, policy: policy.clone(), shared };
        std::thread::spawn(move || watcher.run(events));
        page.load(address)?;
        Ok(page)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state.lock().unwrap()
    }

    fn session(&self) -> String {
        self.state().session.clone()
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.cdp.call(Some(&self.session()), method, params, COMMAND_TIMEOUT)
    }

    /// [Claude] Returns how long the page has gone without a call.
    pub fn idle(&self) -> Option<Duration> {
        let _busy = self.busy.try_lock().ok()?;
        Some(self.view.lock().unwrap().last_used.elapsed())
    }

    /// [Claude] Returns whether the page is of no more use: its tab or Chrome is gone, or it went to a refused address.
    pub fn dead(&self) -> bool {
        let state = self.state();
        state.gone || state.refusal.is_some() || self.cdp.closed()
    }

    fn load(&self, address: &str) -> Result<(), String> {
        self.call("Page.enable", json!({}))?;
        self.call("Page.setLifecycleEventsEnabled", json!({ "enabled": true }))?;
        self.call("Network.enable", json!({}))?;
        self.call("Fetch.enable", document_requests())?;
        let deadline = Instant::now() + self.limits.page;
        let navigation = self.cdp.send(Some(&self.session()), "Page.navigate", json!({ "url": address }));
        let mut loader: Option<Option<String>> = None;
        loop {
            {
                let state = self.state();
                if let Some(refusal) = &state.refusal {
                    return Err(refusal.clone());
                }
                if state.gone {
                    return Err("The tab of the page closed while it loaded.".to_string());
                }
                // [Claude] Take the load event only once the document of the navigation has come, so that a late load
                // [Claude] event of the blank tab doesn't count; a redirect by script afterwards counts as part of it.
                if let Some(loader) = &loader
                    && loader.as_ref().is_none_or(|l| state.loaders.contains(l))
                    && state.loaded
                    && !state.navigating
                {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    return Err(format!("The page did not load within {} seconds.", self.limits.page.as_secs()));
                }
                let wait = Duration::from_millis(50).min(deadline - now);
                drop(self.shared.changed.wait_timeout(state, wait).unwrap());
            }
            if loader.is_none() {
                match navigation.try_recv() {
                    Ok(reply) => {
                        let result = reply.map_err(|e| format!("Chrome failed to load the page: {e}."))?;
                        if let Some(error) = result.get("errorText").and_then(Value::as_str) {
                            let refusal = self.state().refusal.clone();
                            return Err(refusal.unwrap_or_else(|| format!("The page could not be loaded: {error}.")));
                        }
                        loader = Some(result.get("loaderId").and_then(Value::as_str).map(str::to_string));
                    }
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => return Err("Chrome has exited.".to_string()),
                }
            }
        }
        self.settle(deadline)?;
        self.check_origin()
    }

    /// [Claude] Waits until the main frame shows a document that has loaded and whose text has stayed the same for
    /// [Claude] `limits.settled`, or until `deadline`; a page that has loaded but is still changing then is taken as it
    /// [Claude] is.
    fn settle(&self, deadline: Instant) -> Result<(), String> {
        let mut last_length: Option<i64> = None;
        let mut unchanged_since = Instant::now();
        loop {
            let ready = {
                let state = self.state();
                if let Some(refusal) = &state.refusal {
                    return Err(refusal.clone());
                }
                if state.gone {
                    return Err("The tab of the page closed.".to_string());
                }
                let now = Instant::now();
                let ready = state.loaded && !state.navigating;
                if now >= deadline {
                    return if state.loaded {
                        Ok(())
                    } else {
                        Err(format!("The page did not load within {} seconds.", self.limits.page.as_secs()))
                    };
                }
                if ready && now.duration_since(unchanged_since) >= self.limits.settled {
                    return Ok(());
                }
                let wait = self.limits.poll.min(deadline - now);
                drop(self.shared.changed.wait_timeout(state, wait).unwrap());
                ready
            };
            let length = if ready {
                self.evaluate(TEXT_LENGTH_SCRIPT, Duration::from_secs(5))
                    .ok()
                    .and_then(|v| v.as_i64())
            } else {
                None
            };
            if length.is_none() || length != last_length {
                last_length = length;
                unchanged_since = Instant::now();
            }
        }
    }

    /// [Claude] Checks where the document that the main frame shows came from, because Chrome may have resolved the
    /// [Claude] host name to another address than the check before loading did (DNS rebinding).
    fn check_origin(&self) -> Result<(), String> {
        let document = self.state().document.clone().ok_or("Chrome reported no response for the page.")?;
        match document.remote {
            Some(remote) if self.policy.allows(remote) => Ok(()),
            Some(remote) => Err(format!(
                "The page {} came from {}, which is not on the public internet, so it is not returned.",
                document.url,
                remote.ip()
            )),
            None => Err(format!("Chrome didn't say where the page {} came from, so it is not returned.", document.url)),
        }
    }

    /// [Claude] Returns the isolated world of the daemon in the document that the main frame shows, making it first if
    /// [Claude] there is none.
    /// [Claude] An isolated world shares the DOM of the page but not its JavaScript, so the scripts of the page can
    /// [Claude] neither see the scripts of the daemon nor change the functions they use.
    fn world(&self, fresh: bool) -> Result<i64, String> {
        if !fresh && let Some(world) = self.state().world {
            return Ok(world);
        }
        let target = self.state().target.clone();
        let world = self.call("Page.createIsolatedWorld", json!({ "frameId": target, "worldName": "web-fetch-mcp" }))?;
        let context = world["executionContextId"].as_i64().ok_or("Chrome made no isolated world")?;
        self.state().world = Some(context);
        Ok(context)
    }

    /// [Claude] Evaluates `expression` in the isolated world of the daemon and returns its value and the world.
    fn evaluate_in_world(&self, expression: &str, timeout: Duration) -> Result<(Value, i64), String> {
        let mut context = self.world(false)?;
        match self.evaluate_in(context, expression, timeout) {
            Err(e) if e.contains(NO_CONTEXT) => {
                context = self.world(true)?;
                Ok((self.evaluate_in(context, expression, timeout)?, context))
            }
            result => Ok((result?, context)),
        }
    }

    fn evaluate(&self, expression: &str, timeout: Duration) -> Result<Value, String> {
        self.evaluate_in_world(expression, timeout).map(|(value, _)| value)
    }

    fn evaluate_in(&self, context: i64, expression: &str, timeout: Duration) -> Result<Value, String> {
        let reply = self.cdp.send(
            Some(&self.session()),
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

    /// [Claude] Extracts the page as it is now: its main content, or with `raw` the whole page.
    /// [Claude] With `numbered`, its clickable things get numbers that follow those of the latest state, and this
    /// [Claude] becomes the latest state; without, the page is extracted as it was before clicks existed: no numbers, no
    /// [Claude] section for dialogs.
    pub fn extract(&self, raw: bool, numbered: bool) -> Result<Arc<LoadedPage>, PageError> {
        let _busy = self.busy.lock().unwrap();
        self.extract_now(raw, numbered)
    }

    fn extract_now(&self, raw: bool, numbered: bool) -> Result<Arc<LoadedPage>, PageError> {
        let mut view = self.view.lock().unwrap();
        let first = if numbered { Some(view.numbers.end.max(1)) } else { None };
        let (extracted, world) = self.evaluate_in_world(&extraction_script(raw, first), Duration::from_secs(20))?;
        let extracted: Value = serde_json::from_str(extracted.as_str().ok_or("The extraction returned no text.")?)
            .map_err(|e| format!("The extraction returned something unreadable: {e}"))?;
        let status = self.state().document.as_ref().and_then(|d| d.status);
        let page = Arc::new(LoadedPage {
            title: extracted["title"].as_str().unwrap_or_default().trim().to_string(),
            address: extracted["address"].as_str().unwrap_or_default().to_string(),
            status,
            markdown: extracted["markdown"].as_str().unwrap_or_default().to_string(),
            whole_page: extracted["wholePage"].as_bool().unwrap_or(true),
        });
        if let Some(first) = first {
            view.numbers = first..first + extracted["count"].as_u64().unwrap_or(0);
            view.elements_world = Some(world);
            view.latest = Some(page.clone());
            view.raw = raw;
        }
        view.last_used = Instant::now();
        Ok(page)
    }

    /// [Claude] Returns the latest state of the page, extracted again first when `raw` differs from how it was
    /// [Claude] extracted and `again` allows it.
    pub fn latest(&self, raw: bool, again: bool) -> Result<Arc<LoadedPage>, PageError> {
        let _busy = self.busy.lock().unwrap();
        {
            let mut view = self.view.lock().unwrap();
            view.last_used = Instant::now();
            if let Some(latest) = &view.latest
                && view.raw == raw
            {
                return Ok(latest.clone());
            }
            if !again {
                let (wanted, had) = if raw { ("whole page", "main content") } else { ("main content", "whole page") };
                return Err(PageError::mild(format!(
                    "The latest state of the page was extracted as its {had}; to get its {wanted}, ask for the piece \
                     at 0 first."
                )));
            }
        }
        if self.dead() {
            return Err(PageError::fatal(self.why_dead()));
        }
        self.extract_now(raw, true)
    }

    fn why_dead(&self) -> String {
        let state = self.state();
        match &state.refusal {
            Some(refusal) => format!("The page went to a refused address: {refusal}"),
            None => "The tab of the page is gone.".to_string(),
        }
    }

    /// [Claude] Clicks the clickable thing numbered `element` in the latest state, waits for the page to settle, and
    /// [Claude] returns the page as it is then, as the new latest state.
    pub fn click(&self, element: u64, raw: bool) -> Result<Arc<LoadedPage>, PageError> {
        let _busy = self.busy.lock().unwrap();
        let (numbers, world) = {
            let mut view = self.view.lock().unwrap();
            view.last_used = Instant::now();
            (view.numbers.clone(), view.elements_world)
        };
        if self.dead() {
            return Err(PageError::fatal(self.why_dead()));
        }
        if !numbers.contains(&element) {
            return Err(PageError::mild(if element < numbers.start {
                format!(
                    "Element {element} belongs to an earlier state of the page; the numbers of its latest state are {}.",
                    describe(&numbers)
                )
            } else {
                format!("The page has no element {element}; the numbers of its latest state are {}.", describe(&numbers))
            }));
        }
        let world = world.ok_or_else(|| PageError::mild("The page has no numbered elements."))?;
        let script = format!("{CLICK_SCRIPT}({element})");
        {
            // [Claude] Bring the tab to the front before finding where to click, because a headed Chrome doesn't
            // [Claude] deliver mouse events to a tab in the background, and a tab made in the background may have
            // [Claude] another size until it is shown, which moves what is on it.
            let _clicking = self.browser.clicking();
            self.call("Page.bringToFront", json!({}))?;
            let target = match self.evaluate_in(world, &script, Duration::from_secs(5)) {
                Ok(target) => target,
                Err(e) if e.contains(NO_CONTEXT) => {
                    return Err(PageError::mild(format!(
                        "The page has gone to another document since its latest state, so element {element} is no \
                         longer there; ask for the piece at 0 of the page to get its state now."
                    )));
                }
                Err(e) => return Err(PageError::fatal(e)),
            };
            if let Some(problem) = target["problem"].as_str() {
                return Err(PageError::mild(format!(
                    "Element {element} {problem}; ask for the piece at 0 of the page to get its state now."
                )));
            }
            let (x, y) = (target["x"].as_f64().unwrap_or(0.0), target["y"].as_f64().unwrap_or(0.0));
            for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
                self.call(
                    "Input.dispatchMouseEvent",
                    json!({ "type": kind, "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1 }),
                )?;
            }
        }
        self.settle(Instant::now() + self.limits.page)?;
        self.check_origin()?;
        self.extract_now(raw, true)
    }

    /// [Claude] Closes the tab of the page.
    pub fn close(&self) {
        let mut state = self.state();
        if !state.gone {
            state.gone = true;
            self.browser.forget_opener(&state.target);
            self.cdp.unsubscribe(&state.session);
            let _ = self.cdp.send(None, "Target.closeTarget", json!({ "targetId": state.target }));
        }
        self.shared.changed.notify_all();
    }
}

impl Drop for OpenPage {
    fn drop(&mut self) {
        self.close();
    }
}

fn describe(numbers: &Range<u64>) -> String {
    if numbers.is_empty() { "none".to_string() } else { format!("{} to {}", numbers.start, numbers.end - 1) }
}

/// [Claude] Returns the parameters of `Fetch.enable` that pause every request for a document (the page, a frame, every
/// [Claude] redirect), so that each address is checked before Chrome sends the request.
fn document_requests() -> Value {
    json!({ "patterns": [{ "urlPattern": "*", "resourceType": "Document", "requestStage": "Request" }] })
}

/// [Claude] Handles the events of the tab of a page, for as long as the tab is open.
struct Watcher {
    browser: Arc<Browser>,
    cdp: Arc<Cdp>,
    policy: AddressPolicy,
    shared: Arc<Shared>,
}

impl Watcher {
    /// [Claude] Handles the events until the tab is closed and nothing sends events of the page any more.
    fn run(self, events: Receiver<Event>) {
        for event in events {
            if self.shared.state.lock().unwrap().gone {
                break;
            }
            self.handle(event);
            self.shared.changed.notify_all();
        }
        let mut state = self.shared.state.lock().unwrap();
        if !state.gone {
            state.gone = true;
            self.browser.forget_opener(&state.target);
        }
        self.shared.changed.notify_all();
    }

    fn send(&self, session: &str, method: &str, params: Value) {
        let _ = self.cdp.send(Some(session), method, params);
    }

    /// [Claude] Handles an event of the tab: checks paused document requests, dismisses dialogs of JavaScript, follows
    /// [Claude] the documents of the main frame, and takes over a new tab that the page opened.
    fn handle(&self, event: Event) {
        let params = &event.params;
        let mut state = self.shared.state.lock().unwrap();
        let current = event.session == state.session;
        let main = params["frameId"].as_str() == Some(state.target.as_str());
        match event.method.as_str() {
            "Fetch.requestPaused" => {
                let request = params["requestId"].as_str().unwrap_or_default();
                let url = params["request"]["url"].as_str().unwrap_or_default();
                let checked = if current { self.policy.check_url(url).map(|_| ()) } else { Err(String::new()) };
                match checked {
                    Ok(()) => {
                        if main {
                            state.navigating = true;
                        }
                        self.send(&event.session, "Fetch.continueRequest", json!({ "requestId": request }));
                    }
                    Err(why) => {
                        if current && main && state.refusal.is_none() {
                            state.refusal = Some(why);
                        }
                        self.send(
                            &event.session,
                            "Fetch.failRequest",
                            json!({ "requestId": request, "errorReason": "BlockedByClient" }),
                        );
                    }
                }
            }
            "Page.javascriptDialogOpening" => {
                self.send(&event.session, "Page.handleJavaScriptDialog", json!({ "accept": false }));
            }
            "Page.lifecycleEvent" if current && main => {
                let loader = params["loaderId"].as_str().unwrap_or_default().to_string();
                match params["name"].as_str() {
                    Some("init") => {
                        state.loaded = false;
                        state.navigating = false;
                        state.world = None;
                        state.loaders.push(loader);
                    }
                    Some("load") if state.loaders.last() == Some(&loader) => state.loaded = true,
                    _ => {}
                }
            }
            // [Claude] Clear the request for another document when the main frame stops loading without having shown
            // [Claude] it, as when the response is a download or has no content.
            "Page.frameStoppedLoading" if current && main => state.navigating = false,
            "Network.responseReceived" if current && params["type"] == "Document" && main => {
                let response = &params["response"];
                let remote = response["remoteIPAddress"].as_str().and_then(|ip| {
                    let ip: IpAddr = ip.trim_start_matches('[').trim_end_matches(']').parse().ok()?;
                    Some(SocketAddr::new(ip, response["remotePort"].as_u64().unwrap_or(0) as u16))
                });
                state.document = Some(Document {
                    status: response["status"].as_u64().map(|s| s as u16),
                    remote,
                    url: response["url"].as_str().unwrap_or_default().to_string(),
                });
            }
            NEW_TAB_EVENT if params["openerId"].as_str() == Some(state.target.as_str()) => {
                let (Some(target), Some(session)) = (params["targetId"].as_str(), params["sessionId"].as_str()) else {
                    return;
                };
                // [Claude] Set up the checks of the new tab before letting it run, so that its first request is
                // [Claude] checked too; the commands of one session run in the order sent.
                self.send(session, "Page.enable", json!({}));
                self.send(session, "Page.setLifecycleEventsEnabled", json!({ "enabled": true }));
                self.send(session, "Network.enable", json!({}));
                self.send(session, "Fetch.enable", document_requests());
                self.send(session, "Runtime.runIfWaitingForDebugger", json!({}));
                let old_target = std::mem::replace(&mut state.target, target.to_string());
                let old_session = std::mem::replace(&mut state.session, session.to_string());
                state.loaders.clear();
                state.loaded = false;
                state.navigating = true;
                state.document = None;
                state.world = None;
                self.browser.move_opener(&old_target, target);
                self.cdp.unsubscribe(&old_session);
                let _ = self.cdp.send(None, "Target.closeTarget", json!({ "targetId": old_target }));
            }
            NEW_TAB_EVENT => {
                // [Claude] Close a new tab of a tab that the page no longer has.
                if let Some(target) = params["targetId"].as_str() {
                    self.cdp.unsubscribe(&event.session);
                    let _ = self.cdp.send(None, "Target.closeTarget", json!({ "targetId": target }));
                }
            }
            _ => {}
        }
    }
}

/// [Claude] Is an expression that measures the text of the page, for telling whether the page still changes: the text
/// [Claude] of its body, and that of its open shadow roots, which the text of the body leaves out.
/// [Claude] Some cookie walls, such as the DPG Media Privacy Gate, are all in a shadow root.
const TEXT_LENGTH_SCRIPT: &str = r#"(function () {
  if (!document.body) return 0;
  let length = document.body.innerText.length;
  const walk = (root) => {
    for (const element of root.querySelectorAll("*")) {
      if (element.shadowRoot) {
        length += element.shadowRoot.textContent.length;
        walk(element.shadowRoot);
      }
    }
  };
  walk(document.body);
  return length;
})()"#;

/// [Claude] Is a function that scrolls the clickable thing with the number it is given into view, in the isolated world
/// [Claude] where the extraction numbered it, and returns the middle of it in the coordinates of the tab: `{x, y}`, or
/// [Claude] `{problem}`.
const CLICK_SCRIPT: &str = r#"(function (number) {
  const elements = globalThis.webFetchElements;
  const element = elements && elements.list[number - elements.first];
  if (!element) return { problem: "is not on the page" };
  if (!element.isConnected) return { problem: "is no longer on the page" };
  element.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
  const box = element.getBoundingClientRect();
  if (box.width === 0 || box.height === 0) return { problem: "no longer shows" };
  let x = box.left + box.width / 2;
  let y = box.top + box.height / 2;
  for (let view = element.ownerDocument.defaultView; view && view.frameElement; view = view.parent) {
    const frame = view.frameElement;
    const frameBox = frame.getBoundingClientRect();
    const style = frame.ownerDocument.defaultView.getComputedStyle(frame);
    x += frameBox.left + frame.clientLeft + parseFloat(style.paddingLeft);
    y += frameBox.top + frame.clientTop + parseFloat(style.paddingTop);
  }
  return { x: x, y: y };
})"#;

/// [Claude] Returns the script that extracts the page: Readability, Turndown and its plugin, and extract.js in one
/// [Claude] function, so that their names stay inside it.
fn extraction_script(raw: bool, first_number: Option<u64>) -> String {
    let first = first_number.map_or("null".to_string(), |n| n.to_string());
    format!(
        "(function () {{\n{READABILITY}\n{TURNDOWN}\n{TURNDOWN_GFM}\n{EXTRACT}\nreturn webFetchExtract({raw}, {MIN_MAIN_CONTENT_CHARS}, {first});\n}})()"
    )
}
