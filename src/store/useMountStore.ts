import { invoke } from '@tauri-apps/api/core';
import { listen, type Event } from '@tauri-apps/api/event';
import { create } from 'zustand';
import { useToastStore } from './useToastStore';
import type {
  GoogleAccountInfo,
  MountCommandError,
  MountState,
  MountStatus,
  SavedMount,
  UnsentFile,
  UnsentFiles,
} from '../types';

export function mountKey(provider: string, account: string): string {
  return `${provider}:${account}`;
}

// The service account has no mount name, so it cannot mount.
export function savedGoogleMount(account: GoogleAccountInfo): SavedMount | null {
  if (account.mountName === null) return null;
  return { provider: 'gdrive', account: account.email, name: account.mountName };
}

interface MountStore {
  /** The latest status of each mount the helper has, by `mountKey`. Empty until the window first lists, and after the helper closes. */
  mounts: Record<string, MountStatus>;
  /** Each mount's unsent files, by `mountKey`, while the helper's list is known. A key with no entry is not known: the window has not listed it, or the mount takes no writes. */
  unsent: Record<string, UnsentFiles>;
  /** Each account's last mount request that failed and left no newer status, by `mountKey`, such as a helper that will not start or a -1009. A status clears it, so when both are held, the error is the newer word. A failed mount with a status holds its own error in `mounts`. */
  mountErrors: Record<string, MountCommandError>;
  /** Why the last `list_mounts` failed, or null after one answers. On Windows it holds the error that Marlin cannot mount there. */
  listError: MountCommandError | null;
}

export const useMountStore = create<MountStore>(() => ({
  mounts: {},
  unsent: {},
  mountErrors: {},
  listError: null,
}));

// Listing starts a helper when none runs. A helper that will not start, or keeps closing, is listed again at waits that double up to a minute. One that stayed up longer than that is listed again after the first wait. On Windows every command fails at once and starts nothing (#375).
const FIRST_RETRY_MS = 1000;
const LAST_RETRY_MS = 60_000;
// How long a helper that refused a mount with -1009 gets before the saved accounts are mounted again.
const BUSY_RETRY_MS = 3000;

// A mount in these states has no unsent list: the helper answers null.
const NO_UNSENT: ReadonlySet<MountState> = new Set(['starting', 'failed', 'unmounted']);

// A mount in one of these states is up. Eject unmounts it, and a new sign-in refreshes it.
const UP: ReadonlySet<MountState> = new Set(['mounted', 'degraded', 'offline', 'auth-required']);

export type MountPhase = 'up' | 'down' | 'moving';

/** Whether a mount is up, down, or on its way. A request error is newer than the status, and means the mount is down. */
export function mountPhase(
  status: MountStatus | undefined,
  error: MountCommandError | undefined
): MountPhase {
  if (error || !status) return 'down';
  if (UP.has(status.state)) return 'up';
  return status.state === 'starting' || status.state === 'unmounting' ? 'moving' : 'down';
}

/** Why a mount is down by a failure: the request error, which is newer, or a failed status's own. Undefined for a mount that is up, on its way, ejected, or not known. */
export function mountFailure(
  status: MountStatus | undefined,
  error: MountCommandError | undefined
): MountCommandError | undefined {
  return (
    error ??
    (status?.state === 'failed' ? (status.error ?? { message: 'The mount failed.' }) : undefined)
  );
}

// Whether the window may start a helper by listing: the last `listNow` given to `followMounts`.
let wanted = false;
// The saved accounts the window mounts: the last `accounts` given to `followMounts`.
let saved: SavedMount[] = [];
// The three `listen` calls, made once, before any request.
let listening: Promise<unknown> | null = null;
// The connection's state: `listed` once a `list_mounts` answer came over it, `listing` while that request runs.
let listed = false;
let listing: Promise<void> | null = null;
// The timer that lists again after a failed list or a closed connection, its next wait, and when the last list answered.
let retry: ReturnType<typeof setTimeout> | null = null;
let retryDelay = FIRST_RETRY_MS;
let listedAt = 0;
// Every request and notice takes the next number. An answer to a request sent before the last `mount-helper-closed` came over the old connection. Per mount, `mountHeard` and `unsentHeard` hold the number of the newest word applied to its status and to its unsent list: notices arrive in order, but an answer can land after a newer notice or a newer answer.
let seq = 0;
let closedAt = 0;
const mountHeard = new Map<string, number>();
const unsentHeard = new Map<string, number>();
/** Each account's mount request that is out. An unmount waits for it: requests on one connection run at the same time, so a mount and an unmount sent back to back can run in either order. An automatic request joins the one that is out. A user's request waits, then sends its own. Two user clicks send two mounts, one after the other, which the helper allows. */
const mounting = new Map<string, Promise<void>>();
// An automatic mount the helper refused with -1009, while it finishes its uploads after a quit. One timer mounts the saved accounts again while this connection lasts.
let busyRetry: ReturnType<typeof setTimeout> | null = null;

/**
 * Registers the helper's three events, then lists the mounts when `listNow` and nothing has listed them over the open connection. The Sidebar passes whether the user has a saved account and the Google accounts to mount. With `false` the window sends no command, so it starts no helper. An event comes only over an open connection, so the first one makes the window list then, which starts nothing. Once a list has answered, it mounts the saved accounts.
 */
export async function followMounts(listNow: boolean, accounts: SavedMount[]): Promise<void> {
  wanted = listNow;
  saved = accounts;
  listening ??= Promise.all([
    listen<MountStatus>('mount-changed', onMountChanged),
    listen<UnsentFiles>('unsent-changed', onUnsentChanged),
    listen('mount-helper-closed', onHelperClosed),
  ]);
  await listening;
  if (!wanted) return;
  // A list that answers mounts the saved accounts itself.
  if (listed) mountSaved();
  else await listMounts();
}

/** A mount the user asked for. It goes ahead even when the mount went away. Errors land in `mountErrors`. */
export function mountAccount(account: SavedMount): Promise<void> {
  return mountOnce(account, false);
}

/** Opening an account mounts it when its mount is down (decision 0009, choice 2). */
export function mountIfDown(account: SavedMount): void {
  const key = mountKey(account.provider, account.account);
  const { mounts, mountErrors } = useMountStore.getState();
  if (mountPhase(mounts[key], mountErrors[key]) === 'down') {
    void mountAccount(account);
  }
}

/** After a sign-in to a saved account. It reads the store after the sign-in, since the browser can take minutes. A mount that is up is refreshed and `My Drive` read, and a failure says so in a toast. A mount that failed is mounted again. One that is on its way, or that the user ejected while the browser was open, is left alone. */
export async function afterSignIn(account: SavedMount): Promise<void> {
  const key = mountKey(account.provider, account.account);
  const { mounts, mountErrors } = useMountStore.getState();
  const status = mounts[key];
  const error = mountErrors[key];
  const phase = mountPhase(status, error);
  if (status && phase === 'up') {
    try {
      await invoke('refresh_mount', {
        provider: account.provider,
        account: account.account,
      });
      await invoke('read_directory', { path: `${status.mountPoint}/My Drive` });
    } catch (caught) {
      useToastStore.getState().addToast({
        type: 'error',
        message: `Signed in to ${account.account}, but Marlin could not reach Google Drive yet: ${commandError(caught).message}`,
      });
    }
    return;
  }
  // An eject made while the browser was open stays an eject. A click mounts it. A failure is always down.
  if (mountFailure(status, error)) {
    await mountAccount(account);
  }
}

/** Unmounts the account because the user ejected it. Errors reach the caller. */
export async function ejectAccount(provider: string, account: string): Promise<void> {
  const key = mountKey(provider, account);
  await mounting.get(key);
  await invoke('unmount_account', { provider, account });
}

/**
 * Unmounts the account's mount before the account is removed. When the window knows no mount, it sends nothing, so a computer with no helper can still remove the account. Errors reach the caller.
 */
export async function unmountBeforeRemoval(provider: string, account: string): Promise<void> {
  const key = mountKey(provider, account);
  // A list that is out can still answer that the account is mounted. A list that fails leaves no status.
  await listing;
  await mounting.get(key);
  const status = useMountStore.getState().mounts[key];
  if (!status || status.state === 'unmounted') return;
  await invoke('unmount_account', { provider, account });
}

/** Sends one unsent file again, or drops its changes, then lists the mount's files again. Errors reach the caller unchanged. */
export async function retryOrDiscardUnsent(
  action: 'retry' | 'discard',
  files: UnsentFiles,
  file: UnsentFile
): Promise<void> {
  try {
    await invoke(action === 'retry' ? 'retry_unsent_file' : 'discard_unsent_file', {
      provider: files.provider,
      account: files.account,
      mountId: files.mountId,
      node: file.node,
    });
  } finally {
    // The list updates at once. After a -1015 it shows the helper's current list.
    void listUnsent(files.provider, files.account);
  }
}

/** The error a command rejected with: a mount command's `MountCommandError`, or the text of any other. */
export function commandError(error: unknown): MountCommandError {
  if (
    typeof error === 'object' &&
    error !== null &&
    typeof (error as MountCommandError).message === 'string'
  ) {
    return error as MountCommandError;
  }
  return { message: String(error) };
}

/** Asks for an automatic mount of each saved account whose status is missing or `unmounted`, once a list answered over the open connection. The window skips a mount it holds up, starting, or failed only to save a request; the app's mount table decides. An `unmounted` account is asked again because removing an account makes the table forget it, so the account added again mounts. */
function mountSaved(): void {
  if (!listed) return;
  const { mounts } = useMountStore.getState();
  for (const account of saved) {
    const status = mounts[mountKey(account.provider, account.account)];
    if (status && status.state !== 'unmounted') continue;
    void mountOnce(account, true);
  }
}

function mountOnce(account: SavedMount, automatic: boolean): Promise<void> {
  const key = mountKey(account.provider, account.account);
  const current = mounting.get(key);
  if (current && automatic) return current;
  // A user's request waits for any request that is out, then sends its own: the app can answer an automatic request from its table, which would leave the click mounting nothing.
  const sent = current
    ? current.then(() => requestMount(account, false, key))
    : requestMount(account, automatic, key);
  const run = sent.finally(() => {
    if (mounting.get(key) === run) mounting.delete(key);
  });
  mounting.set(key, run);
  return run;
}

// A status says what the mount is now, so it replaces the account's request error.
function applyStatus(
  mounts: Record<string, MountStatus>,
  mountErrors: Record<string, MountCommandError>,
  key: string,
  status: MountStatus
): void {
  mounts[key] = status;
  delete mountErrors[key];
}

async function requestMount(account: SavedMount, automatic: boolean, key: string): Promise<void> {
  const asked = ++seq;
  let outcome: { status: MountStatus } | { error: unknown };
  try {
    outcome = {
      status: await invoke<MountStatus>('mount_account', {
        provider: account.provider,
        account: account.account,
        name: account.name,
        automatic,
      }),
    };
  } catch (error) {
    console.warn('Could not mount the account:', error);
    outcome = { error };
  }
  // An answer over a closed connection, or after newer word about the mount: a failed mount's status holds its own error.
  if (asked < closedAt || asked < (mountHeard.get(key) ?? 0)) return;
  if ('status' in outcome) {
    const status = outcome.status;
    mountHeard.set(key, asked);
    useMountStore.setState((state) => {
      const mounts = { ...state.mounts };
      const mountErrors = { ...state.mountErrors };
      applyStatus(mounts, mountErrors, key, status);
      return { mounts, mountErrors };
    });
    return;
  }
  const failed = commandError(outcome.error);
  useMountStore.setState((state) => ({
    mountErrors: { ...state.mountErrors, [key]: failed },
  }));
  // Only an automatic mount starts the timer. A user's mount refused with -1009 starts none; the next automatic pass can ask for that account again.
  if (automatic && failed.code === -1009) {
    busyRetry ??= setTimeout(() => {
      busyRetry = null;
      mountSaved();
    }, BUSY_RETRY_MS);
  }
}

/** Lists the mounts, unless an answer already came over the open connection. Two triggers send one request. */
function listMounts(): Promise<void> {
  if (listed) return Promise.resolve();
  if (listing === null) {
    const run = requestMounts().finally(() => {
      if (listing === run) listing = null;
    });
    listing = run;
  }
  return listing;
}

function scheduleList(): void {
  if (!wanted) return;
  if (retry !== null) clearTimeout(retry);
  retry = setTimeout(() => {
    retry = null;
    if (wanted) void listMounts();
  }, retryDelay);
  retryDelay = Math.min(retryDelay * 2, LAST_RETRY_MS);
}

async function requestMounts(): Promise<void> {
  const asked = ++seq;
  let statuses: MountStatus[];
  try {
    statuses = await invoke<MountStatus[]>('list_mounts');
  } catch (error) {
    console.warn('Could not list the mounts:', error);
    if (asked > closedAt) {
      useMountStore.setState({ listError: commandError(error) });
      scheduleList();
    }
    return;
  }
  if (asked < closedAt) return;
  listed = true;
  listedAt = Date.now();
  const listedKeys = new Set(statuses.map((status) => mountKey(status.provider, status.account)));
  useMountStore.setState((state) => {
    const mounts = { ...state.mounts };
    const unsent = { ...state.unsent };
    const mountErrors = { ...state.mountErrors };
    // A mount the list leaves out is gone, with its unsent list, unless newer word about it came after the request.
    for (const key of Object.keys(mounts)) {
      if (!listedKeys.has(key) && asked > (mountHeard.get(key) ?? 0)) delete mounts[key];
    }
    for (const key of Object.keys(unsent)) {
      if (!listedKeys.has(key) && asked > (unsentHeard.get(key) ?? 0)) delete unsent[key];
    }
    for (const status of statuses) {
      const key = mountKey(status.provider, status.account);
      if (asked > (mountHeard.get(key) ?? 0)) applyStatus(mounts, mountErrors, key, status);
    }
    return { mounts, unsent, mountErrors, listError: null };
  });
  for (const status of Object.values(useMountStore.getState().mounts)) {
    if (!NO_UNSENT.has(status.state)) void listUnsent(status.provider, status.account);
  }
  mountSaved();
}

async function listUnsent(provider: string, account: string): Promise<void> {
  const key = mountKey(provider, account);
  const asked = ++seq;
  let files: UnsentFiles | null;
  try {
    files = await invoke<UnsentFiles | null>('list_unsent_files', { provider, account });
  } catch (error) {
    console.warn('Could not list the unsent files:', error);
    return;
  }
  if (asked < closedAt || asked < (unsentHeard.get(key) ?? 0)) return;
  unsentHeard.set(key, asked);
  useMountStore.setState((state) => {
    const unsent = { ...state.unsent };
    if (files) unsent[key] = files;
    else delete unsent[key];
    return { unsent };
  });
}

function onMountChanged({ payload: status }: Event<MountStatus>): void {
  const key = mountKey(status.provider, status.account);
  const heard = ++seq;
  mountHeard.set(key, heard);
  // The old list's mount id is gone. A mount in any other state is asked again, since one that came up has a new list.
  const gone = NO_UNSENT.has(status.state);
  if (gone) unsentHeard.set(key, heard);
  useMountStore.setState((state) => {
    const mounts = { ...state.mounts };
    const mountErrors = { ...state.mountErrors };
    applyStatus(mounts, mountErrors, key, status);
    if (!gone) return { mounts, mountErrors };
    const unsent = { ...state.unsent };
    delete unsent[key];
    return { mounts, unsent, mountErrors };
  });
  if (!gone && listed) void listUnsent(status.provider, status.account);
  void listMounts();
}

function onUnsentChanged({ payload: files }: Event<UnsentFiles>): void {
  const key = mountKey(files.provider, files.account);
  unsentHeard.set(key, ++seq);
  useMountStore.setState((state) => ({ unsent: { ...state.unsent, [key]: files } }));
  void listMounts();
}

function onHelperClosed(): void {
  // Only a connection whose list answered can have stayed up. One that closed before that is a helper that dies while it starts.
  if (listed && Date.now() - listedAt > LAST_RETRY_MS) retryDelay = FIRST_RETRY_MS;
  closedAt = ++seq;
  listed = false;
  listing = null;
  // A request over the closed connection must not stand in for the new helper's.
  mounting.clear();
  mountHeard.clear();
  unsentHeard.clear();
  if (busyRetry !== null) clearTimeout(busyRetry);
  busyRetry = null;
  // A new helper gets a new try. The relist sets `listError` and calls `mountSaved`.
  useMountStore.setState({ mounts: {}, unsent: {}, mountErrors: {} });
  scheduleList();
}
