# Web Fetch MCP

A remote MCP server that lets AI apps such as claude.ai read web pages through a real Chrome on a machine of your own
(the browser machine), on your own internet connection, with a Chrome profile that you can sign in to the sites you
choose. Pages come back as Markdown, with a number after each link and button, and the app can click those, so it can
get past cookie walls and read pages that plain fetching cannot.

> [!WARNING]
> **Anyone allowed to sign in browses as you.**
>
> - The Chrome profile holds the logins of every site you sign it in to. Every GitHub account in `ALLOWED_GITHUB_IDS`,
>   and every app that such an account connects, loads pages with those logins, without asking anyone.
> - Clicks act on sites as a real visit does: a click can accept, send, buy or change something. The tool is
>   nevertheless marked read-only, not destructive and idempotent, so that apps do not ask for approval on every call;
>   apps that trust those hints will not warn before a click.
> - The virtual screen on which Chrome runs has no VNC password: anyone who can reach its port can take over that
>   Chrome, with all its logins. Keep `WEB_FETCH_SCREEN_ADDRESS` at `127.0.0.1` (and reach it through an SSH tunnel),
>   or set it to an address that only your own devices reach, such as a Tailscale address.

Designation: claude-first. The owner, @MikeNakis, allows Claude Code to commit and push changes to this repository without asking.

## What it offers

The server offers one tool, `multitool`, which takes the name of an action and the parameters of that action. The
action `list_actions` describes all the others:

- `fetch_page` loads a page in a tab of its own and returns it as Markdown, in pieces of up to 20,000 characters, under
  a header with the id of the tab. A dialog over the page, such as a cookie wall, comes last, under "Dialog on the
  page". Later pieces are asked for by the id of the tab, without loading anything.
- `click_page` clicks one numbered thing on the page in an open tab, with a real mouse click, waits for the page to
  settle, and returns the page as it is then, with new numbers.

A tab stays open for 5 minutes after the last call on it.

The tool is marked read-only, so claude.ai can leave it at "always allow" without asking. Cloudflare's Browser Run MCP
server keeps asking for permission in claude.ai even with its tools set to "always allow", because its tools carry no
read-only hint, and the voice mode of claude.ai asks for approval on every call of a tool that is not marked read-only,
whatever its "always allow" setting.

## How it works

- **The daemon** (`crates/daemon`, the program `web-fetch-mcp`) runs on the browser machine as the systemd user
  service `web-fetch-mcp`. It keeps one Chrome running, with a window, on the virtual screen `:2`, with the profile
  `~/.local/share/web-fetch-mcp/chrome-profile`, and drives it over `--remote-debugging-pipe`, so Chrome opens no
  debugging port. It connects out to the MCP server over a WebSocket, so the browser machine needs no open port.
- **The virtual screen** `:2` is the user service `web-fetch-screen` (`bin/web-fetch-screen`): Xvnc with the window
  manager Openbox, with a VNC server at port 5902. Through it you watch the Chrome of the daemon, sign it in to sites,
  and accept cookie walls once.
- **The MCP server** (`crates/mcp-server`) is a Cloudflare Worker, written in Rust compiled to WebAssembly, around
  `entry.js`, which runs `@cloudflare/workers-oauth-provider`. `/mcp` is the MCP endpoint (OAuth 2.1, GitHub sign-in,
  only the GitHub ids in `ALLOWED_GITHUB_IDS`); `/agent` is the WebSocket of the daemon (the agent token); `/health`
  (open) says whether the daemon is connected, when it was last seen, and whether its Chrome runs. The Durable Object
  `Relay` holds the WebSocket of the daemon and forwards each call to it; it waits 90 s for an answer, and holds calls
  for up to 30 s while the daemon restarts.
- **What both share** (`crates/shared`): the definition of the tool, its actions, the instructions of the server, and
  the messages over the WebSocket. claude.ai resets "always allow" of a tool whenever its definition or the
  instructions change, so those two are fixed text that says nothing about any one action, and a test fails on any
  change; the actions and the text of `list_actions` can change freely.

### How a page is loaded

1. The address must be `http` or `https` and resolve to public addresses only: no loopback, private ranges, link-local
   or Tailscale addresses, so that a page cannot make the app read the router or anything else on your network.
2. A tab is opened, and every document request of the tab (the page, its frames, every redirect) is paused and checked
   the same way.
3. After the load event, the page counts as settled once its text has stayed the same for 3 s; at most 30 s from the
   start of the navigation.
4. The address that the main document came from must be public too, against DNS rebinding.
5. In an isolated world of the tab, Turndown turns the visible page into Markdown. Dialogs, and layers fixed over at
   least a quarter of the window, are left out of the page and come in a last section, unless `raw` is given.
6. The clickable things that show (links, buttons, the labels of checkboxes and radio buttons, and elements with roles
   such as `button`, `tab` or `checkbox`), also in open shadow roots and in frames of the same origin, are numbered as
   `⟦12⟧`. Numbers keep growing on a page, so a number of an earlier state is refused.
7. Every navigation of an open tab, whether a click or the page itself causes it, is checked like the first load. A
   tab that a click opens takes over the id of the tab, and the old tab is closed. Downloads are refused.

## Setting up

You need:

- A Linux machine that stays on, with systemd, Google Chrome (`google-chrome`, or set `WEB_FETCH_CHROME`), Xvnc
  (`tigervnc-standalone-server` on Debian and Ubuntu), Openbox, a VNC viewer on the device you watch it from, and
  Rust (through rustup).
- A Cloudflare account with a domain whose DNS it manages. The Workers Free plan is enough.
- A GitHub account, and a claude.ai plan that allows custom connectors.

Steps:

1. Clone the repository on the browser machine and build it: `cargo build --release`. The commands below run
   `target/release/web-fetch-mcp`.
2. Make the settings file: copy `deploy/settings.example.env` to `~/.web-fetch-mcp/settings.env`, make it readable by
   you only (`chmod 600 ~/.web-fetch-mcp/settings.env`; the daemon refuses it otherwise), and fill it in:
   - `WEB_FETCH_DOMAIN`: the domain of the server, such as `web-fetch.example.com`, in a zone of your Cloudflare
     account.
   - `WEB_FETCH_AGENT_TOKEN`: a random word of at least 20 characters, such as the output of `openssl rand -hex 32`.
   - `CLOUDFLARE_API_TOKEN`: an API token made from the template "Edit Cloudflare Workers", which may also read the
     zone of the domain. You can leave it out of the file and set the environment variable when you deploy instead.
   - `CLOUDFLARE_ACCOUNT_ID`: the id of your Cloudflare account.
3. Set the address of the VNC server: copy `deploy/web-fetch-screen.example.env` to `deploy/web-fetch-screen.env`,
   which is not committed, and set `WEB_FETCH_SCREEN_ADDRESS` there (see the warning above). Without it, the VNC server
   listens on `127.0.0.1`.
4. Install and start the two services: `target/release/web-fetch-mcp install`. It writes them into
   `~/.config/systemd/user` with the paths of your clone; run it again after moving the clone or changing the files
   in `deploy`. To start them at boot, before anyone logs in, run `loginctl enable-linger`.
5. Deploy the MCP server: `target/release/web-fetch-mcp deploy`. It builds the Worker, uploads it through the API of
   Cloudflare (no Node, no Wrangler), creates the Workers KV namespace that keeps the sign-ins, and attaches the domain.
6. Make the GitHub OAuth app through which people sign in: on GitHub, Settings → Developer settings → OAuth Apps → New
   OAuth App, with the homepage `https://<domain>` and the callback URL `https://<domain>/callback`; then generate a
   client secret. The server uses this app only to learn who signs in.
7. Store the secrets in the Worker; each command reads the value from its standard input:

   ```sh
   printf '%s\n' '<the agent token of step 2>' | target/release/web-fetch-mcp deploy --secret AGENT_TOKEN
   printf '%s\n' '<the client ID of step 6>' | target/release/web-fetch-mcp deploy --secret GITHUB_CLIENT_ID
   printf '%s\n' '<the client secret of step 6>' | target/release/web-fetch-mcp deploy --secret GITHUB_CLIENT_SECRET
   printf '%s\n' '<your numeric GitHub id>' | target/release/web-fetch-mcp deploy --secret ALLOWED_GITHUB_IDS
   ```

   Your numeric GitHub id is the `id` in `https://api.github.com/users/<your login>`. Shells keep their command lines
   in their history, so you may prefer to type each value on the standard input instead.
8. Restart the daemon, so that it connects: `target/release/web-fetch-mcp restart`. `https://<domain>/health` then
   says `"connected":true`.
9. Open the virtual screen with a VNC viewer at port 5902 of `WEB_FETCH_SCREEN_ADDRESS`, and sign the Chrome there in
   to the sites you want read with your logins.
10. In claude.ai, Settings → Connectors → Add custom connector, with the URL `https://<domain>/mcp`; then connect, allow
    the access on the page of the server, and sign in to GitHub with an allowed account.

## Settings

The daemon and the deploy tool take each setting from the environment variable of its name, else from
`settings.env` in the state folder.

| Setting | What it is |
| --- | --- |
| `WEB_FETCH_DOMAIN` | The domain of the MCP server. The daemon connects to `wss://<domain>/agent`; `deploy` serves the Worker there unless `--domain` names another. |
| `WEB_FETCH_AGENT_TOKEN` | The token with which the daemon connects to the MCP server; the same value as the secret `AGENT_TOKEN` of the Worker. Without it, the daemon serves only the command line. |
| `CLOUDFLARE_API_TOKEN` | The API token of Cloudflare, for `deploy`. |
| `CLOUDFLARE_ACCOUNT_ID` | The id of the Cloudflare account, for `deploy`. |

Environment variables only:

| Variable | What it is |
| --- | --- |
| `WEB_FETCH_STATE_DIR` | The state folder: `settings.env`, the log `daemon.log`, the log of Chrome, and the socket of the daemon. Default: `~/.web-fetch-mcp`. |
| `WEB_FETCH_PROFILE_DIR` | The profile of Chrome. Default: `~/.local/share/web-fetch-mcp/chrome-profile`. |
| `WEB_FETCH_CHROME` | The program of Chrome. Default: `google-chrome`. |
| `WEB_FETCH_SCREEN_ADDRESS` | The address on which the VNC server listens, also read from `deploy/web-fetch-screen.env`. Default: `127.0.0.1`. |

Secrets of the Worker:

| Secret | What it is |
| --- | --- |
| `AGENT_TOKEN` | The token of the daemon. |
| `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET` | The GitHub OAuth app. |
| `ALLOWED_GITHUB_IDS` | The numeric ids of the GitHub accounts that may sign in, separated by commas or spaces. Ids, not logins, because a login can be renamed and then registered by someone else. |
| `ALLOWED_REDIRECT_HOSTS` | Optional: the hosts to which the server sends sign-ins, separated by commas. Default: `claude.ai, claude.com`. |
| `TEST_MCP_TOKEN` | Only on a test copy (see below), never on the real Worker. |

## Commands

- `web-fetch-mcp fetch <url> [--raw]`: prints what `fetch_page` answers, through the daemon when it runs, else with a
  Chrome of its own.
- `web-fetch-mcp fetch --tab <id> [--start N] [--raw]`: prints a piece of the page in an open tab.
- `web-fetch-mcp click <tab> <element> [--raw]`: prints what `click_page` answers.
- `web-fetch-mcp install`: installs and (re)starts the services `web-fetch-screen` and `web-fetch-mcp`.
- `web-fetch-mcp restart`: builds the release program, closes the link of the daemon with the close code of a restart
  (so that the MCP server holds the calls that come in meanwhile), and restarts the service.
- `web-fetch-mcp deploy [--script NAME] [--domain DOMAIN] [--dry-run]`: builds the MCP server and uploads it to
  Cloudflare as the Worker `NAME` (default `web-fetch-mcp`).
- `web-fetch-mcp deploy --secret NAME [--script NAME]`: sets a secret of the Worker from the standard input.
- `web-fetch-mcp daemon`: what the service runs.

Logs: `journalctl --user -u web-fetch-mcp -f`, and `~/.web-fetch-mcp/daemon.log`.

## A test copy

A second Worker, deployed with `deploy --script web-fetch-mcp-test --domain <test domain>`, can have dummy GitHub
settings, a dummy agent token, and the secret `TEST_MCP_TOKEN`, of at least 32 characters: a call of `/mcp` with
`Authorization: Bearer <TEST_MCP_TOKEN>` then passes as the first id of `ALLOWED_GITHUB_IDS`, so that the MCP endpoint
can be tried end to end without a GitHub sign-in. To connect a second daemon to it, run `web-fetch-mcp daemon` with
its own `WEB_FETCH_STATE_DIR` (whose `settings.env` names the test domain and the dummy agent token) and its own
`WEB_FETCH_PROFILE_DIR`.

## Building and testing

`cargo test` runs the tests of the daemon and the shared crate, including a real Chrome without a window against pages
served by the test on the loopback address, and the server link against a WebSocket server of the test.
`cargo test -p web-fetch-mcp-server` runs the tests of the MCP server on the host.
`cargo clippy --all-targets -- -D warnings` and
`cargo clippy -p web-fetch-mcp-server --target wasm32-unknown-unknown -- -D warnings` must pass.

## License

Apache 2.0; see `LICENSE`. Third-party code is listed in `THIRD-PARTY-NOTICES.md`.
