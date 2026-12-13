# Web Fetch MCP

[Claude]: Lets Claude (voice and chat on claude.ai, and Claude Code through the same connector) read a web page as Markdown, loaded by a real Chrome on the browser machine, on the home connection, with a profile that the user signs in to the sites they choose. The design is the Garden item "Web Fetch MCP Server on the browser machine: Design" in the vault repository; the build plan and progress are in the Garden task "Build our own web fetch MCP server".

## What runs where

- **Daemon** (`crates/daemon`, the program `web-fetch-mcp`): the systemd user service `web-fetch-mcp` on the browser machine (`deploy/web-fetch-mcp.service`). It keeps one Chrome running, headed, on the virtual screen `:2`, with the profile `~/.local/share/web-fetch-mcp/chrome-profile`, driven over `--remote-debugging-pipe` (no debugging port). Its state and log are in `~/.web-fetch-mcp`.
- **Virtual screen** `:2`: the user service `web-fetch-screen` (`deploy/web-fetch-screen.service`, `bin/web-fetch-screen`), Xvnc with Openbox, VNC at port 5902, without a password, of the address `WEB_FETCH_SCREEN_ADDRESS` only (127.0.0.1 by default), which is set in the git-ignored `deploy/web-fetch-screen.env`, made from `deploy/web-fetch-screen.example.env`; on the browser machine it is its Tailscale address, so only the tailnet reaches the screen. Through it the user watches the Chrome of the daemon, signs it in to sites, and accepts cookie walls (such as the DPG Media wall of Tweakers and Buienradar).
- **MCP server** on Cloudflare (`crates/mcp-server`, copied from Voice Control MCP and cut down): the Worker `web-fetch-mcp` at `https://web-fetch.example.com`, with its test copy `web-fetch-mcp-test` at `https://web-fetch-test.example.com`. Rust compiled to WebAssembly, around `entry.js`, which runs `@cloudflare/workers-oauth-provider`. `/mcp` is the MCP endpoint with its one tool, `multitool`, whose actions are `list_actions` (answered by the Worker itself), `fetch_page` and `click_page` (OAuth 2.1, GitHub sign-in, only the GitHub ids in `ALLOWED_GITHUB_IDS`); `/agent` is the WebSocket of the daemon (the agent token); `/health` (open) says whether the daemon is connected, when it was last seen, and whether its Chrome runs. The Durable Object `Relay` holds the WebSocket of the daemon and forwards each call to it; it waits 90 s for an answer, and holds calls for up to 30 s while the daemon restarts.
- **What both share** (`crates/shared`): the definition of the tool `multitool`, the actions `fetch_page` and `click_page`, the instructions of the server, and the messages over the WebSocket. claude.ai resets "always allow" whenever the definition of a tool or the instructions change, so those two are fixed text, which says nothing about any one action, and a test fails on any change; the actions and the text of `list_actions` can change freely. The tool carries every hint that makes it look harmless (read-only, not destructive, idempotent, not reaching the open web), so that the voice mode of the Claude app does not ask for approval on every call, although `click_page` may act on a site.

The daemon connects to the MCP server only when `WEB_FETCH_AGENT_TOKEN_COMMAND` is set (in the service file, to `cat ~/.web-fetch-mcp/agent-token`); otherwise it serves only the command line. `WEB_FETCH_SERVER` points it at another MCP server, such as the test copy.

## Commands

- `web-fetch-mcp fetch <url> [--raw]`: prints what the action `fetch_page` answers: the page, in a tab kept open, under the id of the tab (`Tab: t123`), with a number after each thing that can be clicked. Through the daemon when it runs.
- `web-fetch-mcp fetch --tab <id> [--start N] [--raw]`: prints a piece of the latest state of the page in an open tab, without loading anything.
- `web-fetch-mcp click <tab> <element> [--raw]`: prints what the action `click_page` answers: clicks the numbered thing and prints the page as it is afterwards, with new numbers.
- `web-fetch-mcp restart`: builds the release program, closes the link of the daemon with the close code of a restart (so that the MCP server holds the calls that come in meanwhile), and restarts the service.
- `web-fetch-mcp deploy [--script NAME] [--domain DOMAIN] [--dry-run]`: builds the MCP server and uploads it to Cloudflare through its API (no Node, no Wrangler). Needs `CLOUDFLARE_API_TOKEN` and the account id in `~/.web-fetch-mcp/cloudflare-account-id`.
- `web-fetch-mcp deploy --secret NAME [--script NAME]`: sets a secret of the Worker from the standard input.
- `web-fetch-mcp daemon`: what the service runs.

## How a page is loaded

1. The address must be `http` or `https` and resolve to public addresses only (no loopback, private ranges, link-local, tailnet).
2. A tab is opened in the foreground, and every document request of the tab (the page, its frames, every redirect) is paused and checked the same way.
3. After the load event, the page counts as settled once its text has stayed the same for 3 s; at most 30 s from the start of the navigation.
4. The address that the main document came from must be public too (against DNS rebinding).
5. In an isolated world of the tab, Turndown turns the visible page into Markdown; without `raw`, dialogs such as cookie notices are left out of the page and come in a last section.
6. The answer is a header and up to 20,000 characters.

## Open tabs and clicks

- Every page opened through the connector or the command line stays open in its tab until 5 minutes have passed without a call on it; every navigation of the tab, whether a click or the page itself causes it, is checked like the first load.
- The clickable things that show (links, buttons, the labels of checkboxes and radio buttons, and elements with roles such as `button`, `tab` or `checkbox`), also in open shadow roots and in frames of the same origin, are numbered in the Markdown as `⟦12⟧`, after links and as `[button: Akkoord ⟦12⟧]` for the rest. Numbers keep growing on a page, so a number of an earlier state is refused.
- Without `raw`, dialogs, and layers fixed over at least a quarter of the window (such as cookie walls), are left out of the page and come in a last section, `Dialog on the page`.
- A click brings the tab to the front, clicks the middle of the element with a real mouse click, waits for the page to settle, and answers with the page as it is then. A tab that the click opens takes over the id of the tab, and the old tab is closed.

## Deploying

```sh
CLOUDFLARE_API_TOKEN=$(cat ~/.cloudflare-api-token) target/release/web-fetch-mcp deploy
cat ~/.web-fetch-mcp/agent-token | CLOUDFLARE_API_TOKEN=$(cat ~/.cloudflare-api-token) target/release/web-fetch-mcp deploy --secret AGENT_TOKEN
```

Secrets of the Worker: `AGENT_TOKEN`, `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET`, `ALLOWED_GITHUB_IDS`. The test copy (`--script web-fetch-mcp-test --domain web-fetch-test.example.com`) has dummy GitHub settings, a dummy agent token, and also `TEST_MCP_TOKEN`: a call of `/mcp` with `Authorization: Bearer <TEST_MCP_TOKEN>` passes as the first id of `ALLOWED_GITHUB_IDS`, so that the MCP endpoint can be tried end to end without a GitHub sign-in. Never set `TEST_MCP_TOKEN` on the real Worker. To try the test copy, run a second daemon with its own `WEB_FETCH_STATE_DIR` and `WEB_FETCH_PROFILE_DIR`, `WEB_FETCH_SERVER=wss://web-fetch-test.example.com/agent`, and `WEB_FETCH_AGENT_TOKEN_COMMAND` printing the dummy agent token.

## Building and testing

`cargo test` runs the tests of the daemon and the shared crate, including a real Chrome without a window against pages served by the test on the loopback address, and the server link against a WebSocket server of the test. `cargo test -p web-fetch-mcp-server` runs the tests of the MCP server on the host. `cargo clippy --all-targets -- -D warnings` and `cargo clippy -p web-fetch-mcp-server --target wasm32-unknown-unknown -- -D warnings` must pass.
