// Prints the messages in the database of the event log, the oldest first:
//   node tests\log.mjs <onesync-log.db>
import { existsSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';

const file = process.argv[2];
if (existsSync(file)) {
  const db = new DatabaseSync(file);
  try {
    for (const { text } of db.prepare('SELECT text FROM log ORDER BY id').all()) console.log(text);
  } catch (e) {
    // The program is just making it.
    if (!e.message.includes('no such table')) throw e;
  }
}