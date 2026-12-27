// node make-files.mjs <folder> <number of folders> <files per folder>
import { mkdirSync, writeFileSync } from 'node:fs';
const [dir, folders, files] = [process.argv[2], +process.argv[3], +process.argv[4]];
for (let i = 0; i < folders; i++) {
  const p = `${dir}/${String(Math.floor(i / 50)).padStart(2, '0')}/folder ${String(i).padStart(4, '0')}`;
  mkdirSync(p, { recursive: true });
  for (let j = 0; j < files; j++) writeFileSync(`${p}/file ${String(j).padStart(3, '0')}.dat`, Buffer.alloc((i * 7919 + j * 104729) % 6000, (i + j) & 255));
}
console.log(`   ${folders * files} files created`);
