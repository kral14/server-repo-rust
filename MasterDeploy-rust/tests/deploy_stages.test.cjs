const test = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const fs = require('node:fs');
const ctx = vm.createContext({window:{}});
vm.runInContext(fs.readFileSync(__dirname+'/../static/js/deploy_terminal.js','utf8'),ctx);

const git = `Connecting to server test
[1/5] Yığım qovluğu və yazma icazəsi yoxlanılır...
[SUCCESS] Layihə qovluğu hazırdır.
[2/5] Git repository
[3/5] Docker image build
#9 [5/5] COPY . .
#9 DONE 99.9s`;
const states = (text, status) => ctx.deploymentStageStates(text,status).join(' ');
test('one running stage, no false progress from Dockerfile layers',()=>{
  assert.equal(states(git,'building'),'done done running waiting waiting');
  assert.equal(states(git+'\n[4/5] Keçid\n[5/5] Yeni konteyner','deploying'),'done done done done running');
  assert.equal(states(git,'success'),'done done done done done');
});
test('failure and cancellation do not fail later steps',()=>{
  assert.equal(states(git,'failed'),'done done error skipped skipped');
  assert.equal(states(git,'cancelled'),'done done cancelled skipped skipped');
  assert.equal(states('','queued'),'waiting waiting waiting waiting waiting');
});
test('registry skips Docker build only after pull',()=>{
  const image='[2/5] Registry imici';
  assert.equal(states(image,'building'),'done running waiting waiting waiting');
  assert.equal(states(image+'\n[3/5] Docker build mərhələsi keçildi\n[4/5] Keçid','deploying'),'done done skipped running waiting');
  assert.equal(states(image,'success'),'done done skipped done done');
});
test('duration uses actual timestamps or remains empty',()=>{
  ctx.currentDeploymentStatus='success';
  ctx.currentDeploymentCreatedAt='2027-01-01 10:01:00';
  assert.equal(ctx.getDeploymentTotalTime(),'');
  vm.runInContext("currentDeploymentFinishedAt='2027-01-01T10:03:27Z'",ctx);
  assert.equal(ctx.getDeploymentTotalTime(),'Müddət 02:27');
});
