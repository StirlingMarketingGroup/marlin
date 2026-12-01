import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import type { Browser } from 'webdriverio';
import { fileRow, helperPids, openFolder, runCommand, startApp, startFakeGoogle } from './app';

// A mount needs macFUSE on a Mac (the helper loads this libfuse), and /dev/fuse with fusermount3 on Linux. Without them, as on a machine with no FUSE, the test is skipped. CI's runners have FUSE, so there it never skips.
const canMount =
  process.platform === 'darwin'
    ? fs.existsSync('/usr/local/lib/libfuse3.4.dylib')
    : fs.existsSync('/dev/fuse') && spawnSync('fusermount3', ['--version']).status === 0;

describe.skipIf(!canMount && !process.env.CI)('a Google account in a mount', () => {
  let app: Awaited<ReturnType<typeof startApp>>;
  let google: Awaited<ReturnType<typeof startFakeGoogle>>;

  beforeAll(async () => {
    google = await startFakeGoogle();
    app = await startApp({ google: google.address });
  });

  afterAll(async () => {
    try {
      await app?.stop();
    } finally {
      await google?.stop();
    }
  });

  it('adds an account against a fake Google, mounts it, and lists a file from it', async () => {
    const { browser } = app;
    // The app has no saved account, so no helper runs.
    expect(await runCommand(browser, 'get_google_accounts')).toEqual([]);
    expect(helperPids(path.dirname(app.home))).toEqual([]);
    // The fake Google signs in at once, as if the user picked the account in the browser.
    await browser.$('//button[span[text()="Add Google Account..."]]').click();
    await browser.$('//button[span[text()="app-test@example.com"]]').waitForExist({
      timeout: 30_000,
      timeoutMsg: 'the account app-test@example.com never appeared in the sidebar',
    });

    const accounts = (await runCommand(browser, 'get_google_accounts')) as {
      email: string;
      mountName: string;
    }[];
    expect(accounts).toHaveLength(1);
    const { email, mountName } = accounts[0];

    // No control in the window mounts an account (#687), so the test sends the mount command itself.
    const status = (await runCommand(browser, 'mount_account', {
      provider: 'gdrive',
      account: email,
      name: mountName,
    })) as { state: string; mountPoint: string };
    expect(status).toMatchObject({ state: 'mounted' });

    await openFolder(browser, path.join(status.mountPoint, 'My Drive'));
    await fileRow(browser, 'big.bin').waitForExist({
      timeout: 30_000,
      timeoutMsg: 'big.bin from the fake Google never appeared',
    });

    // The resolver against the real helper, so a ` (2)` name, an escaped `/`, and an item with no visible parent each map both ways.
    const mp = status.mountPoint;
    const root = `gdrive://${email}`;
    expect(
      await runCommand(browser, 'address_of_mount_path', {
        path: path.join(mp, 'My Drive', 'same (2).txt'),
      })
    ).toBe(`${root}/id/same-2`);
    expect(
      await runCommand(browser, 'address_of_mount_path', {
        path: path.join(mp, 'My Drive', 'a%2Fb.txt'),
      })
    ).toBe(`${root}/id/slash`);
    expect(
      await runCommand(browser, 'address_of_mount_path', {
        path: path.join(mp, 'My Drive'),
      })
    ).toBe(`${root}/My Drive`);
    expect(await runCommand(browser, 'address_of_mount_path', { path: mp })).toBe(`${root}/`);
    expect(
      await runCommand(browser, 'address_of_mount_path', {
        path: path.join(mp, 'Shared with me', 'Plans'),
      })
    ).toBe(`${root}/id/shared-folder`);
    expect(
      await runCommand(browser, 'mount_path_of_address', { address: `${root}/id/same-2` })
    ).toEqual({ kind: 'path', path: path.join(mp, 'My Drive', 'same (2).txt') });
    expect(
      await runCommand(browser, 'mount_path_of_address', { address: `${root}/id/slash` })
    ).toEqual({ kind: 'path', path: path.join(mp, 'My Drive', 'a%2Fb.txt') });
    expect(
      await runCommand(browser, 'mount_path_of_address', { address: `${root}/id/shared-folder` })
    ).toEqual({ kind: 'path', path: path.join(mp, 'Shared with me', 'Plans') });
    expect(
      await runCommand(browser, 'mount_path_of_address', { address: `${root}/My Drive/big.bin` })
    ).toEqual({ kind: 'path', path: path.join(mp, 'My Drive', 'big.bin') });
    expect(
      await runCommand(browser, 'mount_path_of_address', { address: `${root}/Starred` })
    ).toMatchObject({ kind: 'missing' });
    expect(
      await runCommand(browser, 'mount_path_of_drive_link', { id: 'nested', accounts: [email] })
    ).toEqual({
      kind: 'path',
      path: path.join(mp, 'Shared with me', 'Plans', 'nested.txt'),
    });
    expect(
      await runCommand(browser, 'mount_path_of_address', { address: `${root}/id/no-such-file` })
    ).toMatchObject({ kind: 'missing' });

    // A file written into the mount shows in the sidebar's list as being written, then waiting, then uploading, then leaves it.
    const waitForText = async (element: ReturnType<Browser['$']>, text: string) => {
      await browser.waitUntil(async () => (await element.getText()).includes(text), {
        timeout: 15_000,
        timeoutMsg: `the unsent list never showed "${text}"`,
      });
    };
    const list = browser.$('[data-testid="unsent-files"]');
    const saved = await fs.promises.open(
      path.join(status.mountPoint, 'My Drive', 'saved.txt'),
      'w'
    );
    try {
      await saved.write('saved from the test');
      const mark = browser.$('[data-testid="unsent-mark"]');
      await mark.waitForExist({
        timeout: 10_000,
        timeoutMsg: 'the sidebar never marked the unsent file',
      });
      await mark.click();
      await waitForText(list, 'Being written');
    } finally {
      await saved.close();
    }
    await waitForText(list, 'Waiting to upload');
    await waitForText(list, 'Uploading');
    // The list must say it is empty: a lost helper would also take saved.txt off it.
    await browser.waitUntil(
      async () => (await list.getText()).includes('No files are waiting to upload.'),
      { timeout: 30_000, timeoutMsg: 'saved.txt never left the unsent list' }
    );
    expect(await list.getText()).not.toContain('saved.txt');
    expect(await browser.$('[data-testid="unsent-mark"]').isExisting()).toBe(false);

    // A cut of a Google Doc out of Drive copies its link file and leaves the Doc in Drive.
    const cutTo = path.join(app.files, 'cut');
    fs.mkdirSync(cutTo);
    const cut = (await runCommand(browser, 'paste_items_to_location', {
      destination: cutTo,
      sourcePaths: [path.join(status.mountPoint, 'My Drive', 'Notes.document.html')],
      isCut: true,
    })) as {
      pastedPaths: string[];
      keptPaths: string[];
      linksKept: number;
      errorMessage?: string | null;
    };
    expect(cut.linksKept).toBe(1);
    expect(cut.errorMessage).toBeNull();
    expect(cut.keptPaths).toEqual([path.join(cutTo, 'Notes.document.html')]);
    expect(fs.readFileSync(path.join(cutTo, 'Notes.document.html'), 'utf8')).toContain(
      'https://drive.google.com/open?id=doc'
    );
    expect(fs.existsSync(path.join(status.mountPoint, 'My Drive', 'Notes.document.html'))).toBe(
      true
    );
  });
});
