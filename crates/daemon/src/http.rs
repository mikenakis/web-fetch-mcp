//! [Claude] The TLS set-up that the WebSocket to the MCP server and the HTTP client of the deploy tool share.

use std::sync::Once;

/// [Claude] Makes aws-lc-rs, the default of rustls, the cryptography of TLS for the whole process, once.
/// [Claude] rustls needs one chosen before the first connection when more than one is built in, as can happen when a
/// [Claude] dependency asks for ring.
pub fn install_crypto() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}
