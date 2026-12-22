# Aetherpost

An HTTP debugging proxy and API client with a native Wayland interface: one app for what
Charles and Postman do, on one core. See [DESIGN.md](DESIGN.md) for where it is going and
[../GUI.md](../GUI.md) for the look.

## Where it is

Steps 1 to 4 of the plan: a forward proxy with the live list, SSL proxying, the request client, and rules.

- HTTP is read, recorded and passed on (bodies decoded from chunks, kept as the server sent them).
- It starts capturing when it opens, and HTTPS is opened by default (the `…` menu next to the
  rocket turns it off, makes a new certificate, or sets which hosts). The Pause button keeps
  the traffic flowing but stops listing it. The servers' own certificates are not checked.
- The rocket opens a browser through the proxy, in a profile of its own. Chrome, Chromium,
  Brave, Edge and Vivaldi are told to accept the certificate made here, so there is nothing
  to install; Firefox gets the proxy but must import the certificate. Hold the rocket (or
  right-click) to pick another browser. For a browser you start yourself, the ☰ menu has
  "Trust in browsers" (needs `certutil`, package libnss3-tools) and "Trust on this computer…"
  (asks for the password through polkit).
- HTTPS (CONNECT) passes through as a tunnel, with its size and time, when it is switched off:
  the hosts the rules allow are shown a certificate made here and
  their requests are read, recorded and sent on over a new TLS connection. The program must
  trust the root certificate (`aetherpost ca` says where it is and how to install it); a program
  that does not is shown as a row saying so. Rules: only these hosts, never these hosts
  (`example.com`, `*.example.com`, `*`).
- Compressed bodies (gzip, deflate, brotli) are shown decoded, JSON laid out.
- WebSocket upgrades pass through as bytes over plain HTTP (not yet over opened HTTPS).
- The list shows status, method, host, type, size, time and path; the one-field filter
  (`host:`, `method:`, `status:4xx`, `type:json`, `has:error`); double-click or Enter opens an
  exchange with its headers, bodies and timing; Copy and Copy as curl.

- **Rules** (the Rules button, kept in `~/.config/aetherpost/rules.toml`, in force as soon as
  they are changed): match by method, host and path (`*` is any text), then
  *Block* (answer with a status at once), *Map local* (answer from a file, or from a folder by
  path), *Map remote* (send to another server, optionally with a path in front), *Host address*
  (connect to another address; the name is kept), *Set/Remove header* and *Replace in body* on
  the request or the response (a compressed body is decoded first), *Set status*, *Throttle*
  (delay and speed), and *Breakpoint*: the request or the answer is held and a window opens
  to change the method, path or status, headers and body, then Execute or Abort. A change
  that rules made is noted on the exchange ("Rules: ..."), and what is recorded is what was
  sent on. Right-click an exchange for quick rules (breakpoint or block this host, or a rule
  prefilled from the request).
- **Repeat** (right-click): once, or many times with several at once and a pause; the answers
  join the list. **Compare**: select one exchange, right-click another and compare, to see
  what differs in a line diff.
- **Requests** (the second mode, Ctrl+2): collections and environments on the left, the request
  in the middle (method, URL, headers, body, basic or bearer login, follow redirects), the
  answer on the right. `{{name}}` is filled from the chosen environment, or made on the spot
  (`{{$guid}}`, `{{$timestamp}}`, `{{$isoTimestamp}}`, `{{$randomInt}}`); a request with an
  unknown variable is not sent. What is sent is recorded in the same list as what the proxy
  sees (filter `source:sent`), and "Edit and send" turns any captured request into one to edit.
- **Files**: collections are plain TOML in `~/Documents/Aetherpost` (set `workspace` in the
  settings): a folder for each collection and folder, a file for each request, `environments/`
  for environments. A secret variable's value is kept in `~/.config/aetherpost/secrets.toml`
  (mode 0600), not in the files, so they can go in git.

- **Scripts and tests**: each request has a script before it is sent and tests after the answer,
  in JavaScript (embedded QuickJS) with the usual `pm` object: `pm.environment`, `pm.variables`,
  `pm.request`, `pm.response`, `pm.test`, `pm.expect`, `pm.sendRequest`. Results are in the
  answer's Tests tab. Right-click a folder and choose Run all to send everything in it in order.
- **Mock, WebSocket, events**: the Mock button in Capture answers requests from routes or an
  OpenAPI description. In Requests, a `ws://` or `wss://` address connects (a log of messages, and
  a box to send), and Listen opens an address as a stream of server-sent events.
- **OAuth 2.0**: the Auth tab has client credentials, password, and authorization code with PKCE
  (the browser comes back to a port on this computer). A token is asked for when the request is
  sent, kept until it runs out, and refreshed. `aetherpost token request.toml` prints one.
- **Import**: Import in the sidebar takes a curl command, a Postman collection or environment,
  an OpenAPI 3 description (JSON or YAML), or a HAR file (pasted, or as a path).
- **Bodies**: every body can be read as Text (JSON laid out), Hex or, for PNG, JPEG, GIF and WebP, a Picture. *Find* shows the lines of a text body that hold a word, with the word shaded; *Copy* takes the whole body; *Save* puts it, as it is, in your Downloads folder under a name taken from the address, never over a file that is there. XML is laid out like JSON. Protobuf and gRPC bodies are read without their schema, by field number, as `protoc --decode_raw` does. An HTML page has *Preview*, which opens it in your browser from a file, with its pictures and styles fetched from where it came from. Compare (select two rows) shows the bodies side by side as a line diff. The same controls are on the answer in Requests.
- **Editing**: Params edits the address's query as a table, Body has a Form mode (name/value
  table, escaped for you), and Code copies the request as curl, Python, JavaScript, Go or HTTPie.

## Use

    cargo build --release
    aetherpost -s                      # window, listening on 127.0.0.1:8080 at once
    aetherpost proxy 127.0.0.1:9000    # no window: one line for each exchange
    aetherpost proxy --https           # ... opening HTTPS (trust the certificate first)
    aetherpost ca                      # the certificate, and how to trust it
    aetherpost -r request.toml --send  # open a request file in Requests, and send it
    aetherpost run Shop --env Prod     # run a folder with its scripts; exit status 1 on failure
    aetherpost import collection.json  # Postman, HAR, curl (or - for standard input)
    aetherpost code python request.toml
    aetherpost menubar install         # a menu bar item: capture state, start/stop, HTTPS, curl
    aetherpost ctl toggle              # start or stop capturing in the background
    aetherpost mock api.json           # a mock server from an OpenAPI description (or routes.toml)
    aetherpost ws wss://host/socket    # talk to a WebSocket: lines are sent, messages printed
    aetherpost sse https://host/events # listen to server-sent events
    curl -x http://127.0.0.1:8080 http://example.com/

Keys: Enter opens (or sends, in the address), Ctrl+1 Capture, Ctrl+2 Requests, Ctrl+S saves a
request, Ctrl+Enter sends it, Ctrl+L filter, Ctrl+K clear, Escape closes. `AETHERPOST_THEME=light|dark`
overrides the desktop's theme. Wayland only. Settings: `~/.config/aetherpost/config.toml`; the
certificate authority: `~/.config/aetherpost/ca/` (the key is mode 0600).

## License

GPL-2.0-only.
