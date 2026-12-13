'use strict';
const assert = require('assert');
const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

let failed = 0;
const results = [];

function ok(name, cond, detail) {
  const line = (cond ? 'ok ' : 'BAD ') + 'node: ' + name + (detail === undefined ? '' : ' (' + detail + ')');
  if (!cond) failed++;
  console.log(line);
}

function note(text) {
  console.log('note node: ' + text);
}

async function step(name, fn) {
  const start = Date.now();
  let timer;
  try {
    await Promise.race([fn(), new Promise((resolve, reject) => { timer = setTimeout(() => reject(new Error('no answer in 300 s')), 300000); })]);
  } catch (e) {
    ok(name, false, String(e && e.stack || e).split('\n').slice(0, 3).join(' | '));
  }
  clearTimeout(timer);
  results.push([name, Date.now() - start]);
}

function why(r) {
  return [r.status, r.signal, r.error && r.error.code, (r.stderr || '').slice(0, 300)].filter((x) => x !== null && x !== undefined && x !== '').join(' ');
}

function run(file, args, opts) {
  return cp.spawnSync(file, args, Object.assign({ encoding: 'utf8', timeout: 240000 }, opts));
}

async function main() {
  await step('basics', async () => {
    ok('runs ' + process.version + ' on ' + process.arch + '/' + process.platform, process.arch === 'arm64' && process.platform === 'linux');
    ok('os.cpus lists the cores', os.cpus().length >= 1, os.cpus().length);
    ok('os.totalmem', os.totalmem() > 100 * 1024 * 1024, Math.round(os.totalmem() / 1048576) + ' MiB');
    ok('Intl formats numbers', new Intl.NumberFormat('en-US').format(1234.5) === '1,234.5');
    ok('Date and time zone', !isNaN(new Date().getTime()) && typeof Intl.DateTimeFormat().resolvedOptions().timeZone === 'string');
  });

  await step('jit', async () => {
    function hot(n) {
      let s = 0;
      for (let i = 0; i < n; i++) s = (s + i * 7) % 1000003;
      return s;
    }
    let s = 0;
    for (let k = 0; k < 200; k++) s = hot(20000);
    const t = Date.now();
    for (let k = 0; k < 200; k++) s = hot(20000);
    const ms = Date.now() - t;
    ok('a hot loop gives the right answer', s === hot(20000), s);
    note('200 x 20000 hot iterations took ' + ms + ' ms after warm-up');
    const r = run(process.execPath, ['--jitless', '-e', 'let s=0;for(let i=0;i<1e6;i++)s+=i;console.log(s)']);
    ok('node --jitless runs', r.status === 0 && r.stdout.trim() === '499999500000', why(r));
    const v8 = require('v8');
    ok('v8 heap statistics', v8.getHeapStatistics().total_heap_size > 0);
  });

  await step('files', async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nodetest-'));
    const f = path.join(dir, 'a.txt');
    fs.writeFileSync(f, 'hello\n'.repeat(1000));
    ok('write and read a file', fs.readFileSync(f, 'utf8').length === 6000);
    await fs.promises.appendFile(f, 'more');
    ok('fs.promises append and stat', (await fs.promises.stat(f)).size === 6004);
    fs.renameSync(f, f + '.2');
    ok('rename and readdir', fs.readdirSync(dir).join() === 'a.txt.2');
    fs.rmSync(dir, { recursive: true });
    ok('recursive remove', !fs.existsSync(dir));
  });

  await step('timers', async () => {
    const order = [];
    await new Promise((resolve) => {
      setTimeout(() => order.push('t20'), 20);
      setTimeout(() => order.push('t5'), 5);
      setImmediate(() => order.push('imm'));
      Promise.resolve().then(() => order.push('micro'));
      process.nextTick(() => order.push('tick'));
      setTimeout(resolve, 60);
    });
    ok('microtasks, immediates and timers run in order', order.slice(0, 2).sort().join() === 'micro,tick' && order.slice(2).join() === 'imm,t5,t20', order.join());
    const t = process.hrtime.bigint();
    await new Promise((r) => setTimeout(r, 100));
    const ms = Number(process.hrtime.bigint() - t) / 1e6;
    ok('a 100 ms timer waits about 100 ms', ms >= 95 && ms < 2000, Math.round(ms) + ' ms');
  });

  await step('workers', async () => {
    const { Worker } = require('worker_threads');
    const w = new Worker('const { parentPort } = require("worker_threads"); parentPort.on("message", (m) => parentPort.postMessage(m * 2));', { eval: true });
    const got = await new Promise((resolve, reject) => {
      w.once('message', resolve);
      w.once('error', reject);
      w.postMessage(21);
    });
    ok('a worker thread answers', got === 42, got);
    const shared = new SharedArrayBuffer(4);
    const view = new Int32Array(shared);
    const w2 = new Worker('const { workerData } = require("worker_threads"); const v = new Int32Array(workerData); Atomics.store(v, 0, 7); Atomics.notify(v, 0);', { eval: true, workerData: shared });
    const gone = new Promise((resolve) => w2.once('exit', resolve));
    const r = Atomics.waitAsync(view, 0, 0, 30000);
    await r.value;
    ok('Atomics wait and notify across threads', Atomics.load(view, 0) === 7);
    await w.terminate();
    await gone;
  });

  await step('spawn', async () => {
    const r = run(process.execPath, ['-e', 'console.log(process.argv.length, process.pid > 0)']);
    ok('spawnSync another node', r.status === 0 && r.stdout.trim() === '1 true', why(r));
    const child = cp.spawn(process.execPath, ['-e', 'process.stdin.pipe(process.stdout)']);
    let out = '';
    child.stdout.on('data', (d) => (out += d));
    child.stdin.end('through a pipe');
    const code = await new Promise((resolve) => child.on('close', resolve));
    ok('pipes to and from a child', code === 0 && out === 'through a pipe', code + ' ' + out);
    const f = cp.spawn(process.execPath, ['-e', 'setTimeout(() => {}, 60000)']);
    await new Promise((resolve) => setTimeout(resolve, 300));
    f.kill();
    const sig = await new Promise((resolve) => f.on('exit', (c, s) => resolve(s)));
    ok('kill a child', sig === 'SIGTERM', sig);
    const sh = run('/bin/sh', ['-c', 'echo from-sh']);
    ok('/bin/sh -c from node, as child_process.exec and npm scripts use', sh.status === 0 && (sh.stdout || '').trim() === 'from-sh', (sh.stdout || '').trim() + ' ' + why(sh));
    const ex = await new Promise((resolve) => cp.exec('echo via-exec', (e, out) => resolve(e ? String(e) : out.trim())));
    ok('child_process.exec', ex === 'via-exec', ex);
  });

  await step('network', async () => {
    const http = require('http');
    const server = http.createServer((req, res) => res.end('hi ' + req.url));
    await new Promise((resolve, reject) => server.once('error', reject).listen(0, '127.0.0.1', resolve));
    const port = server.address().port;
    const body = await new Promise((resolve, reject) => {
      http.get({ host: '127.0.0.1', port, path: '/x' }, (res) => {
        let b = '';
        res.on('data', (d) => (b += d));
        res.on('end', () => resolve(b));
      }).on('error', reject);
    });
    ok('an http server answers on loopback', body === 'hi /x', body);
    server.close();
    const net = require('net');
    const sock = path.join(os.tmpdir(), 'nodetest.sock');
    try { fs.unlinkSync(sock); } catch (e) {}
    const us = net.createServer((c) => c.end('unix'));
    await new Promise((resolve, reject) => us.once('error', reject).listen(sock, resolve));
    const got = await new Promise((resolve, reject) => {
      let b = '';
      net.connect(sock).on('data', (d) => (b += d)).on('end', () => resolve(b)).on('error', reject);
    });
    ok('a unix socket server answers', got === 'unix', got);
    us.close();
  });

  await step('crypto', async () => {
    const crypto = require('crypto');
    ok('sha256', crypto.createHash('sha256').update('abc').digest('hex') === 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');
    ok('randomBytes', crypto.randomBytes(16).length === 16);
    const zlib = require('zlib');
    const big = Buffer.alloc(100000, 'abc');
    ok('gzip round trip', zlib.gunzipSync(zlib.gzipSync(big)).equals(big));
  });

  await step('npm', async () => {
    const npmCli = '/usr/lib/node_modules/npm/bin/npm-cli.js';
    const home = fs.mkdtempSync(path.join(os.tmpdir(), 'npmhome-'));
    const env = Object.assign({}, process.env, { HOME: home, npm_config_cache: path.join(home, 'cache'), npm_config_update_notifier: 'false', npm_config_fund: 'false', npm_config_audit: 'false' });
    let r = run(process.execPath, [npmCli, '--version'], { env });
    ok('npm --version', r.status === 0 && /^\d+\.\d+\.\d+/.test(r.stdout.trim()), (r.stdout || '').trim() + ' ' + why(r));
    r = run('/usr/bin/npm', ['--version'], { env });
    ok('/usr/bin/npm runs as a script', r.status === 0 && /^\d+\.\d+\.\d+/.test(r.stdout.trim()), why(r));
    const lib = path.join(home, 'lib');
    fs.mkdirSync(lib);
    fs.writeFileSync(path.join(lib, 'package.json'), JSON.stringify({ name: 'nodetest-lib', version: '1.0.0', main: 'index.js' }));
    fs.writeFileSync(path.join(lib, 'index.js'), 'module.exports = () => "from the lib";\n');
    r = run(process.execPath, [npmCli, 'pack', '--silent'], { env, cwd: lib });
    const tgz = path.join(lib, 'nodetest-lib-1.0.0.tgz');
    ok('npm pack', r.status === 0 && fs.existsSync(tgz), why(r));
    const app = path.join(home, 'app');
    fs.mkdirSync(app);
    r = run(process.execPath, [npmCli, 'init', '-y'], { env, cwd: app });
    ok('npm init -y', r.status === 0 && fs.existsSync(path.join(app, 'package.json')), why(r));
    r = run(process.execPath, [npmCli, 'install', '--offline', '--no-audit', '--no-fund', tgz], { env, cwd: app });
    ok('npm install of a local package', r.status === 0 && fs.existsSync(path.join(app, 'node_modules/nodetest-lib/index.js')), why(r));
    r = run(process.execPath, ['-e', 'console.log(require("nodetest-lib")())'], { env, cwd: app });
    ok('and require it', r.status === 0 && r.stdout.trim() === 'from the lib', (r.stdout || '').trim() + ' ' + why(r));
    const pkg = JSON.parse(fs.readFileSync(path.join(app, 'package.json'), 'utf8'));
    pkg.scripts = { hi: 'echo from-script && node -e "console.log(require(\'nodetest-lib\')())"' };
    fs.writeFileSync(path.join(app, 'package.json'), JSON.stringify(pkg));
    r = run(process.execPath, [npmCli, 'run', '--silent', 'hi'], { env, cwd: app });
    ok('npm run of a script', r.status === 0 && (r.stdout || '').trim() === 'from-script\nfrom the lib', (r.stdout || '').trim() + ' ' + why(r));
    const online = await new Promise((resolve) => require('dns').lookup('registry.npmjs.org', (e) => resolve(!e)));
    if (!online) {
      note('registry.npmjs.org does not resolve, so the online install was not tried');
    } else {
      r = run(process.execPath, [npmCli, 'install', '--no-audit', '--no-fund', 'is-number@7.0.0'], { env, cwd: app, timeout: 300000 });
      ok('npm install from the registry', r.status === 0 && fs.existsSync(path.join(app, 'node_modules/is-number/index.js')), why(r));
    }
  });

  for (const [name, ms] of results) note(name + ' took ' + ms + ' ms');
  console.log('nodetest: ' + (failed ? failed + ' failed' : 'all ok'));
}

main().then(() => process.exit(failed ? 1 : 0), (e) => {
  console.log('BAD node: ' + e);
  console.log('nodetest: 1 failed');
  process.exit(1);
});
