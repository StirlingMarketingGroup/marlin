// The saved servers, the keychain, the host key check, and the connect live in `marlin-sftp`.
// Only the running app shows the commands, that crate, the in-memory keychain, and the temporary home working together.
import { execFile, spawn, type ChildProcess } from 'node:child_process';
import fs from 'node:fs/promises';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { isDeepStrictEqual, promisify } from 'node:util';
import { afterAll, beforeAll, expect, test } from 'vitest';
import { type Browser } from 'webdriverio';
import {
  commandOrControl,
  fileRow,
  freePort,
  openFolder,
  preferencesPath,
  rowNames,
  runCommand,
  startApp,
} from './app';

const execFileAsync = promisify(execFile);
const sshdPath = '/usr/sbin/sshd';

let dir: string | undefined;
let sshd: ChildProcess | undefined;
// Settles once sshd has ended, however it ended: a failed spawn emits `close` but no `exit`.
let sshdClosed: Promise<void> | undefined;
let sshdLog: fs.FileHandle | undefined;
let app: Awaited<ReturnType<typeof startApp>> | undefined;
let port: number;
let fingerprint: string;
let served: string;

const username = os.userInfo().username;

async function waitForCut(browser: Browser, item: string) {
  await browser.waitUntil(
    async () => {
      const contents = (await runCommand(browser, 'clipboard_get_contents')) as {
        isCut?: boolean;
        cutItems?: { path: string }[];
      };
      return (
        contents?.isCut === true &&
        isDeepStrictEqual(
          contents.cutItems?.map((entry) => entry.path),
          [item]
        )
      );
    },
    { timeout: 10_000, timeoutMsg: `the clipboard never held a cut of ${item}` }
  );
}

async function sshdLogText(): Promise<string> {
  if (dir === undefined) return '';
  return fs.readFile(path.join(dir, 'sshd.log'), 'utf8').catch(() => '');
}

beforeAll(async () => {
  dir = await fs.realpath(await fs.mkdtemp('/tmp/marlin-sshd-'));
  try {
    await fs.access(sshdPath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      throw new Error(`Install OpenSSH's server. ${sshdPath} does not exist.`);
    }
    throw error;
  }

  await execFileAsync('ssh-keygen', [
    '-q',
    '-t',
    'ed25519',
    '-N',
    '',
    '-f',
    path.join(dir, 'host_key'),
  ]);
  // The app keeps this passphrase in the keychain and reads it back to sign in, so a broken
  // keychain read fails the connection.
  await execFileAsync('ssh-keygen', [
    '-q',
    '-t',
    'ed25519',
    '-N',
    'marlin test passphrase',
    '-f',
    path.join(dir, 'client_key'),
  ]);
  await fs.copyFile(path.join(dir, 'client_key.pub'), path.join(dir, 'authorized_keys'));

  port = await freePort();
  const config = path.join(dir, 'sshd_config');
  await fs.writeFile(
    config,
    [
      `Port ${port}`,
      'ListenAddress 127.0.0.1',
      `HostKey ${dir}/host_key`,
      `PidFile ${dir}/sshd.pid`,
      `AuthorizedKeysFile ${dir}/authorized_keys`,
      'PasswordAuthentication no',
      'KbdInteractiveAuthentication no',
      'PubkeyAuthentication yes',
      'UsePAM no',
      'StrictModes no',
      'Subsystem sftp internal-sftp',
      '',
    ].join('\n')
  );

  served = path.join(dir, 'served');
  await fs.mkdir(served);
  await fs.writeFile(path.join(served, 'hello.txt'), 'hello over sftp\n');

  const logPath = path.join(dir, 'sshd.log');
  sshdLog = await fs.open(logPath, 'a');
  let ended: string | undefined;
  sshd = spawn(sshdPath, ['-D', '-e', '-f', config], {
    stdio: ['ignore', sshdLog.fd, sshdLog.fd],
  });
  sshdClosed = new Promise((resolve) => sshd?.once('close', () => resolve()));
  sshd.once('error', (error) => {
    ended = error.message;
  });
  sshd.once('exit', (code, signal) => {
    ended = `code ${code}, signal ${signal}`;
  });

  const deadline = Date.now() + 10_000;
  for (;;) {
    if (ended !== undefined) {
      throw new Error(
        `sshd ended before it accepted a connection: ${ended}\n${await sshdLogText()}`
      );
    }
    const open = await new Promise<boolean>((resolve) => {
      const socket = net.connect(port, '127.0.0.1');
      socket.once('connect', () => {
        socket.end();
        resolve(true);
      });
      socket.once('error', () => {
        socket.destroy();
        resolve(false);
      });
    });
    if (open) break;
    if (Date.now() > deadline) {
      throw new Error(
        `sshd did not accept a connection on port ${port} within 10 seconds.\n${await sshdLogText()}`
      );
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }

  const { stdout } = await execFileAsync('ssh-keygen', [
    '-l',
    '-E',
    'sha256',
    '-f',
    path.join(dir, 'host_key.pub'),
  ]);
  const field = stdout.trim().split(/\s+/)[1];
  if (field === undefined || !field.startsWith('SHA256:')) {
    throw new Error(`ssh-keygen did not print a SHA256 fingerprint: ${stdout}`);
  }
  fingerprint = field;

  app = await startApp();
});

afterAll(async () => {
  try {
    await app?.stop();
  } finally {
    sshd?.kill();
    const forceKill = setTimeout(() => sshd?.kill('SIGKILL'), 5_000);
    await sshdClosed;
    clearTimeout(forceKill);
    await sshdLog?.close();
    if (dir !== undefined) {
      await fs.rm(dir, { recursive: true, force: true });
    }
  }
});

test(
  'an SFTP server is added, trusted, listed, read, written, and removed through the app',
  { timeout: 60_000 },
  async () => {
    const { browser, files, home } = app!;
    const server = {
      hostname: '127.0.0.1',
      port,
      username,
      authMethod: 'key',
    };
    const remote = `sftp://${username}@127.0.0.1:${port}${served}`;

    const added = await runCommand(browser, 'add_sftp_server', {
      ...server,
      password: 'marlin test passphrase',
      keyPath: path.join(dir!, 'client_key'),
    });
    expect(added).toMatchObject(server);

    const listed = await runCommand(browser, 'get_sftp_servers');
    expect(listed).toEqual([added]);

    const refused = await runCommand(browser, 'read_directory', { path: remote });
    expect(refused).toContain(
      `[SFTP_HOST_KEY_UNKNOWN] 127.0.0.1:${port} is not in ${home}/.ssh/known_hosts.`
    );
    expect(refused).toContain(fingerprint);

    const unknown = await runCommand(browser, 'get_sftp_unknown_host_key', {
      hostname: '127.0.0.1',
      port,
    });
    expect(unknown).toEqual({
      keyType: 'ssh-ed25519',
      fingerprint,
      knownHostsPath: `${home}/.ssh/known_hosts`,
    });

    const trusted = await runCommand(browser, 'trust_sftp_host_key', {
      hostname: '127.0.0.1',
      port,
      fingerprint,
    });
    expect(trusted).toBeNull();
    // russh writes a line feed before the first key of a new file.
    const knownHosts = (await fs.readFile(path.join(home, '.ssh', 'known_hosts'), 'utf8'))
      .split('\n')
      .filter((line) => line.trim() !== '');
    expect(knownHosts).toHaveLength(1);
    expect(knownHosts[0].startsWith(`[127.0.0.1]:${port} ssh-ed25519 `)).toBe(true);

    // The first connection comes from an address with no user. It signs in as the server saved
    // for the host and port, and the listing names that user.
    const byHost = `sftp://127.0.0.1:${port}${served}`;
    const listingByHost = await runCommand(browser, 'read_directory', { path: byHost });
    expect(listingByHost).toMatchObject({
      location: expect.objectContaining({ raw: remote }),
      entries: [
        expect.objectContaining({
          name: 'hello.txt',
          is_directory: false,
          size: 16,
          path: `${remote}/hello.txt`,
        }),
      ],
    });
    const metadataByHost = await runCommand(browser, 'get_file_metadata', {
      path: `${byHost}/hello.txt`,
    });
    expect(metadataByHost).toMatchObject({ name: 'hello.txt', is_directory: false, size: 16 });

    // Typed into the path bar, the address opens the folder and comes back with the user.
    const pathInput = browser.$('[data-testid="path-input"]');
    await pathInput.click();
    await pathInput.setValue(byHost);
    await browser.keys('Enter');
    await browser.waitUntil(async () => (await rowNames(browser)).includes('hello.txt'), {
      timeout: 10_000,
      timeoutMsg: 'hello.txt never appeared',
    });
    await browser.waitUntil(async () => (await pathInput.getValue()) === remote, {
      timeout: 10_000,
      timeoutMsg: `the path bar never showed ${remote}`,
    });

    // A file read as a folder answers [ENOTDIR]; a missing path and a path under the file do not.
    const fileAsFolder = await runCommand(browser, 'read_directory', {
      path: `${remote}/hello.txt`,
    });
    expect(fileAsFolder).toMatch(/^\[ENOTDIR\] /);
    for (const missing of [`${remote}/hello.txt/more`, `${remote}/missing.txt`]) {
      expect(await runCommand(browser, 'read_directory', { path: missing })).toMatch(
        /^Failed to read directory: /
      );
    }

    await openFolder(browser, files);
    await pathInput.click();
    await pathInput.setValue(`${byHost}/hello.txt`);
    await browser.keys('Enter');
    await browser.waitUntil(async () => (await pathInput.getValue()) === remote, {
      timeout: 10_000,
      timeoutMsg: `the path bar never showed ${remote}`,
    });
    await browser.waitUntil(
      async () =>
        (await fileRow(browser, 'hello.txt').getAttribute('class'))?.includes(
          'bg-accent-selected'
        ) === true,
      { timeout: 10_000, timeoutMsg: 'hello.txt was never selected' }
    );

    const listing = await runCommand(browser, 'read_directory', { path: remote });
    expect(listing).toMatchObject({
      entries: [expect.objectContaining({ name: 'hello.txt', is_directory: false, size: 16 })],
    });

    const downloaded = await runCommand(browser, 'download_sftp_file', {
      path: `${remote}/hello.txt`,
    });
    expect(await fs.readFile(String(downloaded), 'utf8')).toBe('hello over sftp\n');
    expect(path.basename(String(downloaded))).toBe('hello.txt');

    // A copy keeps each file's exact name, and two files with one name stay apart (#672).
    await fs.mkdir(path.join(served, 'one'));
    await fs.mkdir(path.join(served, 'two'));
    await fs.writeFile(path.join(served, 'one', '.env'), 'one\n');
    await fs.writeFile(path.join(served, 'two', '.env'), 'two\n');
    await fs.writeFile(path.join(served, 'one', 'notes: draft.txt'), 'draft\n');
    await runCommand(browser, 'download_and_copy_to_clipboard', {
      paths: [`${remote}/one/.env`, `${remote}/two/.env`, `${remote}/one/notes: draft.txt`],
      isCut: false,
    });
    // A paste reads the OS clipboard, so the copies must be there under their own names.
    let clipboardCopies: string[] = [];
    await browser.waitUntil(
      async () => {
        const contents = (await runCommand(browser, 'clipboard_get_contents')) as {
          hasFiles?: boolean;
          hasImage?: boolean;
          filePaths?: string[];
          isCut?: boolean;
          cutItems?: unknown[];
        };
        if (contents?.filePaths?.length !== 3) return false;
        clipboardCopies = contents.filePaths;
        return isDeepStrictEqual(contents, {
          hasFiles: true,
          hasImage: false,
          filePaths: clipboardCopies,
          isCut: false,
          cutItems: [],
        });
      },
      { timeout: 10_000, timeoutMsg: 'the copies never reached the clipboard' }
    );
    expect(clipboardCopies.map((file) => path.basename(file))).toEqual([
      '.env',
      '.env',
      'notes: draft.txt',
    ]);
    expect(clipboardCopies[0]).not.toBe(clipboardCopies[1]);
    expect(await fs.readFile(clipboardCopies[0], 'utf8')).toBe('one\n');
    expect(await fs.readFile(clipboardCopies[1], 'utf8')).toBe('two\n');
    expect(await fs.readFile(clipboardCopies[2], 'utf8')).toBe('draft\n');

    const pasted = path.join(files, 'pasted');
    await fs.mkdir(pasted);
    const paste = await runCommand(browser, 'paste_items_to_location', {
      destination: pasted,
      sourcePaths: [clipboardCopies[0], clipboardCopies[2]],
      isCut: false,
    });
    expect(paste).toEqual({
      pastedPaths: [path.join(pasted, '.env'), path.join(pasted, 'notes: draft.txt')],
      keptPaths: [],
      linksKept: 0,
      skippedCount: 0,
      errorMessage: null,
      cancelled: false,
    });
    expect(await fs.readFile(path.join(pasted, '.env'), 'utf8')).toBe('one\n');
    expect(await fs.readFile(path.join(pasted, 'notes: draft.txt'), 'utf8')).toBe('draft\n');

    // A final space is part of the name, so the copy and the paste keep it (#720).
    const spacedName = 'report.txt ';
    const spacedBytes = 'ends with a space\n';
    await fs.writeFile(path.join(served, spacedName), spacedBytes);
    await runCommand(browser, 'download_and_copy_to_clipboard', {
      paths: [`${remote}/${spacedName}`],
      isCut: false,
    });
    let spacedCopy = '';
    await browser.waitUntil(
      async () => {
        const contents = (await runCommand(browser, 'clipboard_get_contents')) as {
          filePaths?: string[];
        };
        const file = contents?.filePaths?.[0];
        if (contents?.filePaths?.length !== 1 || file === undefined) return false;
        if (path.basename(file) !== spacedName) return false;
        spacedCopy = file;
        return true;
      },
      { timeout: 10_000, timeoutMsg: 'the copy of report.txt  never reached the clipboard' }
    );
    const spacedPaste = await runCommand(browser, 'paste_items_to_location', {
      destination: pasted,
      sourcePaths: [spacedCopy],
      isCut: false,
    });
    expect(spacedPaste).toEqual({
      pastedPaths: [path.join(pasted, spacedName)],
      keptPaths: [],
      linksKept: 0,
      skippedCount: 0,
      errorMessage: null,
      cancelled: false,
    });
    expect(await fs.readFile(path.join(pasted, spacedName), 'utf8')).toBe(spacedBytes);

    // A paste of the same local file twice: the second takes the next free name (#671).
    const notes = path.join(files, 'notes.txt');
    await fs.writeFile(notes, 'notes from this computer\n');
    for (const name of ['notes.txt', 'notes (2).txt']) {
      const uploaded = await runCommand(browser, 'paste_items_to_location', {
        destination: remote,
        sourcePaths: [notes],
        isCut: false,
      });
      expect(uploaded).toEqual({
        pastedPaths: [`${remote}/${name}`],
        keptPaths: [],
        linksKept: 0,
        skippedCount: 0,
        errorMessage: null,
        cancelled: false,
      });
      expect(await fs.readFile(path.join(served, name), 'utf8')).toBe('notes from this computer\n');
    }

    // A link whose target is gone still holds its name.
    const report = path.join(files, 'report.txt');
    await fs.writeFile(report, 'report\n');
    await fs.symlink('gone.txt', path.join(served, 'report.txt'));
    const besideLink = await runCommand(browser, 'paste_items_to_location', {
      destination: remote,
      sourcePaths: [report],
      isCut: false,
    });
    expect(besideLink).toEqual({
      pastedPaths: [`${remote}/report (2).txt`],
      keptPaths: [],
      linksKept: 0,
      skippedCount: 0,
      errorMessage: null,
      cancelled: false,
    });
    expect(await fs.readlink(path.join(served, 'report.txt'))).toBe('gone.txt');
    expect(await fs.readFile(path.join(served, 'report (2).txt'), 'utf8')).toBe('report\n');

    // A paste from the same server copies through the SFTP provider.
    await fs.mkdir(path.join(served, 'copies'));
    const copied = await runCommand(browser, 'paste_items_to_location', {
      destination: `${remote}/copies`,
      sourcePaths: [`${remote}/hello.txt`],
      isCut: false,
    });
    expect(copied).toEqual({
      pastedPaths: [`${remote}/copies/hello.txt`],
      keptPaths: [],
      linksKept: 0,
      skippedCount: 0,
      errorMessage: null,
      cancelled: false,
    });
    expect(await fs.readFile(path.join(served, 'copies', 'hello.txt'), 'utf8')).toBe(
      'hello over sftp\n'
    );

    const removed = await runCommand(browser, 'remove_sftp_server', {
      hostname: '127.0.0.1',
      port,
    });
    expect(removed).toBeNull();
    expect(await runCommand(browser, 'get_sftp_servers')).toEqual([]);

    const notSaved = await runCommand(browser, 'read_directory', { path: byHost });
    expect(notSaved).toContain(
      `[SFTP_NO_CREDENTIALS] No credentials stored for server: 127.0.0.1:${port}`
    );
  }
);

// A cut on Linux pastes as a copy until #653.
test.skipIf(process.platform === 'linux')(
  'a file cut on an SFTP server in one window moves when another window pastes it',
  { timeout: 60_000 },
  async () => {
    const { browser, files } = app!;
    const server = {
      hostname: '127.0.0.1',
      port,
      username,
      authMethod: 'key',
    };
    const remote = `sftp://${username}@127.0.0.1:${port}${served}`;
    await runCommand(browser, 'add_sftp_server', {
      ...server,
      password: 'marlin test passphrase',
      keyPath: path.join(dir!, 'client_key'),
    });
    let newHandle = '';
    try {
      await fs.writeFile(path.join(served, 'moving.txt'), 'moving\n');
      await fs.writeFile(path.join(served, 'changed.txt'), 'before\n');
      await fs.writeFile(path.join(served, 'proof.pdf'), 'keep me\n');
      await fs.writeFile(path.join(served, 'proof.pdf '), 'move me\n');
      // A cut within the second of the write is racy, so both times are one minute in the past.
      const past = new Date(Date.now() - 60_000);
      await fs.utimes(path.join(served, 'moving.txt'), past, past);
      await fs.utimes(path.join(served, 'changed.txt'), past, past);
      await fs.utimes(path.join(served, 'proof.pdf'), past, past);
      await fs.utimes(path.join(served, 'proof.pdf '), past, past);

      // A remote folder never reports a watch, so this types the address instead of openFolder.
      const pathInput = browser.$('[data-testid="path-input"]');
      await pathInput.click();
      await pathInput.setValue(remote);
      await browser.keys('Enter');
      await fileRow(browser, 'moving.txt').waitForExist({
        timeout: 10_000,
        timeoutMsg: 'moving.txt never appeared',
      });
      await fileRow(browser, 'moving.txt').click();
      await browser.keys([commandOrControl, 'x']);
      await waitForCut(browser, `${remote}/moving.txt`);

      const dest = path.join(files, 'dest');
      await fs.mkdir(dest);
      await fs.writeFile(path.join(dest, 'here.txt'), '');
      const before = await browser.getWindowHandles();
      await runCommand(browser, 'new_window', { path: dest });
      await browser.waitUntil(
        async () => {
          const added = (await browser.getWindowHandles()).filter(
            (handle) => !before.includes(handle)
          );
          if (added.length !== 1) return false;
          newHandle = added[0];
          return true;
        },
        { timeout: 10_000, timeoutMsg: 'the second window never opened' }
      );
      await browser.switchWindow(newHandle);
      await fileRow(browser, 'here.txt').waitForExist({
        timeout: 10_000,
        timeoutMsg: 'here.txt never appeared',
      });
      await browser.keys([commandOrControl, 'v']);

      const moved = path.join(dest, 'moving.txt');
      await browser.waitUntil(
        async () =>
          fs.readFile(moved, 'utf8').then(
            (text) => text === 'moving\n',
            () => false
          ),
        { timeout: 10_000, timeoutMsg: 'the paste never wrote moving.txt' }
      );
      await browser.waitUntil(
        async () =>
          fs.access(path.join(served, 'moving.txt')).then(
            () => false,
            () => true
          ),
        { timeout: 10_000, timeoutMsg: 'the original stayed on the server' }
      );
      // The paste clears the clipboard after it deletes the original.
      await browser.waitUntil(
        async () =>
          isDeepStrictEqual(await runCommand(browser, 'clipboard_get_contents'), {
            hasFiles: false,
            hasImage: false,
            filePaths: [],
            isCut: false,
            cutItems: [],
          }),
        { timeout: 10_000, timeoutMsg: 'the cut stayed on the clipboard after the paste' }
      );

      await browser.switchWindow('main');
      await browser.waitUntil(async () => !(await rowNames(browser)).includes('moving.txt'), {
        timeout: 10_000,
        timeoutMsg: 'the first window still lists moving.txt',
      });

      // The name with a final space is a different file from the one without it (#810).
      await fileRow(browser, 'proof.pdf ').click();
      await browser.keys([commandOrControl, 'x']);
      await waitForCut(browser, `${remote}/proof.pdf `);
      await browser.switchWindow(newHandle);
      await browser.keys([commandOrControl, 'v']);
      const movedProof = path.join(dest, 'proof.pdf ');
      await browser.waitUntil(
        async () =>
          fs.readFile(movedProof, 'utf8').then(
            (text) => text === 'move me\n',
            () => false
          ),
        { timeout: 10_000, timeoutMsg: 'the paste never wrote proof.pdf ' }
      );
      await browser.waitUntil(
        async () =>
          fs.access(path.join(served, 'proof.pdf ')).then(
            () => false,
            () => true
          ),
        { timeout: 10_000, timeoutMsg: 'proof.pdf  stayed on the server' }
      );
      expect(await fs.readFile(path.join(served, 'proof.pdf'), 'utf8')).toBe('keep me\n');
      await browser.switchWindow('main');
      await browser.waitUntil(async () => !(await rowNames(browser)).includes('proof.pdf '), {
        timeout: 10_000,
        timeoutMsg: 'the first window still lists proof.pdf ',
      });

      await fileRow(browser, 'changed.txt').waitForExist({
        timeout: 10_000,
        timeoutMsg: 'changed.txt never appeared',
      });
      await fileRow(browser, 'changed.txt').click();
      await browser.keys([commandOrControl, 'x']);
      await waitForCut(browser, `${remote}/changed.txt`);
      await fs.writeFile(path.join(served, 'changed.txt'), 'after the cut\n');
      await browser.switchWindow(newHandle);
      await browser.keys([commandOrControl, 'v']);
      const changedCopy = path.join(dest, 'changed.txt');
      await browser.waitUntil(
        async () =>
          fs.readFile(changedCopy, 'utf8').then(
            (text) => text === 'before\n',
            () => false
          ),
        { timeout: 10_000, timeoutMsg: 'the paste never wrote changed.txt' }
      );
      await browser.waitUntil(
        async () => {
          const text = await browser.execute(() => document.body.innerText);
          return String(text).includes('changed after it was cut');
        },
        {
          timeout: 10_000,
          timeoutMsg: 'the paste did not say the file changed after it was cut',
        }
      );
      expect(await fs.readFile(path.join(served, 'changed.txt'), 'utf8')).toBe('after the cut\n');
    } finally {
      if (newHandle && (await browser.getWindowHandles()).includes(newHandle)) {
        await browser.switchWindow(newHandle);
        await browser.closeWindow();
      }
      await browser.switchWindow('main');
      await runCommand(browser, 'remove_sftp_server', {
        hostname: '127.0.0.1',
        port,
      });
    }
  }
);

test(
  'with no server saved, a typed address asks in the connect window: closing it puts the address back, and after a sign-in a file opens its folder and a missing folder fails',
  { timeout: 60_000 },
  async () => {
    const { browser, files } = app!;
    // No server is saved: the app starts with an empty home, and the test before removes its
    // server. The connect window's own host key prompt is a system dialog WebDriver cannot
    // reach, so the key is trusted here when this test runs alone.
    const tried = await runCommand(browser, 'test_sftp_connection', {
      hostname: '127.0.0.1',
      port,
      username,
      password: 'marlin test passphrase',
      authMethod: 'key',
      keyPath: path.join(dir!, 'client_key'),
    });
    if (String(tried).includes('[SFTP_HOST_KEY_UNKNOWN]')) {
      await runCommand(browser, 'trust_sftp_host_key', {
        hostname: '127.0.0.1',
        port,
        fingerprint,
      });
    }

    const byHost = `sftp://127.0.0.1:${port}${served}`;
    const remote = `sftp://${username}@127.0.0.1:${port}${served}`;
    await openFolder(browser, files);

    const pathInput = browser.$('[data-testid="path-input"]');
    await pathInput.click();
    await pathInput.setValue(byHost);
    await browser.keys('Enter');
    await browser.waitUntil(
      async () => (await browser.getWindowHandles()).includes('sftp-connect'),
      { timeout: 10_000, timeoutMsg: 'the connect window never opened' }
    );
    await browser.switchWindow('sftp-connect');
    await browser.$('button=Cancel').click();
    await browser.waitUntil(
      async () => !(await browser.getWindowHandles()).includes('sftp-connect'),
      { timeout: 10_000, timeoutMsg: 'the connect window never closed' }
    );
    await browser.switchWindow('main');
    const failure = browser.$('[data-testid="path-bar-failure"]');
    await failure.waitForDisplayed({ timeout: 10_000 });
    const text = await browser.execute(
      () => document.querySelector('[data-testid="path-bar-failure"]')?.textContent ?? ''
    );
    expect(text).toContain('Sign-in was cancelled.');
    expect(await pathInput.getValue()).toBe(byHost);
    expect(await runCommand(browser, 'is_watching_directory', { path: files })).toBe(true);

    // Types an address into the path bar, then signs in with the key in the connect window
    // it opens.
    const signInAfterTyping = async (address: string) => {
      await pathInput.click();
      await pathInput.setValue(address);
      await browser.keys('Enter');
      await browser.waitUntil(
        async () => (await browser.getWindowHandles()).includes('sftp-connect'),
        { timeout: 10_000, timeoutMsg: `the connect window never opened for ${address}` }
      );
      await browser.switchWindow('sftp-connect');
      await browser.$('#sftp-username').setValue(username);
      // A click on an <option> does not change its <select> under this WebDriver (docs/testing.md).
      await browser.execute(() => {
        const select = document.querySelector('#sftp-auth-method') as HTMLSelectElement;
        const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')?.set;
        setter?.call(select, 'key');
        select.dispatchEvent(new Event('change', { bubbles: true }));
      });
      await browser.$('#sftp-key-path').waitForExist({ timeout: 10_000 });
      await browser.$('#sftp-key-path').setValue(path.join(dir!, 'client_key'));
      await browser.$('#sftp-key-passphrase').setValue('marlin test passphrase');
      await browser.$('button=Connect').click();
      await browser.waitUntil(
        async () => !(await browser.getWindowHandles()).includes('sftp-connect'),
        { timeout: 10_000, timeoutMsg: 'the connect window never closed after signing in' }
      );
      await browser.switchWindow('main');
    };

    // A file opens its folder with the file selected, and Back returns to the folder before.
    await signInAfterTyping(`${byHost}/hello.txt`);
    await browser.waitUntil(async () => (await pathInput.getValue()) === remote, {
      timeout: 10_000,
      timeoutMsg: `the path bar never showed ${remote}`,
    });
    await browser.waitUntil(
      async () =>
        (await fileRow(browser, 'hello.txt').getAttribute('class'))?.includes(
          'bg-accent-selected'
        ) === true,
      { timeout: 10_000, timeoutMsg: 'hello.txt was never selected' }
    );
    await browser.$('[title^="Back"]').click();
    await browser.waitUntil(async () => (await pathInput.getValue()) === files, {
      timeout: 10_000,
      timeoutMsg: `the path bar never showed ${files}`,
    });

    // A folder that fails after the sign-in goes back to the path bar with its reason.
    await runCommand(browser, 'remove_sftp_server', { hostname: '127.0.0.1', port });
    const missing = `${byHost}/missing`;
    await signInAfterTyping(missing);
    await browser.waitUntil(
      async () =>
        (
          await browser.execute(
            () => document.querySelector('[data-testid="path-bar-failure"]')?.textContent ?? ''
          )
        ).includes('Failed to read directory'),
      { timeout: 10_000, timeoutMsg: 'the failure never came back to the path bar' }
    );
    expect(await pathInput.getValue()).toBe(missing);
    expect(await runCommand(browser, 'is_watching_directory', { path: files })).toBe(true);
  }
);

test('folder settings and the last folder saved with port 22 load under the address without it', async () => {
  const { browser, home } = app!;
  const prefsPath = preferencesPath(home);
  const saved = JSON.parse(await fs.readFile(prefsPath, 'utf8').catch(() => '{}')) as {
    directoryPreferences?: Record<string, unknown>;
  };
  saved.directoryPreferences = {
    ...saved.directoryPreferences,
    'sftp://alice@files.example:22/team': { sortBy: 'size' },
    'sftp://bob@files.example:22/both': { sortBy: 'name' },
    'sftp://bob@files.example/both': { sortBy: 'modified', showHidden: true },
    // A server opened from the sidebar saves an empty entry under its address without the port.
    'sftp://carol@files.example/': {},
    'sftp://carol@files.example:22/': { sortBy: 'size' },
  };
  await fs.writeFile(
    prefsPath,
    JSON.stringify({ ...saved, lastDir: 'sftp://dave:secret@files.example:22/home' })
  );

  const dirPrefs = async (address: string) =>
    JSON.parse(String(await runCommand(browser, 'get_dir_prefs', { path: address })));
  expect(await dirPrefs('sftp://alice@files.example/team')).toEqual({ sortBy: 'size' });
  expect(await dirPrefs('sftp://alice@files.example:22/team')).toEqual({ sortBy: 'size' });
  // Two keys for one folder are read as one entry: `sortBy` from the key with `:22`, which holds
  // the user's choices, and `showHidden` from the other.
  expect(await dirPrefs('sftp://bob@files.example/both')).toEqual({
    sortBy: 'name',
    showHidden: true,
  });
  expect(await dirPrefs('sftp://carol@files.example/')).toEqual({ sortBy: 'size' });

  const read = JSON.parse(String(await runCommand(browser, 'read_preferences'))) as {
    directoryPreferences: Record<string, unknown>;
    lastDir: string;
  };
  expect(read.directoryPreferences['sftp://alice@files.example/team']).toEqual({ sortBy: 'size' });
  expect(Object.keys(read.directoryPreferences).filter((key) => key.includes(':22/'))).toEqual([]);
  expect(read.lastDir).toBe('sftp://dave@files.example/home');

  expect(
    await runCommand(browser, 'set_dir_prefs', {
      path: 'sftp://alice@files.example/team',
      prefs: JSON.stringify({ showHidden: true }),
    })
  ).toBeNull();
  const written = JSON.parse(await fs.readFile(prefsPath, 'utf8')) as {
    directoryPreferences: Record<string, unknown>;
    lastDir: string;
  };
  expect(written.directoryPreferences['sftp://alice@files.example/team']).toEqual({
    sortBy: 'size',
    showHidden: true,
  });
  expect(written.directoryPreferences['sftp://bob@files.example/both']).toEqual({
    sortBy: 'name',
    showHidden: true,
  });
  expect(Object.keys(written.directoryPreferences).filter((key) => key.includes(':22/'))).toEqual(
    []
  );
  expect(written.lastDir).toBe('sftp://dave@files.example/home');
});
