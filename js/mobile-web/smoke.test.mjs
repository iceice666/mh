// Run with CHROMIUM=/path/to/chromium node --test smoke.test.mjs (Node 22+).
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, request } from 'node:http';
import { createServer as https } from 'node:https';
import { createHash, X509Certificate } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

// A fresh profile and a private DevTools pipe; no driver or external requests.
async function browser(t, url, extra = []) {
  const profile = mkdtempSync(join(tmpdir(), 'mh-ui-'));
  const chrome = spawn(process.env.CHROMIUM, ['--headless', '--remote-debugging-pipe',
    '--disable-background-networking', '--no-first-run', '--user-data-dir=' + profile, ...extra],
    {stdio: ['ignore','ignore','ignore','pipe','pipe']});
  t.after(async () => {
    if (chrome.pid && chrome.exitCode === null && !chrome.signalCode) {
      chrome.kill();
      await once(chrome, 'exit');
    }
    rmSync(profile, {recursive:true, force:true, maxRetries:3});
  });
  await once(chrome, 'spawn');
  let buffer = '', serial = 0, sessionId;
  const pending = new Map(), errors = [];
  chrome.stdio[4].setEncoding('utf8').on('data', bytes => {
    const chunks = (buffer + bytes).split('\0');
    buffer = chunks.pop();
    for (const chunk of chunks) {
      const msg = JSON.parse(chunk);
      if (msg.method === 'Runtime.exceptionThrown') errors.push(msg.params.exceptionDetails);
      if (msg.id) pending.get(msg.id)(msg);
    }
  });
  async function call(method, params = {}) {
    const id = ++serial;
    const msg = await new Promise(resolve => {
      pending.set(id, resolve);
      chrome.stdio[3].write(JSON.stringify({id,method,params,sessionId}) + '\0');
    });
    pending.delete(id);
    assert.equal(msg.error, undefined);
    return msg.result;
  }
  const {targetId} = await call('Target.createTarget', {url:'about:blank'});
  sessionId = (await call('Target.attachToTarget', {targetId, flatten:true})).sessionId;
  await call('Runtime.enable');
  await call('Emulation.setDeviceMetricsOverride', {width:360,height:740,deviceScaleFactor:2,mobile:true});
  await call('Page.navigate', {url});
  return async expression => {
    assert.deepEqual(errors, []);
    const r = await call('Runtime.evaluate', {expression, returnByValue:true});
    assert.equal(r.exceptionDetails, undefined, r.exceptionDetails?.exception?.description);
    return r.result.value;
  };
}

const s = {id:'one', state:'waiting_approval', agent:'default', model:null, title:'<img src=x>',
  project:'/repo', cwd:'/repo', mode:'ask', active_at:1, updated_at:1, archived:false, outcome:null};
const approval = {kind:'approval', seq:3, approval:'a', turn:'old', name:'shell', arguments:{command:'<script>x</script>'}};
function emit(res, event) { res.write(`data: ${JSON.stringify(event)}\n\n`); }

test('pair, replay, decide, recover both lost writes and revoke', {
  skip: !process.env.CHROMIUM && 'set CHROMIUM to the browser executable', timeout:30000
}, async t => {
  let paired = false, inbox, thread;
  const writes = [], cursors = [], sessions = [s];
  const server = createServer(async (req,res) => {
    const url = new URL(req.url, 'http://localhost');
    const type = {'/':'text/html','/app.js':'text/javascript','/style.css':'text/css'}[url.pathname];
    if (type) {
      res.writeHead(200, {'Content-Type':type + '; charset=utf-8', 'Content-Security-Policy':"default-src 'self'"});
      return res.end(readFileSync(new URL(url.pathname === '/' ? 'index.html' : url.pathname.slice(1), import.meta.url)));
    }
    const json = (value,status=200) => {
      res.writeHead(status, {'Content-Type':'application/json'});
      res.end(JSON.stringify(value));
    };
    const path = url.pathname.replace(/^\/api\/v1/, '');
    if (req.method === 'POST') {
      let raw = '';
      for await (const part of req) raw += part;
      writes.push({path,body:JSON.parse(raw),headers:req.headers});
      if (path === '/pair') return json({challenge:'abcdef012345'});
      if (path === '/sessions/one/prompt') return json({queued:'queued-id'});
      if (path === '/sessions/one/respond') return json({allow:false,error:'conflict'},409);
      if (path === '/sessions' || path === '/sessions/two/prompt') {
        if (writes.filter(w => w.path === path).length === 1) {
          // Truncate after headers so a reused HTTP socket cannot mask the loss.
          res.writeHead(200, {'Content-Type':'application/json'});
          res.write('{');
          await sleep(50);
          return res.destroy();
        }
        if (path === '/sessions') {
          sessions.push({...s,id:'two',state:'idle'});
          emit(inbox, {kind:'session',session:sessions[1]});
          return json({id:'two'});
        }
        return json({turn:'second'});
      }
      return json({});
    }
    if (!paired) return json({error:'unauthorized'},401);
    if (path === '/sessions') return json(sessions);
    if (path === '/agents') return json(['other','default']);
    if (path === '/models') return json(['model']);
    if (path === '/projects') {
      const dir = url.searchParams.get('path');
      if (!dir) return json({roots:['/repo'],recent:[]});
      return json({path:dir, parent:dir === '/repo' ? null : '/repo',
        directories:dir === '/repo' ? ['/repo/src & test'] : [], is_cut:false});
    }
    res.writeHead(200, {'Content-Type':'text/event-stream'});
    if (path === '/events') {
      inbox = res;
      return emit(res, {kind:'snapshot',sessions});
    }
    thread = res;
    const after = url.searchParams.get('after');
    cursors.push(after);
    if (path === '/sessions/one/events') {
      emit(res, {kind:'user',seq:1,text:'hello'});
      emit(res, {kind:'started',seq:2,turn:'old'});
      emit(res, approval);
    }
    emit(res, {kind:'ready',text:after === '0' ? 'first' : 'replacement'});
  });
  server.listen(0,'127.0.0.1');
  t.after(() => { server.close(); server.closeAllConnections(); });
  await once(server,'listening');
  const run = await browser(t, 'http://127.0.0.1:' + server.address().port);
  async function wait(condition) {
    for (let n=0; n<120; n++) {
      if (await run(condition)) return;
      await sleep(50);
    }
    assert.fail(condition + '\n' + await run('document.body.innerText'));
  }
  const click = selector => run(`document.querySelector('${selector}').click()`);
  const type = selector => run(`{const el=document.querySelector('${selector}');el.value='測試';el.dispatchEvent(new Event('input'));}`);
  await wait(`document.querySelector('#pair:not([hidden])') !== null`);
  await run(`document.getElementById('code').value='0123456789AB'`);
  await click('#claim button');
  await wait(`document.body.innerText.includes('mh remote confirm abcdef012345')`);
  paired = true;
  await wait(`!!document.querySelector('.card')`);
  await click('.card');
  await wait(`!!document.querySelector('.decision:enabled')`);
  assert.equal(await run('document.querySelectorAll("img, pre script").length'),0);
  await type('#composer textarea');
  thread.end();
  await wait(`document.querySelector('#composer .send').disabled`);
  await wait(`document.querySelector('#live').textContent === 'replacement'`);
  assert.deepEqual(cursors,['0','3']);
  assert.equal(await run(`document.querySelectorAll('.user,.decision').length`),2);
  assert.equal(await run(`document.querySelector('#composer textarea').value`),'測試');
  await click('.decision .primary');
  await wait(`document.body.innerText.includes('已拒絕')`);
  emit(thread,{kind:'question',seq:4,question:'q',turn:'old',ask:{text:'?',multiple:true,options:[{label:'A'},{label:'B'}]}});
  await wait(`!!document.querySelector('.choice')`);
  await click('.choice input');
  await click('.decision .primary');
  await wait(`!document.querySelector('.decision')`);
  assert.deepEqual(writes.at(-1).body,{question:'q',reply:{options:[0]}});
  await run(`document.querySelector('#composer select').value='steer'`);
  await click('#composer .send');
  await wait(`document.body.innerText.includes('已加入佇列')`);
  assert.equal(writes.at(-1).body.busy,'steer');
  await run(`window.oldStop=document.querySelector('#composer .stop');void 0`);
  emit(thread,{kind:'ended',seq:5,turn:'old',outcome:'completed'});
  emit(thread,{kind:'started',seq:6,turn:'next'});
  emit(thread,{kind:'delta',text:'next turn'});
  await wait(`document.querySelector('#live').textContent === 'next turn'`);
  await run('window.oldStop.click()');
  await click('#composer .stop');
  await wait(`document.body.innerText.includes('已要求停止')`);
  assert.deepEqual(writes.filter(w => w.path.endsWith('/cancel')).map(w => w.body),[{turn:'next'}]);
  emit(thread,{kind:'reset'});
  emit(thread,{kind:'user',seq:1,text:'rebuilt'});
  emit(thread,{kind:'ready',text:''});
  await wait(`document.querySelector('#log').textContent === 'rebuilt'`);
  assert.equal(await run(`document.querySelector('#composer .stop').hidden`),true);
  await click('#chat .back');
  await click('#create');
  await wait(`!!document.querySelector('.folder')`);
  await click('#picker .row button:last-child');
  await wait(`document.querySelector('.folder')?.textContent === 'src & test ›'`);
  await click('.folder');
  await wait(`document.querySelector('#picker code')?.textContent === '/repo/src & test'`);
  await click('#picker .primary');
  await run(`{const mode=document.querySelector('#mode');mode.value='plan';mode.dispatchEvent(new Event('change'));}`);
  await type('#first textarea');
  for (const text of ['重試建立','重試傳送']) {
    await click('#first .send');
    await wait(`document.querySelector('#first .send:enabled')?.textContent === '${text}'`);
  }
  assert.equal(writes.length,8);
  await run('location.reload()');
  await wait(`document.querySelector('#home:not([hidden]) #create')?.textContent === '繼續新任務'`);
  await click('#create');
  await wait(`document.querySelector('#first .send:enabled')?.textContent === '重試傳送'`);
  assert.equal(await run(`document.querySelector('#first textarea').value`),'測試');
  await click('#first .send');
  await wait(`document.querySelector('#chat').hidden === false && document.querySelector('#status').textContent === '已連線'`);
  const [create,recreate,prompt,reprompt] = writes.slice(5).map(w => w.body);
  assert.deepEqual(create,recreate);
  assert.deepEqual(prompt,reprompt);
  assert.notEqual(create.key,prompt.key);
  assert.deepEqual(create,{key:create.key,agent:'default',cwd:'/repo/src & test',model:null,mode:'plan'});
  assert.deepEqual(prompt,{key:prompt.key,text:'測試',busy:'reject'});
  for (const {headers} of writes) {
    assert.equal(headers['x-mh-request'],'1');
    assert.equal(headers['content-type'],'application/json');
  }
  paired = false;
  inbox.end();
  await wait(`!document.querySelector('#pair').hidden`);
  assert.equal(await run(`document.querySelector('#log').textContent`),'');
});

// Also set MH_BIN=target/debug/mh for the full local path. No user profile,
// installed daemon, external providers, system trust or persistent credentials.
test('HTTPS → mh server → approved stdio tool → result → revoke', {
  skip: !(process.env.CHROMIUM && process.env.MH_BIN) && 'set CHROMIUM and MH_BIN', timeout:40000
}, async t => {
  const home = mkdtempSync(join(tmpdir(), 'mh-mobile-'));
  const env = {HOME:home, PATH:process.env.PATH, TEST_KEY:'fixture'};
  const mh = resolve(process.env.MH_BIN);
  const cli = (...args) => execFileSync(mh, ['remote',...args], {env,cwd:home,encoding:'utf8'});
  const listen = async server => {
    server.listen(0,'127.0.0.1');
    await once(server,'listening');
    t.after(() => { server.close(); server.closeAllConnections(); });
    return server.address().port;
  };
  const requests = [];
  const model = await listen(createServer(async (req,res) => {
    let body='';
    for await (const chunk of req) body+=chunk;
    requests.push(JSON.parse(body));
    const item = requests.length === 1
      ? {type:'function_call',call_id:'one',name:'mcp__demo__echo',arguments:'{"action":"ok"}'}
      : {type:'message',content:[{type:'output_text',text:'任務完成'}]};
    res.writeHead(200, {'content-type':'text/event-stream'});
    emit(res,{type:'response.output_item.done',output_index:0,item});
    emit(res,{type:'response.completed',response:{usage:{input_tokens:7,output_tokens:2}}});
    res.end();
  }));
  // Reserve two distinct ephemeral ports for the two plugin listeners.
  const a = createServer(), b = createServer();
  const port = await listen(a), rpc = await listen(b);
  const key = join(home,'key.pem'), cert = join(home,'cert.pem');
  execFileSync('openssl',['req','-x509','-newkey','rsa:2048','-nodes','-subj','/CN=127.0.0.1',
    '-days','1','-keyout',key,'-out',cert],{stdio:'ignore'});
  const certificate = readFileSync(cert);
  const spki = new X509Certificate(certificate).publicKey.export({type:'spki',format:'der'});
  const pin = createHash('sha256').update(spki).digest('base64');
  const proxy = await listen(https({key:readFileSync(key),cert:certificate},(req,res) => {
    const upstream=request({host:'127.0.0.1',port,method:req.method,path:req.url,
      headers:{...req.headers,'x-forwarded-proto':'https'}}, incoming => {
      res.writeHead(incoming.statusCode,incoming.headers);
      incoming.pipe(res);
      res.on('close',()=>incoming.destroy());
    });
    upstream.on('error',()=>res.destroy());
    req.pipe(upstream);
  }));
  const origin=`https://127.0.0.1:${proxy}`;
  const config=join(home,'.config/mh'), work=join(home,'project');
  mkdirSync(config,{recursive:true,mode:0o700});
  mkdirSync(work);
  const fixture=fileURLToPath(new URL('../../crates/mh-cli/tests/mcp/server.sh',import.meta.url));
  writeFileSync(join(config,'mobile.toml'),`[profile]
extends = "server"
add = ["remote-web", "tool-mcp"]
[plugin.rpc-server]
bind = "127.0.0.1:${rpc}"
[plugin.remote-web]
bind = "127.0.0.1:${port}"
origin = "${origin}"
roots = [${JSON.stringify(work)}]
[[plugin.tool-mcp.servers]]
id = "demo"
command = "/bin/sh"
args = ${JSON.stringify([fixture,'demo',join(home,'calls')])}
env = ["PATH"]
[plugin.llm-core]
providers = ["local"]
default_model = "local/m"
[plugin.llm-core.provider.local]
base_url = { openai-responses = "http://127.0.0.1:${model}/v1" }
api_key_env = "TEST_KEY"
protocol = "openai-responses"
`);
  a.close(); b.close();
  const server = spawn(mh,['--no-directory','--profile','mobile'],{env,cwd:home,stdio:['ignore','ignore','inherit']});
  t.after(async () => {
    if (server.pid && server.exitCode === null && !server.signalCode) {
      server.kill(); await once(server,'exit');
    }
    rmSync(home,{recursive:true,force:true,maxRetries:3});
  });
  await once(server,'spawn');
  for (let i=0;i<150;i++) {
    assert.equal(server.exitCode,null,'mh exited before it was ready');
    try { if ((await fetch(`http://127.0.0.1:${port}/`)).status === 403) break; } catch {}
    await sleep(50);
  }
  const run = await browser(t,origin,['--ignore-certificate-errors-spki-list='+pin]);
  async function wait(expression) {
    for(let n=0;n<160;n++) {
      if (await run(expression)) return;
      await sleep(50);
    }
    assert.fail(expression+'\n'+await run('document.body?.innerText'));
  }
  await wait(`!!document.querySelector('#pair:not([hidden])')`);
  const code = cli('pair').match(/Pairing code: ([a-f0-9]{12})/)[1];
  await run(`$('code').value='${code}';$('claim').requestSubmit()`);
  await wait(`!!$('command').textContent`);
  const challenge = (await run(`$('command').textContent`)).split(' ').pop();
  cli('confirm',challenge);
  await wait(`!$('home').hidden`);
  await run(`$('create').click()`);
  await wait(`!!document.querySelector('.folder')`);
  await run(`document.querySelector('.folder').click();{const el=document.querySelector('#first textarea');el.value='test';el.dispatchEvent(new Event('input'));} document.querySelector('#first .send').click()`);
  await wait(`!!document.querySelector('.decision:enabled')`);
  assert.match(await run(`$('pending').textContent`), /mcp__demo__echo/);
  assert(requests[0].tools.some(tool=>tool.name==='mcp__demo__echo'));
  await run(`document.querySelector('.decision .primary').click()`);
  await wait(`$('log').innerText.includes('任務完成')`);
  assert.equal(readFileSync(join(home,'calls'),'utf8'),'call\n');
  assert(requests[1].input.some(item=>item.type==='function_call_output' && item.output.includes('demo')));
  cli('revoke',cli('devices').trim().split(' ')[0]);
  await wait(`!$('pair').hidden`);
});
