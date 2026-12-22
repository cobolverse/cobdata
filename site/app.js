import { examples } from './examples.js';

const $ = id => document.getElementById(id);
const book = $('book'), when = $('when'), out = $('out'), dump = $('dump');
const ENCODINGS = ['cp037', 'cp1047', 'cp500', 'cp273', 'cp277', 'cp278', 'cp280', 'cp284', 'cp285', 'cp297', 'cp870', 'cp871',
  'cp1025', 'cp1026', 'cp1140', 'cp1141', 'cp1142', 'cp1143', 'cp1144', 'cp1145', 'cp1146', 'cp1147', 'cp1148', 'cp1149', 'ascii'];
const SHOWN = 1536; // bytes drawn in the dump

/** The COBOL file, the current output, and what the converter said about them. */
const state = { data: new Uint8Array(), output: new Uint8Array(), to: 'jsonl', reply: null, name: 'data', field: null };

// ---- the converter, in a worker

const worker = new Worker(new URL('worker.js', import.meta.url), { type: 'module' });
const waiting = new Map();
let calls = 0;
worker.onmessage = ({ data }) => { waiting.get(data.id)?.(data); waiting.delete(data.id); };
worker.onerror = () => say('The converter could not start. It needs WebAssembly and module workers.', true);

function convert(from, to, data, extra) {
  const request = {
    copybook: book.value, encoding: $('encoding').value, recfm: $('recfm').value, from, to,
    when: when.value.split('\n').map(s => s.trim()).filter(Boolean), ...extra,
  };
  return new Promise(done => {
    const id = ++calls;
    waiting.set(id, done);
    worker.postMessage({ id, request, data });
  });
}

// Only the newest edit counts; answers to older ones are dropped.
let turn = 0;

/** The COBOL file or the copybook changed: make the output again. */
async function forward() {
  const mine = ++turn;
  const to = state.to === 'kafka' ? 'avro' : state.to;
  const r = await convert('data', to, state.data);
  if (mine !== turn) return;
  if (r.reply.error) return say(r.reply.error, true);
  state.reply = r.reply;
  state.output = r.file;
  if (isText()) setText(out, pretty(new TextDecoder().decode(r.file)));
  draw();
}

/** The output was edited: make the COBOL file again. */
async function back() {
  const mine = ++turn;
  const data = new TextEncoder().encode(out.value);
  const r = await convert(state.to, 'data', data);
  if (mine !== turn) return;
  if (r.reply.error) return say(r.reply.error, true);
  state.reply = r.reply;
  state.data = r.file;
  state.output = data;
  if (!own) state.json = new TextDecoder().decode((await convert('data', 'jsonl', r.file)).file);
  if (mine === turn) draw();
}

/** Lay JSON records out on short lines, without touching the numbers in them. */
function pretty(t) {
  if (state.to !== 'jsonl') return t;
  const layOut = (s, indent, before = 0) => {
    if (indent.length + before + s.length <= 46 || !/^[[{]/.test(s)) return s;
    const parts = [];
    let depth = 0, from = 1, quoted = false;
    for (let i = 1; i < s.length; i++) {
      if (s[i] === '\\') i++;
      else if (s[i] === '"') quoted = !quoted;
      else if (quoted) continue;
      else if ('[{'.includes(s[i])) depth++;
      else if (i === s.length - 1 || (s[i] === ',' && !depth)) { parts.push(s.slice(from, i)); from = i + 1; }
      else if (']}'.includes(s[i])) depth--;
    }
    const inner = `${indent}  `;
    const lines = parts.map(p => {
      const key = s[0] === '{' ? /^"(?:[^"\\]|\\.)*":/.exec(p)[0] : '';
      return `${inner}${key}${key && ' '}${layOut(p.slice(key.length), inner, key.length)}`;
    });
    return `${s[0]}\n${lines.join(',\n')}\n${indent}${s.at(-1)}`;
  };
  return t.split('\n').map(line => layOut(line, '')).join('\n');
}

const isText = () => state.to === 'jsonl' || state.to === 'csv';

function say(text, bad = false) {
  $('status').textContent = text;
  $('status').classList.toggle('bad', bad);
}

// ---- drawing

const hex = b => b.toString(16).toUpperCase().padStart(2, '0');
const el = (tag, props = {}, ...kids) => { const e = Object.assign(document.createElement(tag), props); e.append(...kids); return e; };
const visible = c => /[\p{L}\p{N}\p{P}\p{S}]/u.test(c) ? c : '';

function draw() {
  const { reply, data } = state;
  const n = reply.records;
  say([`${n} ${n === 1 ? 'record' : 'records'}.`, ...reply.notes.map(s => `${s}.`),
    ...reply.unknown.map(u => `${u} is not in the copybook, so it was dropped.`)].join('\n'));
  $('size').textContent = `${data.length.toLocaleString('en')} bytes`;
  drawDump();
  drawChart();
  drawSchema();
  pick(null);
}

let byteField = []; // which span each drawn byte belongs to

function drawDump() {
  const { reply, data } = state;
  const cols = dump.clientWidth < 330 ? 8 : dump.clientWidth < 460 ? 10 : dump.clientWidth < 620 ? 12 : 16;
  dump.style.setProperty('--cols', cols);
  const end = Math.min(data.length, SHOWN);
  byteField = new Array(end).fill(-1);
  reply.spans.forEach(([, at, len], i) => { for (let k = at; k < Math.min(at + len, end); k++) byteField[k] = i; });
  const rows = [];
  for (let at = 0; at < end; at += cols) {
    const row = el('div', { className: 'row' }, el('i', { textContent: at.toString(16).toUpperCase().padStart(4, '0') }));
    for (let k = at; k < Math.min(at + cols, end); k++) {
      const f = byteField[k];
      const b = el('span', { className: `b ${f < 0 ? 'h' : f % 2 ? 'z' : 'a'}`, textContent: hex(data[k]) }, el('small', { textContent: visible(reply.page[data[k]]) }));
      b.dataset.k = k;
      if (f < 0) b.title = 'Not in a field: a record or block length, FILLER, or padding';
      row.append(b);
    }
    rows.push(row);
  }
  if (data.length > end) rows.push(el('p', { className: 'more', textContent: `The first ${end.toLocaleString('en')} bytes. The output has every record.` }));
  if (!data.length) rows.push(el('p', { className: 'more', textContent: 'The file is empty.' }));
  dump.replaceChildren(...rows);
}

function drawChart() {
  const page = state.reply.page;
  const head = el('tr', {}, el('th'), ...Array.from({ length: 16 }, (_, i) => el('th', { textContent: `·${hex(i)[1]}`, scope: 'col' })));
  const rows = Array.from({ length: 16 }, (_, r) => el('tr', {}, el('th', { textContent: `${hex(r)[1]}·`, scope: 'row' }),
    ...Array.from({ length: 16 }, (_, c) => {
      const b = r * 16 + c, ch = page[b], code = ch.codePointAt(0);
      const control = code < 32 || (code >= 127 && code < 160);
      const td = el('td', { textContent: control ? code.toString(16).toUpperCase().padStart(2, '0') : code === 32 ? 'SP' : code === 160 ? 'NB' : code === 173 ? 'SH' : ch });
      td.className = control || code === 32 || code === 160 || code === 173 ? 'c' : '';
      td.title = `${hex(b)} is U+${code.toString(16).toUpperCase().padStart(4, '0')}`;
      return td;
    })));
  $('codes').replaceChildren(head, ...rows);
}

function drawSchema() {
  $('text-out').hidden = !isText();
  const box = $('schema-out');
  box.hidden = isText();
  if (isText()) return;
  const { reply, output, to } = state;
  const size = `${output.length.toLocaleString('en')} bytes`;
  if (to === 'parquet') {
    box.replaceChildren(el('p', { textContent: `A Parquet file of ${size}, Snappy compressed. Groups are structs, tables are lists, decimals stay exact.` }), el('pre', { textContent: reply.parquet }));
  } else if (to === 'avro') {
    box.replaceChildren(el('p', { textContent: `An Avro file of ${size}, deflate compressed. Its schema, made from the copybook:` }), el('pre', { textContent: JSON.stringify(reply.avro, null, 2) }));
  } else {
    const m = reply.message ?? '';
    const spaced = s => s.toUpperCase().replace(/../g, '$& ').trim();
    box.replaceChildren(
      el('p', { textContent: `One message per record, ${reply.records} in all, in the format Confluent's clients use. The first one:` }),
      el('dl', {},
        el('dt', { textContent: 'Marker' }), el('dd', { textContent: m.slice(0, 2) }),
        el('dt', { textContent: 'Schema id' }), el('dd', { textContent: `${spaced(m.slice(2, 10))}, from the schema registry` }),
        el('dt', { textContent: 'Avro' }), el('dd', { textContent: spaced(m.slice(10)) })),
      el('p', { textContent: 'cobdata registers this schema, creates the topic if it isn’t there, and reads a topic back into a COBOL file:' }),
      el('pre', { textContent: `cobdata convert -c book.cpy … \\\n    --brokers localhost:9092 \\\n    --registry http://localhost:8081 \\\n    kafka:orders ORDERS.NEW` }));
  }
  $('save-out').hidden = to === 'kafka';
}

// ---- one field, in all three panels

/** Put `text` behind its textarea with [from, to) marked. */
function setMark(area, range) {
  const pre = area.previousElementSibling, t = area.value;
  if (range) pre.replaceChildren(t.slice(0, range[0]), el('mark', { textContent: t.slice(...range) }), `${t.slice(range[1])}\n`);
  else pre.textContent = '';
  if (range) {
    const mark = pre.querySelector('mark');
    const x = mark.offsetLeft, y = mark.offsetTop;
    if (document.activeElement !== area) {
      if (y < area.scrollTop + 10 || y > area.scrollTop + area.clientHeight - 40) area.scrollTop = Math.max(0, y - area.clientHeight / 3);
      if (x < area.scrollLeft + 10 || x + mark.offsetWidth > area.scrollLeft + area.clientWidth - 20) area.scrollLeft = Math.max(0, x - 120);
    }
  }
  pre.scrollTop = area.scrollTop;
  pre.scrollLeft = area.scrollLeft;
}

function setText(area, text) {
  if (area.value !== text) area.value = text;
}

function pick(i, byte = null) {
  state.field = i;
  dump.querySelectorAll('.on').forEach(b => b.classList.remove('on'));
  $('codes').querySelectorAll('.on').forEach(b => b.classList.remove('on'));
  const span = i === null ? null : state.reply?.spans[i];
  setMark(book, span && bookRange(span[4]));
  setMark(out, span && isText() ? outRange(span[0], span[3]) : null);
  if (byte !== null) $('codes').rows[(byte >> 4) + 1]?.cells[(byte & 15) + 1]?.classList.add('on');
  const box = $('readout');
  if (!span) {
    box.textContent = 'Point at a byte, or put the cursor in the output, to follow one field through all three.';
    return;
  }
  const [rec, at, len, path, cobol] = span;
  dump.querySelectorAll('.b').forEach(b => b.classList.toggle('on', byteField[b.dataset.k] === i));
  const raw = [...state.data.subarray(at, at + len)].map(hex).join(' ');
  const line = state.reply.listing.split('\n').find(l => new RegExp(`\\d\\d ${cobol}(  |$)`).test(l));
  const shape = line?.split(`${cobol}`)[1]?.trim().split('  ')[0] ?? '';
  box.replaceChildren(el('b', { textContent: path || cobol }), el('span', { textContent: `${cobol} ${shape}` }),
    el('span', { textContent: `record ${rec + 1}, ${len} ${len === 1 ? 'byte' : 'bytes'} at offset ${at}` }), el('code', { textContent: raw }));
}

/** Where the copybook declares a name. */
function bookRange(name) {
  const m = new RegExp(`(^|\\s)(\\d\\d?\\s+)(${name})(?=[\\s.])`, 'im').exec(book.value);
  if (!m) return null;
  const from = m.index + m[1].length + m[2].length;
  return [from, from + m[3].length];
}

/** Where the output has record `rec`'s field `path`. */
function outRange(rec, path) {
  return (state.to === 'csv' ? csvPlaces : jsonPlaces)(out.value).find(p => p.rec === rec && p.path === path)?.range ?? null;
}

/** Every value of JSON records one after another: its path and where it is. */
function jsonPlaces(t) {
  const places = [];
  let i = 0, rec = 0;
  const blank = () => { while (/\s/.test(t[i] ?? '')) i++; };
  const string = () => { const from = i++; while (i < t.length && t[i] !== '"') i += t[i] === '\\' ? 2 : 1; i++; return t.slice(from, i); };
  const value = path => {
    blank();
    if (t[i] === '{' || t[i] === '[') {
      const list = t[i++] === '[';
      for (let n = 1; ; n++) {
        blank();
        if (i >= t.length || t[i] === '}' || t[i] === ']') { i++; return; }
        if (t[i] === ',') { i++; blank(); }
        if (list) value(`${path}[${n}]`);
        else { let k; try { k = JSON.parse(string()); } catch { i = t.length; return; } blank(); i++; value(path ? `${path}.${k}` : k); }
        blank();
      }
    }
    const from = i;
    if (t[i] === '"') string(); else while (i < t.length && !/[\s,\]}]/.test(t[i])) i++;
    if (i === from) i++;
    places.push({ rec, path, range: [from, i] });
  };
  for (blank(); i < t.length; blank(), rec++) value('');
  return places;
}

function csvPlaces(t) {
  const places = [];
  let head = null, row = [], from = 0, i = 0, rec = 0;
  const cell = () => { row.push([from, i]); from = i + 1; };
  const line = () => {
    if (!head) head = row.map(([a, b]) => t.slice(a, b).replace(/\.(\d+)(?=\.|$)/g, '[$1]'));
    else { row.forEach((range, k) => places.push({ rec, path: head[k], range })); rec++; }
    row = [];
  };
  for (let quoted = false; i < t.length; i++) {
    if (t[i] === '"') quoted = !quoted;
    else if (!quoted && t[i] === ',') cell();
    else if (!quoted && t[i] === '\n') { cell(); line(); }
  }
  if (from < t.length) { cell(); line(); }
  return places;
}

// ---- events

function overByte(e) {
  const b = e.target.closest?.('.b');
  if (!b) return;
  const k = +b.dataset.k, f = byteField[k];
  if (f >= 0) pick(f, state.data[k]);
}
dump.addEventListener('pointerover', overByte);
dump.addEventListener('click', overByte);
dump.addEventListener('keydown', e => {
  const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
  const last = (state.reply?.spans.length ?? 0) - 1;
  if (!step || last < 0) return;
  e.preventDefault();
  const next = state.field === null ? 0 : Math.min(last, Math.max(0, state.field + step));
  pick(next, state.data[state.reply.spans[next][1]]);
  dump.querySelector('.on')?.scrollIntoView({ block: 'nearest' });
});

function atCursor() {
  if (document.activeElement !== out || !isText() || !state.reply) return;
  const at = out.selectionStart;
  const p = (state.to === 'csv' ? csvPlaces : jsonPlaces)(out.value).find(p => p.range[0] <= at && at <= p.range[1]);
  const i = p ? state.reply.spans.findIndex(s => s[0] === p.rec && s[3] === p.path) : -1;
  if (i < 0) return pick(null);
  pick(i);
  const b = dump.querySelector('.on');
  if (b) dump.scrollTop = Math.max(0, b.parentElement.offsetTop - dump.offsetTop - dump.clientHeight / 3);
}
out.addEventListener('click', atCursor);
out.addEventListener('keyup', atCursor);
for (const area of [book, out]) {
  area.addEventListener('scroll', () => { const p = area.previousElementSibling; p.scrollTop = area.scrollTop; p.scrollLeft = area.scrollLeft; });
}

let timer;
const soon = go => { clearTimeout(timer); timer = setTimeout(go, 180); };
for (const e of [book, when]) e.addEventListener('input', () => { pick(null); soon(forward); });
out.addEventListener('input', () => { setMark(out, null); soon(back); });
for (const id of ['encoding', 'recfm']) {
  // An example's records are written again the new way; your own file is read again the new way.
  $(id).addEventListener('change', () => own ? forward() : fromJson(state.json));
}
document.querySelectorAll('[data-to]').forEach(b => b.addEventListener('click', () => {
  state.to = b.dataset.to;
  document.querySelectorAll('[data-to]').forEach(x => x.setAttribute('aria-pressed', x === b));
  $('save-out').hidden = state.to === 'kafka';
  forward();
}));

function save(bytes, name) {
  const url = URL.createObjectURL(new Blob([bytes]));
  el('a', { href: url, download: name }).click();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}
$('save-data').addEventListener('click', () => save(state.data, `${state.name}.dat`));
$('save-out').addEventListener('click', async () => {
  // an edited output may be laid out by hand; give back what cobdata writes
  const r = await convert('data', state.to, state.data);
  if (!r.reply.error) save(r.file, `${state.name}.${state.to}`);
});

/** The person opened their own file, so changing the encoding re-reads it. */
let own = false;
$('open').addEventListener('change', async e => {
  const file = e.target.files[0];
  if (!file) return;
  if (file.size > 100e6) return say('That is over 100 MB. Use cobdata on the command line for files that large.', true);
  own = true;
  state.name = file.name.replace(/\.[^.]*$/, '') || 'data';
  state.data = new Uint8Array(await file.arrayBuffer());
  e.target.value = '';
  forward();
});

/** Make the COBOL file from records, then the output from the file. */
async function fromJson(json) {
  const mine = ++turn;
  const r = await convert('jsonl', 'data', new TextEncoder().encode(json));
  if (mine !== turn) return;
  if (r.reply.error) return say(r.reply.error, true);
  state.data = r.file;
  await forward();
}

function show(ex) {
  own = false;
  state.json = ex.json;
  state.name = ex.id;
  setText(book, ex.copybook);
  setText(when, ex.when);
  $('encoding').value = ex.encoding;
  $('recfm').value = ex.recfm;
  book.scrollTop = out.scrollTop = 0;
  return fromJson(ex.json);
}

for (const e of examples) $('example').append(el('option', { value: e.id, textContent: e.name }));
for (const e of ENCODINGS) $('encoding').append(el('option', { value: e, textContent: e === 'ascii' ? 'ASCII (GnuCOBOL)' : e }));
$('example').addEventListener('change', () => show(examples.find(e => e.id === $('example').value)));

let width = dump.clientWidth;
new ResizeObserver(() => {
  if (dump.clientWidth === width || !state.reply) return;
  width = dump.clientWidth;
  drawDump();
}).observe(dump);

show(examples[0]).then(() => { document.documentElement.dataset.ready = ''; });
