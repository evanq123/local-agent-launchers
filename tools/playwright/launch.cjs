// Run Microsoft's CLI or its stdio server with the same private browser and runtime.
const path = require('node:path');
const { createHash } = require('node:crypto');
const env = process.env;
const tool = process.argv.splice(2, 1)[0];
if (!['cli', 'mcp'].includes(tool)) throw Error('Expected cli or mcp');
const windows = process.platform === 'win32';
const browsers = path.join(__dirname, 'browsers');
const entry = path.join(__dirname, 'node_modules', '@playwright', tool,
  tool === 'cli' ? 'playwright-cli.js' : 'cli.js');
process.argv[1] = entry;
process.umask(0o077);
env.NO_UPDATE_NOTIFIER = '1';
env.PLAYWRIGHT_BROWSERS_PATH = browsers;
env.PLAYWRIGHT_MCP_EXECUTABLE_PATH = path.join(browsers, 'shell',
  windows ? 'chrome-headless-shell.exe' : 'chrome-headless-shell');
env.PLAYWRIGHT_MCP_HEADLESS = 'true';
env.PLAYWRIGHT_MCP_SANDBOX = 'true';
if (tool === 'cli') {
  const owner = env.ORCA_AGENT_SESSION_ID || env.CODEX_THREAD_ID || env.CLAUDE_CODE_SESSION_ID;
  if (owner && !env.PLAYWRIGHT_CLI_SESSION) {
    env.PLAYWRIGHT_CLI_SESSION = 'agent-' + createHash('sha256').update(owner).digest('hex').slice(0, 14);
  }
} else {
  env.PLAYWRIGHT_MCP_ISOLATED = 'true';
}
require(entry);
