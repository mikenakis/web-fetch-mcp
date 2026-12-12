//! [Claude] Tests of loading pages in a real Chrome, without a window, against pages that the test serves itself on the
//! [Claude] loopback address, so that the tests don't depend on the internet.
//! [Claude] The tests are skipped when there is no Chrome.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;
use web_fetch::address::AddressPolicy;
use web_fetch::browser::{Browser, BrowserOptions};
use web_fetch::fetcher::Fetcher;
use web_fetch::page::Limits;

fn paragraph(n: usize) -> String {
    format!(
        "<p>Paragraph {n} of the article tells a long story about a washing machine, its drum, its price of 499 euros, its \
         energy label, and the many reviews that people wrote about it after using it for a year or more.</p>"
    )
}

fn article(paragraphs: usize) -> String {
    let body: String = (0..paragraphs).map(paragraph).collect();
    format!(
        "<html><head><title>The article</title></head><body><nav><a href=\"/a\">Home</a> <a href=\"/b\">Shop</a></nav>\
         <article><h1>The article</h1>{body}</article><div style=\"display:none\">Hidden text</div>\
         <footer>Footer links</footer></body></html>"
    )
}

/// [Claude] Serves the pages of the tests on a port of the loopback address, and returns the port.
/// [Claude] `refused_port` is a port that the policy of the tests does not allow, which the redirects point to.
fn serve(refused_port: u16) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                let _ = reader.read_line(&mut first);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                }
                let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, extra, body) = match path.as_str() {
                    "/article" => ("200 OK", String::new(), article(8)),
                    "/long" => ("200 OK", String::new(), article(400)),
                    "/short" => (
                        "200 OK",
                        String::new(),
                        "<html><head><title>Short</title></head><body><p>Just a <a href=\"/x\">link</a>.</p>\
                         <script>var hidden = 1;</script></body></html>"
                            .to_string(),
                    ),
                    "/late" => (
                        "200 OK",
                        String::new(),
                        format!(
                            "<html><head><title>Late</title></head><body><div id=\"c\">Loading</div><script>\
                             setTimeout(function () {{ document.getElementById('c').innerHTML = {:?}; }}, 500);\
                             </script></body></html>",
                            article(8)
                        ),
                    ),
                    "/contents" => (
                        "200 OK",
                        String::new(),
                        "<html><head><title>Cards</title></head><body><h1>Results</h1>\
                         <div style=\"display:contents\"><p>Washing machine one costs 764 euros.</p></div>\
                         <div style=\"display:none\"><div style=\"display:contents\"><p>Hidden card</p></div></div>\
                         </body></html>"
                            .to_string(),
                    ),
                    "/missing" => ("404 Not Found", String::new(), "<html><head><title>Gone</title></head><body><p>No such page.</p></body></html>".to_string()),
                    "/redirect-in" => ("302 Found", "Location: /article\r\n".to_string(), String::new()),
                    "/redirect-out" => {
                        ("302 Found", format!("Location: http://127.0.0.1:{refused_port}/secret\r\n"), String::new())
                    }
                    "/script-out" => (
                        "200 OK",
                        String::new(),
                        format!(
                            "<html><body><p>Moving on</p><script>location.href = 'http://127.0.0.1:{refused_port}/secret';</script></body></html>"
                        ),
                    ),
                    _ => ("404 Not Found", String::new(), "not found".to_string()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\n{extra}Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    port
}

fn chrome_available() -> bool {
    std::process::Command::new(BrowserOptions::default_chrome()).arg("--version").output().is_ok_and(|o| o.status.success())
}

#[test]
fn pages_load_as_markdown_and_private_addresses_are_refused() {
    if !chrome_available() {
        eprintln!("Chrome is not installed, so the tests of loading pages are skipped.");
        return;
    }
    let refused = TcpListener::bind("127.0.0.1:0").unwrap();
    let refused_port = refused.local_addr().unwrap().port();
    let port = serve(refused_port);
    let base = format!("http://127.0.0.1:{port}");
    let profile = web_fetch::paths::temp_dir();
    let browser = Browser::new(
        BrowserOptions {
            chrome: BrowserOptions::default_chrome(),
            profile_dir: profile.clone(),
            headless: true,
            keep_running: false,
            chrome_log: None,
        },
        Arc::new(|_: &str| {}),
    );
    let limits = Limits { page: Duration::from_secs(20), settled: Duration::from_secs(2), poll: Duration::from_millis(250) };
    let fetcher = Fetcher::new(browser.clone(), AddressPolicy { allowed_loopback_ports: vec![port] }, limits);

    let answer = fetcher.open(&format!("{base}/article"), false).unwrap();
    assert!(answer.starts_with("Page: p"), "{answer}");
    assert!(answer.contains(&format!("\nTitle: The article\nAddress: {base}/article\nStatus: 200\nContent: main content\n")), "{answer}");
    assert!(answer.contains("Paragraph 7 of the article"), "{answer}");
    assert!(!answer.contains("Footer links") && !answer.contains("Hidden text"), "{answer}");

    let answer = fetcher.open(&format!("{base}/article"), true).unwrap();
    assert!(answer.contains("Content: whole page") && answer.contains("Footer links"), "{answer}");
    assert!(answer.contains(&format!("[Home]({base}/a)")), "{answer}");
    assert!(!answer.contains("Hidden text"), "{answer}");

    let answer = fetcher.open(&format!("{base}/short"), false).unwrap();
    assert!(answer.contains("Content: whole page") && answer.contains("Just a [link]"), "{answer}");
    assert!(!answer.contains("hidden = 1"), "{answer}");

    let answer = fetcher.open(&format!("{base}/late"), false).unwrap();
    assert!(answer.contains("Paragraph 7 of the article"), "{answer}");

    let answer = fetcher.open(&format!("{base}/contents"), false).unwrap();
    assert!(answer.contains("Washing machine one costs 764 euros."), "{answer}");
    assert!(!answer.contains("Hidden card"), "{answer}");

    let answer = fetcher.open(&format!("{base}/missing"), false).unwrap();
    assert!(answer.contains("Status: 404") && answer.contains("No such page."), "{answer}");

    let answer = fetcher.open(&format!("{base}/redirect-in"), false).unwrap();
    assert!(answer.contains(&format!("Address: {base}/article")), "{answer}");

    let error = fetcher.open(&format!("{base}/redirect-out"), false).unwrap_err();
    assert!(error.contains("not on the public internet") && error.contains(&refused_port.to_string()), "{error}");

    let error = fetcher.open(&format!("{base}/script-out"), false).unwrap_err();
    assert!(error.contains("not on the public internet"), "{error}");

    let error = fetcher.open(&format!("http://127.0.0.1:{refused_port}/"), false).unwrap_err();
    assert!(error.contains("not on the public internet"), "{error}");

    let first = fetcher.open(&format!("{base}/long"), false).unwrap();
    let next: usize = first
        .lines()
        .nth(5)
        .and_then(|l| l.rsplit("start_index ").next())
        .and_then(|n| n.trim_end_matches('.').parse().ok())
        .unwrap_or_else(|| panic!("no next piece in {}", &first[..300]));
    assert!(next <= 20_000);
    let page = first.lines().next().and_then(|l| l.strip_prefix("Page: ")).unwrap();
    let second = fetcher.piece(page, next, false).unwrap();
    assert!(second.contains(&format!("Characters {next} to ")), "{}", &second[..300]);

    browser.shutdown();
    drop(refused);
    let _ = std::fs::remove_dir_all(profile);
}
