#!/usr/bin/env node
// Runs one coding job with an agent SDK as the unprivileged `agent` user.
//   engine.mjs <claude|codex|muse>   with {"task","cwd","session"?,"model"?} as JSON on stdin
// Prints one JSON line: {"ok","text","session","engine"}.
// No keys here: models go through the broker's relay when it has a credential,
// otherwise the engine uses its own sign-in. Claude's built-in shell and web
// tools are off; it uses the OS tools, which the broker's policy checks.
import { readFile, mkdir } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';

const BROKER = process.env.PIAGENT_URL || 'http://127.0.0.1:47800';
const SDKS = process.env.PIAGENT_SDKS || `${process.env.HOME}/.local/lib/engines/node_modules`;
// the token of the task that started this engine (the broker refuses the agent the shared one)
const TOKEN_FILE = process.env.PIAGENT_TOKEN_FILE;
if (!TOKEN_FILE) { console.error('engine.mjs: PIAGENT_TOKEN_FILE is not set; start engines through run_coding_engine'); process.exit(2); }

const FILE_TOOLS = ['Read', 'Edit', 'Write', 'Glob', 'Grep'];

const load = path => import(pathToFileURL(`${SDKS}/${path}`).href);

async function readJob() {
  let text = '';
  for await (const chunk of process.stdin) text += chunk;
  const job = JSON.parse(text);
  if (!job.task || !job.cwd?.startsWith('/')) throw new Error('task and an absolute cwd are required');
  await mkdir(job.cwd, { recursive: true });
  return job;
}

async function relays(token) {
  try {
    const response = await fetch(`${BROKER}/llm/status`, { headers: { Authorization: `Bearer ${token}` } });
    return response.ok ? await response.json() : {};
  } catch { return {}; }
}

async function claude(job, token, relay) {
  const { query } = await load('@anthropic-ai/claude-agent-sdk/sdk.mjs');
  const env = { ...process.env };
  if (relay.anthropic) Object.assign(env, { ANTHROPIC_BASE_URL: `${BROKER}/llm/anthropic`, ANTHROPIC_AUTH_TOKEN: token, ANTHROPIC_API_KEY: '' });
  const run = query({
    prompt: job.task,
    options: {
      cwd: job.cwd, env, resume: job.session || undefined, model: job.model || undefined, maxTurns: 100,
      // project settings could add hooks or servers from a repository the agent merely downloaded
      settingSources: [], strictMcpConfig: true,
      permissionMode: 'acceptEdits',
      tools: FILE_TOOLS, allowedTools: [...FILE_TOOLS, 'mcp__piagent'], disallowedTools: ['Bash', 'WebFetch', 'WebSearch'],
      mcpServers: { piagent: { type: 'http', alwaysLoad: true, url: `${BROKER}/mcp`, headers: { Authorization: `Bearer ${token}` } } },
      systemPrompt: { type: 'preset', preset: 'claude_code', append: 'Run commands with the piagent shell tool. A BLOCKED or DENIED answer is final: do not work around it.' },
    },
  });
  let last;
  for await (const message of run) if (message.type === 'result') last = message;
  if (!last) throw new Error('Claude ended without a result');
  return { ok: last.subtype === 'success' && !last.is_error, text: last.result ?? `stopped: ${last.subtype}`, session: last.session_id };
}

async function codex(job, token, relay) {
  const { Codex } = await load('@openai/codex-sdk/dist/index.js');
  const config = relay.openai ? { model_provider: 'piagent', model_providers: { piagent: {
    name: 'Pi Agent OS', base_url: `${BROKER}/llm/openai`, wire_api: 'responses', env_key: 'PIAGENT_MCP_TOKEN' } } } : {};
  const client = new Codex({ config, env: { ...process.env, PIAGENT_MCP_TOKEN: token } });
  const options = { workingDirectory: job.cwd, skipGitRepoCheck: true, sandboxMode: 'workspace-write', approvalPolicy: 'never', model: job.model || undefined };
  const thread = job.session ? client.resumeThread(job.session, options) : client.startThread(options);
  const turn = await thread.run(job.task);
  return { ok: true, text: turn.finalResponse, session: thread.id };
}

async function muse(job) {
  const { MuseClient } = await load('@muse-code/sdk/dist/src/index.js');
  const client = await MuseClient.spawn({ args: ['serve'], clientInfo: { name: 'pi_agent_os', version: '1.0.0' } });
  try {
    // no approval handler: anything needing approval is denied by Muse's own default
    const session = job.session ? await client.resumeSession({ sessionId: job.session }) : await client.startSession({ workspaceRoot: job.cwd });
    const { outcome, finalText } = await session.run(job.task);
    return { ok: outcome.kind === 'completed' && outcome.params.terminal === 'completed', text: finalText || outcome.params?.error?.message || '', session: session.sessionId };
  } finally { await client.close(); }
}

async function main() {
  const engine = process.argv[2];
  const runner = { claude, codex, muse }[engine];
  if (!runner) throw new Error('usage: engine.mjs claude|codex|muse');
  const job = await readJob();
  const token = (await readFile(TOKEN_FILE, 'utf8')).trim();
  const result = await runner(job, token, await relays(token));
  return { engine, ...result };
}

const print = value => new Promise(done => process.stdout.write(JSON.stringify(value) + '\n', done));
try {
  await print(await main());
  process.exit(0);
} catch (error) {
  await print({ ok: false, engine: process.argv[2], text: String(error?.message || error).slice(0, 2000) });
  process.exit(1);
}
