import { useState, type MouseEvent } from 'react';
import { message } from '@tauri-apps/plugin-dialog';
import { CircleNotch, Eject, SignIn, Warning, WarningCircle } from 'phosphor-react';
import { useAppStore } from '@/store/useAppStore';
import {
  commandError,
  ejectAccount,
  mountFailure,
  mountKey,
  mountPhase,
  type MountPhase,
  useMountStore,
} from '@/store/useMountStore';
import { useToastStore } from '@/store/useToastStore';
import type { MountCommandError, MountStatus, SavedMount, UnsentFiles } from '@/types';

export interface RowView {
  /** `up`: Eject unmounts it. `down`: a click mounts it. `moving`: neither, while it starts, unmounts, or waits. */
  mount: MountPhase;
  /** What shows beside the name: a mark with its text, or Sign in. */
  shows: { kind: 'busy' | 'warning' | 'failed'; text: string } | { kind: 'sign-in' } | null;
}

/** What a Google row shows and does for its mount (decision 0009, choices 4 and 5). A request error is newer than the status when both are held. */
export function rowView(
  status: MountStatus | undefined,
  error: MountCommandError | undefined,
  listError: MountCommandError | null,
  unsent: UnsentFiles | undefined
): RowView {
  const mount = mountPhase(status, error);
  const failure = mountFailure(status, error);

  if (failure?.code === -1013) {
    return { mount, shows: { kind: 'sign-in' } };
  }
  if (failure?.code === -1009) {
    return {
      mount,
      shows: {
        kind: 'busy',
        text: 'Marlin is finishing uploads from before. The account mounts when they end.',
      },
    };
  }
  if (failure) {
    return { mount, shows: { kind: 'failed', text: failure.message } };
  }

  if (mount === 'up') {
    if (status?.state === 'degraded') {
      return {
        mount,
        shows: {
          kind: 'warning',
          text: 'Some requests to Google Drive are failing. Try opening a folder on the mount again.',
        },
      };
    }
    if (status?.state === 'offline') {
      return {
        mount,
        shows: {
          kind: 'warning',
          text: 'Google Drive cannot be reached. Check your connection, then try opening a folder on the mount again.',
        },
      };
    }
    return { mount, shows: status?.state === 'auth-required' ? { kind: 'sign-in' } : null };
  }

  if (status?.state === 'starting') {
    return { mount, shows: { kind: 'busy', text: 'Mounting…' } };
  }
  if (status?.state === 'unmounting') {
    // Disconnect and Eject both pass through here while the helper waits for uploads.
    const count =
      unsent?.files.filter((file) => file.state === 'waiting' || file.state === 'uploading')
        .length ?? 0;
    const text =
      count === 0
        ? 'Unmounting…'
        : `Waiting for ${count} ${count === 1 ? 'file' : 'files'} to upload`;
    return { mount, shows: { kind: 'busy', text } };
  }

  // A known status that is not up or moving is down. A list error shows only when there is no status.
  if (!status && listError) {
    return { mount, shows: { kind: 'failed', text: listError.message } };
  }
  return { mount, shows: null };
}

export default function MountState({ account, label }: { account: SavedMount; label: string }) {
  const key = mountKey(account.provider, account.account);
  const status = useMountStore((state) => state.mounts[key]);
  const error = useMountStore((state) => state.mountErrors[key]);
  const listError = useMountStore((state) => state.listError);
  const unsent = useMountStore((state) => state.unsent[key]);
  const [signingIn, setSigningIn] = useState(false);
  const [ejecting, setEjecting] = useState(false);
  const view = rowView(status, error, listError, unsent);
  const shows = view.shows;

  if (!shows && view.mount !== 'up') return null;

  function onMark(event: MouseEvent<HTMLButtonElement>) {
    event.stopPropagation();
    if (!shows || shows.kind === 'sign-in' || shows.kind === 'busy') return;
    const title = shows.kind === 'failed' ? `${label} is not mounted` : `${label} has a problem`;
    const text =
      shows.kind === 'failed' ? `${shows.text}\n\nClick the account to try again.` : shows.text;
    void message(text, { title, kind: shows.kind === 'failed' ? 'error' : 'warning' }).catch(
      (error) => console.warn('Failed to show the mount state:', error)
    );
  }

  async function onSignIn(event: MouseEvent<HTMLButtonElement>) {
    event.stopPropagation();
    setSigningIn(true);
    try {
      const signedIn = await useAppStore.getState().addGoogleAccount(account.account);
      if (signedIn.email !== account.account) {
        useToastStore.getState().addToast({
          type: 'error',
          message: `You signed in as ${signedIn.email}. Sign in as ${account.account} to mount this account.`,
        });
      }
    } catch (caught) {
      useToastStore.getState().addToast({
        type: 'error',
        message: commandError(caught).message,
      });
    } finally {
      setSigningIn(false);
    }
  }

  async function onEject(event: MouseEvent<HTMLButtonElement>) {
    event.stopPropagation();
    setEjecting(true);
    try {
      await ejectAccount(account.provider, account.account);
    } catch (caught) {
      useToastStore.getState().addToast({
        type: 'error',
        message: `Could not eject ${label}: ${commandError(caught).message}`,
      });
    } finally {
      setEjecting(false);
    }
  }

  return (
    <div className="flex items-center gap-0.5 flex-shrink-0" data-tauri-drag-region={false}>
      {shows?.kind === 'busy' && (
        <span
          role="img"
          data-testid="mount-mark"
          aria-label={`${account.account}: ${shows.text}`}
          title={shows.text}
        >
          <CircleNotch
            className="w-3.5 h-3.5 animate-spin text-app-muted"
            weight="regular"
            aria-hidden
          />
        </span>
      )}
      {shows && shows.kind !== 'busy' && shows.kind !== 'sign-in' && (
        <button
          type="button"
          onClick={onMark}
          className="p-0.5 rounded hover:bg-app-light/50 transition-colors"
          data-testid="mount-mark"
          aria-label={`${account.account}: ${shows.text}`}
          title={shows.text}
          data-tauri-drag-region={false}
        >
          {shows.kind === 'warning' ? (
            <Warning className="w-3.5 h-3.5 text-app-yellow" weight="fill" />
          ) : (
            <WarningCircle className="w-3.5 h-3.5 text-app-red" weight="fill" />
          )}
        </button>
      )}
      {shows?.kind === 'sign-in' && (
        <button
          type="button"
          onClick={onSignIn}
          disabled={signingIn}
          className="p-0.5 rounded hover:bg-app-light/50 text-app-muted hover:text-app-text transition-colors"
          aria-label={`Sign in to ${account.account}`}
          title="Google no longer accepts the saved sign-in. Sign in again."
          data-testid="mount-sign-in"
          data-tauri-drag-region={false}
        >
          {signingIn ? (
            <CircleNotch className="w-3.5 h-3.5 animate-spin" weight="regular" />
          ) : (
            <SignIn className="w-3.5 h-3.5" weight="regular" />
          )}
        </button>
      )}
      {view.mount === 'up' && (
        <button
          type="button"
          onClick={onEject}
          disabled={ejecting}
          className="p-0.5 rounded hover:bg-app-light/50"
          aria-label={`Eject ${account.account}`}
          title={ejecting ? 'Ejecting...' : 'Eject'}
          data-testid="mount-eject"
          data-tauri-drag-region={false}
        >
          {ejecting ? (
            <CircleNotch className="w-3 h-3 animate-spin text-app-muted" weight="regular" />
          ) : (
            <Eject className="w-3 h-3 text-app-text hover:text-accent" weight="regular" />
          )}
        </button>
      )}
    </div>
  );
}
