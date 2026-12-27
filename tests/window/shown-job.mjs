// Started with "-setcur_job bad". Without it, the first job or the one from last time is shown.
export default async ({ ready, text, waitFor, ok }) => {
  await ready();
  await waitFor(`document.querySelector('.job.active .ellipsis')?.textContent === 'Bad job'`, 5000).catch(() => { /* see below */ });
  ok('-setcur_job: shows this job', (await text('.job.active .ellipsis')) === 'Bad job', await text('.job.active'));
};
