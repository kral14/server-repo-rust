// Disposable panel with a synthetic read-only host report. Never contacts live servers.
const pp=require(process.env.PUPPETEER_PATH),assert=require('node:assert/strict');
const {execFileSync}=require('node:child_process'),{randomUUID}=require('node:crypto');
const docker=(...a)=>execFileSync('docker',a,{encoding:'utf8',timeout:20000}).trim();
const token=randomUUID(), name='md-ui-'+randomUUID().slice(0,8);
const domain='edge-acceptance.mdgate.win';
const testImage=process.env.TEST_IMAGE||'masterdeploy:round6-local';
(async()=>{
let browser,container;
try{
  const imageArgs=['run','-d','--rm','--name',name,'-p','127.0.0.1::3000','--env','MASTERDEPLOY_BOOTSTRAP_TOKEN='+token];
  if(process.env.MOUNT_STATIC==='1') imageArgs.push('-v',require('node:path').resolve('static')+':/app/static:ro');
  imageArgs.push('--env','PATH=/tmp/md-probe:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin',testImage);
  container=docker(...imageArgs);
  const base='http://'+docker('port',container,'3000/tcp')+'/';
  browser=await pp.launch({headless:true,executablePath:process.env.CHROME_PATH});
  const page=await browser.newPage();
  page.setDefaultTimeout(12000);
  await page.setRequestInterception(true);
  const posts=[], errors=[];
  page.on('request',r=>{
    if(!r.url().startsWith(base)) return r.abort();
    if(r.method()==='POST' && r.url()===base+'api/applications'){
      errors.push('unexpected deploy request');
      return r.abort();
    }
    if(r.method()==='POST' && r.url().startsWith(base+'api/gateway/public')) posts.push(r.url());
    return r.continue();
  });
  page.on('dialog',d=>{errors.push('Native dialog: '+d.type());d.dismiss()});
  page.on('pageerror',e=>errors.push(e.message.slice(0,150)));
  const click=async sel=>{await page.waitForSelector(sel,{visible:true});await page.click(sel)};
  await page.goto(base);
  await click('#setup-token');await page.type('#setup-token',token);await page.type('#setup-password','T!2zz'+randomUUID());
  await click('#setup-btn');await page.waitForSelector('.nav-btn[data-tab=applications]');
  const db=sql=>docker('exec',container,'sqlite3','/app/data/masterdeploy.db',sql);
  // The disposable container has no Docker socket. Record synthetic requests only.
  docker('exec',container,'sh','-ec',`mkdir -p /tmp/md-probe
cat >/tmp/md-probe/docker <<'EOF'
#!/bin/sh
case "$1" in
  stop|restart|rm) echo "$*" >> /tmp/md-calls
    if [ -f /tmp/md-deny ]; then echo denied >>/tmp/md-rejected; exit 1; fi
    exit 0;;
  *) exit 1;;
esac
EOF
cat >/tmp/md-probe/curl <<'EOF'
#!/bin/sh
echo 200
EOF
chmod 755 /tmp/md-probe/docker /tmp/md-probe/curl
touch /tmp/md-calls`);
  db("INSERT INTO applications(id,name,repo_url,branch,port,server_id,status,app_ready,service_kind,active_service_kind,active_container_name,active_host_port,active_container_port) VALUES ('probe','demo','https://example.invalid/probe','main',19091,'local-server-id','running',1,'web','web','demo-cand-12345678',41002,8080)");
  const send=async action=>page.evaluate(async action=>{
    const res=await fetch('/api/applications/probe'+(action==='delete'?'':'/'+action),{method:action==='delete'?'DELETE':'POST',headers:{'Content-Type':'application/json'}});
    return [res.status,(await res.text()).slice(0,90)];
  },action);
  const results=[];
  const run=async action=>{
    const res=await send(action);
    const status=db("SELECT status FROM applications WHERE id='probe'");
    const cmds=docker('exec',container,'cat','/tmp/md-calls').split('\n');
    const row={action,res,status,cmd:cmds[cmds.length-1]};
    console.log(row);results.push(row);
  };
  // Fault only the final write, after simulated container cleanup succeeds.
  db("CREATE TRIGGER fail_final_delete BEFORE DELETE ON applications WHEN OLD.id='probe' BEGIN SELECT RAISE(ABORT,'synthetic final write failure'); END;");
  await run('delete');
  db('DROP TRIGGER fail_final_delete');
  await new Promise(resolve=>setTimeout(resolve,500));
  await run('delete');
  assert(results[0].res[0]>=400 && results[0].status!=='' && results[1].res[0]===200 && results[1].status==='',
     'Removing the final DB fault must allow retry without restarting the panel');
} finally {
 if(browser) await browser.close();
 if(container)docker('rm','-f',container);
}
})().catch(e=>{console.error(e.message);process.exitCode=1});

