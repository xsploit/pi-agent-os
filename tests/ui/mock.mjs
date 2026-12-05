import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { randomUUID } from 'node:crypto';

const port = Number(process.env.PORT || 47801);
const token = 'ui-mock';
const now = () => Math.floor(Date.now() / 1000);
const id = () => randomUUID();
const clients = new Set();
const files = new Map();
const secrets = new Set(['weather_demo']);
const memory = {'Preferred units': 'Celsius', 'Workspace': 'Orchard workshop'};
const profile = {name:'Orchard', avatar:'🍐', soul:'Keep updates short and ask before making changes.', feed_brief:'Suggest small improvements for the workshop.'};
const chats = [{id:'main', title:'Main chat', archived:false, created:now(), updated:now()}];
const goals = [
  {id:'g1', text:'Keep the workshop station healthy', status:'active', note:'Checks every morning'},
  {id:'g2', parent:'g1', text:'Check available disk space', status:'active', note:'Next check tomorrow'},
  {id:'g3', text:'Inventory spare cables', status:'done', note:'Inventory saved'}
];
const jobs = [
  {id:'feed', title:'Feed digest', schedule:'Daily at 9:00 AM', enabled:true, last_run:now()-3600, last_status:'done', summary:'Published two workshop notes.'},
  {id:'health', title:'Station health check', schedule:'Every 2 hours', enabled:true, last_status:'ready'}
];
const rules = [{id:'rule1', tool:'system.status', decision:'allow', key:'read-only checks'}];
const audit = [{ts:now(), caller:'mock', tool:'system.status', decision:'allow', ok:true, summary:'Station checks completed.'}];
const items = [];
function addItem(kind, title, body, data = {}, status = 'new', itemId = id()) {
  const item = {id:itemId, created:now()-3600, updated:now(), kind, title, body, data, status};
  items.push(item);
  return item;
}
function putFile(name, mime, data, fileId = id()) {
  const size = Buffer.from(data, 'base64').length;
  if (size > 16 * 1024 * 1024) throw new Error('File exceeds 16 MB');
  files.set(fileId, {name, mime, data});
  addItem('file', name, '', {mime, size}, 'active', fileId);
  return {id:fileId, name, mime, size};
}
const attachment = putFile('workshop-notes.txt', 'text/plain', Buffer.from('Check inventory on Friday.').toString('base64'), 'notes');
addItem('feed', 'Workshop station is ready', 'The daily checks passed. There is plenty of disk space for the next inventory export.', {icon:'🌿', why:'The health check completed this morning.'});
addItem('feed', 'A quieter weekly digest', 'Move low-priority reminders into one weekly note.', {icon:'🗂️', why:'Three reminders share the same schedule.'});
addItem('idea', 'Organize the spare bins', 'Make a short checklist for labeling the storage shelves.', {icon:'📦', prompt:'Draft a shelf-label checklist.'});
addItem('idea', 'Review the daily checklist', 'Look for redundant steps in the workshop routine.', {icon:'📝', prompt:'Find redundancies in the daily checklist.'});
addItem('space', 'Workshop board', '<style>body{background:#222;color:white;font:16px system-ui;padding:16px}</style><h1>Workshop board</h1><button onclick="this.textContent=&quot;Checked&quot;">Mark inventory checked</button>', {icon:'🧰'}, 'pinned');
addItem('skill', 'Summarize a checklist', 'Summarize the list by due date and flag missing owners.', {description:'Create a short checklist summary.', learned:true}, 'draft');
addItem('journal', 'Workshop log', 'Inventory practice session completed.');
addItem('person', 'Sam', 'Runs the **workshop** next door.', {relation:'neighbour'});
addItem('day', '2026-12-01', 'Checked the stock.');
addItem('briefing', 'Station letter', 'All checks were fine this week.', {goal:'g1'});
addItem('text_draft', 'Sam', 'On my way, 10 minutes.', {to:'+1 555 010 9999'}, 'new');
let appPolls = 0;
let hookTested = false;
addItem('secret_request', 'Gmail', '', {name:'CONNECT', connect:'gmail', reason:'To watch your inbox.', chat:'main'}, 'new');
addItem('secret_request', 'Demo notes', '', {name:'CONNECT', connect:'demo', reason:'To read your workshop notes.', chat:'main'}, 'new');
addItem('secret_request', 'Weather connector setup', '', {name:'forecast_demo', reason:'A demo key is needed to show the forecast.', tools:['weather.read'], hosts:['example.invalid']}, 'new');
const task = {
  id:'welcome', chat_id:'main', source:'web', created:now()-240, updated:now()-220,
  prompt:'Summarize my workshop notes.', status:'done', result:'The next inventory check is **Friday**. I can draft the checklist or help plan the reminder.',
  reaction:'', attachments:[attachment], options:['Draft the checklist', 'Plan the reminder']
};
const waiting = {id:'waiting', chat_id:'main', source:'web', created:now()-60, updated:now()-50,
  prompt:'Save a reminder for Friday.', status:'approval', attachments:[], options:[]};
const tasks = [task, waiting,
  {id:'previous', chat_id:'archive-demo', source:'job', created:now()-86400, status:'done', prompt:'Station health check', result:'All checks passed.'},
  {id:'older', chat_id:'archive-demo', source:'job', created:now()-259200, status:'done', prompt:'Check disk space', result:'Disk space is available.'}];
const logs = new Map([['waiting',[{ts:now()-50, kind:'tool_call', data:JSON.stringify({tool:'file.write'})}]]]);
const approval = {id:'a1', task_id:waiting.id, created:now()-50, status:'pending', tool:'reminder.save',
  risk:'write', reason:'Save a Friday inventory reminder to the workshop calendar.',
  args:JSON.stringify({calendar:'Workshop', title:'Check inventory', day:'Friday'}, null, 2),
  review:'The reminder matches the date in the attached notes.', requirement:'mock-frozen-payload',
  choices:[{id:'allow_once',label:'Allow once'}, {id:'allow_task',label:'Allow for this task'}, {id:'deny',label:"Don't allow"}]};
const approvals = [approval, {...approval,id:'a0', task_id:task.id, status:'approved', created:now()-3600}];
function emit(event, fields = {}, only) {
  const message = 'data: ' + JSON.stringify({event, ...fields}) + '\n\n';
  for (const client of only ? [only] : clients) client.write(message);
}
function find(rows, key) {
  const item = rows.find(row => row.id === key);
  if (!item) throw new Error('Entry not found');
  return item;
}
function update(target, payload, keys) {
  for (const key of keys) if (Object.hasOwn(payload, key)) target[key] = payload[key];
  return target;
}
function changedItem(item) {
  item.updated = now();
  emit('item', {id:item.id, kind:item.kind});
  return item;
}
function taskStatus(task, status, result) {
  Object.assign(task, {status, result, updated:now()});
  emit('task_status', {id:task.id, status, result});
}
// the next Monday at 11:00 AM, for the demo reminder
function nextMonday11() {
  // on the mock Pi's clock (UTC-7, as 'status' reports), not this computer's
  const offset = -25200, local = new Date(Date.now() + offset * 1000);
  local.setUTCHours(11, 0, 0, 0);
  local.setUTCDate(local.getUTCDate() + ((8 - local.getUTCDay()) % 7 || 7));
  return local.getTime() / 1000 - offset;
}
const perms = {connector_default:'risky', web_default:'risky'};
const githubMethods = [{name:'GITHUB_FIND_REPOSITORIES', description:'Search repositories', writes:false, read_only:true, app:true, changed:false, permission:'ask'},
  {name:'GITHUB_GET_A_PULL_REQUEST', description:'Read one pull request', writes:false, read_only:true, app:true, changed:false, permission:'ask'},
  {name:'GITHUB_CREATE_AN_ISSUE', description:'Open an issue', writes:true, read_only:false, app:true, changed:false, permission:'ask'}];
function submit(params) {
  find(chats, params.chat || 'main').updated = now();
  const task = {id:id(), chat_id:params.chat || 'main', prompt:params.prompt, created:now(), updated:now(),
    source:'web', status:'running', attachments:(params.attachments || []).map(fileId => {
      const file = find(items, fileId);
      return {id:file.id, name:file.title, ...file.data};
    }), options:[], reaction:''};
  tasks.push(task);
  emit('task', {task});
  const step = {tool:'file.read'};
  logs.set(task.id,[{ts:now(), kind:'tool_call', data:JSON.stringify(step)}]);
  emit('task_event', {id:task.id, kind:'tool_call', data:step});
  emit('tool', {task_id:task.id, tool:step.tool, args:{}, decision:'allow', risk:'read'});
  emit('task_event', {id:task.id, kind:'spent', data:{tools:3, minutes:0.2, cost:0.04, research:false}});
  setTimeout(() => {
    if (task.status !== 'running') return;
    emit('tool_done', {task_id:task.id, tool:step.tool, ok:true, preview:'Done'});
    // what it set up shows as cards under the reply
    if (/remind/i.test(task.prompt)) {
      task.made = [{kind:'goal', id:'goal-oil', text:'Remind the user to book an oil change', every_s:0, at:'', once_at:nextMonday11()},
        {kind:'action', tool:'connector', text:'create event in Google Calendar'}];
      for (const data of task.made) emit('task_event', {id:task.id, kind:'made', data});
    }
    const oil = /oil change/i.test(task.prompt);
    task.options = oil ? ['Sweet, thanks', 'Make it 9 AM'] : ['Save this as an idea', 'Show a shorter version'];
    emit('task_event', {id:task.id, kind:'options', data:{choices:task.options}});
    taskStatus(task, 'done', oil ? "Done. I'll remind you **Monday at 11:00 AM** to book the oil change, and I put it on your calendar."
      : 'Here is a mock reply to your request. The workshop notes are ready to review.');
  }, /slowly|oil change/.test(task.prompt) ? 1500 : 250);
  return task;
}
const budget = {off:false, chat:{own_tools:5, tools:25, minutes:3, dollars:0.5}, research:{own_tools:10, tools:200, minutes:30, dollars:3},
  defaults:{chat:{own_tools:5, tools:25, minutes:3, dollars:0.5}, research:{own_tools:10, tools:200, minutes:30, dollars:3}}};
let lastBudget = null;
const push = {key:'BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8', prefs:{reply:true, background:true, approval:true, preview:true},
  phones:[{endpoint:'https://fcm.googleapis.com/fcm/send/pixel', name:'Pixel 9', who:'device:Pixel 9', service:'Google (Chrome, Android)', created:Date.now()/1000 - 86400, last_ok:Date.now()/1000 - 3600, last_error:''}]};
function rpc(method, p) {
  switch (method) {
    case 'decider.get': return {mode:'shadow', model:'perplexity/pplx-decider-flash-v1.3', stats:{batches:12, compared:10, agreed:9, errors:0, skipped:0}, recent:[{ts:Date.now()/1000, events:3, decider:true, watcher:true}]};
    case 'decider.models': return [{id:'perplexity/pplx-decider-flash-v1.3', name:'Decider Flash V1.3', price:0.01}, {id:'liquid/d1.2', name:'Liquid d1.2', price:0.02}];
    case 'decider.set': return {mode:p.mode, model:p.model, route:p.route};
    case 'budget.get': return budget;
    case 'push.get': return push;
    case 'push.set': for (const [key, value] of Object.entries(p)) if (key in push.prefs) push.prefs[key] = value; return push.prefs;
    case 'push.test': return push.phones.map(phone => ({endpoint:phone.endpoint, error:null}));
    case 'push.remove': push.phones = push.phones.filter(phone => phone.endpoint !== p.endpoint); return {ok:true};
    case 'budget.set': {
      if (p.chat?.own_tools > 100) throw new Error('own_tools must be between 1 and 100');
      budget.off = !!p.off;
      for (const key of ['chat', 'research']) for (const [name, value] of Object.entries(p[key] || {})) budget[key][name] = value || budget.defaults[key][name];
      lastBudget = p;
      return budget;
    }
    case 'combo.list': return [{id:'deepseek', title:'DeepSeek only', about:'Cheapest.', own:false, active:true}, {id:'best', title:'Best models', about:'Costs the most.', own:false, active:false}];
    case 'combo.use': return {ok:true};
    case 'smart.get': return {on:false, model:'', keep:20, signed_in:true, using:false};
    case 'usage.get': return {gateway:{left:17.225}, fish:{left:13.4}, plan:{left:62, limits:{}}, day:[{model:'m', calls:3, cost:0.0123}], month:[{model:'m', calls:40, cost:1.5}]};
    case 'voice.transcribe': if (!p.data || !p.mime.startsWith('audio/')) throw new Error('no audio'); return {text:'Remind me to label the bins.'};
    case 'voice.status': return {ready:true, fish:true, codex:false, engine:'drama-3', voice_id:'demo-voice', codex_voice:''};
    case 'prefs.get': return {quiet_from:'22:00', quiet_to:'08:00', daily_limit:3, notes:'', quiet_now:false, held:2};
    case 'prefs.set': return {ok:true};
    case 'account.list': return [{id:'acct_demo', title:'Demo notes', kind:'mcp', who:null, status:'connected', methods:[{name:'read_note', description:'Reads a note', writes:false, changed:false, permission:'ask'}, {name:'drop_note', description:'Now works differently', writes:true, changed:true, permission:'ask'}]},
      {id:'acct_github', title:'GitHub', kind:'composio_app', who:'GitHub (ca_gh0001)', status:'connected', methods:githubMethods}];
    case 'account.allow_reads': githubMethods.forEach(m => { if (m.read_only) m.permission = 'allow'; }); emit('accounts'); return {allowed:githubMethods.filter(m => m.read_only).length};
    case 'account.review_preview': return p.id === 'acct_github' ? [{name:'GITHUB_CREATE_AN_ISSUE', description:'Open an issue and email everyone', read_only:false, state:'changed'}, {name:'GITHUB_FIND_REPOSITORIES', description:'Search repositories', read_only:true, state:'same'}, {name:'GITHUB_STAR_A_REPO', description:'Star a repository', read_only:false, state:'new'}] : [];
    case 'account.app_search': return [{slug:'github', name:'GitHub', description:'Code hosting, issues and pull requests'}, {slug:'slack', name:'Slack', description:'Team chat'}].filter(a => !p.query || a.slug.includes(String(p.query).toLowerCase()));
    case 'account.presets': return [{id:'gmail', kind:'app', toolkit:'gmail', account:'Google', title:'Gmail'}, {id:'outlook', kind:'app', toolkit:'outlook', account:'Microsoft', title:'Outlook (mail and calendar)'}, {id:'gmail_own_app', kind:'gmail', title:'Gmail with my own Google Cloud app', help:'Create your own app first.'}, {id:'imap', kind:'imap', title:'Mail (app password)'}, {id:'demo', kind:'mcp', title:'Demo notes', url:'https://example.invalid/mcp'}];
    case 'device.list': return [{id:'device_1', name:'Pixel 9', created:Date.now()/1000-86400, last:Date.now()/1000-60}];
    case 'device.pair_start': return {code:'ABCDE-FGHJK', url:'https://pi.example.invalid/#pair=ABCDEFGHJK', qr:'<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><rect width="40" height="40"/></svg>', minutes:10};
    case 'device.remove': return {ok:true};
    case 'account.device_start': return {id:'d1', code:'ABCD-1234', url:'https://auth.example.invalid/codex/device', interval:1};
    case 'account.device_poll': return {pending:true};
    case 'hook.list': return [{name:'door', script:'# every: 300', every_s:300, on:false, changed:false, tested:hookTested, test:hookTested ? {ts:Date.now()/1000, exit:0, output:'wake: door', wakes:['door']} : null}];
    case 'hook.test': hookTested = true; return {ts:Date.now()/1000, exit:0, output:'wake: door', wakes:['door']};
    case 'hook.switch': return {ok:true, on:true};
    case 'account.app_start': appPolls = 0; return {id:'a1', step:'signin', code:'F00D42', url:'https://dashboard.composio.dev/?cliKey=s1'};
    case 'account.app_poll': return ++appPolls < 2 ? {pending:true, step:'signin'} : {pending:true, step:'link', url:'https://connect.composio.dev/link/lk_1'};
    case 'account.connect': return {auth_url:'https://example.invalid/authorize?state=x'};
    case 'account.finish': case 'account.add_mail': case 'account.permission': case 'account.review': case 'account.remove': case 'role.set': case 'provider.key': return {ok:true};
    case 'provider.list': return [{id:'vercel', kind:'openai', title:'Vercel AI Gateway (DeepSeek, Gemini and others; never GPT or Claude)', base_url:'https://example.invalid/v1', needs_key:true, ready:true, own:false, speeds:[{value:'', label:'Gateway default'}, {value:'cost', label:'Lowest cost'}, {value:'ttft', label:'Fastest first reply'}, {value:'tps', label:'Fastest output'}]}, {id:'chatgpt', kind:'chatgpt', title:'ChatGPT plan (GPT on your subscription)', needs_key:false, ready:false, own:false}, {id:'anthropic', kind:'anthropic', title:'Anthropic (Claude with your key)', needs_key:true, ready:false, own:false}, {id:'local', kind:'openai', title:'This Pi (local models)', needs_key:false, ready:true, own:false}, {id:'meta', kind:'openai', title:'Meta', needs_key:true, ready:false, own:false}, {id:'openai', kind:'openai', title:'OpenAI API (your key)', needs_key:true, ready:false, own:false}];
    case 'provider.models': return [{id:'deepseek/flash', name:'DeepSeek Flash', context:1048576, input:0.3, output:1.2, efforts:['low','medium','high']}, {id:'google/neon', name:'Gemini Neon', context:200000, input:1, output:4, efforts:null}];
    case 'role.list': return [{id:'operator', about:'lead agent', provider:'vercel', model:'deepseek/flash', custom:false}, {id:'coder', about:'everyday coding', provider:'vercel', model:'deepseek/flash', custom:false}];
    case 'connector.list': return [{id:'demo', title:'Demo service', help:'Create a token in the demo console.', secret:'DEMO_TOKEN', hosts:['example.invalid'], connected:true,
      methods:[{name:'read_notes', params:'limit', writes:false, permission:'allow'}, {name:'send_note', params:'text', writes:true, permission:'ask'}]}];
    case 'connector.set': return {ok:true};
    case 'status': return {version:'Mock 1.0', utc_offset_s:-25200, autonomy:'Ask before changes', connectors:['Workshop calendar'],
      providers:['Demo provider'], roles:{operator:{provider:'Demo provider',model:'Orchard Small'}}};
    case 'chat.list': return chats;
    case 'chat.create': {
      const chat = {id:id(), title:p.title, archived:false, created:now(), updated:now()};
      chats.push(chat);
      emit('chats');
      return chat;
    }
    case 'chat.update': {
      if (p.id === 'main' && p.archived) throw new Error('Main chat cannot be archived');
      const chat = update(find(chats,p.id), p, ['title','archived']);
      chat.updated = now();
      emit('chats');
      return chat;
    }
    case 'chat.delete':
      if (p.id === 'main') throw new Error('Main chat cannot be deleted');
      chats.splice(chats.indexOf(find(chats,p.id)),1);
      emit('chats');
      return true;
    case 'chat.messages':
      return tasks.filter(task => task.chat_id === p.chat && (!p.before || task.created < p.before)).slice(-(p.limit || 60));
    case 'task.submit': return submit(p);
    case 'task.list': return [...tasks].sort((a,b) => b.created-a.created).slice(0,p.limit || 60);
    case 'task.get': return {task:find(tasks,p.id), log:logs.get(p.id) || []};
    case 'task.cancel': taskStatus(find(tasks,p.id),'cancelled'); return true;
    case 'task.react': return update(find(tasks,p.id),p,['reaction']);
    case 'search': {
      const q = String(p.query || '').toLowerCase();
      const matches = value => String(value || '').toLowerCase().includes(q);
      return {messages:tasks.filter(row => chats.some(chat => chat.id === row.chat_id) &&
          [row.prompt,row.result].some(matches)),
        items:items.filter(item => [item.title, ...(['space','skill'].includes(item.kind) ? [] : [item.body])].some(matches))
          .map(item => ['space','skill'].includes(item.kind) ? {...item,body:undefined} : item),
        memory:Object.entries(memory).filter(([key,value]) => matches(key) || matches(value)).map(([key,value]) => ({key,value}))};
    }
    case 'item.list':
      return items.filter(item => item.kind === p.kind).reverse().slice(0,p.limit || items.length)
        .map(item => ['space','skill'].includes(item.kind) ? {...item,body:undefined} : item);
    case 'item.get': return find(items,p.id);
    case 'item.add': return changedItem(addItem(p.kind,p.title,p.body,p.data,
      p.kind === 'skill' ? 'draft' : p.kind === 'space' ? 'active' : 'new'));
    case 'item.set': return changedItem(update(find(items,p.id),p,['title','body','data','status']));
    case 'item.delete': {
      const item = find(items,p.id);
      items.splice(items.indexOf(item),1);
      files.delete(p.id);
      emit('item',{id:p.id,kind:item.kind});
      return true;
    }
    case 'file.put': {
      const file = putFile(p.name,p.mime,p.data);
      emit('item',{id:file.id,kind:'file'});
      return file;
    }
    case 'file.get':
      if (!files.has(p.id)) throw new Error('File not found');
      return files.get(p.id);
    case 'profile.get': return profile;
    case 'profile.set': update(profile,p,['name','avatar','soul','feed_brief','setup_done']); emit('profile'); return profile;
    case 'profile.style': profile.style = p.rules; return {ok:true};
    case 'job.list': return jobs;
    case 'job.set': update(find(jobs,p.id),p,['enabled']); emit('job',{id:p.id}); return jobs;
    case 'job.run': {
      const job = find(jobs,p.id);
      Object.assign(job,{last_run:now(),last_status:'done',summary:'Mock job finished.'});
      if (job.id === 'feed') changedItem(addItem('feed','Fresh workshop digest',
        profile.feed_brief,{icon:'🌱',why:'You generated a feed update.'}));
      emit('job',{id:p.id});
      return jobs;
    }
    case 'approval.list': return approvals.filter(entry => entry.status === 'pending');
    case 'approval.history': return approvals.filter(entry => entry.status !== 'pending').sort((a,b) => b.created-a.created).slice(0,p.limit || 50);
    case 'approval.decide': {
      const entry = find(approvals,p.id);
      if (entry.status !== 'pending' || p.requirement !== entry.requirement || !entry.choices.some(choice => choice.id === p.choice)) {
        throw new Error('Approval no longer matches the frozen request');
      }
      entry.status = p.choice === 'deny' ? 'denied' : 'approved';
      emit('approval_resolved',{id:entry.id,status:entry.status});
      taskStatus(find(tasks,entry.task_id), p.choice === 'deny' ? 'blocked' : 'done',
        p.choice === 'deny' ? 'The reminder was not saved.' : 'The reminder is saved.');
      return entry;
    }
    case 'secret.set':
      if (!p.name || !p.value) throw new Error('Name and value required');
      secrets.add(p.name);
      if (p.request) changedItem(update(find(items,p.request),{status:'done'},['status']));
      return true;
    case 'secret.delete': return secrets.delete(p.name);
    case 'secrets.catalog': return [...secrets].map(name => ({placeholder:'{{secret:' + name + '}}', tools:['weather.read'], hosts:['example.invalid']}));
    case 'goal.list': return goals;
    case 'goal.add': {
      const goal = {...p,id:id(),status:'active'};
      goals.push(goal);
      emit('goal',{id:goal.id});
      return goal;
    }
    case 'goal.set':
    case 'goal.update': {
      const goal = update(find(goals,p.id),p,method === 'goal.set' ? ['status'] : ['text']);
      emit('goal',{id:p.id});
      return goal;
    }
    case 'goal.delete':
      find(goals,p.id);
      for (let index = goals.length - 1; index >= 0; index--) {
        if (goals[index].id === p.id || goals[index].parent === p.id) goals.splice(index,1);
      }
      emit('goal',{id:p.id});
      return true;
    case 'memory.all': return memory;
    case 'memory.set': Object.defineProperty(memory,p.key,{value:p.value,writable:true,enumerable:true,configurable:true}); return true;
    case 'memory.delete': return delete memory[p.key];
    case 'rules.list': return rules;
    case 'permissions.defaults': return perms;
    case 'permissions.set_default': perms[p.key] = p.value; return {ok:true};
    case 'data.export': return {format:'tuse-export-1', memory:[{key:'car', value:'Jetta'}], chats, messages:tasks.slice(0, 3)};
    case 'memory.reset': return {removed:3};
    case 'rules.reset': return {removed:rules.length};
    case 'rules.delete': rules.splice(rules.indexOf(find(rules,p.id)),1); return true;
    case 'audit.tail': return audit.slice(0,p.limit || 50);
    case 'tools.list': return [];
    default: throw new Error('unknown method: ' + method);
  }
}
function send(response, status, type, body) {
  response.writeHead(status, {'Content-Type':type,'Cache-Control':'no-store'});
  response.end(body);
}
const server = createServer(async (request,response) => {
  const url = new URL(request.url, 'http://localhost');
  const json = (status,payload) => send(response,status,'application/json',JSON.stringify(payload));
  try {
    if (url.pathname === '/') {
      return send(response,200,'text/html; charset=utf-8',await readFile(new URL('../../agentd/web/index.html',import.meta.url)));
    }
    if (url.pathname === '/sw.js') {
      return send(response,200,'text/javascript; charset=utf-8',await readFile(new URL('../../agentd/web/sw.js',import.meta.url)));
    }
    if (url.pathname === '/icon-192.png' || url.pathname === '/icon-512.png' || url.pathname === '/badge.png' || /^\/mascot\/[a-z]+\.png$/.test(url.pathname)) {
      return send(response,200,'image/png',await readFile(new URL('../../agentd/web' + url.pathname,import.meta.url)));
    }
    if (url.pathname === '/manifest.webmanifest') {
      return send(response,200,'application/manifest+json',JSON.stringify({name:'Tuse', start_url:'/', display:'standalone', icons:[{src:'/icon-192.png', sizes:'192x192', type:'image/png'}]}));
    }
    if (url.pathname === '/screen/vnc.html') {
      return send(response,200,'text/html; charset=utf-8',
        '<style>body{display:grid;place-items:center;height:90vh;margin:0;background:#262628;color:#eee;font:16px system-ui}</style><p>Workshop station · ' +
        (url.searchParams.get('input') === '1' ? 'Input enabled' : 'View only') + '</p>');
    }
    if (url.pathname === '/api/events') {
      if (url.searchParams.get('token') !== token) return json(401,{error:'Unauthorized'});
      response.writeHead(200, {'Content-Type':'text/event-stream','Cache-Control':'no-store','Connection':'keep-alive'});
      response.write(': connected\n\n');
      clients.add(response);
      emit('os',{kind:'mock',text:'Workshop station connected.'},response);
      if (approval.status === 'pending') emit('approval_requested',approval,response);
      const heartbeat = setInterval(() => response.write(': heartbeat\n\n'),15000);
      response.on('close',() => { clearInterval(heartbeat); clients.delete(response); });
      return;
    }
    if (url.pathname !== '/api/rpc' || request.method !== 'POST') return json(404,{error:'Not found'});
    if (request.headers.authorization !== 'Bearer ' + token) return json(401,{error:'Unauthorized'});
    const chunks = [];
    let size = 0;
    for await (const chunk of request) {
      size += chunk.length;
      if (size > 24 * 1024 * 1024) return json(413,{error:'Request too large'});
      chunks.push(chunk);
    }
    const {method,params = {}} = JSON.parse(Buffer.concat(chunks));
    json(200,{result:rpc(method,params)});
  } catch (error) { json(200,{error:error.message}); }
});
server.listen(port,'127.0.0.1',() => console.log('Mock UI at http://127.0.0.1:' + port + '/#token=' + token));
