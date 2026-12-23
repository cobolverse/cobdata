// Use the built site in a real browser: node tools/check-site.mjs [build/site]
// Needs playwright. Screenshots go to build/shots.
import { createRequire } from 'node:module';
import { createServer } from 'node:http';
import { readFile, mkdir } from 'node:fs/promises';
import { extname, join, resolve } from 'node:path';
import assert from 'node:assert/strict';

const require = createRequire(import.meta.url);
const { chromium } = require('playwright');
const root = resolve(process.argv[2] ?? 'build/site');
const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml', '.wasm': 'application/wasm', '.woff2': 'font/woff2' };
const server = createServer(async (q, r) => {
  const path = new URL(q.url, 'http://x').pathname;
  try {
    const body = await readFile(join(root, path === '/' ? 'index.html' : path));
    r.writeHead(200, { 'content-type': types[extname(path)] ?? 'text/html' }).end(body);
  } catch { r.writeHead(404).end(); }
}).listen(0, '127.0.0.1');
await new Promise(ok => server.once('listening', ok));
await mkdir('build/shots', { recursive: true });

const browser = await chromium.launch();
const problems = [];
const open = async (name, width, height) => {
  const page = await browser.newPage({ viewport: { width, height }, deviceScaleFactor: 2 });
  page.setDefaultTimeout(5000);
  page.on('console', m => m.type() === 'error' && problems.push(`${name}: ${m.text()}`));
  page.on('pageerror', e => problems.push(`${name}: ${e.message}`));
  page.on('request', r => r.url().startsWith(`http://127.0.0.1:${server.address().port}/`) || problems.push(`${name}: asked for ${r.url()}`));
  await page.goto(`http://127.0.0.1:${server.address().port}/`);
  await page.waitForSelector('html[data-ready]');
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0, `${name}: scrolls sideways`);
  return page;
};
const file = async (page, button) => {
  const [d] = await Promise.all([page.waitForEvent('download'), page.click(button)]);
  return { name: d.suggestedFilename(), bytes: await readFile(await d.path()) };
};
const edit = async (page, id, change) => {
  const before = await page.inputValue(id);
  const after = change(before);
  assert.notEqual(after, before, `the edit of ${id} changed nothing`);
  await page.fill(id, after);
  await page.waitForTimeout(500);
};

const page = await open('desktop', 1440, 900);
const status = () => page.textContent('#status');
assert.equal(await status(), '3 records.');

// a field is marked in all three panels
await page.locator('.b.a, .b.z').nth(32).hover();
assert.match(await page.textContent('#readout'), /CARD-LAST-4 PIC 9\(4\)/);
assert.equal(await page.textContent('#book-marks mark'), 'CARD-LAST-4');
assert.equal(await page.textContent('#out-marks mark'), '4242');
assert.equal(await page.locator('#codes .on').textContent(), '4');
await page.screenshot({ path: 'build/shots/desktop.png' });
await page.screenshot({ path: 'build/shots/full.png', fullPage: true });

// editing the JSON changes the bytes, and CSV then shows the edit
await edit(page, '#out', s => s.replace('4242', '1977'));
assert.match(await page.textContent('#dump'), /F1.*F9.*F7.*F7/s);
assert.equal(await status(), '3 records.');
await page.click('[data-to=csv]');
await page.waitForFunction(() => document.getElementById('out').value.startsWith('order_id,'));
await edit(page, '#out', s => s.replace('179.92', '180.01'));
await page.click('[data-to=jsonl]');
await page.waitForFunction(() => document.getElementById('out').value.startsWith('{'));

// the cursor in the output finds the bytes
await page.evaluate(() => { const o = document.getElementById('out'); o.focus(); o.selectionStart = o.selectionEnd = o.value.indexOf('180.01') + 1; });
await page.keyboard.press('Shift');
assert.equal(await page.locator('.b.on').allTextContents().then(t => t.map(s => s.slice(0, 2)).join('')), '000018001C');

// the edit survives another encoding
await page.selectOption('#encoding', 'cp500');
await page.waitForTimeout(500);
assert.match(await page.inputValue('#out'), /180\.01/);

// mistakes are said, and fixed again
const good = await page.inputValue('#out');
await edit(page, '#out', s => s.replace('180.01', '"abc"'));
assert.match(await status(), /total: "abc"/);
await page.fill('#out', good);
await page.waitForTimeout(500);
assert.equal(await status(), '3 records.');
await edit(page, '#book', s => s.replace('PIC XX.', 'PIC QQ.'));
assert.ok(await page.locator('#status.bad').count());

// every example, as every format, comes down as a file; the text ones are edited back unchanged
for (const id of await page.locator('#example option').evaluateAll(o => o.map(x => x.value))) {
  await page.selectOption('#example', id);
  await page.waitForTimeout(500);
  assert.match(await status(), /^\d+ records\.$/, id);
  const data = (await file(page, '#save-data')).bytes;
  for (const [to, magic] of [['parquet', 'PAR1'], ['avro', 'Obj\x01'], ['kafka'], ['csv'], ['jsonl', '{']]) {
    await page.click(`[data-to=${to}]`);
    await page.waitForTimeout(300);
    if (id === 'orders') await page.screenshot({ path: `build/shots/${to}.png` });
    if (magic) {
      const f = await file(page, '#save-out');
      assert.equal(f.name, `${id}.${to}`);
      assert.equal(f.bytes.subarray(0, magic.length).toString('latin1'), magic);
    }
    if (to === 'csv' || to === 'jsonl') {
      await edit(page, '#out', s => `${s}\n`);
      assert.ok(data.equals((await file(page, '#save-data')).bytes), `${id}: ${to} and back`);
    }
  }
  await page.screenshot({ path: `build/shots/example-${id}.png` });
}

// your own file is read, not rewritten
await page.setInputFiles('#open', { name: 'MINE.DAT', mimeType: 'application/octet-stream', buffer: Buffer.from('LUGANO  2026122107009p102130001\0\0\0\0\0\0\0\0', 'latin1') });
await page.waitForTimeout(500);
assert.match(await status(), /record/);
assert.equal((await file(page, '#save-data')).name, 'MINE.dat');

for (const [name, w, h] of [['tablet', 900, 1100], ['phone', 390, 844]]) {
  const p = await open(name, w, h);
  await p.locator('.b.a, .b.z').nth(32).click();
  await p.screenshot({ path: `build/shots/${name}.png`, fullPage: true });
}
await browser.close();
server.close();
assert.deepEqual(problems, []);
console.log('site: all good');
