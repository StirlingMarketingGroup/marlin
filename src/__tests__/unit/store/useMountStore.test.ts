import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { MountState, MountStatus, SavedMount } from '@/types';

type Handler = (event: { payload: unknown }) => void;

const { handlers, invokeMock } = vi.hoisted(() => ({
  handlers: new Map<string, Handler>(),
  invokeMock: vi.fn(),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (event: string, handler: Handler) => {
    handlers.set(event, handler);
    return Promise.resolve(() => {
      handlers.delete(event);
    });
  },
}));

type MountModule = typeof import('../../../store/useMountStore');

type Pending = {
  cmd: string;
  args: Record<string, unknown> | undefined;
  resolve: (value: unknown) => void;
  reject: (reason: unknown) => void;
};

type Call = { cmd: string; args: Record<string, unknown> | undefined };

type Recorder = {
  calls: Pending[];
  nextCall(cmd: string, account?: string): Promise<Pending>;
};

function saved(account: string): SavedMount {
  return { provider: 'gdrive', account, name: `gdrive-${account}` };
}

function status(account: string, state: MountState): MountStatus {
  return {
    provider: 'gdrive',
    account,
    name: `gdrive-${account}`,
    mountPoint: `/mnt/${account}`,
    state,
  };
}

function keyOf(account: string): string {
  return `gdrive:${account}`;
}

async function load(): Promise<MountModule> {
  vi.resetModules();
  handlers.clear();
  return import('../../../store/useMountStore');
}

// Lets a command's store update finish, and lets its `mounting` entry leave. A check that no command was sent does not need it.
async function tick(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

function matches(call: Pending, cmd: string, account?: string): boolean {
  return call.cmd === cmd && (account === undefined || call.args?.account === account);
}

function recordCalls(): Recorder {
  const calls: Pending[] = [];
  const untaken: Pending[] = [];
  const waiters: {
    cmd: string;
    account?: string;
    resolve: (pending: Pending) => void;
  }[] = [];
  invokeMock.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    return new Promise((resolve, reject) => {
      const pending = { cmd, args, resolve, reject };
      calls.push(pending);
      const index = waiters.findIndex((waiter) => matches(pending, waiter.cmd, waiter.account));
      if (index === -1) untaken.push(pending);
      else waiters.splice(index, 1)[0].resolve(pending);
    });
  });
  return {
    calls,
    nextCall(cmd: string, account?: string) {
      const index = untaken.findIndex((call) => matches(call, cmd, account));
      if (index !== -1) return Promise.resolve(untaken.splice(index, 1)[0]);
      return new Promise((resolve) => {
        waiters.push({ cmd, account, resolve });
      });
    },
  };
}

function answerWith(
  answer: (cmd: string, args: Record<string, unknown> | undefined) => unknown
): Call[] {
  const calls: Call[] = [];
  invokeMock.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    calls.push({ cmd, args });
    return Promise.resolve(answer(cmd, args));
  });
  return calls;
}

function ofCmd<T extends { cmd: string; args?: Record<string, unknown> }>(
  calls: T[],
  cmd: string,
  account?: string
): T[] {
  return calls.filter(
    (call) => call.cmd === cmd && (account === undefined || call.args?.account === account)
  );
}

function emit(event: string, payload: unknown): void {
  const handler = handlers.get(event);
  if (!handler) throw new Error(`no listener for ${event}`);
  handler({ payload });
}

async function listedEmpty(store: MountModule, accounts: SavedMount[]): Promise<Recorder> {
  const recorder = recordCalls();
  const done = store.followMounts(true, accounts);
  const listing = await recorder.nextCall('list_mounts');
  listing.resolve([]);
  await done;
  return recorder;
}

describe('useMountStore', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    handlers.clear();
  });

  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it('mounts each saved account that has no mount once a list answers', async () => {
    const store = await load();
    const accounts = [
      saved('open@example.com'),
      saved('mounted@example.com'),
      saved('starting@example.com'),
      saved('failed@example.com'),
    ];
    const calls = answerWith((cmd, args) => {
      if (cmd === 'list_mounts') {
        return [
          status('mounted@example.com', 'mounted'),
          status('starting@example.com', 'starting'),
          status('failed@example.com', 'failed'),
        ];
      }
      if (cmd === 'list_unsent_files') return null;
      if (cmd === 'mount_account') return status(String(args?.account), 'mounted');
      throw new Error(`unexpected command ${cmd}`);
    });

    await store.followMounts(true, accounts);

    expect(ofCmd(calls, 'mount_account').map((call) => call.args)).toEqual([
      {
        provider: 'gdrive',
        account: 'open@example.com',
        name: 'gdrive-open@example.com',
        automatic: true,
      },
    ]);
  });

  it('asks again for an account after an unmounted notice, and mounts a new one', async () => {
    const store = await load();
    const kept = saved('outside@example.com');
    const added = saved('new@example.com');
    const recorder = await listedEmpty(store, [kept]);
    const first = await recorder.nextCall('mount_account');
    first.resolve(status(kept.account, 'mounted'));
    await tick();
    emit('mount-changed', status(kept.account, 'unmounted'));

    await store.followMounts(true, [kept, added]);
    const again = await recorder.nextCall('mount_account', kept.account);
    expect(again.args).toMatchObject({ automatic: true });
    const second = await recorder.nextCall('mount_account', added.account);
    expect(second.args).toMatchObject({ automatic: true });
    expect(ofCmd(recorder.calls, 'mount_account', kept.account)).toHaveLength(2);
  });

  it('asks again for an unmounted account that left the saved list and came back', async () => {
    const store = await load();
    const account = saved('left-unmounted@example.com');
    const recorder = await listedEmpty(store, [account]);
    const first = await recorder.nextCall('mount_account');
    first.resolve(status(account.account, 'mounted'));
    await tick();
    emit('mount-changed', status(account.account, 'unmounted'));
    expect(store.useMountStore.getState().mounts[keyOf(account.account)].state).toBe('unmounted');

    await store.followMounts(true, []);
    expect(store.useMountStore.getState().mounts[keyOf(account.account)].state).toBe('unmounted');

    await store.followMounts(true, [account]);
    const again = await recorder.nextCall('mount_account');
    expect(again.args).toEqual({
      provider: 'gdrive',
      account: account.account,
      name: account.name,
      automatic: true,
    });
  });

  it('mounts only a new account, and two calls while a mount is out send one request', async () => {
    const store = await load();
    const first = saved('one@example.com');
    const second = saved('two@example.com');
    const recorder = await listedEmpty(store, [first]);
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(1);

    await store.followMounts(true, [first, second]);
    expect(ofCmd(recorder.calls, 'mount_account', first.account)).toHaveLength(1);
    expect(ofCmd(recorder.calls, 'mount_account', second.account)).toHaveLength(1);

    await store.followMounts(true, [first, second]);
    expect(ofCmd(recorder.calls, 'mount_account', first.account)).toHaveLength(1);
    expect(ofCmd(recorder.calls, 'mount_account', second.account)).toHaveLength(1);
  });

  it('keeps a rejected mount in mountErrors until a status answers, and asks again on the next change', async () => {
    const store = await load();
    const account = saved('rejected@example.com');
    const recorder = await listedEmpty(store, [account]);
    const failed = await recorder.nextCall('mount_account');
    failed.reject({ message: 'helper will not start' });
    await tick();
    expect(store.useMountStore.getState().mountErrors[keyOf(account.account)]).toEqual({
      message: 'helper will not start',
    });

    await store.followMounts(true, [account]);
    const again = await recorder.nextCall('mount_account', account.account);
    expect(again.args).toMatchObject({ automatic: true });
    expect(store.useMountStore.getState().mountErrors[keyOf(account.account)]).toEqual({
      message: 'helper will not start',
    });
    again.resolve(status(account.account, 'mounted'));
    await tick();
    expect(store.useMountStore.getState().mountErrors[keyOf(account.account)]).toBeUndefined();
  });

  it('sends a mount the user asks for with automatic false', async () => {
    const store = await load();
    const account = saved('asked@example.com');
    const recorder = await listedEmpty(store, [account]);
    const automatic = await recorder.nextCall('mount_account');
    automatic.resolve(status(account.account, 'failed'));
    await tick();

    const asking = store.mountAccount(account);
    const sent = await recorder.nextCall('mount_account', account.account);
    expect(sent.args).toMatchObject({ automatic: false });
    sent.resolve(status(account.account, 'mounted'));
    await asking;
    expect(store.useMountStore.getState().mounts[keyOf(account.account)].state).toBe('mounted');
  });

  it('sends a -1009 again after 3 seconds, and leaves the error until that answer', async () => {
    vi.useFakeTimers();
    const store = await load();
    const account = saved('busy@example.com');
    const recorder = await listedEmpty(store, [account]);
    const failed = await recorder.nextCall('mount_account');
    failed.reject({ code: -1009, message: 'finishing uploads' });
    await tick();

    await vi.advanceTimersByTimeAsync(2999);
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    const retry = await recorder.nextCall('mount_account');
    expect(retry.args).toMatchObject({ automatic: true });
    expect(store.useMountStore.getState().mountErrors[keyOf(account.account)]).toEqual({
      code: -1009,
      message: 'finishing uploads',
    });
    retry.resolve(status(account.account, 'mounted'));
    await tick();
    expect(store.useMountStore.getState().mountErrors[keyOf(account.account)]).toBeUndefined();
  });

  it('drops a -1009 timer when the helper closes, forgets the failures, and the relist mounts again', async () => {
    vi.useFakeTimers();
    const store = await load();
    const account = saved('reopen@example.com');
    const recorder = await listedEmpty(store, [account]);
    const failed = await recorder.nextCall('mount_account');
    failed.reject({ code: -1009, message: 'finishing uploads' });
    await tick();

    emit('mount-helper-closed', undefined);
    expect(store.useMountStore.getState().mountErrors).toEqual({});

    await vi.advanceTimersByTimeAsync(1000);
    const relist = await recorder.nextCall('list_mounts');
    relist.resolve([]);
    const again = await recorder.nextCall('mount_account');
    expect(again.args).toMatchObject({ automatic: true });
    again.reject({ code: -1009, message: 'finishing uploads' });
    await tick();

    // The first refusal's timer would fire here, 3 seconds after it, if the close had left it.
    await vi.advanceTimersByTimeAsync(2000);
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1000);
    const retry = await recorder.nextCall('mount_account');
    expect(retry.args).toMatchObject({ automatic: true });
  });

  it('sets listError when a list fails, and the next list that answers clears it and mounts', async () => {
    vi.useFakeTimers();
    const store = await load();
    const account = saved('unlistable@example.com');
    const recorder = recordCalls();
    const first = store.followMounts(true, [account]);
    const listing = await recorder.nextCall('list_mounts');
    listing.reject({ message: 'Could not connect to the mount helper' });
    await first;
    expect(store.useMountStore.getState().listError).toEqual({
      message: 'Could not connect to the mount helper',
    });
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(0);

    const second = store.followMounts(true, [account]);
    const again = await recorder.nextCall('list_mounts');
    again.resolve([]);
    await second;
    expect(store.useMountStore.getState().listError).toBeNull();
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(1);
  });

  it('ejects an account', async () => {
    const store = await load();
    const recorder = recordCalls();
    const ejecting = store.ejectAccount('gdrive', 'gone@example.com');
    const ejected = await recorder.nextCall('unmount_account');
    expect(ejected.args).toEqual({
      provider: 'gdrive',
      account: 'gone@example.com',
    });
    ejected.resolve(null);
    await ejecting;
  });

  it('unmounts before removal when a mount is known', async () => {
    const store = await load();
    const mounted = saved('held@example.com');
    const recorder = recordCalls();
    const listing = store.followMounts(true, [mounted]);
    const listed = await recorder.nextCall('list_mounts');
    listed.resolve([status(mounted.account, 'mounted')]);
    await listing;
    const removing = store.unmountBeforeRemoval('gdrive', mounted.account);
    const removed = await recorder.nextCall('unmount_account', mounted.account);
    expect(removed.args).toEqual({
      provider: 'gdrive',
      account: mounted.account,
    });
    removed.resolve(null);
    await removing;
  });

  it('sends no unmount before removal when the window knows no mount', async () => {
    const store = await load();
    const recorder = await listedEmpty(store, []);
    await store.unmountBeforeRemoval('gdrive', 'missing@example.com');
    expect(ofCmd(recorder.calls, 'unmount_account')).toHaveLength(0);
  });

  it('sends no unmount before removal when the mount is unmounted', async () => {
    const store = await load();
    const idle = saved('idle@example.com');
    const recorder = recordCalls();
    const listing = store.followMounts(true, [idle]);
    const listed = await recorder.nextCall('list_mounts');
    listed.resolve([status(idle.account, 'mounted')]);
    await listing;
    emit('mount-changed', status(idle.account, 'unmounted'));
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(0);
    await store.unmountBeforeRemoval('gdrive', idle.account);
    expect(ofCmd(recorder.calls, 'unmount_account')).toHaveLength(0);
  });

  it('waits for an in-flight mount before it unmounts, then unmounts because the answer is in the store', async () => {
    const store = await load();
    const left = saved('left@example.com');
    const right = saved('right@example.com');
    const recorder = await listedEmpty(store, [left, right]);

    let ejected = false;
    const ejecting = store.ejectAccount('gdrive', left.account).then(() => {
      ejected = true;
    });
    const removing = store.unmountBeforeRemoval('gdrive', right.account);
    expect(ejected).toBe(false);
    expect(ofCmd(recorder.calls, 'unmount_account')).toHaveLength(0);

    const leftMount = await recorder.nextCall('mount_account', left.account);
    leftMount.resolve(status(left.account, 'mounted'));
    const leftUnmount = await recorder.nextCall('unmount_account', left.account);
    expect(leftUnmount.args).toEqual({ provider: 'gdrive', account: left.account });
    leftUnmount.resolve(null);
    await ejecting;

    expect(ofCmd(recorder.calls, 'unmount_account', right.account)).toHaveLength(0);
    const rightMount = await recorder.nextCall('mount_account', right.account);
    rightMount.resolve(status(right.account, 'mounted'));
    const rightUnmount = await recorder.nextCall('unmount_account', right.account);
    expect(rightUnmount.args).toEqual({ provider: 'gdrive', account: right.account });
    rightUnmount.resolve(null);
    await removing;
  });

  it('skips a -1009 retry for an account that left the saved list', async () => {
    vi.useFakeTimers();
    const store = await load();
    const account = saved('retry-drop@example.com');
    const recorder = await listedEmpty(store, [account]);
    const mount = await recorder.nextCall('mount_account');
    mount.reject({ code: -1009, message: 'finishing uploads' });
    await tick();
    await store.followMounts(true, []);
    await vi.advanceTimersByTimeAsync(3000);
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(1);
  });

  it('keeps a failed mount error on its status when the request then rejects', async () => {
    const store = await load();
    const account = saved('failed-then-reject@example.com');
    const recorder = await listedEmpty(store, [account]);
    const mounting = await recorder.nextCall('mount_account');
    const failed = {
      ...status(account.account, 'failed'),
      error: { code: -1005, message: 'the mount failed' },
    };
    emit('mount-changed', failed);
    mounting.reject({ code: -1005, message: 'the mount failed' });
    await tick();
    const key = keyOf(account.account);
    expect(store.useMountStore.getState().mountErrors[key]).toBeUndefined();
    expect(store.useMountStore.getState().mounts[key].error).toEqual({
      code: -1005,
      message: 'the mount failed',
    });
  });

  it('leaves no error when a mounted notice arrives before the request rejects', async () => {
    const store = await load();
    const account = saved('mounted-then-reject@example.com');
    const recorder = await listedEmpty(store, [account]);
    const mounting = await recorder.nextCall('mount_account');
    emit('mount-changed', status(account.account, 'mounted'));
    mounting.reject({ message: 'late failure' });
    await tick();
    const key = keyOf(account.account);
    expect(store.useMountStore.getState().mountErrors[key]).toBeUndefined();
    expect(store.useMountStore.getState().mounts[key].error).toBeUndefined();
  });

  it('drops a mount error when any newer mount-changed arrives', async () => {
    const store = await load();
    const account = saved('noticed@example.com');
    const recorder = await listedEmpty(store, [account]);
    const failed = await recorder.nextCall('mount_account');
    failed.reject({ message: 'helper will not start' });
    await tick();

    emit('mount-changed', status(account.account, 'mounted'));
    expect(store.useMountStore.getState().mountErrors[keyOf(account.account)]).toBeUndefined();

    const asking = store.mountAccount(account);
    const sent = await recorder.nextCall('mount_account', account.account);
    sent.reject({ message: 'still down' });
    await asking;
    emit('mount-changed', status(account.account, 'failed'));
    expect(store.useMountStore.getState().mountErrors[keyOf(account.account)]).toBeUndefined();
  });

  it('ignores a mount answer older than a mount-changed for that account', async () => {
    const store = await load();
    const account = saved('older-than-notice@example.com');
    const recorder = await listedEmpty(store, [account]);
    const mounting = await recorder.nextCall('mount_account');
    emit('mount-changed', status(account.account, 'degraded'));
    mounting.resolve(status(account.account, 'mounted'));
    await tick();
    expect(store.useMountStore.getState().mounts[keyOf(account.account)].state).toBe('degraded');
  });

  it('unmounts after a list that was still out answers mounted', async () => {
    const store = await load();
    const account = saved('list-still-out@example.com');
    const recorder = recordCalls();
    const following = store.followMounts(true, [account]);
    const listing = await recorder.nextCall('list_mounts');
    const removing = store.unmountBeforeRemoval('gdrive', account.account);
    expect(ofCmd(recorder.calls, 'unmount_account')).toHaveLength(0);
    listing.resolve([status(account.account, 'mounted')]);
    await following;
    const unmount = await recorder.nextCall('unmount_account', account.account);
    expect(unmount.args).toEqual({
      provider: 'gdrive',
      account: account.account,
    });
    unmount.resolve(null);
    await removing;
  });

  it('sends nothing when a list that was still out fails', async () => {
    vi.useFakeTimers();
    const store = await load();
    const account = saved('list-rejected@example.com');
    const recorder = recordCalls();
    const following = store.followMounts(true, [account]);
    const listing = await recorder.nextCall('list_mounts');
    const removing = store.unmountBeforeRemoval('gdrive', account.account);
    listing.reject({ message: 'no helper' });
    await following;
    await removing;
    expect(ofCmd(recorder.calls, 'unmount_account')).toHaveLength(0);
  });

  it('stores a user mount refused with -1009 and starts no retry', async () => {
    vi.useFakeTimers();
    const store = await load();
    const account = saved('user-busy@example.com');
    const recorder = await listedEmpty(store, [account]);
    const automatic = await recorder.nextCall('mount_account');
    automatic.resolve(status(account.account, 'unmounted'));
    await tick();

    const asking = store.mountAccount(account);
    const userMount = await recorder.nextCall('mount_account');
    expect(userMount.args).toMatchObject({ automatic: false });
    userMount.reject({ code: -1009, message: 'finishing uploads' });
    await asking;
    expect(store.useMountStore.getState().mountErrors[keyOf(account.account)]).toEqual({
      code: -1009,
      message: 'finishing uploads',
    });

    await vi.advanceTimersByTimeAsync(3000);
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(2);
  });

  it('retries two accounts refused with -1009 on one timer', async () => {
    vi.useFakeTimers();
    const store = await load();
    const first = saved('busy-one@example.com');
    const second = saved('busy-two@example.com');
    const recorder = await listedEmpty(store, [first, second]);
    const firstMount = await recorder.nextCall('mount_account', first.account);
    firstMount.reject({ code: -1009, message: 'finishing uploads' });
    await tick();
    await vi.advanceTimersByTimeAsync(1000);
    const secondMount = await recorder.nextCall('mount_account', second.account);
    secondMount.reject({ code: -1009, message: 'finishing uploads' });
    await tick();
    expect(vi.getTimerCount()).toBe(1);

    await vi.advanceTimersByTimeAsync(1999);
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1);
    const retryFirst = await recorder.nextCall('mount_account', first.account);
    const retrySecond = await recorder.nextCall('mount_account', second.account);
    expect(retryFirst.args).toMatchObject({ automatic: true });
    expect(retrySecond.args).toMatchObject({ automatic: true });
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(4);

    await vi.advanceTimersByTimeAsync(1000);
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(4);
  });

  it('stores an unmounted answer and asks again on the next followMounts', async () => {
    const store = await load();
    const account = saved('went-away@example.com');
    const recorder = await listedEmpty(store, [account]);
    const first = await recorder.nextCall('mount_account');
    expect(first.args).toMatchObject({ automatic: true });
    first.resolve(status(account.account, 'unmounted'));
    await tick();
    expect(store.useMountStore.getState().mounts[keyOf(account.account)].state).toBe('unmounted');

    await store.followMounts(true, [account]);
    const second = await recorder.nextCall('mount_account');
    expect(second.args).toMatchObject({ automatic: true });
    second.resolve(status(account.account, 'unmounted'));
    await tick();
    expect(store.useMountStore.getState().mounts[keyOf(account.account)].state).toBe('unmounted');
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(2);
  });

  it('mounts again after the helper closes while a mount request is still out', async () => {
    vi.useFakeTimers();
    const store = await load();
    const account = saved('closed-while-mounting@example.com');
    const recorder = await listedEmpty(store, [account]);
    await recorder.nextCall('mount_account');

    emit('mount-helper-closed', undefined);
    await vi.advanceTimersByTimeAsync(1000);
    const relist = await recorder.nextCall('list_mounts');
    relist.resolve([]);
    const again = await recorder.nextCall('mount_account');
    expect(again.args).toMatchObject({ automatic: true });
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(2);
  });

  it('sends no command when the window has no saved account', async () => {
    const store = await load();
    const recorder = recordCalls();
    await store.followMounts(false, []);
    expect(recorder.calls).toEqual([]);
  });

  it('a second automatic request joins, and a user request waits for the one that is out and then sends its own', async () => {
    const store = await load();
    const account = saved('queued@example.com');
    const recorder = await listedEmpty(store, [account]);
    const automatic = await recorder.nextCall('mount_account');
    expect(automatic.args).toMatchObject({ automatic: true });

    await store.followMounts(true, [account]);
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(1);

    const firstAsk = store.mountAccount(account);
    const secondAsk = store.mountAccount(account);
    await tick();
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(1);

    const ejecting = store.ejectAccount('gdrive', account.account);
    await tick();
    expect(ofCmd(recorder.calls, 'unmount_account')).toHaveLength(0);

    automatic.resolve(status(account.account, 'unmounted'));
    const firstUser = await recorder.nextCall('mount_account', account.account);
    expect(firstUser.args).toMatchObject({ automatic: false });
    await tick();
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(2);
    expect(ofCmd(recorder.calls, 'unmount_account')).toHaveLength(0);

    firstUser.resolve(status(account.account, 'mounted'));
    const secondUser = await recorder.nextCall('mount_account', account.account);
    expect(secondUser.args).toMatchObject({ automatic: false });
    await tick();
    expect(ofCmd(recorder.calls, 'unmount_account')).toHaveLength(0);

    secondUser.resolve(status(account.account, 'mounted'));
    const unmount = await recorder.nextCall('unmount_account', account.account);
    expect(unmount.args).toEqual({ provider: 'gdrive', account: account.account });
    unmount.resolve(null);
    await firstAsk;
    await secondAsk;
    await ejecting;
    expect(store.useMountStore.getState().mounts[keyOf(account.account)].state).toBe('mounted');
  });

  it('says whether a mount is up, down, or moving', async () => {
    const store = await load();
    const account = 'phase@example.com';
    expect(store.mountPhase(undefined, undefined)).toBe('down');
    expect(store.mountPhase(status(account, 'starting'), undefined)).toBe('moving');
    expect(store.mountPhase(status(account, 'unmounting'), undefined)).toBe('moving');
    expect(store.mountPhase(status(account, 'mounted'), undefined)).toBe('up');
    expect(store.mountPhase(status(account, 'degraded'), undefined)).toBe('up');
    expect(store.mountPhase(status(account, 'offline'), undefined)).toBe('up');
    expect(store.mountPhase(status(account, 'auth-required'), undefined)).toBe('up');
    expect(store.mountPhase(status(account, 'failed'), undefined)).toBe('down');
    expect(store.mountPhase(status(account, 'unmounted'), undefined)).toBe('down');
    expect(
      store.mountPhase(status(account, 'mounted'), { code: -1013, message: 'needs a sign-in' })
    ).toBe('down');
  });

  it('names the failure that puts a mount down', async () => {
    const store = await load();
    const account = 'failure@example.com';
    const request = { code: -1006, message: 'needs macFUSE' };
    expect(store.mountFailure(status(account, 'mounted'), request)).toEqual(request);
    const withError = {
      ...status(account, 'failed'),
      error: { code: -1005, message: 'refused' },
    };
    expect(store.mountFailure(withError, undefined)).toEqual(withError.error);
    expect(store.mountFailure(status(account, 'failed'), undefined)).toEqual({
      message: 'The mount failed.',
    });
    expect(store.mountFailure(status(account, 'unmounted'), undefined)).toBeUndefined();
  });

  it('after a sign-in, mounts again when a request error is newer than a mounted status', async () => {
    const store = await load();
    const account = saved('error-again@example.com');
    store.useMountStore.setState({
      mounts: { [keyOf(account.account)]: status(account.account, 'mounted') },
      mountErrors: {
        [keyOf(account.account)]: { code: -1013, message: 'needs a sign-in' },
      },
    });
    const recorder = recordCalls();
    const done = store.afterSignIn(account);
    const sent = await recorder.nextCall('mount_account', account.account);
    expect(sent.args).toMatchObject({ automatic: false });
    sent.resolve(status(account.account, 'mounted'));
    await done;
    expect(ofCmd(recorder.calls, 'refresh_mount')).toHaveLength(0);
  });

  it('after a sign-in, leaves a mount that is starting', async () => {
    const store = await load();
    const account = saved('starting-again@example.com');
    store.useMountStore.setState({
      mounts: { [keyOf(account.account)]: status(account.account, 'starting') },
    });
    const recorder = recordCalls();
    await store.afterSignIn(account);
    expect(recorder.calls).toEqual([]);
  });

  it('after a sign-in, leaves an unmounted account', async () => {
    const store = await load();
    const account = saved('ejected@example.com');
    store.useMountStore.setState({
      mounts: { [keyOf(account.account)]: status(account.account, 'unmounted') },
    });
    const recorder = recordCalls();
    await store.afterSignIn(account);
    expect(recorder.calls).toEqual([]);
  });

  it('after a sign-in, refreshes an auth-required mount and reads My Drive', async () => {
    const store = await load();
    const account = saved('auth-again@example.com');
    store.useMountStore.setState({
      mounts: { [keyOf(account.account)]: status(account.account, 'auth-required') },
    });
    const recorder = recordCalls();
    const done = store.afterSignIn(account);
    const refresh = await recorder.nextCall('refresh_mount', account.account);
    expect(refresh.args).toEqual({ provider: 'gdrive', account: account.account });
    refresh.resolve(undefined);
    const read = await recorder.nextCall('read_directory');
    expect(read.args).toEqual({ path: `/mnt/${account.account}/My Drive` });
    read.resolve(undefined);
    await done;
    expect(ofCmd(recorder.calls, 'mount_account')).toHaveLength(0);
  });

  it('after a sign-in, mounts a failed account again', async () => {
    const store = await load();
    const account = saved('failed-again@example.com');
    store.useMountStore.setState({
      mounts: { [keyOf(account.account)]: status(account.account, 'failed') },
    });
    const recorder = recordCalls();
    const done = store.afterSignIn(account);
    const sent = await recorder.nextCall('mount_account', account.account);
    expect(sent.args).toMatchObject({ automatic: false });
    sent.resolve(status(account.account, 'mounted'));
    await done;
  });

  it('after a sign-in, says when My Drive cannot be read', async () => {
    const store = await load();
    const account = saved('read-failed@example.com');
    store.useMountStore.setState({
      mounts: { [keyOf(account.account)]: status(account.account, 'auth-required') },
    });
    const recorder = recordCalls();
    const done = store.afterSignIn(account);
    const refresh = await recorder.nextCall('refresh_mount', account.account);
    refresh.resolve(undefined);
    const read = await recorder.nextCall('read_directory');
    read.reject({ message: 'offline' });
    await done;

    const toast = await import('../../../store/useToastStore');
    expect(toast.useToastStore.getState().toasts.map((item) => item.message)).toContain(
      `Signed in to ${account.account}, but Marlin could not reach Google Drive yet: offline`
    );
  });
});
