//! [Claude] The two halves of the Worker that entry.js hands requests to: `mcp`, the MCP endpoint, which the OAuth
//! [Claude] library calls only with a valid token, and `site`, everything else (health, the socket of the daemon,
//! [Claude] consent and GitHub sign-in).
//! [Claude] Both talk to the Durable Object Relay through `fetch` on its stub: /agent (the socket of the daemon),
//! [Claude] /status and /call (see relay_object.rs).

use crate::auth::{
    ConsentDetails, RedirectTarget, authorization_error_redirect, bearer_token, consent_page, github_authorize_url,
    is_allowed, message_page, redirect_host_allowed, refused_page,
};
use crate::interop::{self, call, from_js, get, get_string, object, response, to_js};
use crate::landing_page::{FAVICON_ICO, LANDING_PAGE, LOGO};
use crate::mcp::{HttpReply, handle_mcp_http, same_secret};
use crate::relay::{HARD_TIMEOUT_MS, late, relay_restarting};
use futures_util::future::{Either, select};
use serde_json::{Value, json};
use std::time::Duration;
use wasm_bindgen::prelude::*;
use web_fetch_shared::{ToolCall, ToolResult};
use web_sys::{FormData, Headers, Request, Response};

const SCOPE: &str = "web-fetch-mcp";

fn relay_of(env: &JsValue) -> Result<JsValue, JsValue> {
    let namespace = get(env, "RELAY");
    let id = call_now(&namespace, "idFromName", &[&JsValue::from_str("relay")])?;
    call_now(&namespace, "get", &[&id])
}

/// [Claude] Calls a method that returns its result at once, not as a promise.
fn call_now(target: &JsValue, method: &str, args: &[&JsValue]) -> Result<JsValue, JsValue> {
    let function: js_sys::Function = get(target, method).dyn_into()?;
    function.apply(target, &args.iter().copied().collect())
}

/// [Claude] Sends `request` to the Durable Object Relay and returns its response as it is, WebSocket included.
async fn relay_fetch(relay: &JsValue, request: &JsValue) -> Result<Response, JsValue> {
    call(relay, "fetch", &[request]).await?.dyn_into()
}

/// [Claude] Returns a request for the Durable Object Relay, to its internal `path`, with a JSON body if given.
fn relay_request(path: &str, body: Option<&Value>) -> Result<JsValue, JsValue> {
    let init = match body {
        Some(body) => object(&[("method", &"POST".into()), ("body", &JsValue::from_str(&body.to_string()))]),
        None => object(&[]),
    };
    Ok(Request::new_with_str_and_init(&format!("https://relay{path}"), init.unchecked_ref())?.into())
}

/// [Claude] Returns the text of `response`.
async fn text_of(response: &JsValue) -> Result<String, JsValue> {
    Ok(call(response, "text", &[]).await?.as_string().unwrap_or_default())
}

/// [Claude] Asks the Durable Object Relay to run a call on the browser machine and returns its result, or the error
/// [Claude] that the Durable Object threw.
async fn call_relay(relay: &JsValue, call: &ToolCall) -> Result<ToolResult, JsValue> {
    let body = serde_json::to_value(call).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let request = relay_request("/call", Some(&body))?;
    let reply = relay_fetch(relay, &request).await?;
    let ok = reply.ok();
    let text = text_of(&reply).await?;
    if !ok {
        return Err(JsValue::from_str(&text));
    }
    serde_json::from_str(&text).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// [Claude] Returns `message` of an error that JavaScript threw, or the error as text.
fn error_message(error: &JsValue) -> String {
    get_string(error, "message").or_else(|| error.as_string()).unwrap_or_else(|| format!("{error:?}"))
}

/// [Claude] Returns an HTML response, with the headers given (for example the cookies of the OAuth library).
fn html(body: &str, status: u16, headers: Option<Headers>) -> Result<Response, JsValue> {
    let headers = match headers {
        Some(headers) => headers,
        None => Headers::new()?,
    };
    headers.set("Content-Type", "text/html; charset=utf-8")?;
    response(Some(body), status, &headers)
}

fn json_response(body: &Value, status: u16) -> Result<Response, JsValue> {
    http_response(HttpReply::json(body, status))
}

fn http_response(reply: HttpReply) -> Result<Response, JsValue> {
    let headers = Headers::new()?;
    for (name, value) in reply.headers {
        headers.set(name, value)?;
    }
    response(reply.body.as_deref(), reply.status, &headers)
}

/// [Claude] Returns a redirect to `location`, with the headers given.
fn redirect(location: &str, headers: Headers) -> Result<Response, JsValue> {
    headers.set("Location", location)?;
    response(None, 302, &headers)
}

/// The MCP endpoint, reached only with a valid token (the library checks it first).
/// [Claude] `props` is what the token carries (encrypted by the library), `{ githubId, login }`, checked again on every
/// [Claude] MCP request.
/// [Claude] The log of a call names neither the address nor the page, because they don't belong in Workers Logs.
#[wasm_bindgen]
pub async fn mcp(req: Request, env: JsValue, props: JsValue) -> Result<Response, JsValue> {
    let props: Value = from_js(props).unwrap_or(Value::Null);
    // Removing an id from the allowlist cuts off its existing tokens at once.
    if !is_allowed(props.get("githubId"), get_string(&env, "ALLOWED_GITHUB_IDS").as_deref()) {
        return json_response(
            &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32001, "message": "This GitHub account is no longer allowed." } }),
            403,
        );
    }
    let relay = relay_of(&env)?;
    let method = req.method();
    let body = if method == "POST" { text_of(&req).await? } else { String::new() };
    let public_url = get_string(&env, "PUBLIC_URL").unwrap_or_default();
    let run_tool = async |call: ToolCall| {
        let t0 = interop::now();
        let late_timer = worker::Delay::from(Duration::from_millis(HARD_TIMEOUT_MS));
        // [Claude] Answer every exception from the Durable Object Relay as a restart of Relay.
        // [Claude] Relay returns a timeout and an offline daemon as results, so an exception comes only from the
        // [Claude] Durable Object itself.
        let result = match select(Box::pin(call_relay(&relay, &call)), late_timer).await {
            Either::Left((Ok(result), _)) => result,
            Either::Left((Err(error), _)) => {
                interop::log(&json!({ "tool": call.tool(), "relayError": error_message(&error) }).to_string());
                relay_restarting()
            }
            Either::Right(_) => late(),
        };
        let mut line = json!({ "tool": call.tool(), "ms": (interop::now() - t0) as i64, "error": result.is_error });
        if let Some(login) = props.get("login") {
            line["github"] = login.clone();
        }
        interop::log(&line.to_string());
        result
    };
    http_response(handle_mcp_http(&public_url, &method, &body, &run_tool).await)
}

/// [Claude] Everything that isn't the MCP endpoint: health, the socket of the daemon, consent and GitHub sign-in.
#[wasm_bindgen]
pub async fn site(req: Request, env: JsValue) -> Result<Response, JsValue> {
    match site_routes(&req, &env).await {
        Ok(response) => Ok(response),
        Err(error) => match get_string(&error, "name").as_deref() {
            Some("AuthorizationError") => {
                if let Some(redirect_to) = get_string(&error, "redirectTo").filter(|r| !r.is_empty()) {
                    return Response::redirect_with_status(&redirect_to, 302);
                }
                let message = get_string(&error, "description").unwrap_or_else(|| "The request is not valid.".into());
                html(&message_page("Sign-in stopped", &format!("{message} Start again from Claude.")), 400, None)
            }
            Some("CimdFetchError") => html(
                &message_page("Sign-in stopped", "This app could not be verified. Start again from Claude."),
                400,
                None,
            ),
            _ => Err(error),
        },
    }
}

async fn site_routes(req: &Request, env: &JsValue) -> Result<Response, JsValue> {
    let url = url::Url::parse(&req.url()).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let method = req.method();
    let header = |name: &str| req.headers().get(name).ok().flatten();

    match (url.path(), method.as_str()) {
        ("/health", _) => {
            let reply = relay_fetch(&relay_of(env)?, &relay_request("/status", None)?).await?;
            let status: Value = serde_json::from_str(&text_of(&reply).await?).unwrap_or(Value::Null);
            json_response(&status, 200)
        }
        ("/agent", _) => {
            let token = get_string(env, "AGENT_TOKEN").unwrap_or_default();
            if !same_secret(bearer_token(header("Authorization").as_deref()), &token) {
                return interop::text("unauthorized", 401);
            }
            if header("Upgrade").map(|u| u.to_lowercase()).as_deref() != Some("websocket") {
                return interop::text("expected websocket", 426);
            }
            relay_fetch(&relay_of(env)?, req).await
        }
        ("/", "GET") => html(LANDING_PAGE, 200, None),
        ("/favicon.svg", "GET") => {
            let headers = Headers::new()?;
            headers.set("Content-Type", "image/svg+xml")?;
            headers.set("Cache-Control", "public, max-age=86400")?;
            response(Some(LOGO), 200, &headers)
        }
        ("/favicon.ico", "GET") => {
            let headers = Headers::new()?;
            headers.set("Content-Type", "image/x-icon")?;
            headers.set("Cache-Control", "public, max-age=86400")?;
            interop::binary_response(FAVICON_ICO, 200, &headers)
        }
        ("/authorize", "GET") => authorize(req, env).await,
        ("/authorize", "POST") => consent(req, env).await,
        ("/callback", "GET") => callback(req, env, &url).await,
        _ => interop::text("Not found", 404),
    }
}

/// [Claude] Returns the helpers that OAuthProvider puts on the environment for the default handler.
fn oauth(env: &JsValue) -> JsValue {
    get(env, "OAUTH_PROVIDER")
}

/// [Claude] Shows the consent page, after checking that the request sends access only to Claude.
async fn authorize(req: &Request, env: &JsValue) -> Result<Response, JsValue> {
    let oauth = oauth(env);
    let request = call(&oauth, "parseAuthRequest", &[req]).await?;
    let redirect_uri = get_string(&request, "redirectUri").unwrap_or_default();
    if !redirect_host_allowed(&redirect_uri, get_string(env, "ALLOWED_REDIRECT_HOSTS").as_deref()) {
        let host = url::Url::parse(&redirect_uri).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
        let message = format!("Web Fetch MCP only signs in for Claude. This request wants to send access to {host}.");
        return html(&message_page("Not allowed", &message), 400, None);
    }
    let details: ConsentDetails = from_js(call(&oauth, "describeConsent", &[&request]).await?)?;
    let consent = call(&oauth, "beginConsent", &[&request]).await?;
    let handle = get_string(&consent, "handle").unwrap_or_default();
    html(&consent_page(&details, &handle), 200, Some(interop::headers_or_new(get(&consent, "headers"))?))
}

/// [Claude] Takes the answer of the consent page: a denial goes back to the client, an approval goes on to GitHub
/// [Claude] sign-in.
async fn consent(req: &Request, env: &JsValue) -> Result<Response, JsValue> {
    let oauth = oauth(env);
    let form: FormData = wasm_bindgen_futures::JsFuture::from(req.form_data()?).await?.dyn_into()?;
    let handle = JsValue::from_str(&form.get("handle").as_string().unwrap_or_default());
    if form.get("decision").as_string().as_deref() != Some("approve") {
        let denied = call(&oauth, "denyConsent", &[req, &handle]).await?;
        return response(None, 302, &interop::headers_or_new(get(&denied, "headers"))?);
    }
    let options = to_js(&json!({ "scope": [SCOPE] }));
    let approved = call(&oauth, "approveConsent", &[req, &handle, &options]).await?;
    let verifier = interop::random_uuid() + &interop::random_uuid();
    let upstream_options = object(&[("data", &to_js(&json!({ "verifier": verifier }))), ("headers", &get(&approved, "headers"))]);
    let upstream = call(&oauth, "beginUpstream", &[&get(&approved, "request"), &upstream_options]).await?;
    let state = get_string(&upstream, "state").unwrap_or_default();
    let client_id = get_string(env, "GITHUB_CLIENT_ID").unwrap_or_default();
    let public_url = get_string(env, "PUBLIC_URL").unwrap_or_default();
    let github = github_authorize_url(&client_id, &public_url, &state, &verifier);
    redirect(&github, interop::headers_or_new(get(&upstream, "headers"))?)
}

/// [Claude] Finishes GitHub sign-in: only an allowed GitHub account gets a grant, which goes back to the client.
async fn callback(req: &Request, env: &JsValue, url: &url::Url) -> Result<Response, JsValue> {
    let oauth = oauth(env);
    let finished = call(&oauth, "finishUpstream", &[req]).await?;
    let original = get(&finished, "request");
    let headers = interop::headers_or_new(get(&finished, "headers"))?;
    let param = |key: &str| url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
    let code = param("code").filter(|c| !c.is_empty());
    let (Some(code), false) = (code, param("error").is_some_and(|e| !e.is_empty())) else {
        let target: RedirectTarget = from_js(original)?;
        let location = authorization_error_redirect(&target, "access_denied", None)?;
        return redirect(&location, headers);
    };
    let verifier = get_string(&get(&finished, "data"), "verifier").unwrap_or_default();
    let Some((id, login)) = github_user(env, &code, &verifier).await else {
        return html(&message_page("GitHub sign-in failed", "GitHub did not confirm who you are. Try again."), 502, Some(headers));
    };
    if !is_allowed(Some(&json!(id)), get_string(env, "ALLOWED_GITHUB_IDS").as_deref()) {
        interop::log(&json!({ "refused": login, "id": id }).to_string());
        return html(&refused_page(&login, id), 403, Some(headers));
    }
    let options = object(&[
        ("request", &original),
        ("userId", &JsValue::from_str(&id.to_string())),
        ("metadata", &to_js(&json!({ "login": login }))),
        ("scope", &to_js(&json!([SCOPE]))),
        ("props", &to_js(&json!({ "githubId": id, "login": login }))),
    ]);
    let completed = call(&oauth, "completeAuthorization", &[&options]).await?;
    redirect(&get_string(&completed, "redirectTo").unwrap_or_default(), headers)
}

/// Exchange GitHub's code for a token, read the account's id and login, and drop the token.
async fn github_user(env: &JsValue, code: &str, verifier: &str) -> Option<(i64, String)> {
    let public_url = get_string(env, "PUBLIC_URL").unwrap_or_default();
    let body = json!({
        "client_id": get_string(env, "GITHUB_CLIENT_ID"),
        "client_secret": get_string(env, "GITHUB_CLIENT_SECRET"),
        "code": code,
        "redirect_uri": format!("{public_url}/callback"),
        "code_verifier": verifier,
    });
    let token_init = object(&[
        ("method", &"POST".into()),
        ("headers", &to_js(&json!({ "Accept": "application/json", "Content-Type": "application/json" }))),
        ("body", &JsValue::from_str(&body.to_string())),
    ]);
    let token = fetch_json("https://github.com/login/oauth/access_token", &token_init).await;
    let access_token = token.get("access_token").and_then(Value::as_str).filter(|t| !t.is_empty())?;
    let user_headers = json!({
        "Authorization": format!("Bearer {access_token}"),
        "Accept": "application/vnd.github+json",
        "User-Agent": "web-fetch-mcp",
    });
    let user = fetch_json("https://api.github.com/user", &object(&[("headers", &to_js(&user_headers))])).await;
    let id = user.get("id").filter(|id| id.is_number()).and_then(Value::as_f64)?;
    let login = user.get("login").and_then(Value::as_str).filter(|l| !l.is_empty())?;
    Some((id as i64, login.to_string()))
}

/// [Claude] Fetches `url` and returns its JSON body, or an empty object when the fetch or the JSON fails.
async fn fetch_json(url: &str, init: &JsValue) -> Value {
    let Ok(reply) = call(&js_sys::global(), "fetch", &[&JsValue::from_str(url), init]).await else {
        return json!({});
    };
    let text = text_of(&reply).await.unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_else(|_| json!({}))
}
