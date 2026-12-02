// Runs the real Claude and Codex SDK engines against a fake broker (no keys, no network needed).
//   node test.mjs <engine.mjs> <node_modules with the SDKs>
import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { writeFileSync, mkdtempSync, mkdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import assert from 'node:assert/strict';

const [engine, sdks] = process.argv.slice(2);
const TOKEN = 'local-token-for-test';
const seen = [];
const body = async request => { let text = ''; for await (const chunk of request) text += chunk; return text ? JSON.parse(text) : {}; };
const sse = (response, events) => { response.writeHead(200, { 'content-type': 'text/event-stream' }); for (const e of events) response.write(`event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`); response.end(); };

const server = createServer(async (request, response) => {
  const data = await body(request);
  const auth = request.headers.authorization === `Bearer ${TOKEN}`;
  const url = request.url.split('?')[0];
  seen.push({ url, auth, data, headers: request.headers });
  if (url === '/llm/status') return response.end(JSON.stringify({ anthropic: true, openai: true }));
  if (url === '/mcp') {
    if (data.id == null) { response.writeHead(202); return response.end(); }
    const result = data.method === 'initialize' ? { protocolVersion: data.params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: 'piagent', version: '1' } }
      : data.method === 'tools/list' ? { tools: [{ name: 'shell', description: 'run a command', inputSchema: { type: 'object', properties: { command: { type: 'string' } } } }] }
      : data.method === 'tools/call' ? { content: [{ type: 'text', text: 'ran through policy' }] } : {};
    response.setHeader('content-type', 'application/json');
    return response.end(JSON.stringify({ jsonrpc: '2.0', id: data.id, result }));
  }
  if (url === '/llm/anthropic/v1/messages') {
    const tool = data.tools?.some(t => t.name === 'mcp__piagent__shell') && !JSON.stringify(data.messages).includes('tool_result');
    const block = tool ? { type: 'tool_use', id: 'toolu_1', name: 'mcp__piagent__shell', input: {} } : { type: 'text', text: '' };
    const delta = tool ? { type: 'input_json_delta', partial_json: '{"command":"ls"}' } : { type: 'text_delta', text: 'claude done' };
    return sse(response, [
      { type: 'message_start', message: { id: 'msg_1', type: 'message', role: 'assistant', model: data.model, content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 1, output_tokens: 1 } } },
      { type: 'content_block_start', index: 0, content_block: block }, { type: 'content_block_delta', index: 0, delta }, { type: 'content_block_stop', index: 0 },
      { type: 'message_delta', delta: { stop_reason: tool ? 'tool_use' : 'end_turn', stop_sequence: null }, usage: { output_tokens: 2 } }, { type: 'message_stop' }]);
  }
  if (url === '/llm/openai/responses') {
    const item = { type: 'message', id: 'm1', role: 'assistant', status: 'completed', content: [{ type: 'output_text', text: 'codex done', annotations: [] }] };
    return sse(response, [{ type: 'response.created', response: { id: 'r1' } }, { type: 'response.output_item.done', output_index: 0, item },
      { type: 'response.completed', response: { id: 'r1', output: [item], usage: { input_tokens: 1, input_tokens_details: { cached_tokens: 0 }, output_tokens: 1, output_tokens_details: { reasoning_tokens: 0 }, total_tokens: 2 } } }]);
  }
  response.writeHead(404);
  response.end('{}');
});
await new Promise(done => server.listen(0, '127.0.0.1', done));

const home = mkdtempSync(join(tmpdir(), 'engine-'));
writeFileSync(join(home, 'token'), TOKEN);
mkdirSync(join(home, '.codex'), { recursive: true });
const run = (name, job) => new Promise(done => {
  const env = { PATH: process.env.PATH, HOME: home, PIAGENT_URL: `http://127.0.0.1:${server.address().port}`, PIAGENT_SDKS: sdks, PIAGENT_TOKEN_FILE: join(home, 'token'), CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: '1' };
  const child = spawn('node', [engine, name], { env });
  let out = '', err = '';
  child.stdout.on('data', d => out += d);
  child.stderr.on('data', d => err += d);
  const timer = setTimeout(() => child.kill('SIGKILL'), 120000);
  child.on('close', () => { clearTimeout(timer); try { done(JSON.parse(out.trim())); } catch { done({ ok: false, text: `no JSON: ${out.slice(0, 300)} ${err.slice(0, 600)}` }); } });
  child.stdin.end(JSON.stringify(job));
});

let failed = 0;
async function check(name, test) {
  try { await test(); console.log('PASS ', name); } catch (error) { failed++; console.log('FAIL ', name, '-', error.message.slice(0, 800)); }
}
const cwd = join(home, 'work');

await check('claude uses the relay and runs commands through the broker', async () => {
  seen.length = 0;
  const result = await run('claude', { task: 'list files', cwd });
  assert.deepEqual([result.ok, result.text], [true, 'claude done'], JSON.stringify(result));
  assert.ok(result.session);
  const calls = seen.filter(r => r.url.endsWith('/v1/messages'));
  assert.ok(calls.length && calls.every(r => r.auth));
  const tools = calls.flatMap(r => (r.data.tools || []).map(t => t.name));
  assert.ok(!tools.includes('Bash') && !tools.includes('WebFetch'), 'Claude must not have its own shell or web tools');
  assert.ok(seen.some(r => r.url === '/mcp' && r.auth && r.data.method === 'tools/call' && r.data.params.name === 'shell'));
});
await check('codex uses the relay', async () => {
  seen.length = 0;
  const result = await run('codex', { task: 'say done', cwd });
  assert.deepEqual([result.ok, result.text], [true, 'codex done'], JSON.stringify(result));
  assert.ok(result.session);
  assert.ok(seen.some(r => r.url === '/llm/openai/responses' && r.auth && r.data.stream === true));
});
await check('bad jobs give a JSON error', async () => {
  assert.equal((await run('codex', { task: 'x', cwd: 'relative' })).ok, false);
  assert.equal((await run('nope', { task: 'x', cwd })).ok, false);
});
server.close();
process.exit(failed ? 1 : 0);
