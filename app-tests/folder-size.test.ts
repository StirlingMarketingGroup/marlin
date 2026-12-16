import fs from 'node:fs/promises';
import path from 'node:path';
import { afterAll, beforeAll, expect, test } from 'vitest';
import { startApp } from './app';

let app: Awaited<ReturnType<typeof startApp>>;

beforeAll(async () => {
  app = await startApp();
});

afterAll(async () => {
  await app?.stop();
});

test('folder size follows a selected folder link and deduplicates hard-linked blocks', async () => {
  const { browser, files } = app;
  const target = path.join(files, 'target');
  await fs.mkdir(target);

  const file = path.join(target, 'data.bin');
  const content = Buffer.alloc(8207, 1);
  await fs.writeFile(file, content);
  await fs.link(file, path.join(target, 'hardlink.bin'));
  await fs.symlink(file, path.join(target, 'nested-link.bin'));

  const rootLink = path.join(files, 'linked');
  await fs.symlink(target, rootLink);

  const stat = await fs.stat(file);
  const requestId = `folder-size-${Date.now()}`;
  const result = await browser.execute(
    // This string runs in the page.
    `const [requestId, root] = arguments;
    const { invoke, transformCallback } = window.__TAURI_INTERNALS__;
    return new Promise((resolve, reject) => {
      const handler = transformCallback(({ payload }) => {
        if (payload.requestId === requestId && (payload.finished || payload.error)) {
          resolve(payload);
        }
      });
      invoke('plugin:event|listen', {
        event: 'folder-size-progress',
        target: { kind: 'Any' },
        handler,
      })
        .then(() => invoke('calculate_folder_size', { requestId, paths: [root] }))
        .catch(reject);
    });`,
    requestId,
    rootLink
  );

  expect(result).toMatchObject({
    finished: true,
    cancelled: false,
    error: null,
    totalItems: 4,
    totalApparentBytes: content.length * 2,
    totalBytes: stat.blocks * 512,
  });
});
