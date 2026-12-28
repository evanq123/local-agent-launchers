const assert = require('node:assert/strict');
const { spawn, execFile } = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const { once } = require('node:events');
const { createInterface } = require('node:readline');
const { promisify } = require('node:util');

const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'pw-check-'));
const launch = path.join(__dirname, 'launch.cjs');
const session = '-s=test' + process.pid + Date.now();
const env = { ...process.env };
for (const key of Object.keys(env)) {
  if (/^(PLAYWRIGHT_|LLM_|ORCA_|NODE_|PATH$)/i.test(key)) delete env[key];
}
env.PATH = process.platform === 'win32' ? path.join(env.SystemRoot, 'System32') : '/nonexistent';
const options = { cwd, env, windowsHide: true, timeout: 45000 };

async function cli(...args) {
  const { stdout } = await promisify(execFile)(process.execPath,
    [launch, 'cli', session, ...args], options);
  if (/### Error/.test(stdout)) throw Error(stdout.slice(0, 1300));
  return stdout;
}

async function mcp(url) {
  const child = spawn(process.execPath, [launch, 'mcp'], { ...options, stdio: ['pipe','pipe','inherit'] });
  const exit = once(child, 'exit');
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  let id = 0;
  const send = data => child.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...data }) + '\n');
  async function request(method, params) {
    send({ id: ++id, method, params });
    for (;;) {
      const line = await lines.next();
      assert(!line.done, 'MCP server stopped unexpectedly');
      const msg = JSON.parse(line.value);
      if (msg.id !== id) continue;
      if (msg.error || msg.result?.isError) throw Error(line.value.slice(0, 1300));
      return msg.result;
    }
  }
  const tool = (name, args = {}) => request('tools/call', { name, arguments: args });
  try {
    await request('initialize', { protocolVersion: '2025-06-18', capabilities: {},
      clientInfo: { name: 'offline-check', version: '1' } });
    send({ method: 'notifications/initialized' });
    const { tools } = await request('tools/list', {});
    assert(tools.some(t => t.name === 'browser_navigate'));
    await tool('browser_navigate', { url });
    const page = JSON.stringify(await tool('browser_snapshot'));
    assert.match(page, /Probe/);
    await tool('browser_close');
  } finally {
    child.stdin.end();
    const timer = setTimeout(() => child.kill(), 4000);
    await exit;
    clearTimeout(timer);
  }
}

async function main() {
  const server = http.createServer((req, res) => {
    res.writeHead(200, { 'Content-Type': 'text/html' });
    res.end('<button onclick="this.textContent=\'Clicked\'">Probe</button>');
  });
  try {
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const url = 'http://127.0.0.1:' + server.address().port + '/';
    try {
      await cli('open', url);
      const page = await cli('snapshot', '--raw');
      const ref = page.match(/button "Probe" \[ref=(e\d+)\]/);
      assert(ref, page);
      await cli('click', ref[1]);
      assert.match(await cli('snapshot', '--raw'), /Clicked/);
      await cli('screenshot', '--filename=check.png');
      assert(fs.statSync(path.join(cwd, 'check.png')).size > 100);
    } finally {
      await cli('close');
    }
    console.log('CLI passed: navigate, snapshot, click, screenshot, close');
    await mcp(url);
    console.log('MCP passed: initialize, tools, navigate, snapshot, close');
  } finally {
    server.close();
    fs.rmSync(cwd, { force: true, recursive: true, maxRetries: 3 });
  }
}
main().catch(err => { console.error(err.message.slice(0, 1800)); process.exitCode = 1; });
