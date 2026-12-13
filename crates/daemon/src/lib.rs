//! [Claude] Web Fetch MCP on the browser machine: the daemon that loads pages in its own Chrome and turns them into
//! [Claude] Markdown, and its command-line tool, both in the one program web-fetch-mcp.

pub mod address;
pub mod browser;
pub mod cdp;
pub mod cli;
pub mod daemon;
pub mod deploy;
pub mod fetcher;
pub mod http;
pub mod ipc;
pub mod log_file;
pub mod page;
pub mod paths;
pub mod server_link;
pub mod settings;
