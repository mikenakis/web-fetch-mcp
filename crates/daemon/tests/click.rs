//! [Claude] Tests of open pages and clicks in a real Chrome, without a window, against pages that the test serves itself
//! [Claude] on the loopback address, so that the tests don't depend on the internet.
//! [Claude] The tests are skipped when there is no Chrome.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;
use web_fetch::address::AddressPolicy;
use web_fetch::browser::{Browser, BrowserOptions};
use web_fetch::fetcher::Fetcher;
use web_fetch::page::Limits;

fn article() -> String {
    (0..8)
        .map(|n| {
            format!(
                "<p>Paragraph {n} of the article tells a long story about a washing machine, its drum, its price of 499 \
                 euros, its energy label, and the many reviews that people wrote about it after using it for a year.</p>"
            )
        })
        .collect()
}

/// [Claude] Serves the pages of the tests on a port of the loopback address, and returns the port.
/// [Claude] `refused_port` is a port that the policy of the tests does not allow.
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
                let body = match path.as_str() {
                    "/article" => format!("<html><head><title>The article</title></head><body><article><h1>The article</h1>{}</article></body></html>", article()),
                    "/button" => "<html><head><title>Button</title></head><body><p id=\"o\">Not pressed yet.</p>\
                         <button onclick=\"document.getElementById('o').textContent = 'Pressed at last!'\">Press me</button>\
                         <button disabled>Not me</button>\
                         <form><label><input type=\"radio\" name=\"c\" style=\"display:none\">Free with ads</label>\
                         <input type=\"checkbox\" id=\"k\"><label for=\"k\">Keep me</label></form></body></html>"
                        .to_string(),
                    "/links" => format!(
                        "<html><head><title>Links</title></head><body><p>Where to?</p>\
                         <a href=\"/article\">To the article</a> \
                         <a href=\"http://127.0.0.1:{refused_port}/secret\">To the secret</a> \
                         <a href=\"/article\" target=\"_blank\">In a new tab</a> \
                         <span role=\"button\" tabindex=\"0\" onclick=\"window.open('/article')\">Open a window</span>\
                         </body></html>"
                    ),
                    "/dialog" => format!(
                        "<html><head><title>Dialog</title></head><body><article><h1>The article</h1>{}</article>\
                         <div role=\"dialog\" style=\"position:fixed;top:0;left:0;right:0;background:white\">\
                         <p>We use cookies for everything.</p>\
                         <button onclick=\"this.parentElement.remove()\">Accept all</button></div></body></html>",
                        article()
                    ),
                    "/shadow" => "<html><head><title>Gate</title></head><body><div id=\"host\"><p>Light text</p></div><script>\
                         const root = document.getElementById('host').attachShadow({ mode: 'open' });\
                         root.innerHTML = '<style>p { color: red; }</style><div role=\"dialog\"><p>Privacy gate of the shadow.</p>\
                         <slot></slot><button>Akkoord</button></div>';\
                         root.querySelector('button').onclick = function () { location.href = '/article'; };\
                         </script></body></html>"
                        .to_string(),
                    "/wall" => format!(
                        "<html><head><title>Wall</title></head><body><article><h1>The article</h1>{}</article>\
                         <div style=\"position:fixed;top:0;left:0;width:100%;height:100%;background:white\">\
                         <p>{}</p><label><input type=\"radio\" style=\"display:none\">Free</label></div></body></html>",
                        article(),
                        "The wall wants consent for cookies, and says so at great length. ".repeat(20)
                    ),
                    "/frame" => "<html><head><title>Frame</title></head><body><p>Outside the frame.</p>\
                         <iframe src=\"/button\" style=\"width:400px;height:200px;margin:30px;border:5px solid\"></iframe>\
                         </body></html>"
                        .to_string(),
                    _ => "not found".to_string(),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

/// [Claude] Returns the id of the page that an answer is about.
fn page_of(answer: &str) -> String {
    answer.lines().next().and_then(|l| l.strip_prefix("Page: ")).unwrap_or_else(|| panic!("no page in {answer}")).to_string()
}

/// [Claude] Returns the number written after `text` in an answer, as in `[button: Press me ⟦3⟧]` or `[x](y) ⟦3⟧`.
fn number_of(answer: &str, text: &str) -> u64 {
    let at = answer.find(text).unwrap_or_else(|| panic!("no {text} in {answer}"));
    let rest = &answer[at..];
    let start = rest.find('⟦').unwrap() + '⟦'.len_utf8();
    let end = rest.find('⟧').unwrap();
    rest[start..end].parse().unwrap()
}

#[test]
fn pages_stay_open_and_can_be_clicked() {
    if !chrome_available() {
        eprintln!("Chrome is not installed, so the tests of clicks are skipped.");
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
    let limits = Limits { page: Duration::from_secs(20), settled: Duration::from_secs(1), poll: Duration::from_millis(250) };
    let idle_limit = Duration::from_secs(6);
    let fetcher =
        Fetcher::with_idle_limit(browser.clone(), AddressPolicy { allowed_loopback_ports: vec![port] }, limits, idle_limit);

    // [Claude] A button that changes the page.
    let answer = fetcher.open(&format!("{base}/button"), false).unwrap();
    let page = page_of(&answer);
    assert!(answer.contains("Not pressed yet.") && answer.contains("[button: Press me ⟦"), "{answer}");
    assert!(!answer.contains("Not me"), "{answer}");
    assert!(answer.contains("[radio, off: Free with ads ⟦") && answer.contains("[checkbox, off: Keep me ⟦"), "{answer}");
    let free = fetcher.click(&page, number_of(&answer, "Free with ads"), false).unwrap();
    assert!(free.contains("[radio, on: Free with ads ⟦"), "{free}");
    let answer = free;
    let press = number_of(&answer, "Press me");
    let after = fetcher.click(&page, press, false).unwrap();
    assert_eq!(page_of(&after), page);
    assert!(after.contains("Pressed at last!"), "{after}");
    let again = number_of(&after, "Press me");
    assert!(again > press, "{after}");

    // [Claude] A number of an earlier state, and a number that no state had.
    let error = fetcher.click(&page, press, false).unwrap_err();
    assert!(error.contains("earlier state"), "{error}");
    let error = fetcher.click(&page, again + 100, false).unwrap_err();
    assert!(error.contains("has no element"), "{error}");
    assert!(fetcher.click(&page, again, false).unwrap().contains("Pressed at last!"));

    // [Claude] A later piece of the latest state, without loading.
    let piece = fetcher.piece(&page, 0, false).unwrap();
    assert!(piece.starts_with(&format!("Page: {page}\n")) && piece.contains("Pressed at last!"), "{piece}");

    // [Claude] A link that goes to another page.
    let answer = fetcher.open(&format!("{base}/links"), false).unwrap();
    let links = page_of(&answer);
    assert_ne!(links, page);
    assert!(answer.contains(&format!("[To the article]({base}/article) ⟦")), "{answer}");
    let after = fetcher.click(&links, number_of(&answer, "To the article"), false).unwrap();
    assert!(after.contains(&format!("Address: {base}/article")) && after.contains("Paragraph 7"), "{after}");

    // [Claude] A link that opens a new tab, and a script that opens a window: the new tab takes over the page.
    let answer = fetcher.open(&format!("{base}/links"), false).unwrap();
    let links = page_of(&answer);
    let after = fetcher.click(&links, number_of(&answer, "In a new tab"), false).unwrap();
    assert_eq!(page_of(&after), links);
    assert!(after.contains(&format!("Address: {base}/article")) && after.contains("Paragraph 7"), "{after}");
    let answer = fetcher.open(&format!("{base}/links"), false).unwrap();
    let links = page_of(&answer);
    let after = fetcher.click(&links, number_of(&answer, "[button: Open a window"), false).unwrap();
    assert!(after.contains(&format!("Address: {base}/article")), "{after}");

    // [Claude] A link to a refused address: the page is refused and closed.
    let answer = fetcher.open(&format!("{base}/links"), false).unwrap();
    let links = page_of(&answer);
    let error = fetcher.click(&links, number_of(&answer, "To the secret"), false).unwrap_err();
    assert!(error.contains("not on the public internet") && error.contains("is closed"), "{error}");
    assert!(fetcher.piece(&links, 0, false).unwrap_err().contains("There is no open page"));

    // [Claude] A dialog over the page: left out of the main content, in a section of its own, and clickable.
    let answer = fetcher.open(&format!("{base}/dialog"), false).unwrap();
    let dialog = page_of(&answer);
    assert!(answer.contains("Content: main content"), "{answer}");
    let section = answer.find("## Dialog on the page").unwrap_or_else(|| panic!("no dialog section in {answer}"));
    assert!(answer[..section].contains("Paragraph 7") && !answer[..section].contains("We use cookies"), "{answer}");
    assert!(answer[section..].contains("We use cookies for everything."), "{answer}");
    let after = fetcher.click(&dialog, number_of(&answer[section..], "Accept all"), false).unwrap();
    assert!(!after.contains("We use cookies") && !after.contains("Dialog on the page"), "{after}");

    // [Claude] A layer fixed over the window, which counts as a dialog.
    let answer = fetcher.open(&format!("{base}/wall"), false).unwrap();
    let section = answer.find("## Dialog on the page").unwrap_or_else(|| panic!("no dialog section in {answer}"));
    assert!(answer[..section].contains("Paragraph 7") && !answer[..section].contains("The wall wants"), "{answer}");
    assert!(answer[section..].contains("The wall wants") && answer[section..].contains("[radio, off: Free ⟦"), "{answer}");

    // [Claude] A dialog in an open shadow root, with a slot, whose button goes to another page.
    let answer = fetcher.open(&format!("{base}/shadow"), false).unwrap();
    let gate = page_of(&answer);
    assert!(answer.contains("Privacy gate of the shadow.") && answer.contains("Light text"), "{answer}");
    assert!(!answer.contains("color: red"), "{answer}");
    let after = fetcher.click(&gate, number_of(&answer, "Akkoord"), false).unwrap();
    assert!(after.contains(&format!("Address: {base}/article")) && after.contains("Paragraph 7"), "{after}");

    // [Claude] A button in a frame of the same origin.
    let answer = fetcher.open(&format!("{base}/frame"), false).unwrap();
    let frame = page_of(&answer);
    assert!(answer.contains("Outside the frame.") && answer.contains("Not pressed yet."), "{answer}");
    let after = fetcher.click(&frame, number_of(&answer, "Press me"), false).unwrap();
    assert!(after.contains("Pressed at last!"), "{after}");

    // [Claude] A page closes after its idle limit; a call before it keeps the page open.
    std::thread::sleep(idle_limit / 2);
    fetcher.piece(&frame, 0, false).unwrap();
    std::thread::sleep(idle_limit + Duration::from_secs(2));
    let error = fetcher.click(&page, again, false).unwrap_err();
    assert!(error.contains("There is no open page"), "{error}");
    assert!(fetcher.piece(&frame, 0, false).unwrap_err().contains("There is no open page"));

    browser.shutdown();
    drop(refused);
    let _ = std::fs::remove_dir_all(profile);
}
