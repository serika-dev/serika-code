# Remote sessions

Follow and drive a Serika Code chat on your PC from serika.dev, in a browser on another computer or
on a phone, signed in to the same account. It is off until you turn it on in Settings › Remote.

## How it connects

```
Serika Code (PC) ──WebSocket, outbound──▶ serika.dev relay ◀──HTTP + SSE── chat-web (browser, phone)
```

- The app opens `wss://api.serika.dev/api/code/remote/desktop` with its serika.dev session
  (`x-auth-token`) and a device id (`x-serika-device`, made once and kept in `remote.json`). No port
  opens on the PC.
- The relay (`routes/codeRemote.js` in the backend) routes only within one account. It keeps
  nothing on disk: in memory it holds what each PC shares and the events of each shared chat's
  current turn, so a browser that opens mid-run sees it.
- chat-web uses plain HTTP, like the rest of the site:
  - `GET /api/code/remote/devices`: your PCs online now.
  - `GET /api/code/remote/stream?device=&session=`: Server-Sent Events. You get the device list,
    and, with `device` and `session`, that chat's current turn and then its live events. A stream
    like that counts as one viewer.
  - `POST /api/code/remote/devices/:id/command`: one command, answered by the PC.

## Protocol (v1, JSON text frames)

PC → relay:

| type | fields |
| --- | --- |
| `hello` | `deviceId, name, platform, version, allowStart, projects, sessions` |
| `projects` | `projects: [{path, name}]` |
| `sessions` | `sessions: [{id, title, project, running, waiting, updatedAt}]` (shared chats only) |
| `event` | `sessionId, event` (one chat event, see below) |
| `reply` | `reqId, ok, result \| error` |
| `ping` | |

Relay → PC: `command {reqId, kind, ...}`, `viewers {sessions: {id: n}, total}`, `pong`.

Commands:

| kind | params | result |
| --- | --- | --- |
| `open` | `sessionId` | `{session, messages, running, runId, approvals}` |
| `send` | `sessionId, prompt, model?` | `{runId}` |
| `approve` | `approvalId, allow` | `{resolved}` |
| `stop` | `sessionId` | `{stopped}` |
| `pilotStop` | | `{stopped}` |
| `start` | `project, prompt, model?` | `{runId, sessionId}` |
| `continue` | `chatId, project` | `{sessionId}` |

These chat events leave the PC: `prompt`, `started`, `status`, `chunk`, `reasoning`, `reset`,
`tool`, `toolOutput`, `approval`, `approvalResolved`, `diff`, `subagent`, `handoff`,
`completed`, `failed` and `cancelled`.

Size limits:

- Tool output: the last 4 KB.
- Diffs and tool arguments: the first 16 KB and 4 KB.

Serika Pilot sends only its approvals (`pilot` with `kind: approval | approvalDone`).

Browser frames, screenshots, usage and the run list stay on the PC.

## What the PC enforces

The relay is not trusted. `serika_runtime::remote` and `serika-cli/src/ipc/remote.rs` check every
command against the app's own state:

- `open`, `send` and `stop` work only on chats that are shared: shared by hand, or by "Share new
  chats automatically". A chat unshared by hand stays unshared.
- `approve` works only for approvals the app showed in a shared chat, or Pilot's while a shared chat
  runs it. Pilot's first "Allow Serika to control your computer?" can only be allowed at the PC.
  The web may decline it.
- `start` and `continue` need "Let serika.dev start chats on this PC" and a folder the app already
  knows. `continue` fetches the serika.dev chat with the PC's own sign-in.
- Messages are capped at 32,000 characters. Ids must be plain ids.

## Disconnects

- The PC pings every 25 seconds. It treats 80 seconds of silence as a drop.
- It reconnects after 1 s, then backs off, doubling up to 30 s.
- On reconnect it sends `hello` again, then re-sends approvals still waiting.
- Chats keep running on the PC while it is offline.
- A refused session token is refreshed once. After that the app shows "Sign in again".
- Signing out, or turning remote access off, closes the socket at once.

## Testing

- `cargo test -p serika-runtime remote::`: settings, command parsing, the approval gate, what
  leaves the PC, and folder matching.
- In the backend: `bun test test/codeRemote.test.js`. It covers the relay: auth, accounts kept
  apart, replay, viewers, commands and dropping a PC.
- `scripts/remote-e2e.js` runs the real relay code (auth stubbed) against the real `serika ipc` over
  a real WebSocket. It covers connect, continue, open, a streamed reply reaching the browser,
  unshare, reconnect after a drop, and turning remote access off:

  ```
  cd <backend checkout>
  bun <this repo>/scripts/remote-e2e.js "$(pwd)" <this repo>/target/debug/serika.exe
  ```
