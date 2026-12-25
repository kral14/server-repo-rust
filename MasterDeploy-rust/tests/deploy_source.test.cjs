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


