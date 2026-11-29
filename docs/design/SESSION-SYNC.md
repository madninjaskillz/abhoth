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
and server-sent events included. The client is always the host's version; in the app it shows
its **phone layout** (below).

- **Gate:** a per-launch secret in an HttpOnly cookie (`/local/enter?t=…`); requests without it
  are refused, so other apps on the phone cannot use the proxy.
- **Connect page** (before sign-in): the hub's address and the phone's name, then Sign in with
  Abhoth: the hub's consent page opens in the window and returns to the proxy's callback. The key
  is kept in the app's private data folder (`device.json`). A key the hub refuses signs the app
  out; Sign out revokes it at the hub.
- **Links** to other sites open in the system browser. **Updates:** the app checks the latest
  GitHub release for the signed `abhoth-<v>-android-arm64.apk` newer than itself
  (`/local/update`): a prompt above the bottom bar once per start, and Check for updates in the
  account sheet.
- **Hub unreachable:** a page load the hub does not answer gets the proxy's offline page (it
  tries again every 10 s, or signs out to pick another host); inside the app a banner says it
  is reconnecting. **Key revoked:** the hub's "Not a valid API key" signs the app out and a page
  load goes to the connect page.

### 5.1 The phone layout (`client/src/features/mobile`)

The client shows `MobileApp` instead of the desktop layout when `window.abhothApp` is set (the
app's init script) or with `?mobile=1` in a browser (remembered; `?mobile=0` undoes it).

- **Bottom bar:** Chat (a project's chat with its engine picker; the project picked at the
  top), Shared (the shared sessions with their inline answers and approvals; a waiting badge),
  Voice and Media (when a router is linked) and, for admins, Sothoth. Screens stay mounted once
  shown; one that fails shows its error in place. Touch targets are 44 px or more.
- **Back button:** tabs and overlays go through the history (`nav.ts`): back closes a viewer or
  sheet, then returns to Chat, then leaves the app. `#shared/<key>` (a notification) opens Shared.
- **System bars:** the Android side pads the webview by the status bar, the navigation bar, a
  cutout and the keyboard (`AbhothBridge.kt`), on the app's dark background.
- **Voice:** push to talk (hold, or tap to start and stop) in the chat's composer and on the
  Voice screen, which talks to a router chat model and speaks the answer; **talk mode** listens
  again after each answer, a pause ending each turn. The microphone gives 16 kHz mono WAV (what
  the router's whisper takes); Android asks for the microphone on first use (`RECORD_AUDIO`).
  Speech plays through the media output, so a Bluetooth headset or headphones get it.
- **Media:** an image, music or a video from the router; each result is kept in the app's files
  (`/local/media`, `mobile/src-tauri/src/media.rs`, newest 300) and opens fullscreen with Share
  (Android's share sheet, through a FileProvider) and Save (the gallery: Pictures, Music or
  Movies / Abhoth, Android 10+). No video engine yet shows as such.
- **Sothoth:** Servers (the supervisor's Glance feed, when configured), Sothoth (the router's
  state, cards and engines), Jobs (jobs, audit, leases) and Approvals (key requests).
- **The router's API for the phone:** `/api/router/v1/*` on the hub (`router_user.rs`) passes a
  short list of the router's routes (models, chat, speech, transcription, music, images, video)
  with **the caller's own key**, for API-key callers only; the router checks the key with the hub
  as for any app. POSTs are audited (`router.media`), never their content.
- **Screens:** the Android workflow's `screens` input runs the app on the emulator against a
  fixture hub (`synced.rs` `phone_fixture`) and keeps a screenshot of every screen.
- **Build:** `mobile/` is its own Cargo workspace (Tauri stays out of the main lock); the
  `app` feature is the Tauri app, `--no-default-features` builds and tests the proxy alone. CI
  builds the APK on a GitHub-hosted runner (it has the Android SDK and NDK): `tauri android init`,
  cleartext allowed (the window loads `http://127.0.0.1`; home hubs are often plain HTTP), then
  `tauri android build --apk`.

## 6. Notifications (FCM) and machine changes

**Push** (`orca-webui` `push.rs`): Firebase Cloud Messaging, HTTP v1, with a service account
(RS256 JWT signed with rustls' aws-lc provider, no extra crates). **Off** unless the JSON exists
at `$ABHOTH_FCM_CREDENTIALS` (checked again every minute, so it lights up without a restart;
`GET /api/push/status` says `enabled` and any problem with the file).

- The phone registers its FCM token with its device key: `POST /api/push/register {token,
  platform}` (a browser session or the launch token is refused), `DELETE` to stop. Kept in
  `<state>/push.json` (0600) by key: a revoked key's phone is skipped and forgotten; at most 20
  per user; a token FCM says is gone is dropped.
- What is sent is FCM **data** only: `{kind, id, session, title, device}` with a generic title
  ("A question is waiting", "An approval is waiting", "A config change is waiting", "A client
  asks for a key"), never the question, the tool, the change or the session's title. Each item
  once per user until it is resolved.
- Kinds and who hears: `question` and `permission` (a synced session's: its owner),
  `config` (a Migo Bridge change waiting on the owner's desktop), `keyRequest` (a client asks
  Sothoth for a key: every admin).

**Machine changes:** the desktop's link also reports its machine's remote changes waiting for
approval (`machine {pending: [{id, title}]}`, looked at every 5 s), which join the user's
pending items (kind `config`, `session` = the device id); `POST
/api/synced/devices/{device}/config/{id} {approve}` relays the decision (`request {kind:
"config", id, approve}`, empty `sid`) to the desktop's own machine handler
(`/api/machine/pending/{id}`), audited (`synced.config`, `sync.relayed`).

**Android side** (`mobile/android/`): `patch.py` adds the FCM service, the notification actions
and the start-up call (channel, the Android 13 permission, the token) to the generated project.
The notification's actions answer the hub directly with the device key (Allow / Deny,
Answer with a reply box, Approve / Reject, key requests Approve / Deny). The token reaches the
Rust side through `files/fcm-token`, which registers it at the hub
(`proxy.rs` `push_loop`); `files/abhoth-device-dir` tells the Kotlin side where `device.json`
is. CI uses the project's `google-services.json` from the `GOOGLE_SERVICES_JSON` secret
(base64), or a placeholder that builds the same code and never receives.

**Release APK:** each `abhoth-v*` tag builds the release APK (arm64), signs it with the release
key (GitHub secrets `ANDROID_KEYSTORE_B64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_PASSWORD`;
RSA 4096, alias `abhoth`; the offline backup is the owner's) and attaches
it to the release as `abhoth-<version>-android-arm64.apk`, which the app's update check
prefers.

**Turning notifications on (once):** the Firebase project's `google-services.json` as the
`GOOGLE_SERVICES_JSON` secret (base64) for the APK; its service account's JSON on the web UI host
(DeepThought: `/mnt/Storage/ai/orca/secrets/firebase/service-account.json`, 0600, owner 568,
mounted read-only with `ABHOTH_FCM_CREDENTIALS` pointing at it).

## Not yet

- Notifications go live when the Firebase project's files arrive (section 6, "Turning
  notifications on").
