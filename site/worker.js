// Runs cobdata.wasm off the page's thread. One request at a time, in order.
let instance;

async function load() {
  const r = await fetch(new URL('cobdata.wasm', import.meta.url));
  if (!r.ok) throw new Error(`cobdata.wasm: ${r.status}`);
  const module = await WebAssembly.compile(await r.arrayBuffer());
  return () => new WebAssembly.Instance(module, {});
}
const make = load();

export async function run(request, data) {
  const fresh = await make;
  instance ??= fresh();
  const x = instance.exports;
  const put = bytes => {
    const p = x.cd_alloc(bytes.length);
    new Uint8Array(x.memory.buffer, p, bytes.length).set(bytes);
    return p;
  };
  const req = new TextEncoder().encode(JSON.stringify(request));
  try {
    x.cd_run(put(req), req.length, put(data), data.length);
  } catch (e) {
    instance = undefined; // a trap leaves it unusable
    throw e;
  }
  const get = (p, n) => new Uint8Array(x.memory.buffer, p, n).slice();
  return {
    reply: JSON.parse(new TextDecoder().decode(get(x.cd_reply_ptr(), x.cd_reply_len()))),
    file: get(x.cd_file_ptr(), x.cd_file_len()),
  };
}

if (typeof WorkerGlobalScope !== 'undefined') {
  let last = Promise.resolve();
  self.onmessage = ({ data: { id, request, data } }) => {
    last = last.then(async () => {
      try {
        const r = await run(request, data);
        self.postMessage({ id, ...r }, [r.file.buffer]);
      } catch (e) {
        self.postMessage({ id, reply: { error: `The converter stopped: ${e.message}` }, file: new Uint8Array() });
      }
    });
  };
}
