// "--folder <B>" arrived from a second start.
export default async ({ root, ev, key, waitFor, ok }) => {
  await waitFor(`document.querySelector('dialog[open]')`); await key('Enter');
  await waitFor(`document.querySelector('#folders input')?.value === ${JSON.stringify(`${root}\\B`)}`, 5000);
  ok('Explorer menu: new job with this folder', (await ev(`document.querySelectorAll('.job').length`)) === 2);
};
