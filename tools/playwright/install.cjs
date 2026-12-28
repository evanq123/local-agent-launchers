const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { createHash, randomUUID } = require('node:crypto');
const { execFileSync } = require('node:child_process');
const digest = bytes => createHash('sha256').update(bytes).digest('hex');
const win = process.platform === 'win32';
const test = process.argv[2] === '--test';
const launcher = process.argv[2] === '--launcher';
const home = test ? fs.mkdtempSync(path.join(os.tmpdir(), 'Playwright check ')) : launcher ? path.resolve(process.argv[3]) : os.homedir();
const root = path.join(home, '.local', 'share', 'agent-playwright');
const bin = path.join(home, '.local', 'bin');
const node = win ? 'node.exe' : 'node';
// The Rust launcher verifies each pinned download before extracting into a
// fresh directory. Record that tree for the same staging checks as offline kits.
if (launcher) {
  const files = {};
  for (const name of fs.readdirSync(__dirname, { recursive: true }).sort()) {
    const file = path.join(__dirname, name);
    const stat = fs.lstatSync(file);
    if (stat.isDirectory()) continue;
    if (!stat.isFile()) throw Error('Unexpected package entry: ' + name);
    files[name.split(path.sep).join('/')] = digest(fs.readFileSync(file));
  }
  fs.writeFileSync(path.join(__dirname, 'manifest.json'),
    JSON.stringify({ target: process.platform + '-' + process.arch, files }), { flag: 'wx' });
}
const manifest = fs.readFileSync(path.join(__dirname, 'manifest.json'));
const { target, files } = JSON.parse(manifest);
const id = digest(manifest).slice(0, 20);
const dest = path.join(root, id);

function verify(dir) {
  for (const [name, hash] of Object.entries(files)) {
    const file = path.resolve(dir, name);
    if (!file.startsWith(dir + path.sep) || !fs.lstatSync(file).isFile() ||
        digest(fs.readFileSync(file)) !== hash) throw Error('Invalid file: ' + name);
  }
}

function atomic(file, content) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const tmp = file + '.' + randomUUID();
  try {
    fs.writeFileSync(tmp, content, { flag: 'wx', mode: file.startsWith(bin + path.sep) ? 0o755 : 0o600 });
    fs.renameSync(tmp, file);
  } finally {
    fs.rmSync(tmp, { force: true });
  }
}

function install() {
  if (target !== process.platform + '-' + process.arch) throw Error('Wrong platform');
  verify(__dirname);
  const state = path.join(root, 'managed.json');
  const previous = fs.existsSync(state) ? JSON.parse(fs.readFileSync(state)) : {};
  const changes = new Map();
  for (const mode of ['cli', 'mcp']) {
    const command = path.join(bin, 'playwright-' + mode + (win ? '.cmd' : ''));
    const base = win ? '%~dp0..\\share\\agent-playwright\\' + id : '${0%/*}/../share/agent-playwright/' + id;
    changes.set(command, win ?
      '@echo off\r\nsetlocal DisableDelayedExpansion\r\n"' + base + '\\node.exe" "' + base + '\\launch.cjs" ' + mode + ' %*\r\n' :
      '#!/bin/sh\nexec "' + base + '/node" "' + base + '/launch.cjs" ' + mode + ' "$@"\n');
  }
  let skill = fs.readFileSync(path.join(__dirname, 'SKILL.md'), 'utf8');
  if (launcher) {
    if (process.argv[5]) {
      skill = skill.replaceAll('$HOME/', '$LLM_HARNESS_HOME/data/homes/playwright/')
        .replaceAll('$HOME\\', '$env:LLM_HARNESS_HOME\\data\\homes\\playwright\\');
    }
    for (const client of process.argv.slice(4)) {
      changes.set(path.resolve(client, 'skills', 'playwright-cli', 'SKILL.md'), skill);
    }
  }
  // Some clients discover both roots. Keep one canonical copy on fresh installs.
  const canonical = path.join(home, '.agents', 'skills', 'playwright-cli');
  const alias = path.join(home, '.claude', 'skills', 'playwright-cli');
  const existing = fs.lstatSync(alias, { throwIfNoEntry: false });
  changes.set(path.join(canonical, 'SKILL.md'), skill);
  if (existing?.isSymbolicLink()) {
    if (fs.realpathSync(alias) !== fs.realpathSync(canonical)) throw Error('Unrelated skill link: ' + alias);
  } else if (win || existing) {
    // Keep separate skill files where Windows may block junction traversal.
    changes.set(path.join(alias, 'SKILL.md'), skill);
  }
  const server = { command: path.join(dest, node), args: [path.join(dest, 'launch.cjs'), 'mcp'] };
  changes.set(path.join(root, 'mcp.json'), JSON.stringify({ mcpServers: { playwright: server } }, null, 2) + '\n');
  const next = {};
  const before = new Map();
  for (const [file, value] of changes) {
    const stat = fs.lstatSync(file, { throwIfNoEntry: false });
    if (stat && !stat.isFile()) throw Error('Unexpected destination: ' + file);
    const prior = stat ? fs.readFileSync(file) : null;
    next[file] = digest(value);
    if (prior && digest(prior) === next[file]) continue;
    if (prior && digest(prior) !== previous[file]) throw Error('Preserving unmanaged file: ' + file);
    before.set(file, prior);
  }
  fs.mkdirSync(root, { recursive: true, mode: 0o700 });
  if (!fs.existsSync(dest)) {
    const stage = fs.mkdtempSync(path.join(root, '.stage-'));
    try {
      for (const file of [...Object.keys(files), 'manifest.json']) {
        fs.mkdirSync(path.dirname(path.join(stage, file)), { recursive: true });
        fs.copyFileSync(path.join(__dirname, file), path.join(stage, file));
      }
      verify(stage);
      fs.renameSync(stage, dest);
    } finally {
      fs.rmSync(stage, { force: true, recursive: true });
    }
  } else verify(dest);
  execFileSync(server.command, [path.join(dest, 'smoke.cjs')], { stdio: 'inherit' });
  const done = [];
  let linked = false;
  try {
    for (const file of before.keys()) {
      atomic(file, changes.get(file));
      done.push(file);
    }
    for (const mode of ['cli', 'mcp']) {
      const command = path.join(bin, 'playwright-' + mode + (win ? '.cmd' : ''));
      const version = win ?
        execFileSync(process.env.ComSpec, ['/d', '/s', '/c', '""' + command + '" --version"'],
          { windowsVerbatimArguments: true }) :
        execFileSync(command, ['--version'], { env: { ...process.env, HOME: home } });
      console.log('playwright-' + mode, version.toString().trim());
    }
    if (!win && !existing) {
      fs.mkdirSync(path.dirname(alias), { recursive: true });
      fs.symlinkSync(canonical, alias, 'dir');
      linked = true;
    }
    if (digest(fs.readFileSync(path.join(alias, 'SKILL.md'))) !== digest(skill)) {
      throw Error('Skill discovery path mismatch');
    }
    atomic(state, JSON.stringify(next, null, 2));
  } catch (err) {
    if (linked) fs.unlinkSync(alias);
    for (const file of done.reverse()) {
      if (before.get(file)) atomic(file, before.get(file));
      else fs.unlinkSync(file);
    }
    throw err;
  }
  console.log(test ? 'Disposable installation passed.' : 'Installed in ' + bin + '. Start a new agent session to discover the skill.');
}

try {
  process.umask(0o077);
  install();
} catch (err) {
  console.error('Installation failed.', err.message);
  process.exitCode = 1;
} finally {
  if (test) fs.rmSync(home, { force: true, recursive: true, maxRetries: 5 });
}
