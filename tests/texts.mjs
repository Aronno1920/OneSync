// Compares the program with locales/en.json, without starting anything:
//   node tests\texts.mjs
//  - every text that the program asks for exists, and every setting has its explanation
//  - names of groups may have one as well
//  - no entry is left over
//  - the interface contains no fixed text of its own
// Whether the translations have the same entries is checked by "cargo test".
import { readFileSync, readdirSync } from 'node:fs';

const root = new URL('../', import.meta.url);
const read = (path) => readFileSync(new URL(path, root), 'utf8');
const list = (folder, ending) => readdirSync(new URL(folder, root), { recursive: true }).map((f) => folder + String(f).replaceAll('\\', '/')).filter((f) => f.endsWith(ending));
const rust = ['onesync-core', 'onesync-app', 'onesync-cli'].flatMap((c) => list(`crates/${c}/src/`, '.rs'));
const script = list('ui/js/', '.js');
let failures = 0;
const ok = (name, wrong) => { if (wrong.length) failures++; console.log(wrong.length ? `FAIL ${name}   <<${wrong.join('; ')}>>` : `ok   ${name}`); };

const entries = JSON.parse(read('locales/en.json'));
const keys = Object.keys(entries);
const areas = new Set(keys.map((k) => k.split('.')[0]));
const used = new Map();       // key -> file
const patterns = new Map();   // for keys that are put together, such as `theme.${v}`
const use = (key, file) => { if (!used.has(key)) used.set(key, file); };

for (const file of rust) {
  // Unit tests are at the end of a file and may use made-up keys.
  const code = read(file).split('#[cfg(test)]\nmod tests')[0].replace(/^\s*\/\/[/!].*$/gm, '');
  for (const [, key] of code.matchAll(/"([a-z][a-z0-9_]*(?:\.[a-z0-9_]+)+)"/g)) {
    // Files and identifiers look similar. Those that are texts stand in text!(), Text::key() or a table of keys.
    const asked = code.includes(`text!("${key}"`) || code.includes(`Text::key("${key}")`);
    if (asked || entries[key]) use(key, file);
  }
}
for (const file of [...script, 'ui/index.html']) {
  const code = read(file);
  for (const [, key] of code.matchAll(/['"]([a-z][a-z0-9_]*(?:\.[a-z0-9_]+)+)['"]/g)) if (areas.has(key.split('.')[0]) || entries[key]) use(key, file);
  for (const [, key] of code.matchAll(/data-(?:text|label)="([^"]+)"/g)) use(key, file);
  // setting(key, ...) shows the explanation as well.
  for (const [, key] of code.matchAll(/(?<![.\w])(?:setting|toggle|period|optional|radios)\('([^']+)'/g)) { use(key, file); use(`${key}.about`, file); }
  const template = (text, about) => {
    const name = text.replace(/\$\{[^}]*(\{[^}]*\})?[^}]*\}/g, '\u0000');
    if (/^[a-z_]+(\.[a-z0-9_]+)*\.\u0000/.test(name) && areas.has(name.split('.')[0])) patterns.set(name + (about ? '.about' : ''), file);
  };
  for (const [, text] of code.matchAll(/`([^`]*)`/g)) template(text, false);
  for (const [, text] of code.matchAll(/\bsetting\(`([^`]*)`/g)) template(text, true);
}
const matching = new Map([...patterns.keys()].map((p) => {
  const test = new RegExp(`^${p.split('\u0000').map((x) => x.replaceAll('.', '\\.')).join('[a-z0-9_]+')}$`);
  return [p, keys.filter((k) => test.test(k))];
}));

ok(`${used.size} texts that the program asks for exist`, [...used].filter(([k]) => !entries[k]).map(([k, f]) => `${k} in ${f}`));
ok(`${patterns.size} groups of texts exist`, [...matching].filter(([, found]) => !found.length).map(([p]) => p.replaceAll('\u0000', '*')));
const known = new Set([...used.keys(), ...[...matching.values()].flat()]);
// These show an explanation if there is one: the answers to a question (`${choiceKey(c)}.about`),
// groups of settings, and choices with a radio button.
const options = read('ui/js/options.js');
const groups = [...options.matchAll(/\b(?:group|table)\('([^']+)'/g)].map(([, k]) => k);
for (const k of keys.filter((k) => /^(choice|versions|theme|log\.level|transfers\.way)\.\w+$/.test(k) || groups.includes(k))) if (known.has(k)) known.add(`${k}.about`);
ok('no entry is left over', keys.filter((k) => !['language.name', 'language.english'].includes(k) && !known.has(k)));

// Every explanation belongs to something, and says something of its own.
const plain = (k) => (typeof entries[k] === 'string' ? entries[k] : Object.values(entries[k]).join(' '));
const abouts = keys.filter((k) => k.endsWith('.about'));
ok(`${abouts.length} explanations are more than a repetition of the name`, abouts.filter((k) => plain(k).length < 12 || plain(k) === (entries[k.slice(0, -6)] && plain(k.slice(0, -6)))));
const twice = abouts.filter((k, n) => abouts.findIndex((x) => plain(x) === plain(k)) !== n);
ok('no two explanations are the same', twice);

// Words between quotation marks or tags that are not keys, CSS classes, units or file types.
const fixed = [];
for (const file of script) {
  read(file).split('\n').forEach((line, n) => {
    const code = line.replace(/\/\/.*$/, '').replace(/^\s*\/?\*.*$/, '');
    for (const [, text] of code.matchAll(/'((?:[^'\\]|\\.)*)'/g)) if (/^[A-Z][a-z]+( [a-z]+|\u2026|\.\.\.)/.test(text)) fixed.push(`${file}:${n + 1} ${text}`);
  });
}
for (const [, text] of read('ui/index.html').replace(/<(title|script|style)[\s\S]*?<\/\1>/g, '').matchAll(/>([^<]*[A-Za-z]{3,}[^<]*)</g)) fixed.push(`ui/index.html ${text.trim()}`);
// Names of files in the example for a filter.
ok('no fixed text in the interface', fixed.filter((f) => !f.endsWith('Report ?.docx')));
process.exit(failures ? 1 : 0);
