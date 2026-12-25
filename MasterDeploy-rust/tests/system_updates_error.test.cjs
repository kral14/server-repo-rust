const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const src = fs.readFileSync(
  path.join(__dirname, '..', 'static', 'js', 'system_updates.js'),
  'utf8'
);

const context = {};
vm.createContext(context);
const match = src.match(/function classifyUpdateErrorTitle[\s\S]*?\n\}/);
assert.ok(match, 'classifyUpdateErrorTitle helper must exist');
vm.runInContext(match[0], context);

test('classifyUpdateErrorTitle distinguishes auth, manifest, pull, and generic errors', () => {
  assert.equal(context.classifyUpdateErrorTitle(401, 'unauthorized'), 'İcazə / Sessiya Xətası');
  assert.equal(context.classifyUpdateErrorTitle(403, 'csrf'), 'İcazə / Sessiya Xətası');
  assert.equal(
    context.classifyUpdateErrorTitle(400, "'v1.0.188' versiyasına aid Docker imici GHCR reyestrində təsdiqlənmədi."),
    'Versiya / Reyestr Xətası'
  );
  assert.equal(
    context.classifyUpdateErrorTitle(400, 'Docker pull xətası baş verdi: denied'),
    'Docker Pull Xətası'
  );
  assert.equal(
    context.classifyUpdateErrorTitle(500, 'unexpected'),
    'Yeniləmə Xətası'
  );
});
