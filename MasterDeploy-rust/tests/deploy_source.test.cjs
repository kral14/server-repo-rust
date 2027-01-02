const test=require('node:test'), assert=require('node:assert/strict'), vm=require('node:vm'), fs=require('node:fs');
const read=name=>fs.readFileSync(__dirname+'/../static/js/'+name+'.js','utf8');
for(const type of ['image','git']) test(type+' source fields on create and edit',async()=>{
 const image='ghcr.io/example/api:v1', git='https://github.com/example/api.git';
 const values={'wiz-app-name':'demo','wiz-app-port':'8080','wiz-app-server':'test','wiz-deploy-type':type,'wiz-registry-image':image,'wiz-app-repo':git,'settings-deploy-type':type,'settings-registry-image':image,'settings-repo-url':git};
 let sent;
 const ctx=vm.createContext({console,getSettingsEnvVarsString(){return ""},addActivityLog(){},alert(){},document:{getElementById:id=>id==='create-service-modal'?null:{value:values[id]||''},querySelectorAll:()=>[]},fetch:async(url,options)=>{sent=JSON.parse(options.body);return {ok:false,text:async()=>''}}});
 const wizard=read('wizard_module'), details=read('app_details_module');
 vm.runInContext(wizard.slice(wizard.indexOf('async function handleWizardDeploy')),ctx);
 vm.runInContext(details.slice(details.indexOf('let settingsCurrentBuildType'),details.indexOf('\n}',details.indexOf('function buildSettingsPayload'))+2),ctx);
 await ctx.handleWizardDeploy();
 for(const data of [sent,ctx.buildSettingsPayload()]){
   assert.equal(data.repo_url,type==='git'?git:'');
   assert.equal(data.registry_image,type==='image'?image:null);
 }
});

for (const mode of ['auto', 'dockerfile', 'buildpack', 'image']) {
  test('wizard submits and deploys the selected mode: ' + mode, async () => {
    const values = {
      'wiz-app-name': 'demo', 'wiz-app-port': '8082', 'wiz-app-server': 'test',
      'wiz-deploy-type': mode === 'image' ? 'image' : 'git',
      'wiz-app-repo': 'https://github.com/example/api.git',
      'wiz-registry-image': 'ghcr.io/example/api:v1',
      'wiz-build-mode': mode === 'image' ? 'buildpack' : mode,
      'wiz-bp-build-command': 'npm run build', 'wiz-df-path': 'ops/Dockerfile'
    };
    const requests = [], deployments = [];
    const ctx = vm.createContext({
      console, wizSelectedBuildOption: mode === 'buildpack' ? 'dockerfile' : 'buildpack',
      document: {
        getElementById: id => id in values ? {value: values[id]} : null,
        querySelectorAll: () => []
      },
      fetch: async (url, options) => {
        requests.push([url, options.method, JSON.parse(options.body)]);
        return {ok: true, json: async () => ({id: 'demo'})};
      },
      clearWizardDraft() {}, addActivityLog() {}, closeModal() {}, loadApplications() {},
      openAppDetails(id) { ctx.currentAppDetailsId = id; },
      deployApp(id) { deployments.push(id); }, alert(message) { assert.fail(message); }
    });
    const js = read('wizard_module');
    vm.runInContext(js.slice(js.indexOf('async function handleWizardDeploy')), ctx);
    await ctx.handleWizardDeploy();
    assert.equal(requests.length, 1);
    const [[url, method, data]] = requests;
    assert.deepEqual([url, method], ['/api/applications', 'POST']);
    assert.equal(data.build_mode, mode);
    assert.equal(data.build_pack_type, mode);
    assert.equal(data.build_command, mode === 'buildpack' ? 'npm run build' : null);
    assert.equal(data.dockerfile_path, ['auto', 'dockerfile'].includes(mode) ? 'ops/Dockerfile' : null);
    assert.deepEqual(deployments, ['demo']);
  });
}


