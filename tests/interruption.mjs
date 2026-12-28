// Kills the program at random moments while it copies, replaces and deletes thousands of files,
// and checks every file after each time: complete, never lost, old versions kept.
//   node interruption.mjs <onesync-cli.exe> <empty folder> <number of kills>
import { mkdirSync, writeFileSync, readFileSync, readdirSync, existsSync, unlinkSync, utimesSync } from 'node:fs';
import { spawn, spawnSync } from 'node:child_process';
const [cli, base, kills] = [process.argv[2], process.argv[3], +process.argv[4]];
const N = 4000, A = `${base}/A`, B = `${base}/B`, data = `${base}/data`;
let fails = 0; const ok = (n, c, x = '') => { console.log(c ? `ok   ${n}` : `FAIL ${n}   <<${x}>>`); if (!c) fails++; };
const name = (n) => `d${n % 40}/f${n}.dat`;
const size = (n, v) => 1000 + ((n * 7919 + v * 131) % 90000);
const body = (n, v) => { const b = Buffer.alloc(size(n, v)); const t = Buffer.from(`file ${n} version ${v};`); for (let i = 0; i < b.length; i += t.length) t.copy(b, i); return b; };
const put = (root, n, v) => { mkdirSync(`${root}/d${n % 40}`, { recursive: true }); const p = `${root}/${name(n)}`; writeFileSync(p, body(n, v)); const t = 1700000000 + v * 1000 + (n % 500); utimesSync(p, t, t); };
// 1, 2: that version, complete. 0: absent. -1: anything else, such as half a file
const version = (p, n) => { let b; try { b = readFileSync(p); } catch (e) { if (e.code === 'ENOENT') return 0; throw e; } for (const v of [1, 2]) if (b.length === size(n, v) && b.equals(body(n, v))) return v; return -1; };
const walk = (d, out = [], rel = '') => { for (const e of readdirSync(d, { withFileTypes: true })) { const r = rel ? `${rel}/${e.name}` : e.name; if (e.isDirectory()) walk(`${d}/${e.name}`, out, r); else out.push(r); } return out; };
const kept = (root, why) => { const m = new Map(), d = `${root}/_ONESYNC/Versioning/${why}`; if (existsSync(d)) for (const r of walk(d)) { const f = r.split('/').slice(1).join('/'); m.set(f, [...(m.get(f) || []), `${d}/${r}`]); } return m; };

for (const d of [A, B, data]) mkdirSync(d, { recursive: true });
const root = (id, path) => ({ id, location: { type: 'folder', path: path.replaceAll('/', '\\') } });
writeFileSync(`${data}/settings.json`, JSON.stringify({ name: 'P', jobs: [{ id: 'k', name: 'Kill', roots: [root('a', A), root('b', B)] }] }));
for (let n = 0; n < N; n++) put(A, n, 1);
const once = () => spawnSync(cli, ['-s', '--data-dir', data], { encoding: 'utf8', maxBuffer: 1 << 28 });
ok('first synchronization', once().status === 0);

// a quarter each: changed in A, changed in B, deleted in A, deleted in B (every second one) or left alone; plus new files on both sides
const plan = (n) => (n >= N ? 'new' : ['editA', 'editB', 'delA', n % 8 === 3 ? 'delB' : 'same'][n % 4]);
for (let n = 0; n < N; n++) { const p = plan(n); if (p === 'editA') put(A, n, 2); if (p === 'editB') put(B, n, 2); if (p === 'delA') unlinkSync(`${A}/${name(n)}`); if (p === 'delB') unlinkSync(`${B}/${name(n)}`); }
for (let n = N; n < N + 600; n++) put(n % 2 ? A : B, n, 1);

const check = (label) => {
  let half = 0, lost = 0, old = 0; const mod = [kept(A, 'Modified'), kept(B, 'Modified')], del = [kept(A, 'Deleted'), kept(B, 'Deleted')];
  const saved = (maps, n, v) => maps.some((m) => (m.get(name(n)) || []).some((p) => version(p, n) === v));
  for (let n = 0; n < N + 600; n++) {
    const a = version(`${A}/${name(n)}`, n), b = version(`${B}/${name(n)}`, n), p = plan(n);
    if (a < 0 || b < 0) half++;
    if (p.startsWith('edit')) { if (a !== 2 && b !== 2) lost++; if (a !== 1 && b !== 1 && !saved(mod, n, 1)) old++; }
    else if (p.startsWith('del')) { if (a !== 1 && b !== 1 && !saved(del, n, 1)) old++; }
    else if (a !== 1 && b !== 1) lost++;
  }
  return { label, half, lost, old, temps: [...walk(A), ...walk(B)].filter((f) => f.endsWith('.onesync-tmp')).length };
};
let killed = 0, worst = { half: 0, lost: 0, old: 0 }, temps = 0, finished = false;
for (let i = 0; i < kills && !finished; i++) {
  const p = spawn(cli, ['-s', '--data-dir', data], { stdio: 'ignore' });
  const end = new Promise((r) => p.on('exit', (code, signal) => r({ code, signal })));
  const t = setTimeout(() => p.kill('SIGKILL'), 120 + Math.random() * 420);
  const { code, signal } = await end; clearTimeout(t);
  if (signal || code !== 0) killed++; else finished = true;
  const c = check(`after ${i + 1}`); temps += c.temps; for (const k of ['half', 'lost', 'old']) worst[k] = Math.max(worst[k], c[k]);
}
console.log(`   killed ${killed} times in the middle; unfinished copies seen afterwards: ${temps}`);
ok('never half a file', worst.half === 0, worst.half); ok('newest version never lost', worst.lost === 0, worst.lost); ok('old version always kept or still in place', worst.old === 0, worst.old);
const last = once(); ok('final run succeeds', last.status === 0, last.stdout + last.stderr);
const c = check('end'); ok('everything intact at the end', !c.half && !c.lost && !c.old, JSON.stringify(c)); ok('no unfinished copies left', c.temps === 0, c.temps);
let wrong = 0; for (let n = 0; n < N + 600; n++) { const want = { editA: 2, editB: 2, delA: 0, delB: 0, same: 1, new: 1 }[plan(n)]; if (version(`${A}/${name(n)}`, n) !== want || version(`${B}/${name(n)}`, n) !== want) wrong++; }
ok('both folders hold exactly the expected files', wrong === 0, wrong);
const strip = (d) => walk(d).filter((f) => !f.startsWith('_ONESYNC/')).sort().join('\n'); ok('no surplus files', strip(A) === strip(B) && strip(A).split('\n').length === N + 600 - 1500, strip(A).split('\n').length);
process.exit(fails ? 1 : 0);
