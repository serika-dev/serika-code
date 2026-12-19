# Changelog

All notable changes to Serika Code are documented in this file.

## [Unreleased]

### Added
- **Antigravity**, Google's coding agent, on your own Google sign-in, next to Claude Code and
  Codex. Install the `agy` CLI and sign in once; Settings › Providers then shows your plan and
  your Gemini and Claude/GPT limits (5-hour and weekly), and the model picker lists Antigravity's
  models (Gemini Neon, Carbon, Helium and Hydrogen, the Orchestrators, Claude Opus and Sonnet) with
  their thinking levels. Serika drives `agy acp` (the Agent Client Protocol, as T3 Code does), so
  Antigravity answers as Serika (with your chat's character, if any), gets Serika's browser,
  Pilot and your connectors for that chat only, and asks you in Serika before a command or other
  change your permission mode does not allow by itself: Standard lets it edit files and asks
  before commands, Read-only refuses changes, Full access lets it run, and deleting always asks.
  Chats resume Antigravity's own session; when that cannot be resumed it gets the whole
  conversation instead.
- **Characters from serika.dev.** A new Character pill in the message box gives the agent a
  serika.dev character to play in a chat. Search your own characters, your favourites and public
  ones, or pick "None (Serika)". The agent then talks with that character's name, personality and
  tone, and its avatar and name sit on the agent's replies. It is still the same agent: tool rules,
  safety rules, your permission mode and Pilot's rules come first, code and commands stay plain,
  and asked which model it runs on it says so truthfully. Each chat keeps its own character
  (forks too), and new chats start with the one you picked last. This works with Serika's own
  models, Claude Code and Codex alike. When spoken replies are on and the character has a
  serika.dev voice, the replies use that voice. Public characters marked NSFW are not listed.
- **Connectors** (Settings › Connectors, which replaces "MCP servers"). A gallery of ready apps as
  remote MCP servers. Notion, Linear, Figma, Atlassian, Sentry, Vercel, Supabase, Cloudflare,
  Stripe, Hugging Face, Canva and Zapier sign in in your browser with one click. Gmail, Google
  Calendar, Google Drive, Slack, Asana and Box sign in only apps registered with them, so they
  take the client ID (and secret) of an OAuth app you create, with the redirect address
  `http://127.0.0.1:33418/callback`. GitHub takes a personal access token. Each
  connector and server can be switched on or off, lists its tools with a switch per tool, shows
  its status or error, and can be reconnected, signed out or removed.
- **OAuth for remote MCP servers**, as the MCP authorization spec describes: discovery from the
  401 challenge or the well-known protected-resource and authorization-server metadata, dynamic
  client registration (or a client ID you give), PKCE with a loopback callback, the resource
  indicator, and token refresh, including after a server rejects an expired token mid-chat.
  Access and refresh tokens, client secrets and header values live in the system credential
  store; they are never written to a file, logged or shown in the app.
- **Add a custom MCP server**: a remote address with OAuth, a header, or nothing; or a local
  command with environment variables.
- **Import from other apps**: Serika lists the MCP servers set up in Claude Desktop, Claude Code,
  Cursor, VS Code, Windsurf and Codex (and the project's `.mcp.json`, `.cursor/mcp.json` and
  `.vscode/mcp.json`), and copies only the ones you pick. Literal tokens in headers move to the
  credential store; `${VAR}` references stay references.
- Connectors work in every route. Claude Code and Codex chats reach them through Serika's local
  MCP endpoint, one server per connector and per chat, so tokens never go into their config
  files and switched-off tools stay hidden.
- **Remote sessions (opt-in).** Follow and drive a chat running on your PC from serika.dev on
  another computer or a phone, signed in to the same account. Turn it on in Settings › Remote.
  Then share a chat from its header or menu, or share every new chat automatically.
  - The app connects out to serika.dev, so no port opens on the PC.
  - The web sees the shared chat's messages, tool runs, file changes and approvals. It can answer
    approvals, send a message, and stop the chat or Serika Pilot.
  - Letting Serika control the computer the first time can only be allowed at the PC.
    Screenshots and the browser panel never leave the PC.
  - Shared chats carry a Shared tag (with how many are watching) and a mark in the sidebar.
  - If the connection drops, the app reconnects on its own, and approvals still waiting are shown
    again. Turning remote access off disconnects at once.
- **Chats between serika.dev and Serika Code.** With "Let serika.dev start chats on this PC" on,
  you can start a Serika Code chat from serika.dev in a project folder the app already knows.
  You can also continue a serika.dev conversation in Serika Code: its messages are copied into a
  new chat in the folder you pick. This needs the `/api/code/remote` relay on serika.dev and the
  Serika Code pages in chat-web.
- **"Hey Serika."** An opt-in wake word (Settings › Voice). While it is on, the microphone stays
  open, but speech is recognised on this computer and nothing is shown, kept or sent until
  Serika hears her name. Say "Hey Serika, open my downloads folder" and Pilot turns on and does it;
  questions go to the chat. "Hey Serika" on its own waits a few seconds for the request, and
  after a spoken reply a follow-up needs no name. It is light on the processor: the speech model
  runs only while someone is talking. A dot on the microphone button shows it is listening.
- **Spoken replies.** Serika can read her answers aloud, a sentence at a time as they stream in,
  without code blocks, links or Markdown marks. It uses Fish Audio when available, otherwise this
  computer's own voice (SAPI on Windows, `say` on macOS, speech-dispatcher or eSpeak on Linux).
  You can pick the voice, preview it and turn it on or off in Settings › Voice. She stops when you
  start talking, use push to talk, say "Hey Serika", or press Stop. Her own voice coming back
  through the microphone is recognised as hers and not sent.
- **Fish Audio calls (opt-in, cloud audio).** In Settings › Voice, "When you talk: Fish Audio
  call" turns the microphone button into a phone call to Serika over Fish Audio's full-duplex
  Duplex API (live-3). Fish detects when you have finished, Serika's own agent writes the reply,
  and Fish speaks it and stops the moment you talk over her. The call hangs up after five quiet
  minutes. The local engine stays the default.
- Fish Audio comes with Serika+, with no key needed. It is billed against your plan's allowance
  through serika.dev's new `/api/code/voice` endpoints. You can also paste your own Fish Audio API
  key, which is used first. The key is kept in the system credential store, never shown again,
  and never logged. Settings links to Fish Audio to get one.
- The voice picker offers Fish Audio's voices, your own serika.dev voices and public ones, and any
  pasted Fish voice ID. When none is picked here, the voice you chose on serika.dev is used.
- **Keep running in the background** (Settings › Voice). Closing the window keeps Serika running, so
  "Hey Serika", calls and spoken replies still work. On Windows she sits in the notification area: the
  tooltip says when the microphone listens, click to open, and right-click to turn "Hey Serika" on or off
  or quit. On other systems the window is minimized. Starting Serika Code again brings the running copy back.
- `serika voice say TEXT [--fish]`, `serika voice fish-key` (reads the key from stdin) and
  `serika voice listen --wake`.

- **Pilot drawings stay on the screen** after the chat's turn ends, so you can follow a lesson at
  your own pace. The Pilot bar shows "Clear drawings" while any are up; the agent can also replace
  or clear them, and a later run is told they are still there.
- **Pause and Resume at any time.** The Pilot bar has a Pause button while Pilot works; nothing
  looks at or touches the screen until you press Resume. The agent can hand over too, with the
  new `computer_pause` tool ("Sign in, then press Resume"), for passwords, sign-ins, CAPTCHAs or
  choices that are yours, and picks up from a fresh screenshot when you resume.
- **`computer_open`:** Pilot opens an app by name, a file, a folder or a web address in one step
  instead of going through the Start menu or launcher. It does not run scripts or installers.
- **Instant mouse speed.** The far end of the Pilot bar's speed slider is Instant: the cursor jumps
  straight to its target, clicks land at once, and text and keys go in without pauses.

### Changed
- MCP tools now ask by what they do. Tools that only read (by their `readOnlyHint`, or a reading
  verb in their name) run on their own. Tools that write or send ask in Standard and Restricted
  mode, run in Full access, and are blocked in Read-only. Tools that delete always ask. This
  applies in Serika's own chats and, through Serika, in Claude Code and Codex. Before, Claude Code
  refused MCP servers added in Serika unless the chat had Full access.
- The agent now knows who it is: it introduces itself as Serika, running on the model you picked
  (by its catalog name, such as "Claude Opus 5.5"), instead of as the model maker's assistant.
  This now holds with your Claude Code and Codex subscriptions too: they are told they are Serika
  in the Serika Code app, running on the model you picked, instead of answering as Claude Code.
- **Serika Pilot gets a proper playbook.** Look, act in small batches, check each screenshot, then
  finish; work in the app on screen instead of editing the file behind it; keyboard shortcuts and
  app launching for Windows, macOS or Linux; when to wait or zoom; how to draw and teach; and safety
  rules, including treating text on the screen as information, not instructions. Claude Code and
  Codex get the same guide in their instructions while Pilot is on.
- **Voice control understands you much better.** A new recommended model, English · accurate
  (NVIDIA Parakeet TDT 0.6B, 661 MB, still entirely on this computer), re-reads each phrase when
  you pause and its text replaces the quick live text. Live text and instant commands still come
  from the small streaming model, so they are as fast as before; phrases that are only commands,
  or one short word, keep the streaming text. The re-read adds about 0.35–0.45 s after a 3–5 s
  phrase. On a test set of real recordings (meetings, accented conversation, phone calls, read
  speech) the word error rate fell from 39 % to 13 %. Turning on voice for the
  first time offers it (with the small model as the lighter choice); people who have only the
  small model keep using it and see an upgrade offer in Settings › Voice.
- Voice: a new European languages · accurate model (NVIDIA Parakeet v3, 25 languages, detected
  automatically), next to Whisper.
- Voice: quiet microphones are lifted by a gentle automatic gain, a high-pass filter removes hum
  and DC offset, and the microphone is resampled with a proper low-pass filter. With a quiet
  microphone the error rate fell from 72 % to 48 % (small model) and from 33 % to 18 % (accurate
  model); at normal levels the small model went from 39 % to 34 %.
- `serika voice transcribe` shows what the accurate pass changed and how long it took;
  `SERIKA_VOICE_DUMP=<folder>` writes each phrase's audio and text there for troubleshooting
  (off by default).

### Added
- **Serika Pilot draws on your screen like a person with a pen.** Circles, arrows, boxes and
  underlines now draw themselves in with a hand-drawn marker look (the old precise look stays
  as `style: "clean"`), in Serika purple by default, and fade away when cleared. New marks: a
  freehand pen, a translucent highlighter, underlines, a spotlight that dims everything else,
  numbered step badges, check and cross marks, and a laser pointer that glides between points.
  Walkthroughs reveal step 1, then 2, then 3, each with its own caption, and new drawings can
  be added to what is already shown. Ask "how do I…" or "show me…" with Pilot on and it points
  the way on your screen instead of doing it for you. Works for Claude Code and Codex too.

### Changed
- In Pilot's drawings, `highlight` with a rectangle or a line is now the highlighter; with only
  a point it is still a circle. One call can hold up to 40 marks (was 16).

## [0.2.5] - 2026-12-15

### Changed
- Serika Pilot has a new mark: Serika purple with a white cursor (pause bars while you have
  control), and its buttons show a cursor instead of a monitor.
- Turning on Serika Pilot the first time explains that it uses much more of your allowance
  (a screenshot after almost every step) and gives tips to keep it lower; "Don't show this
  again" remembers your answer.
- **Serika Pilot is much quicker.** A step's own work (moving, clicking, waiting for the screen,
  capturing it) takes about half as long as before; several actions in one reply (click a field,
  type, press Enter) run back to back with one screenshot after the last; a Pilot action starts
  the moment the model has written it, while the rest of the reply still streams; it waits for
  the screen to stop changing instead of a fixed pause; and on a Serika server that supports it
  the screenshot goes with the message instead of being uploaded first. The model is told what
  changed on the screen since its last look, and the Pilot bar shows how long each step took.

### Added
- **Voice control, on this computer.** Click the mic in the message box or the Pilot bar, or
  hold Ctrl+Space (⌥ Space on macOS; F8/F9 in Settings). A quick tap keeps listening hands-free.
  Speech becomes text with a local model (sherpa-onnx, downloaded once after you agree: about
  81 MB for English, 169 MB for 99 languages, checked against fixed checksums and deletable in
  Settings › Voice). Audio stays in memory and is never recorded or sent anywhere. A level meter
  and the words appear while you talk. With Pilot on, it starts working after your first pause
  while you keep talking, later phrases redirect it, and "stop" stops it. In a chat the text
  goes into the message box, or is sent when you stop talking if you turn that on ("send it"
  sends it). **Instant commands** react without the model: "right", "left", "up", "down",
  "jump", "hold left" … "stop", "click", "right click", "double click", "scroll up/down",
  "enter", "escape", "tab", "press control s", "type …", with repeats like "right right right".
  Edit the words, the keys, tap or hold, and per-app profiles in Settings › Voice; **game mode**
  treats every word as a command and fires it the moment it is heard. `serika voice` does the
  same from the terminal (install, devices, mic-test, transcribe, listen).
- **Serika Pilot: let a chat control your computer.** Turn on "Control computer" in the
  message box (or Ctrl/⌘ Shift P, or the command palette) and the agent sees your screen and
  uses the mouse and keyboard to do the task: it clicks, types, scrolls and drags while a soft
  glow marks the screen, a ring shows where it is about to click, and a floating Pilot bar
  says what it is doing ("Clicking Save…"), with Stop, a mouse-speed slider and a box to
  redirect it mid-task. It can also draw on the screen (circles, arrows, boxes, notes and a
  caption) to show you how to do something. It asks before it starts, and asks you to review
  before sending a message, submitting, buying or permanently deleting anything (Allow is held
  for three seconds). You always win: moving the mouse or typing pauses it, Esc twice or the
  shortcut stops it. Read-only mode can only look and point. Works with Serika models and with
  your Claude Code and Codex subscriptions (over Serika's MCP server). Screenshots stay in
  memory and only the newest one is sent to the model. Windows, macOS (needs Screen Recording
  and Accessibility, which Pilot helps you turn on) and Linux on X11; on Wayland Pilot can only
  look (with grim) and says so.
- **Threads work like an inbox.** Settle a thread when you are done with it (✓ on the row,
  in the header, or Ctrl/⌘ E): it moves to a "settled" shelf under its project and the next
  thread that needs you opens. Your next message in it brings it back. Pin threads to the
  top, snooze one until later (1 or 3 hours, this evening, tomorrow 9:00, next week), and see
  a dot on threads with a reply you have not read yet, also after a restart. A running or
  waiting thread always shows, snoozed or not.
- **Search inside chats.** The sidebar search finds chats by what was said in them, not only
  by title, and shows a line of where it matched.
- **Move a chat to another folder** from its menu ("Move to…"); its next messages run there.
- **Undo.** Deleting or settling a chat shows a toast with Undo (or Ctrl/⌘ Z) for a few
  seconds. Delete no longer asks first.
- **Folders:** pin a folder to the top of the sidebar, and give it a name of your own there
  (the folder on disk keeps its name).
- **Arrange folders your way.** Drag a folder up or down in the sidebar (the others slide
  aside) and it stays there, also after a restart; drag it into or out of the Pinned group to
  pin or unpin it. Move up / Move down in its menu (or Ctrl/⌘ ↑/↓) does the same from the
  keyboard, and "Reset folder order" in the sort menu hands the order back to the sort. A new
  folder shows on top. Drag a chat onto a folder to move it there.
- **A better sidebar.** Filters under the search (All, Unread, Running, Pinned, with counts);
  keyboard use once the list has focus (↑/↓, Enter, ←/→ to fold, E to settle, F2 to rename,
  Delete); right-click any chat or folder for its menu; folded folders stay folded after a
  restart, with Collapse all / Expand all next to the heading; folder headings show their
  chat count, what is running or waiting, unread replies when folded, and a "+" for a new
  chat there; a missing folder offers Locate, Check again and Remove right under its name;
  "Show fewer" after "Show more"; clearer empty, loading and no-match states; rows slide
  instead of jumping, and long lists of chats stay quick.

### Fixed
- The send and stop button no longer slides half out of the message box at medium widths:
  the buttons in the box switch to icons whenever their labels would not fit.
- The side panel starts at the top of the window like the sidebar, instead of under an
  empty band, and its buttons stay clear of the window's own buttons.

## [0.2.4] - 2026-12-14

### Added
- **Serika Code for macOS.** A universal (Apple silicon and Intel) app in a `.dmg`, with a
  native window frame, menu bar and ⌘ shortcuts. It is not notarized yet: the first time,
  right-click the app and choose Open. `install.sh` offers to install it.
- **A better browser.** Sharp on high-DPI and Retina screens, and clicks, typing and
  scrolling answer at once (typing fast no longer scrambles text; switching tabs takes
  ~35 ms instead of ~1.2 s). A tab strip with icons, a security badge, a loading bar,
  stop/reload, "Serika is browsing" while the agent drives it, and ⌘/Ctrl L, R, T, W
  shortcuts. `localhost:3000` opens your dev server instead of searching for it. It finds
  Chrome, Edge, Chromium, Brave and Vivaldi in more places (Snap, Flatpak, per-user
  installs, Beta/Canary), and when none is installed it says how to get one; Settings ›
  Browser lists the browsers found.
- **Background commands.** Dev servers, watchers and log tails (`npm run dev`, `vite`,
  `uvicorn`, `flask run`, `python -m http.server`, `cargo watch`, `docker compose up`…) start
  in the background on their own, and the agent gets their first output and an id such as
  `bg1`. A command still running at its time limit moves to the background instead of being
  killed. `command_output` reads new output (and can wait for more, or list what is running)
  and `command_stop` ends one. They keep running between messages and stop when the app or
  the CLI exits.
- Several reads, searches and git or web lookups in one reply run at the same time.
- `replace_in_file` takes several edits at once (all or nothing), ignores CRLF and
  trailing-space differences, and when the text is not found shows the closest lines with
  line numbers so the model can correct itself.

### Fixed
- The browser kept showing an old picture whenever Serika Code was not the active window,
  so clicks seemed to do nothing.
- Linux and macOS: `install.sh` works on macOS again; the app started from Finder finds
  Homebrew, Node and Cargo; Stop ends the whole process group; the terminal starts a login
  shell; sign-in works without a system keyring (a private file is used, with a warning);
  `serika desktop` finds the installed app; self-update replaces an AppImage in place and
  opens the download page for the macOS app and the .deb; code uses a monospace font that
  exists on each system.
- The chat title no longer runs into the model name when a side panel is open.
- Every enabled Serika model is offered, including ones limited to serika.dev (GPT Astra
  6.3 was missing). Model search matches each word anywhere and ignores punctuation
  ("astra 6.3", "gpt astra"), and "No models match" is no longer cut off.
- Model changes made on Serika (new, removed or renamed models) show up without restarting
  the app. The list is fetched again when the model picker opens, when the window comes back
  to the front, and every few minutes; before, it was only loaded once at start.
- Stopping a command (or exiting) ends the programs it started too. A dev server used to keep
  running after Stop. On Windows every command also runs in a job object, so nothing it
  started outlives Serika even after a crash.
- Long command output keeps its start and its end; the end (errors, test summaries) used to be
  cut off.
- The tool instructions no longer use a fishing game as their example.

## [0.2.3] - 2026-12-14

### Added
- **Project picker.** Adding or opening a project opens an in-app picker instead of the
  system folder dialog: search with the keyboard, recent projects with their branch and when
  you last used them, git repositories found on this computer that are not projects yet,
  **New folder** (optionally a git repository) and **Clone** with git's progress, Stop and
  Hide. A pasted git URL offers to clone it. A missing folder can be located from there.
- **A new splash.** The app starts with its logo, shows what it is loading if that takes a
  moment, and cross-fades into the login page or the app. If the background agent cannot
  start, a card explains it, shows the details to copy, and **Try again** restarts it.

### Changed
- **The `serika` command line is rebuilt.** It draws inline so your scrollback stays, with a
  header (model, account, folder, branch), a multi-line prompt with history, `/` commands and
  `@` file completion, replies rendered as Markdown with highlighted code as they stream,
  thinking as one line, each tool as one live line with a diff or output tail, inline
  approvals (y / a for the session / n), Esc to interrupt, queued messages while a reply
  streams, and a status footer. Piped or `NO_COLOR` output is plain text.
- **Serika models call tools natively.** The app sends its tools (files, shell, git, web
  search, browser, sub-agents, skills, MCP) with each request, and the Serika API now streams
  a model's tool calls back instead of dropping them. Gemini, GPT and DeepSeek models call
  tools the way they were trained to; before, such a call reached the app as an empty reply
  and the turn ended. Open-ended requests ("make a simple game about fishing") are built
  with sensible defaults instead of a round of questions. `SERIKA_TRACE_STREAM=1` saves the
  raw reply stream to a file for debugging.
- **Serika models use tools reliably.** Tools are now called with tags such as
  `<tool name="write_file">` with `<path>` and `<content>`, and file text goes in as it is,
  without JSON escaping. The other tag styles models are trained on, and the old JSON blocks,
  still work. The instructions no longer tell models to open with a `<think>` block: small
  models wrote one and stopped. A reply that only plans is sent back with the exact call it
  meant to make, up to three times. History keeps earlier calls in that form, so the model
  copies them instead of a "Called write_file" sentence. The thought panel only shows what
  the model wrote.
- Streams: a streamed reply no longer stops at ten minutes. The Serika API now starts each
  stream at once and pings it every few seconds, so Cloudflare no longer closes a reply
  while the model thinks, and a stream that really dies is caught in under a minute.

### Fixed
- Running the CLI while the desktop app is open no longer fails with "database is locked".

## [0.2.2] - 2026-12-13

### Added
- Agents can search the web with `web_search`. It uses [OpenSERP](https://github.com/karust/openserp):
  a local server on port 7000, the `openserp` program on PATH, or a copy Serika downloads
  into its app data folder on the first search. The result is titles, links, snippets, and
  the text of the top page.

### Fixed
- The end of a reply is no longer lost. The app was told a reply had finished before the
  last streamed words reached it, so they were dropped or landed in the wrong chat.
- A Serika reply that reattaches after Cloudflare closes the stream no longer repeats a
  piece of text. The app now counts stream frames the way the server stores them.
- A reply that was cut off and continued goes on in the same sentence, instead of after a
  blank line in the middle of a word.
- When a model call fails part-way and is asked again, the half reply is taken back first,
  so the new answer does not land after it.
- After Stop, the stopped reply's last words no longer show up in the next message.
- Streaming is smoother. Tokens are drawn once per frame instead of one redraw each. A
  reply's paragraphs and tool cards are no longer rebuilt (and faded in again) on every
  token, so they no longer flicker and a text selection stays put. The view eases after
  the newest line instead of jumping, and new paragraphs settle into place.
- Linux: the app starts on native Wayland when the session is Wayland and falls back to
  X11 by itself if the Wayland plugin cannot start. `--x11` or `SERIKA_X11=1` forces X11.
  If the GPU cannot draw (a VM without 3D, a remote desktop, a broken driver), the app
  restarts with software drawing instead of showing a blank window; `--software` or
  `SERIKA_SOFTWARE_RENDER=1` asks for it directly. Both are also launcher actions. The
  AppImage ships the X11 plugin alongside Wayland, and the `.deb` depends on the Wayland
  client libraries.
- A Serika `<artifact>` tag is drawn as a titled code card, including while it is still streaming, instead of as raw markup. Stop freezes the reply immediately. A tool call sits in the reply where it ran. Serika streams ask for uncompressed events, and when the server names the run the app reattaches before Cloudflare's free-plan timeout.
- Serika model replies show each token as it arrives. A reply that the provider
  cuts off, or a stream that goes quiet after text has started, continues from
  the last word instead of ending the turn. A stream that never starts is asked
  again instead of sitting on an empty bubble.
- `run_command` uses the shell that matches this computer. On Windows that is PowerShell 7
  when it is installed, otherwise Windows PowerShell. macOS and Linux use the login shell.
  The prompt names that shell and the commands to copy. A PowerShell `$variable` is not
  handed to `cmd.exe`. A command that is already cmd syntax (`%NAME%`, `dir /b`) still
  runs in `cmd.exe`. `&&` works on Windows PowerShell 5.1, and `curl` runs `curl.exe`.
- Claude Code's model list includes Mythos and the other models your account can use,
  including older ones. The CLI's first answer is only its built-in lineup while that
  catalog is still loading; Serika waits for it and fills in anything left out.
- A tool call that a model ends with a literal `\n` is accepted. Long `write_file`
  calls were rejected as invalid JSON, so the file was never written.
- A reply that says it will try, append, or split the work, then stops without calling
  a tool, no longer ends the turn. Serika sends the model back to do the work.
- Tool instructions match the model. Solar is shown its own tool-call tokens, and
  those calls run. Other models get one fenced example and the commands for this
  computer's shell. A reply that stops short is sent back with that same shape. A tool call
  inside an unclosed think block still runs.
- Solar's tool tokens are not shown in the chat and are not sent back on the next
  request. Repeating them made the following model call fail, so the turn stopped
  after a tool ran. While a reply is streaming, a half-written `<|tool_call|>` is
  left out of the bubble so the markdown does not draw it.

## [0.2.1] - 2026-11-16

### Added
- **Installers**: a Windows setup (per-user, no admin needed; Start menu, optional desktop
  shortcut and `serika` on PATH; clean uninstall), a Linux AppImage with delta updates and a
  `.deb` for Debian and Ubuntu. Every release builds them.
- **Replies type out** at an even pace instead of landing in bursts, and new paragraphs fade in.
- **Long messages** fold to a preview with "Show all N lines".
- **Stash conflicts you can work through**: popping or applying a stash that clashes opens a
  card with each place side by side (keep yours, keep the stash, or both), whole-file choices,
  "Ask Serika" to resolve it for you, Undo, and Finish. A popped stash is only removed once
  you finish. Merges, rebases and cherry-picks that stop on conflicts use the same card.
- **Folder not found** can be fixed in place: **Locate folder** points a moved or renamed
  project at its new home, and its chats, drafts and default git account follow. **Check
  again** looks right away, and the app also rechecks on its own while a folder is missing
  (handy for network shares and external drives). A chat whose folder is gone says so.
- **Pick the files for a stash**: tick what goes in; the rest stays in your working tree, and
  the form stays open so you can stash it separately (split work into one stash per ticket).
- **Your own changes never block a stash**: they are set aside, the stash goes in, and they
  come back on top (conflicts, if any, go to the same card).

### Changed
- The window snaps like any other Windows app: drag it to a screen edge, use Win+arrow,
  or hover the maximize button for snap layouts. It can shrink to a half or quarter of
  the screen, and the sidebar, panels, header and settings fold to fit.
- Stash rows have labelled **Apply** and **Pop** buttons instead of copy and download icons.

### Fixed
- The browser no longer flashes white while you click, scroll or type in it: frames are
  decoded once and shown at once instead of loading in the background.
- Pasted text with `<...>` (an email, a log) showed as an empty bubble.
- Opening a long message or clicking in a chat no longer jumps to the bottom.
- The Windows desktop package includes the C++ runtime, so it starts without Qt installed.
- The installer no longer puts its folder first for every `serika-code.exe` started from
  Explorer, which made development builds load the installed Qt.

## [0.2.0] - 2026-11-03

The Qt desktop app grows into a full workspace.

### Added
- **Chats that keep running**: switch chat or project and a running chat carries on in the
  background; the sidebar shows running, waiting-for-approval and finished chats, with stop
  from the sidebar.
- **Drafts**: a new chat shows in the sidebar at once; unsent text is kept per chat.
- **Git panel**: stashes found by ticket number with per-file diffs and apply/pop/drop;
  incoming and outgoing commits; working changes; history; fetch, pull, push and publish with
  visible progress; branch search, switch and create.
- **Git accounts**: commit identity and sign-in login per project, GitHub logins imported from
  the GitHub CLI and Git Credential Manager (with profile pictures); network commands sign in
  as the project's login and fall back to your other logins.
- **Project settings**: overview, Git, Agent (instruction files, skills, MCP) and danger zone.
- **Project instructions**: `AGENTS.md`, `CLAUDE.md` and `.serika/instructions.md` are read
  by Serika's agent.
- **MCP**: the 2026-07-28 revision plus every earlier one over stdio, Streamable HTTP and
  HTTP+SSE; servers imported from Claude Code, Claude Desktop, Codex and `.mcp.json`;
  Serika's browser served to Claude Code and Codex.
- **Skills** from the project, Serika, Claude Code (and plugins) and Codex.
- **Terminal panel** and **docks**: right and bottom docks with draggable tabs, resizable in
  width and height.
- **Browser**: live screencast, real mouse input, clipboard, favicons, reliable tabs.
- **Sidebar**: group by project, date or one list; sort by activity, newest or name;
  `Ctrl+1…9` and `Ctrl+Tab` to move between chats.
- Richer Markdown: headings, nested and task lists, callouts, tables sized to their content.

### Changed
- Much faster: model and account lists answer from saved copies and refresh in the
  background; git overview uses fewer git calls; GitHub CLI answers are cached.
- Smoother motion: springy dialogs, animated sidebar rows, smooth wheel scrolling everywhere.

### Fixed
- Tab switching races in the browser and docks, lost layout writes, CLIs installed after start
  not being found, removing the current project, and many smaller issues.

## [0.1.0] - 2026-10-30

### Added
- **Shared Agent Runtime (`serika-runtime`)**:
  - Live Serika Accounts authentication (password, 2FA, email magic link, token refresh, and OS keychain storage via Windows Credential Manager, macOS Keychain, and Linux Secret Service).
  - Live `POST /api/chat/message` SSE streaming client, model catalog discovery (`GET /api/chat/models`), and usage tracking (`GET /api/chat/usage`).
  - Workspace-bounded tools (`read_file`, `write_file`, `apply_patch`, `search_files`, `list_files`, `run_command`, `git_status`, `git_diff`, `git_commit`) with four permission modes (`read_only`, `standard`, `restricted`, `full`).
  - Full Git & Version Control engine (`gitinfo::snapshot`, staging/unstaging, discard, branch checkout/creation, isolated Git worktrees, commit log, and push/pull).
  - Self-updater (`updater`) with GitHub Releases inspection, semantic version comparison, and FIPS 180-4 SHA-256 verification.
  - System Setup installer (`setup`) configuring user `PATH`, Start Menu / Desktop shortcuts, macOS `.app` bundle, Linux `.desktop` launcher, and Windows Add/Remove Programs uninstall registration.
- **CLI (`serika`)**:
  - Interactive REPL (`serika chat`), one-shot tasks (`serika run`), `serika auth`, `serika models`, `serika usage`, `serika review`, `serika git`, `serika update`, `serika setup`, `serika desktop`, and `serika doctor`.
- **Desktop (`serika-desktop`)**:
  - T3 Code-inspired carbon-obsidian & rose-violet interface with 60+ FPS non-blocking streaming, pre-parsed markdown/code segments, inbox-style thread sidebar, scratch threads (`Turn into Project…`), one-click isolated Git worktrees (`⑂ Isolate Worktree`), Unified & Split Side-by-Side diff inspector, full Source Control panel, Command Palette (`Ctrl+K` / `⌘+K`), and one-click self-updater.
- **CI / Release Automation**:
  - Multi-OS Blacksmith CI and official release workflows (`blacksmith-4vcpu-ubuntu-2404`, `blacksmith-4vcpu-windows-2025`, `blacksmith-6vcpu-macos-latest`) plus `install.sh` and `install.ps1` installers.
