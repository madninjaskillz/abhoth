# Shared sessions and the phone (D160)

**Names ([NAMES.md](../NAMES.md)):** Sothoth is the router, Nodens the supervisor and Migo the bridge.

The user's decisions (2026-11-29): an Android app, **router only** (no local engines), that
chats with the router's models, does voice and media through the router, shows Sothoth admin and
status, and sees **the same sessions** the user has in the desktop app and the web UI, answering
their questions and approvals. The **web UI host is the session hub** (DeepThought `:8093`, which
also proxies `/sothoth/`, `/comfyui/` and `/nodens/`); it only works while the web UI is up.

## 1. The hub (`orca-webui` `synced.rs`)

Per user, in memory and on disk (`<state>/synced/<user id>/<device>~<session>.json`, the last
snapshot), the sessions devices uploaded. Shapes and paths: `orca_core::sync`.

| | |
|---|---|
| `GET /api/synced/link` | websocket, **a device or user API key only** (a browser session is refused) |
| `GET /api/synced` | the caller's sessions: device, title, model, busy, online, pending counts |
| `GET /api/synced/pending` | pending questions and approvals: `{kind, session, id, title, deviceName}` |
| `GET /api/synced/{key}` | `{session, snapshot, events}` (`key` = `<device id>:<session id>`) |
| `GET /api/synced/{key}/stream` | server-sent events: `snapshot`, `event`, `presence`, `removed`, `reload` |
| `POST /api/synced/{key}/relay` | `{kind: "answer", id, answer}`, `{kind: "permission", id, decision}`, `{kind: "prompt", text}`, `{kind: "cancel"}` |
| `DELETE /api/synced/{key}` | forget a session (an offline device's leftovers) |
| `GET /api/admin/device-keys`, `DELETE …/{id}` | admins: every device key, revoke one |

- **Link protocol** (JSON, `type` tagged): the device says `hello {deviceId, deviceName,
  platform, version}` and gets `welcome {username}`; then `upsert {sid, title, snapshot}` (the
  snapshot the web client reads, `snapshot_json`), `event {sid, event}` (each live event), `remove
  {sid}`. The hub sends `request {req, sid, kind, …}` and the device answers `reply {req, ok,
  error?}`. A relay waits 15 s; a device going offline fails its waiting relays at once.
- **Pending items** come from the last snapshot plus the events after it (`question`,
  `questionResolved`, `permission`, `permissionResolved`); the device uploads a new snapshot at
  every turn end, question, approval, session or engine change, which drops the events it covers
  (at most 5000 kept between snapshots).
- **Security.** Only the same user ever lists, reads, streams, answers or forgets a session;
  admins too see only their own. Cookie requests follow the login middleware (CSRF header and a
  same-site Origin on every POST and DELETE; websockets need the Origin); the link needs a key.
  A link rechecks its key every 20 s: a revoked key or a disabled account closes it. At most 200
  sessions per user, 16 MB per link message. Audit: `synced.link`, `synced.unlink` (why),
  `synced.relay` (session, kind, id, ok; never an answer's or a prompt's text), `synced.forget`.

## 2. Device sign-in: Sign in with Abhoth for devices

The D154 provider gains a built-in **public client**, `abhoth-device`: no secret, PKCE S256 and a
**loopback redirect** only (`http://127.0.0.1|localhost|[::1]:<any port>/sso/device-callback`,
RFC 8252 7.3), so a code can only go back to the device that asked. The consent page names the
device (`device_name` in the query) and asks every time (each sign-in makes a key). Any user may
sign their own device in (the admin rule is for routers' admin pages).

`POST /api/oauth/device-token {code, redirectUri, codeVerifier, deviceName, platform}` (public;
the single-use code and the verifier are the proof; failures count toward the exchange limit)
answers `{key, keyId, username, admin}`: a new **device key**, an `abk_` key of kind `device`
named after the device (note: the platform). It has the owner's rights like a user key, at the
web UI and at Sothoth (introspection treats it as a user key); at most 20 per user. It is listed
with the owner's keys (Account > API keys, revocable there) and for admins under Service keys >
Devices. Audit: `sso.device-key`.

An API key's `GET /api/auth/state` now says signed in (`stage: ok`, the user, `csrf: ""`), so
the web client runs on a key (the phone's proxy adds it).

## 3. The desktop app (`orca-webui` `sync_client.rs`)

Settings > **Shared sessions** (desktop admins): "Sync sessions to `<hub>`", on by default in
router mode when the hub is known; the hub defaults to the router's `keyUrl` origin (the web UI
that issues its keys) and can be set by hand; **Sign in with Abhoth** opens the hub's consent
page in the system browser and comes back to the app's own server
(`http://127.0.0.1:<port>/sso/device-callback`, exempt from the sign-in check: its single-use
state is the proof). Without a device key the router key is tried (a user's own key works at the
hub; a service key does not, and the panel asks to sign in). `<state>/sync.json` (0600) keeps
the setting, the device id and the key; the page never sees the key. A refused key (revoked) is
forgotten and the panel says so.

Every created project session except bench runs is followed: uploaded at connect, its events
streamed. A relayed answer calls the session's own `answer_question`, `resolve_permission`,
`submit_prompt` (source `sync`) or `cancel`, exactly as the window would, and is audited
(`sync.relayed`). Reconnects back off from 2 s to 60 s; `wss://` hubs use rustls with the webpki
roots.

## 4. The web UI

A **Shared** button in the header (when the user has synced sessions; a badge counts what
waits) opens the Shared sessions page (`#shared`, `#shared/<key>`): sessions grouped by device
with an online dot; a session's transcript live (history, streaming text, tool calls), its
pending approvals (Allow, Allow for this session, Deny) and questions (options or an answer of
your own), a prompt box and Stop. It is the same page on the phone. Answers to an offline device
are disabled with a note.

## 5. The phone (`mobile/`, Tauri 2)

The app's window shows **the web UI host's own client** through a local proxy in the app
(`mobile/src-tauri/src/proxy.rs`, axum on `127.0.0.1:<random port>`): every request goes to the
hub with the device key added (and the hub's cookies, Origin and Referer removed), websockets
and server-sent events included. So chat with the router's models, the shared sessions, media
tools and Sothoth admin are the host's pages at phone width, always the host's version.

- **Gate:** a per-launch secret in an HttpOnly cookie (`/local/enter?t=…`); requests without it
  are refused, so other apps on the phone cannot use the proxy.
- **Connect page** (before sign-in): the hub's address and the phone's name, then Sign in with
  Abhoth: the hub's consent page opens in the window and returns to the proxy's callback. The key
  is kept in the app's private data folder (`device.json`). A key the hub refuses signs the app
  out; Sign out revokes it at the hub.
- **Links** to other sites open in the system browser. **Updates:** the app checks the latest
  GitHub release for an `.apk` newer than itself (`/local/update`) and offers it.
- **Build:** `mobile/` is its own Cargo workspace (Tauri stays out of the main lock); the
  `app` feature is the Tauri app, `--no-default-features` builds and tests the proxy alone. CI
  builds the APK on a GitHub-hosted runner (it has the Android SDK and NDK): `tauri android init`,
  cleartext allowed (the window loads `http://127.0.0.1`; home hubs are often plain HTTP), then
  `tauri android build --apk`.

## Not yet (needs the user)

- **Notifications (FCM):** agent questions, tool approvals, Migo Bridge config approvals and
  key requests notify the phone with an id and a short title only (`/api/synced/pending` already
  has that shape); the phone fetches the rest. Needs a Firebase project, `google-services.json`
  and the server credentials as CI secrets.
- **A signed APK** in each release: needs the signing keystore (kept outside the repo, its
  password and the keystore in GitHub Actions secrets).
