//! [Claude] Tests the server link of the daemon against a WebSocket server of the test on the loopback address, which
//! [Claude] plays the part of the MCP server.

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tungstenite::Message;
use tungstenite::handshake::server::{Request, Response};
use web_fetch::server_link::{ServerLink, ServerLinkOptions};
use web_fetch_shared::{AgentToServer, ClickArgs, RESTART_CLOSE_CODE, ServerToAgent, ToolCall, ToolResult};

fn read_message(ws: &mut tungstenite::WebSocket<std::net::TcpStream>) -> AgentToServer {
    loop {
        match ws.read().expect("the link sends a message") {
            Message::Text(text) if text.as_str() != "ping" => {
                return serde_json::from_str(text.as_str()).expect("a message of the daemon");
            }
            _ => {}
        }
    }
}

#[test]
fn the_link_signs_in_answers_calls_reports_chrome_and_closes_for_a_restart() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/agent", listener.local_addr().unwrap());
    let chrome = Arc::new(AtomicBool::new(true));
    let chrome_seen = chrome.clone();
    let link = ServerLink::start(ServerLinkOptions {
        url,
        token: "a-token-of-at-least-20-characters".into(),
        run_tool: Arc::new(|call: &ToolCall| ToolResult::ok(serde_json::to_string(call).unwrap())),
        chrome_running: Arc::new(move || chrome_seen.load(Ordering::SeqCst)),
        log: Arc::new(|_: &str| {}),
        ping: Duration::from_secs(30),
        pong: Duration::from_secs(10),
    });

    let (stream, _) = listener.accept().unwrap();
    let mut authorization = String::new();
    let mut ws = tungstenite::accept_hdr(stream, |request: &Request, response: Response| {
        authorization = request.headers().get("Authorization").unwrap().to_str().unwrap().to_string();
        Ok(response)
    })
    .unwrap();
    assert_eq!(authorization, "Bearer a-token-of-at-least-20-characters");
    assert!(matches!(read_message(&mut ws), AgentToServer::Hello { version, .. } if version == env!("CARGO_PKG_VERSION")));
    assert_eq!(read_message(&mut ws), AgentToServer::Chrome { running: true });

    let call = ToolCall::ClickPage(ClickArgs { page: "p7".into(), element: 12, raw: false });
    ws.send(Message::text(serde_json::to_string(&ServerToAgent::Call { id: "c1".into(), call: call.clone() }).unwrap())).unwrap();
    assert_eq!(
        read_message(&mut ws),
        AgentToServer::Result { id: "c1".into(), text: serde_json::to_string(&call).unwrap(), is_error: false }
    );

    chrome.store(false, Ordering::SeqCst);
    assert_eq!(read_message(&mut ws), AgentToServer::Chrome { running: false });

    let stopper = std::thread::spawn(move || link.stop(RESTART_CLOSE_CODE, "restarting"));
    let code = loop {
        match ws.read() {
            Ok(Message::Close(Some(frame))) => break u16::from(frame.code),
            Ok(_) => {}
            Err(e) => panic!("the link closes with a close frame, not {e}"),
        }
    };
    assert_eq!(code, RESTART_CLOSE_CODE);
    stopper.join().unwrap();
}
