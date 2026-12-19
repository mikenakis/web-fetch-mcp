//! [Claude] The MCP server of Web Fetch MCP: a Cloudflare Worker with one Durable Object, Relay.
//!   GET  /           landing page; GET /favicon.svg and /favicon.ico are its logo
//! [Claude]   POST /mcp        MCP endpoint for Claude (the custom connector); OAuth 2.1 bearer tokens only
//! [Claude]   GET  /authorize  consent page, then GitHub sign-in; /callback finishes it (only allowed GitHub ids)
//! [Claude]   /token, /register, /.well-known/*   OAuth endpoints, served by @cloudflare/workers-oauth-provider
//! [Claude]   GET  /agent      WebSocket from the daemon on the browser machine
//! [Claude]                    (Authorization: Bearer <the agent token>)
//! [Claude]   GET  /health     whether the daemon is connected, when it was last seen, and whether its Chrome runs
//! [Claude] The Durable Object Relay holds the WebSocket of the daemon and forwards each call of fetch_page to it.
//! [Claude] The OAuth library stays JavaScript: entry.js, the main module of the Worker, runs it and hands each request
//! [Claude] to the exports `site` and `mcp` of this crate (see worker.rs).
//! [Claude] The modules auth, mcp and relay are pure Rust, so that `cargo test` runs their tests on the host; the others
//! [Claude] build only for WebAssembly.
//! [Claude] Copied from Voice Control MCP (crates/mcp-server) and cut down to the tools of Web Fetch MCP and one machine.
//! Relay and timeouts borrowed from GoldenGuts/voice-bridge-claude-code-oss (MIT), bridge/worker/index.ts.

pub mod auth;
pub mod mcp;
pub mod relay;

#[cfg(target_arch = "wasm32")]
mod interop;
#[cfg(target_arch = "wasm32")]
mod landing_page;
#[cfg(target_arch = "wasm32")]
mod relay_object;
#[cfg(target_arch = "wasm32")]
mod worker;
