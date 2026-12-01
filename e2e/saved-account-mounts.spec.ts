import { test, expect, type Page } from '@playwright/test';
import { getTauriMockScript } from './tauri-mocks';

const ACCOUNT = 'ana@example.com';
const MOUNT_NAME = `gdrive-${ACCOUNT}`;

type HelperCall = { cmd: string; args: unknown };

function mountStatus(state: string) {
  return {
    provider: 'gdrive',
    account: ACCOUNT,
    name: MOUNT_NAME,
    mountPoint: `/Users/testuser/Library/CloudStorage/Marlin-${MOUNT_NAME}`,
    state,
  };
}

function getFakeHelperScript(
  mounts: object[],
  unmountError: { code: number; message: string } | null
): string {
  return `
    (function() {
      const base = window.__TAURI_INTERNALS__.invoke;
      const mounted = ${JSON.stringify(mountStatus('mounted'))};
      const helper = {
        mounts: ${JSON.stringify(mounts)},
        accounts: [{ email: '${ACCOUNT}', displayName: null, mountName: '${MOUNT_NAME}' }],
        calls: [],
        unmountError: ${JSON.stringify(unmountError)},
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
      window.__TAURI_INTERNALS__.invoke = async (cmd, args) => {
        if (cmd === 'list_mounts' || cmd === 'mount_account' || cmd === 'unmount_account' || cmd === 'remove_google_account') {
          helper.calls.push({ cmd, args });
        }
        if (cmd === 'get_google_accounts') return JSON.parse(JSON.stringify(helper.accounts));
        if (cmd === 'list_mounts') {
          const answer = JSON.parse(JSON.stringify(helper.mounts));
          helper.answered[cmd] = (helper.answered[cmd] || 0) + 1;
          return answer;
        }
        if (cmd === 'mount_account') {
          const status = JSON.parse(JSON.stringify(mounted));
          helper.mounts.push(status);
          helper.answered[cmd] = (helper.answered[cmd] || 0) + 1;
          return status;
        }
        if (cmd === 'unmount_account') {
          if (helper.unmountError) throw helper.unmountError;
          if (helper.holdUnmount) await new Promise((resolve) => { helper.releaseUnmount = resolve; });
          helper.mounts = helper.mounts.filter((mount) => mount.account !== (args && args.account));
          return null;
        }
        if (cmd === 'remove_google_account') {
          helper.accounts = helper.accounts.filter((account) => account.email !== (args && args.email));
          return null;
        }
        return base(cmd, args);
      };
    })();
  `;
}

type FakeHelper = {
  __FAKE_HELPER__: {
    calls: HelperCall[];
    accounts: { email: string; displayName: null; mountName: string }[];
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
  unmountError: { code: number; message: string } | null = null
) {
  await page.addInitScript(getTauriMockScript() + getFakeHelperScript(mounts, unmountError));
  await page.goto('/');
}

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
});
