const fs = require('node:fs');
const vm = require('node:vm');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const test = require('node:test');
const badge = {style:{}};
const context = vm.createContext({document:{getElementById:()=>badge}, AbortController, clearTimeout, setTimeout,
    localStorage:{getItem:()=>JSON.stringify({maxRetries:1})}});
vm.runInContext(fs.readFileSync(__dirname+'/../static/js/servers_module.js','utf8'),context);
test('flattened SSH key preserves key material',()=>{
    const key=crypto.generateKeyPairSync('rsa',{modulusLength:2048}).privateKey;
    const pem=key.export({type:'pkcs1',format:'pem'});
    for(const value of [pem,pem.split('\n').join(''),pem.split('\n').join(' '),pem.split('\n').join('\\n')]){
        assert.ok(crypto.createPrivateKey(context.normalizeServerKey(value)).equals(key));
    }
    assert.equal(context.normalizeServerKey(''),'');
});
test('manual check cancels scheduled pause',async()=>{
    context.loadServerLiveMetrics=()=>{};
    context.fetch=async()=>({ok:true,json:async()=>({success:false,error:'test'})});
    assert.equal(await context.checkConnection('test'),false);
    assert.ok(vm.runInContext('serverRetryState.test.isPaused',context));
    context.fetch=async()=>({ok:true,json:async()=>({success:true})});
    assert.equal(await context.checkConnection('test'),true);
    assert.match(badge.innerHTML,/Qoşulub/);
});
