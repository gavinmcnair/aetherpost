# Aetherpost: design

One native Wayland app that replaces both **Postman** (API client) and **Charles** (HTTP
debugging proxy). They are the same thing seen from two sides: Postman *makes* requests and
keeps them; Charles *observes* requests and keeps them. So there is one core, one store of
exchanges, and one UI. Look and feel: `../GUI.md`. Accent: violet (the proxy's) for the app;
the client half uses sky for its own icon and tabs only if it helps tell them apart.

References (not vendored, cloned to /tmp): mitmproxy, hudsucker, http-mitm-proxy, pingora
(proxy); bruno, hoppscotch, postman-collection, postman-runtime, newman (client).
Postman and Charles are closed source: their behaviour is copied from their documentation,
not their code.

## Core idea: the exchange

Everything is an **exchange**: request + response (+ timings, TLS info, errors, notes). An
exchange comes from one of three places and is shown, filtered, edited, replayed and exported
the same way:

| Source | Meaning |
|---|---|
| Captured | seen by the proxy |
| Sent | made by the client from a saved request |
| Imported | HAR, Postman collection, curl, ... |

"Capture → Save to collection" and "Open in editor → Send" are the same move in two
directions. That is the product.

## Feature inventory

### Client (Postman)
- Methods incl. custom; URL, query, path variables; headers; bodies: raw (JSON, XML, text),
  form, multipart, urlencoded, binary, GraphQL (with schema introspection), protobuf.
- Auth: basic, bearer, API key, digest, OAuth 1.0 / 2.0 (all flows, token refresh), AWS
  SigV4, NTLM, Hawk, mTLS client certificates.
- Protocols: HTTP/1.1, HTTP/2, HTTP/3 later, WebSocket, Server-Sent Events, gRPC (unary and
  streaming, reflection), later MQTT/Socket.IO.
- Collections: folders, ordering, per-folder auth/headers/scripts, examples (saved responses),
  documentation (markdown) per request.
- Variables: global, collection, environment, local, secrets (kept in the system keyring,
  never in files); `{{name}}` everywhere; dynamic variables (`{{$guid}}`, `{{$timestamp}}`).
- Scripts: pre-request and test scripts. Postman uses JavaScript with `pm.*`; offer the same
  API (embedded JS engine) so existing collections work, and later a Lua/Rhai option.
- Tests and assertions, collection **runner** (iterations, CSV/JSON data files, delays,
  stop on failure), results report; monitors are out (cloud); scheduled runs via CLI/cron.
- Mock servers from examples; request history; cookies jar (view/edit); proxy and TLS
  settings; response viewer (pretty, raw, preview, headers, cookies, timings, size,
  search, JSONPath/XPath filter, save to file, image/PDF/HTML preview).
- Code generation (curl, Rust, Python, JS, Go, ...), import/export: Postman v2.1, OpenAPI /
  Swagger, Insomnia, Bruno, HAR, curl, WSDL later.
- CLI (Newman's job): `aetherpost run collection.json -e env.json --reporters ...`, no window.

### Proxy (Charles)
- Forward proxy (HTTP, HTTPS CONNECT, SOCKS5), system proxy toggle where the desktop has
  one; transparent mode via redirect for devices on the LAN; shows address and QR code for
  phones; reverse proxy mode.
- **SSL proxying**: own root CA generated per install, per-host leaf certificates, an include
  list ("only these hosts") and exclude list; one-click export/install of the CA for system,
  Firefox/Chromium and mobile; clear warnings; pinned hosts shown as such.
- Views: live list (structure tree by host/path, and flat sequence), split detail: request
  and response as headers, query, form, cookies, raw, hex, JSON/XML tree, images, protobuf,
  gRPC, WebSocket frames, SSE events, timing waterfall, TLS details, size and compression.
- Filters: the same one-field syntax as Aetherscan (`host:`, `method:`, `status:`, `type:`,
  `has:error`, `mime:`, size and time ranges), recording include/exclude lists, focus on a host.
- **Breakpoints** on request and/or response by pattern: stop, edit anything, continue,
  abort, or answer with your own response.
- **Rewrite rules**: set/replace/remove headers, bodies, status, host, path, query, regex.
- **Map Local** (serve a file or folder instead), **Map Remote** (send to another host),
  **Block**, **Allow only**, **No caching**, **Black list / White list**, **DNS spoofing**,
  **Host mapping**.
- **Throttling**: bandwidth, latency, packet loss presets (3G, EDGE, ...), per host.
- **Repeat / Repeat advanced** (n times, concurrency, delay), **Compose** (edit a captured
  exchange and send it: this is the bridge into the client), **Diff** two exchanges.
- Sessions: save/open (own format), HAR import/export, export selected as curl/CSV/JSON,
  auto-save, session compare, max-size rolling buffer, record only while on.
- Auto-decode gzip/br/zstd/deflate; chunked; HTTP/2 shown as such; WebSocket and SSE live.
- Capture from specific apps: use cgroup/network-namespace launch (`aetherpost run -- cmd`)
  so one program is proxied without touching the system. (Wayland has no per-app proxy.)

### Shared
- One store: SQLite (or append-only files) of exchanges with body blobs on disk; search all
  history, tag, star, add notes, group into sessions.
- Workspaces as plain files on disk (TOML/JSON, one file per request, git friendly, like
  Bruno); secrets kept out of them.
- Plugins/extension: scripts can also run in the proxy (modify traffic like mitmproxy addons).
- Everything scriptable from the CLI and headless; `--json` output.

## Architecture

Cargo workspace, one binary `aetherpost` with subcommands.

```
aetherpost-core    exchange model, store, filters, variables, import/export, codegen
aetherpost-net     HTTP/1+2 client and server on hyper, rustls, h2; WebSocket; gRPC; certs (rcgen)
aetherpost-proxy   listener, CONNECT/MITM, rules, breakpoints, throttling (uses net)
aetherpost-script  embedded QuickJS (pm.* API), test runner; no node, no external runtime
aetherpost-gui     egui: main window, inspector, editor, dialogs (style.rs from aetherscan)
aetherpost-cli     run, proxy (headless), import, export, codegen
```

Rules: the GUI never blocks on the network (threads + channels, as in Aetherscan); the proxy
and the client share one connection layer, so a replayed request and a live one look the same
on the wire; TLS is rustls with explicit control to send what a test needs, including bad
certificates, on request.

## UI

Same frame as the suite: command bar, table, status bar. One window, three modes in the
command bar as round toggles: **Capture** (the proxy list), **Collections** (sidebar +
editor + response side by side), **History** (everything, searchable). The detail pane is
the same component in all three. A captured exchange opens in the editor with one key.

## Menu bar

The proxy is the part that should always be there, so it gets a menu bar presence; the main
window is opened from it. Shown in the bar: a dot (grey off, violet capturing, amber paused,
red error), request count, live rate. Menu: start/stop capture, pause, system proxy on/off,
SSL proxying for the current host, throttle presets, clear, recent hosts, open window,
"copy last request as curl", quit.

How it runs, from the plugins already installed (`~/Library/aether/config/plugins/`:
battery, bluetooth, volume): a plugin is an executable named `name.<interval>.sh`. The shell
(`aether-shell`) runs it every interval, with `AETHER_COMPACT` and `AETHER_DARK` in the
environment, and reads stdout in the xbar/SwiftBar format: the first line is the bar title
(`text | icon=... level=... popover=...`), then `---`, then one menu item per line
(`Label | shell=cmd param1=... refresh=true`). Items that have no `shell=` are plain text.
The built-in ones are marked `# aether:builtin` and drawn by the shell from system events;
anything else is a polling script like ours.

So the menu bar item is `aetherpost.5s.sh`, a few lines of shell that call
`aetherpost status --menubar` and print the format above; each menu item is
`shell=aetherpost param1=capture param2=toggle refresh=true`. No Rust plugin API is needed.

- Title: `● 128 | icon=...` (colour by state: off, capturing, paused, error); compact mode
  shows only the icon.
- Items: Start/Stop capture, Pause, System proxy on/off, SSL proxying for the current host,
  throttle presets, Clear, last few hosts, Copy last request as curl, Open Aetherpost, Quit.
- Poll interval of 5 s is too slow for a live rate, so show a count only; the window is the
  live view. If a faster item is wanted, the shell would need a push event (ask the shell's
  author), or use `popover=` if it can show a custom one.

The background part (`aetherpost daemon`) owns the proxy and store and exposes a small local
socket; the window, the CLI and `status --menubar` are all clients of it. A first run
installs the plugin script (with a note, and removable) and starts the daemon on demand.

## Status

1. Done: forward proxy, store, live list, filter, detail window, curl copy.
2. Done: SSL proxying (own CA, per-host certificates, include/exclude rules, switch and dialog,
   `aetherpost ca`), content decoding (gzip, deflate, brotli; zstd not yet), JSON layout.
   Not yet: HTTP/2 (ALPN is http/1.1 on both sides), WebSocket inside opened HTTPS,
   reusing upstream connections, pinned-host detection, installing the CA into browsers.

3. Done: the client: request model with variables and environments (secrets kept out of the
   files), collections as TOML files, send through the same connection layer (redirects,
   default headers), Requests mode in the window, edit-and-send from a captured exchange.
   Not yet: query params and form/multipart bodies as tables, OAuth and other auth, scripts,
   tests and the runner, history of requests apart from the list, import (Postman, HAR, curl).

4. Done: rules and breakpoints (block, map local/remote, host address, rewrite headers/body/status,
   throttle, breakpoints with an edit window), repeat (with concurrency), compare (line diff).
   Not yet: rules for opened HTTPS WebSocket frames, rewrite of query/path by regex, a
   rule on a CONNECT other than block and host address, saving a rule set per workspace.

5. Done: scripts (embedded QuickJS, `pm.*` subset: variables, request, response, `pm.test`,
   `pm.expect`, `pm.sendRequest`, `setNextRequest`; ten seconds and 64 MiB at most; no files,
   processes or modules), the runner (window: Run all on a folder; CLI: `aetherpost run`),
   importers (curl, HAR, Postman collection and environment; window and CLI), codegen
   (curl, Python, JavaScript, Go, HTTPie; the Code menu in the editor), OpenAPI 3 import
   (JSON only), a Params table, a Form body table. Not yet: multipart bodies and files, OAuth
   and other auth kinds, YAML specs, CryptoJS/require in scripts.

6. Done so far (command line and window, tested): mock server (`aetherpost mock`, routes in TOML or from an
   OpenAPI description, path parameters, CORS, every request recorded in the store), WebSocket
   client (`aetherpost ws`, RFC 6455 over TCP or TLS, fragments, ping/pong, close), server-sent
   events (`aetherpost sse`, streaming, chunked). In the window: a Mock button (start, stop, routes
   or OpenAPI), `ws://` and `wss://` addresses connect and show a message log with a box to send
   in, and Listen opens the address as an event stream. OAuth 2.0 (client credentials, password, authorization code with PKCE; a token is kept in
   memory and refreshed; Get token in the Auth tab; `aetherpost token`; Postman's OAuth 2.0 imports).
   Not yet: gRPC,
   GraphQL helpers, OAuth flows, WebSocket frames shown for captured traffic inside opened HTTPS.

7. Done: the background part and the menu bar item. `aetherpost daemon` owns the proxy, the
   exchanges, the rules (breakpoints left out) and the HTTPS switch, and answers JSON lines on a
   Unix socket in the runtime folder (mode 0600; a second daemon is refused). `aetherpost ctl`
   (start, stop, toggle, status, clear, https on|off, curl, copy-curl, quit; start and toggle
   start the daemon on demand), `aetherpost status --menubar` prints the xbar-format menu
   (title: dot and count, the dot is marked only for broken connections, compact mode shows the
   dot alone), `aetherpost menubar install|remove` writes or deletes `aetherpost.5s.sh` in
   `~/Library/aether/config/plugins` (never over a file that is not its own). Checked end to end
   in a throwaway home and runtime folder. The window attaches to a running daemon on start (unless
   `--standalone`): it keeps a copy of the daemon's list (changes polled every 0.3 s, exchanges as
   JSON with base64 bodies), and Start/Stop/Clear/HTTPS go to the daemon. Rules and the HTTPS host
   list are not shared yet (the window says so). Not yet:
   system proxy switch, throttle presets and pause in the menu, a faster refresh than 5 s (the
   shell would have to push), a check that the shell really shows the item (not done: the
   shell's own code was not read, only the plugins it ships).

8. Done: the detail pane always shows both sides (request line and headers, status line and headers,
   with "Waiting for the response" or "No response: it failed first" when there is none, tunnels
   included) with Copy headers; multipart/form-data bodies (text and files read at send time, own
   boundary) and GraphQL bodies (query, variables, operation), in the Body tab, the Postman and curl
   -F importers, and the code generators; zstd bodies are decoded; a host whose certificate a program
   refuses passes through unopened for ten minutes (until the HTTPS settings change); rules and the
   HTTPS host list are shared with the background part; OpenAPI as YAML. Not yet: gRPC (needs HTTP/2
   and protobuf), HTTP/2, WebSocket inside opened HTTPS, CryptoJS/require in scripts, token
   persistence, system proxy switch and throttle presets in the menu.

9. Done: WebSocket through the proxy, plain or inside opened HTTPS, with the frames noted (first
   2000, first 8 KiB of each, both ways) and listed under Messages in the detail pane; they travel
   to a window attached to the background part.

## Order of work

1. core + net: exchange model, forward proxy with plain HTTP, store, table GUI.
2. HTTPS: CA, MITM, SSL include/exclude, HTTP/2, content decoding, detail views.
3. Client: editor, send, variables, environments, collections on disk, history.
4. Rules: breakpoints, rewrite, map local/remote, block, throttle, repeat, compose.
5. Scripts and runner, Postman/HAR/OpenAPI import, codegen, CLI.
6. WebSocket, SSE, gRPC, GraphQL, OAuth flows, mock servers.
7. Daemon split and menu bar item.

## Decisions

- **Scripts run in embedded QuickJS** (the `rquickjs` crate, bundled C source, no runtime
  to install), so the app stays one native binary. Scripts run on a worker thread with a time
  and memory limit, and only see `pm.*`: no file or network access beyond `pm.sendRequest`.
  Full `pm.*` compatibility is a long tail; start with variables, request/response, tests,
  `expect` (chai-style) and `sendRequest`, and grow by importing real collections.

## Open questions

- Menu bar: is polling every few seconds enough, or can `aether-shell` take pushed updates
  or a custom `popover=` for a live request rate?
- Postman cloud features (sync, teams, monitors, API network) are out of scope: confirm.
- Name of the app is Aetherpost; the two halves in the UI: "Capture" and "Requests"?

## Step 10: it just works

- Capture starts when the window opens; HTTPS is open by default (`https_chosen` in the config
  records that the user decided otherwise); the authority is made at the first need.
- Pause (not Stop) keeps the proxy listening and stops listing (`Store::capture`).
- Servers' certificates are accepted whatever they are (`Tls::lenient`): the traffic is the point.
- The rocket (`browser.rs`) starts Chromium browsers with `--ignore-certificate-errors-spki-list`
  (the SHA-256 of the authority's public key), so nothing is installed. Chrome's own services
  pin certificates and refuse ours: those rows are quiet tunnels with the reason, not errors,
  and the "trust it" banner shows only when nothing at all has been opened.
- A busy port means another free one, said in the status bar.
- Tested with real headless Chrome (`proxy::tests::real_chrome_*`, skipped without Chrome).
