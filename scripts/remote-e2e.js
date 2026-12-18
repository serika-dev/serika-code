// End-to-end: the real relay (routes/codeRemote.js, auth stubbed) and the real `serika ipc`,
// talking over a real WebSocket on 127.0.0.1. Run with bun from the backend worktree:
//   bun <this file> <backend dir> <serika exe>
const path = require('path');
const fs = require('fs');
const os = require('os');
const http = require('http');
const { spawn, execSync } = require('child_process');

const [backend, serikaExe] = process.argv.slice(2);
const express = require(path.join(backend, 'node_modules/express'));
const { createRelay } = require(path.join(backend, 'routes/codeRemote.js'));

const USER = 'e2e-user';
const auth = (req, res, next) => { req.user = { id: USER }; next(); };
const relay = createRelay({ authenticate: async () => ({ userId: USER }), authMiddleware: auth });
const app = express();
app.use('/api/code/remote', relay.router);
// serika.dev's chat, for "continue".
app.get('/api/chat/sessions/:id', (req, res) => {
  if (!req.header('x-auth-token')) return res.status(401).json({});
  res.json({ sessionID: req.params.id, title: 'Trip plan', messages: [
    { role: 'user', content: 'Plan a trip to Kyoto' },
    { role: 'assistant', content: 'Day 1: Fushimi Inari.' },
  ] });
});
app.get('/api/chat/models', (req, res) => res.json({ free: [{ id: 'openrouter/free', name: 'Free', isDefault: true }], premium: [] }));
// The model: one short streamed reply.
app.post('/api/chat/message', (req, res) => {
  res.writeHead(200, { 'Content-Type': 'text/event-stream' });
  res.write('data: ' + JSON.stringify({ content: 'Day 2: Arashiyama bamboo grove.' }) + '\n\n');
  res.write('data: [DONE]\n\n');
  res.end();
});
// Anything else the app asks fails fast.
app.use((req, res) => { console.log('stub miss', req.method, req.path); res.status(503).json({ error: 'e2e stub' }); });
const server = http.createServer(app);
relay.attach(server);

let failures = 0;
const check = (ok, what) => { console.log(`${ok ? 'PASS' : 'FAIL'} ${what}`); if (!ok) failures++; };
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, ms = 20000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { const v = await fn(); if (v) return v; await wait(100); }
  return null;
}

(async () => {
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const base = `http://127.0.0.1:${server.address().port}`;
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'serika-e2e-home-'));
  const project = fs.mkdtempSync(path.join(os.tmpdir(), 'serika-e2e-project-'));
  execSync('git init -q', { cwd: project });

  const child = spawn(serikaExe, ['ipc'], {
    cwd: project,
    env: { ...process.env, SERIKA_HOME: home, SERIKA_API_BASE_URL: base, SERIKA_ACCOUNTS_BASE_URL: base },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  const lines = [];
  let buffer = '';
  child.stdout.on('data', (d) => {
    buffer += d;
    let i;
    while ((i = buffer.indexOf('\n')) >= 0) {
      const line = buffer.slice(0, i); buffer = buffer.slice(i + 1);
      try { lines.push(JSON.parse(line)); } catch { /* not json */ }
    }
  });
  child.stderr.on('data', (d) => process.stderr.write(`[serika] ${d}`));
  let nextId = 1;
  const call = async (method, params = {}) => {
    const id = nextId++;
    child.stdin.write(JSON.stringify({ id, method, params }) + '\n');
    return until(() => lines.find((l) => l.id === id), 30000);
  };
  const post = async (device, body) => {
    const res = await fetch(`${base}/api/code/remote/devices/${device}/command`, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
    });
    return { status: res.status, body: await res.json() };
  };

  try {
    const off = await call('remote.status');
    check(off?.result?.enabled === false && off.result.state === 'off', 'remote access is off by default');

    await call('project.set', { path: project });
    await call('remote.configure', { enabled: true, allowStart: true, deviceName: 'E2E PC' });
    const device = await until(() => [...(relay._state.users.get(USER)?.values() || [])][0]);
    check(!!device, 'the app connected out to the relay');
    if (!device) throw new Error('no device');
    await until(() => device.info.name === 'E2E PC');
    check(device.info.name === 'E2E PC' && device.info.allowStart === true, 'hello carries the name and allowStart');
    const status = await until(() => lines.find((l) => l.event === 'remote' && l.state === 'connected'));
    check(!!status, 'the app reports connected');
    const norm = (p) => { try { return fs.realpathSync.native(p).toLowerCase(); } catch { return p.toLowerCase(); } };
    const known = device.projects.find((p) => p.path && norm(p.path) === norm(project));
    if (!known) console.log('projects:', JSON.stringify(device.projects), 'wanted', project);
    check(!!known, 'the known project list includes the folder the app opened');

    // Nothing is shared yet: open is refused by the PC itself.
    const refused = await post(device.id, { kind: 'open', sessionId: 'not-shared' });
    check(refused.status === 422 && /not shared/.test(refused.body.error), 'an unshared chat is refused');
    const bad = await post(device.id, { kind: 'approve', approvalId: 'made-up', allow: true });
    check(bad.status === 422, 'an approval nobody showed is refused');
    const elsewhere = await post(device.id, { kind: 'start', project: 'C:/Windows', prompt: 'hi' });
    check(elsewhere.status === 422 && /does not know/.test(elsewhere.body.error), 'start in an unknown folder is refused');

    // Continue a serika.dev conversation on the PC.
    const cont = await post(device.id, { kind: 'continue', chatId: 'chat-1', project: known.path });
    check(cont.status === 200 && !!cont.body.result?.sessionId, `continue made a chat (${cont.status} ${JSON.stringify(cont.body)})`);
    const sessionId = cont.body.result?.sessionId;
    check(!!lines.find((l) => l.event === 'remoteSession' && l.sessionId === sessionId), 'the app was told about the new chat');
    await until(() => device.sessions.some((s) => s.id === sessionId));
    check(device.sessions.some((s) => s.id === sessionId && s.title === 'Trip plan'), 'the relay lists it as shared');
    const list = await call('sessions.list');
    check(list.result.sessions.some((s) => s.id === sessionId && s.shared === true), 'sessions.list marks it shared');

    const opened = await post(device.id, { kind: 'open', sessionId });
    const msgs = opened.body.result?.messages || [];
    check(opened.status === 200 && msgs.length === 2 && msgs[0].content === 'Plan a trip to Kyoto', 'open returns the copied messages');

    // Watch it, send a message: the run's events reach the browser through the relay.
    const controller = new AbortController();
    const frames = [];
    fetch(`${base}/api/code/remote/stream?device=${device.id}&session=${sessionId}`, { signal: controller.signal })
      .then(async (res) => {
        const reader = res.body.getReader(); let buf = '';
        for (;;) {
          const { value, done } = await reader.read(); if (done) break;
          buf += new TextDecoder().decode(value);
          let cut;
          while ((cut = buf.indexOf('\n\n')) >= 0) {
            const f = buf.slice(0, cut); buf = buf.slice(cut + 2);
            if (f.startsWith('data: ')) frames.push(JSON.parse(f.slice(6)));
          }
        }
      }).catch(() => {});
    await until(() => frames.find((f) => f.type === 'snapshot'));
    const watched = await until(() => lines.find((l) => l.event === 'remote' && (l.watched || {})[sessionId] === 1));
    check(!!watched, 'the app shows one viewer on the shared chat');

    const sent = await post(device.id, { kind: 'send', sessionId, prompt: 'Add day 2' });
    check(sent.status === 200 && !!sent.body.result?.runId, 'send started a run');
    check(!!lines.find((l) => l.event === 'remoteRun' && l.sessionId === sessionId && l.turns?.length === 2), 'the app adopted the run with the chat so far');
    const ended = await until(() => frames.find((f) => f.type === 'event' && ['completed', 'failed', 'cancelled'].includes(f.event.event)), 60000);
    const kinds = frames.filter((f) => f.type === 'event').map((f) => f.event.event);
    check(kinds.includes('started') && kinds.includes('prompt') && kinds.includes('chunk'), `the turn reached the browser (${kinds.join(',')})`);
    check(frames.some((f) => f.event?.event === 'chunk' && /Arashiyama/.test(f.event.text)), 'the reply text streamed to the browser');
    check(frames.some((f) => f.event?.event === 'prompt' && f.event.text === 'Add day 2'), 'the prompt text is what was typed');
    check(!!ended, `the run ended and the browser heard (${ended?.event.event}: ${ended?.event.message || ''})`);
    check(!frames.some((f) => f.event?.event === 'browser' || f.event?.event === 'usage'), 'no browser frames or usage left the PC');

    // Stop works on a shared chat (nothing running: zero stopped).
    const stop = await post(device.id, { kind: 'stop', sessionId });
    check(stop.status === 200 && stop.body.result.stopped === 0, 'stop on an idle shared chat answers');

    // Unshare: the relay drops it, and commands for it are refused.
    await call('remote.share', { sessionId, on: false });
    await until(() => !device.sessions.some((s) => s.id === sessionId));
    check(!device.sessions.some((s) => s.id === sessionId), 'unsharing removes it from the relay');
    const after = await post(device.id, { kind: 'open', sessionId });
    check(after.status === 422, 'an unshared chat cannot be opened any more');
    controller.abort();

    // The relay drops the PC (a backend restart, a network blip): the app comes back by itself.
    device.socket.terminate();
    const back = await until(() => {
      const d = relay._state.users.get(USER)?.get(device.id);
      return d && d !== device && d.info.name === 'E2E PC' ? d : null;
    }, 15000);
    check(!!back, 'after a drop the app reconnects on its own');
    check(!!lines.find((l) => l.event === 'remote' && l.state === 'offline'), 'the app showed the drop while it lasted');

    // Turning it off disconnects at once.
    await call('remote.configure', { enabled: false });
    const gone = await until(() => !relay._state.users.get(USER));
    check(!!gone, 'turning remote access off disconnects');
  } catch (err) {
    console.log('FAIL', err.message);
    console.log(JSON.stringify(lines.filter((l) => l.event === 'remote' || (l.id && !l.ok)).slice(-8)));
    failures++;
  } finally {
    child.stdin.end();
    child.kill();
    server.close();
    console.log(failures ? `${failures} failed` : 'all passed');
    process.exit(failures ? 1 : 0);
  }
})();
