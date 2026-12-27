// Started with "--folder <A>", as by the Explorer menu.
export default async ({ root, ev, key, waitFor, ok, ready }) => {
  await ready(); await waitFor(`document.querySelector('dialog[open]')`);
  await key('Enter'); await waitFor(`document.querySelector('#folders input')?.value.length > 0`);
  ok('Explorer menu: new job with this folder', (await ev(`document.querySelector('#folders input').value`)) === `${root}\\A`);
};
