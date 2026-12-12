//! [Claude] What the tools `fetch_page` and `click_page` do on the browser machine: open a page and keep it open for clicks, click
//! [Claude] on an open page, and answer with one piece of the Markdown of a page under a short header.

use crate::address::AddressPolicy;
use crate::browser::Browser;
use crate::page::{Limits, LoadedPage, OpenPage, PageError};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use web_fetch_shared::{ClickArgs, FetchArgs, ToolCall};

/// [Claude] The most characters of Markdown in one answer.
pub const PIECE_CHARS: usize = 20_000;
/// [Claude] How long a page stays open without a call.
pub const IDLE_LIMIT: Duration = Duration::from_secs(5 * 60);

/// [Claude] Represents the open pages of one browser.
pub struct Fetcher {
    browser: Arc<Browser>,
    policy: AddressPolicy,
    limits: Limits,
    idle_limit: Duration,
    open: Mutex<HashMap<String, Arc<OpenPage>>>,
    next_page: Mutex<u64>,
}

impl Fetcher {
    pub fn new(browser: Arc<Browser>, policy: AddressPolicy, limits: Limits) -> Arc<Fetcher> {
        Fetcher::with_idle_limit(browser, policy, limits, IDLE_LIMIT)
    }

    /// [Claude] Returns a fetcher that closes a page after `idle_limit` without a call, checking every so often on a
    /// [Claude] thread of its own, for as long as the fetcher exists.
    pub fn with_idle_limit(browser: Arc<Browser>, policy: AddressPolicy, limits: Limits, idle_limit: Duration) -> Arc<Fetcher> {
        // [Claude] Start the ids of the pages at a random number, so that the id of a page from before a restart of
        // [Claude] the daemon is unlikely to name a page opened after it.
        let first = u64::from(uuid::Uuid::new_v4().as_bytes()[0]) * 10 + 1;
        let fetcher = Arc::new(Fetcher {
            browser,
            policy,
            limits,
            idle_limit,
            open: Mutex::new(HashMap::new()),
            next_page: Mutex::new(first),
        });
        let watched = Arc::downgrade(&fetcher);
        let tick = (idle_limit / 4).clamp(Duration::from_millis(100), Duration::from_secs(10));
        std::thread::spawn(move || close_idle_pages(watched, tick));
        fetcher
    }

    pub fn browser(&self) -> &Arc<Browser> {
        &self.browser
    }

    /// [Claude] Returns the answer of a call of `fetch_page` or `click_page`.
    pub fn run(&self, call: &ToolCall) -> Result<String, String> {
        match call {
            ToolCall::FetchPage(FetchArgs { page: Some(page), start_index, raw, .. }) => {
                self.piece(page, *start_index as usize, *raw)
            }
            ToolCall::FetchPage(FetchArgs { url: Some(_), start_index, .. }) if *start_index > 0 => {
                Err("A later piece is asked for by the id of the page, not by its address.".to_string())
            }
            ToolCall::FetchPage(FetchArgs { url: Some(url), raw, .. }) => self.open(url, *raw),
            ToolCall::FetchPage(_) => Err("The call has neither a url nor a page.".to_string()),
            ToolCall::ClickPage(ClickArgs { page, element, raw }) => self.click(page, *element, *raw),
        }
    }

    /// [Claude] Opens the page at `url` and keeps it open for clicks; returns the answer of `fetch_page` for its first
    /// [Claude] piece, with the id of the page and the numbers of its clickable things.
    pub fn open(&self, url: &str, raw: bool) -> Result<String, String> {
        let (page, loaded) = {
            let _turn = self.browser.turn()?;
            let page = Arc::new(OpenPage::open(&self.browser, url, &self.policy, self.limits)?);
            let loaded = page.extract(raw).map_err(|e| e.message)?;
            (page, loaded)
        };
        let id = {
            let mut next = self.next_page.lock().unwrap();
            *next += 1;
            format!("p{}", *next - 1)
        };
        self.open.lock().unwrap().insert(id.clone(), page);
        answer(&id, &loaded, 0)
    }

    /// [Claude] Returns the answer of `fetch_page` for the piece of the latest state of the open page `id` that starts
    /// [Claude] at `start_index`, without loading anything; the piece at 0 with another `raw` extracts the page again.
    pub fn piece(&self, id: &str, start_index: usize, raw: bool) -> Result<String, String> {
        let page = self.page(id)?;
        let loaded = page.latest(raw, start_index == 0).map_err(|e| self.failed(id, &page, e))?;
        answer(id, &loaded, start_index)
    }

    /// [Claude] Returns the answer of `click_page`: clicks the element numbered `element` on the open page `id`, and
    /// [Claude] answers with the first piece of the page as it is afterwards.
    pub fn click(&self, id: &str, element: u64, raw: bool) -> Result<String, String> {
        let page = self.page(id)?;
        let loaded = {
            let _turn = self.browser.turn()?;
            page.click(element, raw).map_err(|e| self.failed(id, &page, e))?
        };
        answer(id, &loaded, 0)
    }

    fn page(&self, id: &str) -> Result<Arc<OpenPage>, String> {
        self.open.lock().unwrap().get(id).cloned().ok_or_else(|| {
            format!(
                "There is no open page {id}: a page closes after {} without a call, and when the daemon restarts. \
                 Fetch the page again.",
                humantime::format_duration(self.idle_limit)
            )
        })
    }

    /// [Claude] Returns the message of a failed call of the page `id`, closing the page first when it is of no more use.
    fn failed(&self, id: &str, page: &OpenPage, error: PageError) -> String {
        if error.fatal || page.dead() {
            self.close(id);
            format!("{} The page {id} is closed; fetch it again.", error.message)
        } else {
            error.message
        }
    }

    fn close(&self, id: &str) {
        if let Some(page) = self.open.lock().unwrap().remove(id) {
            page.close();
        }
    }

    /// [Claude] Closes every open page.
    pub fn close_all(&self) {
        for (_, page) in self.open.lock().unwrap().drain() {
            page.close();
        }
    }
}

/// [Claude] Closes the pages of `fetcher` that have gone `idle_limit` without a call, or whose tab is gone, every
/// [Claude] `tick`, until the fetcher is dropped.
fn close_idle_pages(fetcher: Weak<Fetcher>, tick: Duration) {
    loop {
        std::thread::sleep(tick);
        let Some(fetcher) = fetcher.upgrade() else { return };
        let closing: Vec<String> = fetcher
            .open
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, page)| page.dead() || page.idle().is_some_and(|idle| idle >= fetcher.idle_limit))
            .map(|(id, _)| id.clone())
            .collect();
        for id in closing {
            fetcher.close(&id);
        }
    }
}

/// [Claude] Returns what the log says about `call`: the address, which stays on the browser machine, or the page, but not the
/// [Claude] content.
pub fn describe(call: &ToolCall) -> String {
    match call {
        ToolCall::FetchPage(FetchArgs { page: Some(page), start_index, raw, .. }) => {
            format!("piece {start_index} of {page} (raw {raw})")
        }
        ToolCall::FetchPage(FetchArgs { url, raw, .. }) => format!("opening {} (raw {raw})", url.as_deref().unwrap_or("nothing")),
        ToolCall::ClickPage(ClickArgs { page, element, raw }) => format!("clicking {element} on {page} (raw {raw})"),
    }
}

/// [Claude] Returns the answer for the piece of the open page `id`, loaded as `page`, that starts at `start_index`.
pub fn answer(id: &str, page: &LoadedPage, start_index: usize) -> Result<String, String> {
    let total = page.markdown.chars().count();
    if start_index > total || (start_index == total && total > 0) {
        return Err(format!("start_index {start_index} is past the end of the page, which has {total} characters."));
    }
    let (text, end) = piece(&page.markdown, start_index, PIECE_CHARS);
    let more = if end < total { format!(" For more, call fetch_page again with page {id} and start_index {end}.") } else { String::new() };
    let status = page.status.map_or("unknown".to_string(), |s| s.to_string());
    let content = if page.whole_page { "whole page" } else { "main content" };
    Ok(format!(
        "Page: {id}\nTitle: {}\nAddress: {}\nStatus: {status}\nContent: {content}\nCharacters {start_index} to {end} of {total}.{more}\n----\n{text}",
        page.title, page.address
    ))
}

/// [Claude] Returns the piece of `text` that starts at the character `start` and holds at most `max` characters, and the
/// [Claude] character where it ends.
/// [Claude] A piece that doesn't reach the end of the text ends after the last paragraph break in it, else after the last
/// [Claude] line break, else after the last space, so that no line (or at worst no word) is cut in two.
/// [Claude] A break in the first half of the piece is taken only when there is none of any kind in its second half,
/// [Claude] so that one early paragraph break doesn't make a piece much shorter than it can be.
pub fn piece(text: &str, start: usize, max: usize) -> (&str, usize) {
    let byte_at = |chars: usize| text.char_indices().nth(chars).map_or(text.len(), |(i, _)| i);
    let from = byte_at(start);
    let rest = &text[from..];
    let window_end = rest.char_indices().nth(max).map(|(i, _)| i);
    let Some(window_end) = window_end else {
        return (rest, start + rest.chars().count());
    };
    let window = &rest[..window_end];
    let late = |b: &&str| window.rfind(*b).filter(|&i| i >= window.len() / 2).map(|i| i + b.len());
    let any = |b: &&str| window.rfind(*b).filter(|&i| i > 0).map(|i| i + b.len());
    let cut = ["\n\n", "\n", " "].iter().find_map(late).or_else(|| ["\n", " "].iter().find_map(any)).unwrap_or(window_end);
    let piece = &rest[..cut];
    (piece, start + piece.chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_text_is_one_piece() {
        assert_eq!(piece("abc", 0, 10), ("abc", 3));
        assert_eq!(piece("abcdef", 2, 10), ("cdef", 6));
    }

    #[test]
    fn a_piece_ends_at_a_paragraph_then_a_line_then_a_space() {
        assert_eq!(piece("aa\n\nbb\ncc dd", 0, 9), ("aa\n\nbb\n", 7));
        assert_eq!(piece("aa\n\nbb cc", 0, 8), ("aa\n\nbb ", 7));
        assert_eq!(piece("aaaaaa\n\nb\nc dd", 0, 12), ("aaaaaa\n\n", 8));
        assert_eq!(piece("a\nbbbbbbbbbbbb", 0, 10), ("a\n", 2));
        assert_eq!(piece("aa bb cc", 0, 7), ("aa bb ", 6));
        assert_eq!(piece("abcdefgh", 0, 5), ("abcde", 5));
    }

    #[test]
    fn pieces_count_characters_not_bytes_and_fit_together() {
        let text = "één twee drie\nvier vijf zes\nzeven acht";
        let mut start = 0;
        let mut joined = String::new();
        while start < text.chars().count() {
            let (p, end) = piece(text, start, 12);
            assert!(p.chars().count() <= 12);
            joined.push_str(p);
            start = end;
        }
        assert_eq!(joined, text);
    }

    #[test]
    fn the_answer_says_where_the_next_piece_starts() {
        let page = LoadedPage {
            title: "T".into(),
            address: "https://example.com/".into(),
            status: Some(200),
            markdown: format!("{}\n\n{}", "a".repeat(15_000), "b".repeat(15_000)),
            whole_page: false,
        };
        let first = answer("p7", &page, 0).unwrap();
        assert!(first.starts_with(
            "Page: p7\nTitle: T\nAddress: https://example.com/\nStatus: 200\nContent: main content\nCharacters 0 to 15002 of 30002. For more, call fetch_page again with page p7 and start_index 15002.\n----\n"
        ), "{first}");
        let second = answer("p7", &page, 15002).unwrap();
        assert!(second.contains("Characters 15002 to 30002 of 30002.\n----\nbbb"));
        assert!(answer("p7", &page, 30002).unwrap_err().contains("past the end"));
    }
}
