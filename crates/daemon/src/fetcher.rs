//! [Claude] What the tool `fetch_page` does on the browser machine: loads the page, or takes it from the pages already loaded, and
//! [Claude] answers with one piece of its Markdown under a short header.

use crate::address::AddressPolicy;
use crate::browser::Browser;
use crate::page::{self, Limits, LoadedPage};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// [Claude] The most characters of Markdown in one answer.
pub const PIECE_CHARS: usize = 20_000;
/// [Claude] How many loaded pages are kept, in memory only, for the calls that ask for their later pieces.
const KEPT_PAGES: usize = 10;

/// [Claude] Represents the pages of one browser and the pages already loaded.
pub struct Fetcher {
    browser: Arc<Browser>,
    policy: AddressPolicy,
    limits: Limits,
    kept: Mutex<VecDeque<(String, bool, Arc<LoadedPage>)>>,
}

impl Fetcher {
    pub fn new(browser: Arc<Browser>, policy: AddressPolicy, limits: Limits) -> Fetcher {
        Fetcher { browser, policy, limits, kept: Mutex::new(VecDeque::new()) }
    }

    pub fn browser(&self) -> &Arc<Browser> {
        &self.browser
    }

    /// [Claude] Returns the answer of `fetch_page`: the piece of the page at `url` that starts at `start_index`.
    /// [Claude] A call for the first piece always loads the page anew; a call for a later piece takes the page already
    /// [Claude] loaded for the same `url` and `raw`, so that the pieces fit together even when the page changes.
    pub fn fetch(&self, url: &str, start_index: usize, raw: bool) -> Result<String, String> {
        let kept = if start_index == 0 { None } else { self.kept(url, raw) };
        let page = match kept {
            Some(page) => page,
            None => {
                let page = Arc::new(page::load(&self.browser, url, raw, &self.policy, self.limits)?);
                self.keep(url, raw, page.clone());
                page
            }
        };
        answer(&page, start_index)
    }

    fn kept(&self, url: &str, raw: bool) -> Option<Arc<LoadedPage>> {
        self.kept.lock().unwrap().iter().find(|(u, r, _)| u == url && *r == raw).map(|(_, _, page)| page.clone())
    }

    fn keep(&self, url: &str, raw: bool, page: Arc<LoadedPage>) {
        let mut kept = self.kept.lock().unwrap();
        kept.retain(|(u, r, _)| !(u == url && *r == raw));
        kept.push_front((url.to_string(), raw, page));
        kept.truncate(KEPT_PAGES);
    }
}

/// [Claude] Returns the answer for the piece of `page` that starts at `start_index`.
pub fn answer(page: &LoadedPage, start_index: usize) -> Result<String, String> {
    let total = page.markdown.chars().count();
    if start_index > total || (start_index == total && total > 0) {
        return Err(format!("start_index {start_index} is past the end of the page, which has {total} characters."));
    }
    let (text, end) = piece(&page.markdown, start_index, PIECE_CHARS);
    let more = if end < total {
        format!(" For more, call fetch_page again with start_index {end}.")
    } else {
        String::new()
    };
    let status = page.status.map_or("unknown".to_string(), |s| s.to_string());
    let content = if page.whole_page { "whole page" } else { "main content" };
    Ok(format!(
        "Title: {}\nAddress: {}\nStatus: {status}\nContent: {content}\nCharacters {start_index} to {end} of {total}.{more}\n----\n{text}",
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
        let first = answer(&page, 0).unwrap();
        assert!(first.starts_with(
            "Title: T\nAddress: https://example.com/\nStatus: 200\nContent: main content\nCharacters 0 to 15002 of 30002. For more, call fetch_page again with start_index 15002.\n----\n"
        ));
        let second = answer(&page, 15002).unwrap();
        assert!(second.contains("Characters 15002 to 30002 of 30002.\n----\nbbb"));
        assert!(answer(&page, 30002).unwrap_err().contains("past the end"));
    }
}
