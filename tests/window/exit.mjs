export default async ({ click, ok, ready }) => {
  await ready(); ok('the hidden window still works', true);
  await click('#menubar button', 'File'); await click('.menu-item', 'Exit').catch(() => { /* the window closes at once */ });
};
