import { test, expect, type Page } from '@playwright/test';
import { getTauriMockScript } from './tauri-mocks';

const ACCOUNT = 'ana@example.com';
const MOUNT_NAME = `gdrive-${ACCOUNT}`;
const MOUNT_POINT = `/Users/testuser/Library/CloudStorage/Marlin-${MOUNT_NAME}`;

type HelperCall = { cmd: string; args: unknown };

function mountStatus(state: string, error?: { code: number; message: string }) {
  return {
    provider: 'gdrive',
    account: ACCOUNT,
    name: MOUNT_NAME,
    mountPoint: MOUNT_POINT,
    state,
    ...(error ? { error } : {}),
  };
}

function getFakeHelperScript(
  mounts: object[],
  unmountError: { code: number; message: string } | null,
  listError: { message: string } | null,
  accounts: { email: string; displayName: null; mountName: string }[] = [
    { email: ACCOUNT, displayName: null, mountName: MOUNT_NAME },
  ]
): string {
  return `
    (function() {
      const base = window.__TAURI_INTERNALS__.invoke;
      const mounted = ${JSON.stringify(mountStatus('mounted'))};
      const helper = {
        mounts: ${JSON.stringify(mounts)},
        accounts: ${JSON.stringify(accounts)},
        calls: [],
        unmountError: ${JSON.stringify(unmountError)},
        listError: ${JSON.stringify(listError)},
        signInAs: null,
        answered: {},
        // While true, an unmount waits until the test calls releaseUnmount.
        holdUnmount: false,
        releaseUnmount: null,
        emit(event, payload) {
          const handlers = window.__TAURI_EVENT_LISTENERS__?.get(event) || [];
          for (const handler of handlers) {
            window.__TAURI_INTERNALS__.runCallback(handler, { event, payload });
          }
        },
      };
      window.__FAKE_HELPER__ = helper;
      const recorded = {
        list_mounts: true,
        mount_account: true,
        unmount_account: true,
        remove_google_account: true,
        'plugin:dialog|message': true,
        add_google_account: true,
        refresh_mount: true,
        read_directory: true,
        list_unsent_files: true,
      };
      window.__TAURI_INTERNALS__.invoke = async (cmd, args) => {
        if (recorded[cmd]) helper.calls.push({ cmd, args });
        if (cmd === 'get_google_accounts') return JSON.parse(JSON.stringify(helper.accounts));
        if (cmd === 'list_mounts') {
          if (helper.listError) throw helper.listError;
          const answer = JSON.parse(JSON.stringify(helper.mounts));
          helper.answered[cmd] = (helper.answered[cmd] || 0) + 1;
          return answer;
        }
        if (cmd === 'mount_account') {
          if (helper.listError) throw helper.listError;
          helper.answered[cmd] = (helper.answered[cmd] || 0) + 1;
          const same = (mount) => mount.provider === (args && args.provider) && mount.account === (args && args.account);
          const held = helper.mounts.find(same);
          // An automatic mount reads the table. A user's mount goes ahead and replaces what the table held.
          if (args && args.automatic === false) {
            const status = JSON.parse(JSON.stringify(mounted));
            helper.mounts = helper.mounts.filter((mount) => !same(mount));
            helper.mounts.push(status);
            helper.emit('mount-changed', status);
            return status;
          }
          if (held) return JSON.parse(JSON.stringify(held));
          const status = JSON.parse(JSON.stringify(mounted));
          helper.mounts.push(status);
          return status;
        }
        if (cmd === 'unmount_account') {
          if (helper.unmountError) throw helper.unmountError;
          if (helper.holdUnmount) await new Promise((resolve) => { helper.releaseUnmount = resolve; });
          const account = args && args.account;
          let status = null;
          helper.mounts = helper.mounts.map((mount) => {
            if (mount.account !== account) return mount;
            status = JSON.parse(JSON.stringify(mount));
            status.state = 'unmounted';
            delete status.error;
            return status;
          });
          if (status) helper.emit('mount-changed', status);
          return null;
        }
        if (cmd === 'remove_google_account') {
          helper.accounts = helper.accounts.filter((account) => account.email !== (args && args.email));
          return null;
        }
        if (cmd === 'add_google_account') {
          const email = helper.signInAs || (args && args.loginHint) || '${ACCOUNT}';
          // An account that is already saved stays saved. The answer is that account.
          const kept = helper.accounts.find((account) => account.email === email);
          const account = kept || { email: email, displayName: null, mountName: 'gdrive-' + email };
          if (!kept) helper.accounts.push(account);
          return JSON.parse(JSON.stringify(account));
        }
        if (cmd === 'refresh_mount') return null;
        if (cmd === 'read_directory') {
          const path = args && args.path;
          const held = helper.mounts.find((mount) => path === mount.mountPoint + '/My Drive');
          if (held) {
            const status = JSON.parse(JSON.stringify(held));
            status.state = 'mounted';
            delete status.error;
            helper.mounts = helper.mounts.map((mount) =>
              mount.provider === status.provider && mount.account === status.account ? status : mount
            );
            helper.emit('mount-changed', status);
            return null;
          }
        }
        if (cmd === 'list_unsent_files') return null;
        return base(cmd, args);
      };
    })();
  `;
}

type FakeHelper = {
  __FAKE_HELPER__: {
    calls: HelperCall[];
    accounts: { email: string; displayName: null; mountName: string }[];
    signInAs: string | null;
    answered: Record<string, number>;
    holdUnmount: boolean;
    releaseUnmount: (() => void) | null;
    emit: (event: string, payload: unknown) => void;
  };
  __TAURI_EVENT_LISTENERS__?: Map<string, number[]>;
};

function helperCalls(page: Page, cmd: string): Promise<HelperCall[]> {
  return page.evaluate(
    (cmd) =>
      (window as unknown as FakeHelper).__FAKE_HELPER__.calls.filter((call) => call.cmd === cmd),
    cmd
  );
}

function answered(page: Page, cmd: string): Promise<number> {
  return page.evaluate(
    (cmd) => (window as unknown as FakeHelper).__FAKE_HELPER__.answered[cmd] ?? 0,
    cmd
  );
}

function emit(page: Page, event: string, payload: unknown): Promise<void> {
  return page.evaluate(
    ({ event, payload }) => {
      (window as unknown as FakeHelper).__FAKE_HELPER__.emit(event, payload);
    },
    { event, payload }
  );
}

async function openApp(
  page: Page,
  mounts: object[],
  unmountError: { code: number; message: string } | null = null,
  listError: { message: string } | null = null,
  accounts?: { email: string; displayName: null; mountName: string }[]
) {
  await page.addInitScript(
    getTauriMockScript() + getFakeHelperScript(mounts, unmountError, listError, accounts)
  );
  await page.goto('/');
}

const USER_MOUNT = {
  cmd: 'mount_account',
  args: {
    provider: 'gdrive',
    account: ACCOUNT,
    name: MOUNT_NAME,
    automatic: false,
  },
};

test.describe('Saved account mounts', () => {
  test('mounts a saved account at launch when the list has no mount for it', async ({ page }) => {
    await openApp(page, []);
    const expected = {
      cmd: 'mount_account',
      args: {
        provider: 'gdrive',
        account: ACCOUNT,
        name: MOUNT_NAME,
        automatic: true,
      },
    };
    await expect.poll(async () => helperCalls(page, 'mount_account')).toEqual([expected]);
  });

  test('Disconnect unmounts before it removes the account', async ({ page }) => {
    await openApp(page, [mountStatus('mounted')]);
    await expect.poll(async () => answered(page, 'list_mounts')).toBeGreaterThan(0);

    await page.evaluate(() => {
      (window as unknown as FakeHelper).__FAKE_HELPER__.holdUnmount = true;
    });
    await page.getByRole('button', { name: ACCOUNT, exact: true }).hover();
    await page.getByTitle('Disconnect account').click();

    // Disconnect waits for its unmount before it removes the account.
    await expect
      .poll(() =>
        page.evaluate(
          () => (window as unknown as FakeHelper).__FAKE_HELPER__.releaseUnmount !== null
        )
      )
      .toBe(true);
    expect(await helperCalls(page, 'remove_google_account')).toEqual([]);
    expect(await helperCalls(page, 'unmount_account')).toEqual([
      { cmd: 'unmount_account', args: { provider: 'gdrive', account: ACCOUNT } },
    ]);

    await page.evaluate(() => (window as unknown as FakeHelper).__FAKE_HELPER__.releaseUnmount?.());
    await expect
      .poll(async () => (await helperCalls(page, 'remove_google_account')).length)
      .toBe(1);
    await expect(page.getByRole('button', { name: ACCOUNT, exact: true })).toHaveCount(0);
  });

  test('a failed unmount keeps the account and says why', async ({ page }) => {
    await openApp(page, [mountStatus('mounted')], {
      code: -1007,
      message: 'the volume is busy',
    });
    await expect.poll(async () => answered(page, 'list_mounts')).toBeGreaterThan(0);

    await page.getByRole('button', { name: ACCOUNT, exact: true }).hover();
    await page.getByTitle('Disconnect account').click();

    await expect(
      page.getByText('Could not disconnect ana@example.com: the volume is busy')
    ).toBeVisible();
    await expect(page.getByRole('button', { name: ACCOUNT, exact: true })).toBeVisible();
    expect(await helperCalls(page, 'remove_google_account')).toEqual([]);
    expect(await helperCalls(page, 'unmount_account')).toEqual([
      {
        cmd: 'unmount_account',
        args: { provider: 'gdrive', account: ACCOUNT },
      },
    ]);
  });

  test('a google-accounts:changed event removes an account another window deleted', async ({
    page,
  }) => {
    await openApp(page, []);
    await expect(page.getByRole('button', { name: ACCOUNT, exact: true })).toBeVisible();
    await expect
      .poll(() =>
        page.evaluate(
          () =>
            (window as unknown as FakeHelper).__TAURI_EVENT_LISTENERS__?.get(
              'google-accounts:changed'
            )?.length ?? 0
        )
      )
      .toBeGreaterThan(0);

    await page.evaluate(() => {
      (window as unknown as FakeHelper).__FAKE_HELPER__.accounts = [];
    });
    await emit(page, 'google-accounts:changed', null);
    await expect(page.getByRole('button', { name: ACCOUNT, exact: true })).toHaveCount(0);
  });

  test('a starting mount shows Mounting… until it is mounted', async ({ page }) => {
    await openApp(page, [mountStatus('mounted')]);
    await expect.poll(async () => answered(page, 'list_mounts')).toBeGreaterThan(0);

    await emit(page, 'mount-changed', mountStatus('starting'));
    await expect(page.getByRole('img', { name: `${ACCOUNT}: Mounting…` })).toBeVisible();

    await emit(page, 'mount-changed', mountStatus('mounted'));
    await expect(page.getByTestId('mount-mark')).toHaveCount(0);
  });

  test('an offline mount shows its warning, and a click opens that text', async ({ page }) => {
    await openApp(page, [mountStatus('offline')]);
    const text =
      'Google Drive cannot be reached. Check your connection, then try opening a folder on the mount again.';
    const mark = page.getByTestId('mount-mark');
    await expect(mark).toHaveAttribute('aria-label', `${ACCOUNT}: ${text}`);
    await mark.click();
    await expect
      .poll(async () => (await helperCalls(page, 'plugin:dialog|message')).length)
      .toBe(1);
    expect((await helperCalls(page, 'plugin:dialog|message'))[0]?.args).toEqual(
      expect.objectContaining({
        message: text,
        title: `${ACCOUNT} has a problem`,
        kind: 'warning',
      })
    );
  });

  test('a failed mount shows the helper’s text', async ({ page }) => {
    const text = 'Install macFUSE and turn on both File System Extension switches.';
    await openApp(page, [mountStatus('failed', { code: -1006, message: text })]);
    await expect(page.getByTestId('mount-mark')).toHaveAttribute(
      'aria-label',
      `${ACCOUNT}: ${text}`
    );
  });

  test('on Windows a click still shows that Marlin cannot mount', async ({ page }) => {
    const text = 'Marlin cannot mount on this OS yet.';
    await openApp(page, [], null, { message: text });
    await expect(page.getByTestId('mount-mark')).toHaveAttribute(
      'aria-label',
      `${ACCOUNT}: ${text}`
    );
    await page.getByRole('button', { name: ACCOUNT, exact: true }).click();
    await expect.poll(async () => helperCalls(page, 'mount_account')).toEqual([USER_MOUNT]);
    await expect(page.getByTestId('mount-mark')).toHaveAttribute(
      'aria-label',
      `${ACCOUNT}: ${text}`
    );
    await expect(page.getByTestId('mount-eject')).toHaveCount(0);
  });

  test('Eject on a mounted row unmounts the account', async ({ page }) => {
    await openApp(page, [mountStatus('mounted')]);
    await expect.poll(async () => answered(page, 'list_mounts')).toBeGreaterThan(0);
    await page.getByTestId('mount-eject').click();
    await expect
      .poll(async () => helperCalls(page, 'unmount_account'))
      .toEqual([{ cmd: 'unmount_account', args: { provider: 'gdrive', account: ACCOUNT } }]);

    await emit(page, 'google-accounts:changed', null);
    await expect
      .poll(async () =>
        (await helperCalls(page, 'mount_account')).some(
          (call) =>
            typeof call.args === 'object' &&
            call.args !== null &&
            (call.args as { automatic?: boolean }).automatic === true
        )
      )
      .toBe(true);
    await expect(page.getByTestId('mount-eject')).toHaveCount(0);

    await page.getByRole('button', { name: ACCOUNT, exact: true }).click();
    await expect
      .poll(async () => helperCalls(page, 'mount_account'))
      .toEqual(expect.arrayContaining([USER_MOUNT]));
    await expect(page.getByTestId('mount-eject')).toBeVisible();
    await expect(page.getByTestId('path-input')).toHaveValue(`gdrive://${ACCOUNT}/`);
  });

  test('a failed Eject says why', async ({ page }) => {
    await openApp(page, [mountStatus('mounted')], { code: -1007, message: 'the volume is busy' });
    await expect.poll(async () => answered(page, 'list_mounts')).toBeGreaterThan(0);
    await page.getByTestId('mount-eject').click();
    await expect(
      page.getByText('Could not eject ana@example.com: the volume is busy')
    ).toBeVisible();
  });

  test('a click mounts a failed account and leaves a mounted account', async ({ page }) => {
    await openApp(page, [mountStatus('failed')]);
    await expect.poll(async () => answered(page, 'list_mounts')).toBeGreaterThan(0);
    expect(await helperCalls(page, 'mount_account')).toEqual([]);

    await page.getByRole('button', { name: ACCOUNT, exact: true }).click();
    await expect.poll(async () => helperCalls(page, 'mount_account')).toEqual([USER_MOUNT]);
    await expect(page.getByTestId('mount-eject')).toBeVisible();
    await expect(page.getByTestId('mount-sign-in')).toHaveCount(0);
    await expect(page.getByTestId('mount-mark')).toHaveCount(0);

    await page.getByRole('button', { name: ACCOUNT, exact: true }).click();
    expect(await helperCalls(page, 'mount_account')).toEqual([USER_MOUNT]);
  });

  test('Sign in on a failed -1013 mount signs in and mounts', async ({ page }) => {
    await openApp(page, [
      mountStatus('failed', { code: -1013, message: 'the account needs a new sign-in' }),
    ]);
    const signIn = page.getByRole('button', { name: `Sign in to ${ACCOUNT}` });
    await expect(signIn).toBeVisible();
    await signIn.click();
    await expect.poll(async () => helperCalls(page, 'mount_account')).toEqual([USER_MOUNT]);
    expect(await helperCalls(page, 'add_google_account')).toEqual([
      { cmd: 'add_google_account', args: { loginHint: ACCOUNT } },
    ]);
    await expect(page.getByTestId('mount-eject')).toBeVisible();
    await expect(page.getByTestId('mount-sign-in')).toHaveCount(0);
    await expect(page.getByTestId('mount-mark')).toHaveCount(0);
  });

  test('Sign in on an auth-required mount refreshes and reads My Drive', async ({ page }) => {
    await openApp(page, [mountStatus('auth-required')]);
    const signIn = page.getByRole('button', { name: `Sign in to ${ACCOUNT}` });
    await expect(signIn).toBeVisible();
    await expect(page.getByTestId('mount-eject')).toHaveCount(1);
    await signIn.click();
    await expect
      .poll(async () =>
        (await helperCalls(page, 'read_directory')).some(
          (call) =>
            typeof call.args === 'object' &&
            call.args !== null &&
            (call.args as { path?: string }).path === `${MOUNT_POINT}/My Drive`
        )
      )
      .toBe(true);
    expect(await helperCalls(page, 'add_google_account')).toEqual([
      { cmd: 'add_google_account', args: { loginHint: ACCOUNT } },
    ]);
    expect(await helperCalls(page, 'refresh_mount')).toEqual([
      { cmd: 'refresh_mount', args: { provider: 'gdrive', account: ACCOUNT } },
    ]);
    expect(await helperCalls(page, 'mount_account')).toEqual([]);
    const steps = await page.evaluate((path) => {
      const calls = (window as unknown as FakeHelper).__FAKE_HELPER__.calls;
      return calls.flatMap((call) => {
        if (call.cmd === 'add_google_account' || call.cmd === 'refresh_mount') return [call.cmd];
        const args = call.args;
        if (
          call.cmd === 'read_directory' &&
          typeof args === 'object' &&
          args !== null &&
          (args as { path?: string }).path === path
        ) {
          return [call.cmd];
        }
        return [];
      });
    }, `${MOUNT_POINT}/My Drive`);
    expect(steps).toEqual(['add_google_account', 'refresh_mount', 'read_directory']);
    await expect(page.getByTestId('mount-sign-in')).toHaveCount(0);
    await expect(page.getByTestId('mount-eject')).toHaveCount(1);
  });

  test('Sign in that returns another account says so and sends no mount', async ({ page }) => {
    await openApp(
      page,
      [
        mountStatus('failed', { code: -1013, message: 'the account needs a new sign-in' }),
        {
          provider: 'gdrive',
          account: 'other@example.com',
          name: 'gdrive-other@example.com',
          mountPoint: '/mnt/other',
          state: 'failed',
        },
      ],
      null,
      null,
      [
        { email: ACCOUNT, displayName: null, mountName: MOUNT_NAME },
        {
          email: 'other@example.com',
          displayName: null,
          mountName: 'gdrive-other@example.com',
        },
      ]
    );
    await page.evaluate(() => {
      (window as unknown as FakeHelper).__FAKE_HELPER__.signInAs = 'other@example.com';
    });
    await page.getByRole('button', { name: `Sign in to ${ACCOUNT}` }).click();
    await expect(
      page.getByText(
        'You signed in as other@example.com. Sign in as ana@example.com to mount this account.'
      )
    ).toBeVisible();
    expect(await helperCalls(page, 'mount_account')).toEqual([]);
    expect(await helperCalls(page, 'refresh_mount')).toEqual([]);
  });

  test('unmounting with one uploading file says it is waiting for that file', async ({ page }) => {
    await openApp(page, [mountStatus('unmounting')]);
    await expect.poll(async () => answered(page, 'list_mounts')).toBeGreaterThan(0);
    // Emit after the unsent request starts, so its null answer cannot replace this list.
    await expect
      .poll(async () => (await helperCalls(page, 'list_unsent_files')).length)
      .toBeGreaterThan(0);
    await emit(page, 'unsent-changed', {
      provider: 'gdrive',
      account: ACCOUNT,
      mountId: 'mount-1',
      files: [{ node: 1, name: 'notes.txt', size: 4, state: 'uploading', sent: 1 }],
      unplaced: [],
    });
    await expect(
      page.getByRole('img', { name: `${ACCOUNT}: Waiting for 1 file to upload` })
    ).toBeVisible();
  });
});
