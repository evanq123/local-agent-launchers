# Playwright for coding agents

Use [Microsoft's Playwright CLI](https://github.com/microsoft/playwright-cli) with the installed skill. [Playwright MCP](https://github.com/microsoft/playwright-mcp) is included for stdio clients. Both run with private Node.js, Chromium headless shell and FFmpeg. No gateway, global package manager, extension, installed browser or resident service is required. The host must support Chromium including its usual OS libraries and sandbox.

## Install and update with the launcher

Run `llm-harnesses install playwright`. The launcher downloads the runtime, headless browser, FFmpeg and lockfile packages from their upstream sources, verifies their digests and uses the same installer and loopback checks as the offline kit. Network access is required on the first run. The cache supports repeat installations and interrupted downloads. No npm lifecycle scripts run.

The default install adds the commands under `~/.local/bin`, the shared agent and Claude skills, and a skill for the configured OpenClaude home. With an absolute `LLM_HARNESS_HOME`, the launcher keeps the browser under `$LLM_HARNESS_HOME/data/homes/playwright` and adds skills to the isolated OpenClaude, OpenCodex and OpenMuse homes. Use that browser directory in place of `~` in the instructions below. Keep this environment variable set in portable sessions.

Use `llm-harnesses update playwright` to refresh the pinned installation. Launcher 0.5.0 and later also refresh managed installations during `self-update`. A browser failure after a successful wrapper update leaves the updated wrappers in place. Retry the browser update separately. Wrapper rollback only restores the wrappers. When uninstalling, remove any additional launcher-managed playwright-cli skills from the harness homes.

## Install from a trusted offline bundle

Verify the archive's SHA-256 against a trusted checksum before extracting. Extract in a short local path. In the Playwright directory run `sh install.sh` on Linux x64 or macOS arm64, or double-click `Install.cmd` on Windows x64. Use your regular account. The installer checks file hashes, runs a loopback browser test, then adds user commands under `~/.local/bin` and a skill under both `~/.agents/skills` and `~/.claude/skills`. It leaves login files, PATH, client configuration and real browser profiles alone. Open a new agent session and ask it to use playwright-cli. The extracted directory can then be removed.

Use `"$HOME/.local/bin/playwright-cli" --help` in a Unix shell or `& "$HOME\.local\bin\playwright-cli.cmd" --help` in PowerShell. See [SKILL.md](SKILL.md) for named sessions and commands. Use a trusted working directory. Projects can set Playwright configuration. Snapshots can contain sensitive data. The headless browser starts fresh and cannot control native windows or existing authenticated tabs.

For optional MCP, use the generated `~/.local/share/agent-playwright/mcp.json` as a registration example. Add its playwright entry to a trusted stdio client that needs it. The entry invokes the private runtime directly, including on Windows. Keep client tool approvals enabled. No MCP client is configured automatically.

Install a new verified bundle the same way to update. Existing modified commands and skills cause installation to stop. Previous runtimes remain under `~/.local/share/agent-playwright` until removed manually. After updates refresh any copied MCP entry. Close your own sessions before removing old runtimes. To uninstall, remove only this kit's two commands, its playwright-cli skill link (file on Windows) in the Claude directory followed by its skill directory in the agents directory and the agent-playwright data directory, plus any registrations you added.

## Build and test

On a Unix build host with Python 3.10+, Node.js and npm, run `python3 build.py --cache /tmp/pw-downloads --output /tmp/pw-output`. Use a private cache directory. Optionally specify `--target linux-x64`, `--target darwin-arm64` or `--target win-x64`. The build fetches official Node and Playwright archives and verifies pins and npm lock integrity. Review both lockfiles and browser revisions on upgrades. Package licenses are included alongside the binaries and modules. Review redistribution terms before distributing third-party binaries.

Run `sh install.sh --test` or `Install.cmd --test` on each target for a temporary installation. The test exercises both wrappers and runs a private loopback fixture without developer tools on PATH. To repeat just the browser checks use the extracted `./node smoke.cjs` or `.\node.exe smoke.cjs`. The smoke test starts its own CLI session and stdio MCP server and closes both.
