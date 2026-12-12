# Web Fetch MCP

[Claude]: Lets Claude (voice and chat on claude.ai, and Claude Code through the same connector) read a web page as Markdown, loaded by a real Chrome on the browser machine, on the home connection, with a profile that the user signs in to the sites they choose. The design is the Garden item "Web Fetch MCP Server on the browser machine: Design" in the vault repository; the build plan and progress are in the Garden task "Build our own web fetch MCP server".

## What runs where

- **Daemon** (`crates/daemon`, the program `web-fetch-mcp`): the systemd user service `web-fetch-mcp` on the browser machine (`deploy/web-fetch-mcp.service`). It keeps one Chrome running, headed, on the virtual screen `:2`, with the profile `~/.local/share/web-fetch-mcp/chrome-profile`, driven over `--remote-debugging-pipe` (no debugging port). Its state and log are in `~/.web-fetch-mcp`.
- **Virtual screen** `:2`: the user service `web-fetch-screen` (`deploy/web-fetch-screen.service`, `bin/web-fetch-screen`), Xvnc with Openbox, VNC at `port 5902` on the tailnet only. Through it the user watches the Chrome of the daemon, signs it in to sites, and accepts cookie walls (such as the DPG Media wall of Tweakers and Buienradar).
- **MCP server** on Cloudflare: not built yet (phase 2).

## Commands

- `web-fetch-mcp fetch <url> [--start N] [--raw]`: prints what the tool `fetch_page` would answer, through the daemon when it runs.
- `web-fetch-mcp restart`: builds the release program and restarts the service.
- `web-fetch-mcp daemon`: what the service runs.

## How a page is loaded

1. The address must be `http` or `https` and resolve to public addresses only (no loopback, private ranges, link-local, tailnet).
2. A background tab is opened, and every document request of the tab (the page, its frames, every redirect) is paused and checked the same way.
3. After the load event, the page counts as settled once its text has stayed the same for 3 s; at most 30 s from the start of the navigation.
4. The address that the main document came from must be public too (against DNS rebinding).
5. In an isolated world of the tab, Readability takes the main content (without dialogs such as cookie notices) and Turndown turns it into Markdown; with less than 500 characters of main content, or with `raw`, the whole visible page.
6. The answer is a header and up to 20,000 characters; the last 10 pages are kept in memory for the later pieces.

## Building and testing

`cargo test` runs the tests, including a real Chrome without a window against pages served by the test on the loopback address. `cargo clippy --all-targets -- -D warnings` must pass.
