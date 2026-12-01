import { describe, expect, it } from 'vitest';
import { rowView, type RowView } from '@/components/MountState';
import type { MountCommandError, MountState, MountStatus, UnsentFile, UnsentFiles } from '@/types';

function shown(mount: RowView['mount'], patch: Partial<Omit<RowView, 'mount'>> = {}): RowView {
  return {
    mount,
    shows: null,
    ...patch,
  };
}

function status(state: MountState, error?: { code: number; message: string }): MountStatus {
  return {
    provider: 'gdrive',
    account: 'ana@example.com',
    name: 'gdrive-ana@example.com',
    mountPoint: '/mnt/ana',
    state,
    ...(error ? { error } : {}),
  };
}

function unsent(files: UnsentFile[], unplaced: string[] = []): UnsentFiles {
  return {
    provider: 'gdrive',
    account: 'ana@example.com',
    mountId: 'mount-1',
    files,
    unplaced,
  };
}

function uploading(node: number): UnsentFile {
  return { node, name: `file-${node}`, size: 1, state: 'uploading', sent: 0 };
}

describe('rowView', () => {
  it('shows a -1013 request error as Sign in, over a mounted status', () => {
    const current = status('mounted');
    const error = { code: -1013, message: 'needs a sign-in' };
    expect(rowView(current, error, null, undefined)).toEqual(
      shown('down', { shows: { kind: 'sign-in' } })
    );
  });

  it('shows a -1009 request error as busy, and a click mounts', () => {
    const current = status('mounted');
    const error = { code: -1009, message: 'finishing uploads' };
    expect(rowView(current, error, null, undefined)).toEqual(
      shown('down', {
        shows: {
          kind: 'busy',
          text: 'Marlin is finishing uploads from before. The account mounts when they end.',
        },
      })
    );
  });

  it('shows a request error over a mounted status, and passes a -1006 text through', () => {
    const text = 'Install macFUSE and turn on both File System Extension switches.';
    const current = status('mounted');
    const error = { code: -1006, message: text };
    const listError: MountCommandError = { message: 'Marlin cannot mount on this OS yet.' };
    expect(rowView(current, error, listError, undefined)).toEqual(
      shown('down', { shows: { kind: 'failed', text } })
    );
  });

  it('shows Mounting… while the mount is starting', () => {
    const current = status('starting');
    expect(rowView(current, undefined, null, undefined)).toEqual(
      shown('moving', { shows: { kind: 'busy', text: 'Mounting…' } })
    );
  });

  it('counts files that are waiting or uploading while the mount is unmounting', () => {
    const unmounting = status('unmounting');
    expect(rowView(unmounting, undefined, null, unsent([uploading(1), uploading(2)]))).toEqual(
      shown('moving', {
        shows: { kind: 'busy', text: 'Waiting for 2 files to upload' },
      })
    );

    expect(
      rowView(
        unmounting,
        undefined,
        null,
        unsent([{ node: 1, name: 'notes.txt', size: 4, state: 'waiting' }])
      )
    ).toEqual(shown('moving', { shows: { kind: 'busy', text: 'Waiting for 1 file to upload' } }));

    expect(
      rowView(
        unmounting,
        undefined,
        null,
        unsent(
          [{ node: 1, name: 'notes.txt', size: 4, state: 'failed', error: 'refused' }],
          ['/tmp/left-behind']
        )
      )
    ).toEqual(shown('moving', { shows: { kind: 'busy', text: 'Unmounting…' } }));

    expect(rowView(unmounting, undefined, null, undefined)).toEqual(
      shown('moving', { shows: { kind: 'busy', text: 'Unmounting…' } })
    );
  });

  it('offers Eject once the mount is up', () => {
    const current = status('mounted');
    expect(rowView(current, undefined, null, undefined)).toEqual(shown('up'));
  });

  it('warns when some requests fail or Google Drive cannot be reached, and the mount stays up', () => {
    const degraded = status('degraded');
    expect(rowView(degraded, undefined, null, undefined)).toEqual(
      shown('up', {
        shows: {
          kind: 'warning',
          text: 'Some requests to Google Drive are failing. Try opening a folder on the mount again.',
        },
      })
    );
    const offline = status('offline');
    expect(rowView(offline, undefined, null, undefined)).toEqual(
      shown('up', {
        shows: {
          kind: 'warning',
          text: 'Google Drive cannot be reached. Check your connection, then try opening a folder on the mount again.',
        },
      })
    );
  });

  it('offers Sign in, and the mount stays up, when the mount needs a sign-in', () => {
    const current = status('auth-required');
    expect(rowView(current, undefined, null, undefined)).toEqual(
      shown('up', { shows: { kind: 'sign-in' } })
    );
  });

  it('offers Sign in when a failed mount is -1013', () => {
    const current = status('failed', { code: -1013, message: 'the account needs a new sign-in' });
    expect(rowView(current, undefined, null, undefined)).toEqual(
      shown('down', { shows: { kind: 'sign-in' } })
    );
  });

  it('shows a failed mount’s text, or a fixed line when the status has none', () => {
    const text = 'Install macFUSE and turn on both File System Extension switches.';
    const named = status('failed', { code: -1006, message: text });
    expect(rowView(named, undefined, null, undefined)).toEqual(
      shown('down', { shows: { kind: 'failed', text } })
    );
    const unnamed = status('failed');
    expect(rowView(unnamed, undefined, null, undefined)).toEqual(
      shown('down', { shows: { kind: 'failed', text: 'The mount failed.' } })
    );
  });

  it('mounts on click when the mount is gone, and shows no mark', () => {
    const current = status('unmounted');
    expect(rowView(current, undefined, null, undefined)).toEqual(shown('down'));
  });

  it('shows a list error when the account has no status and no request error', () => {
    expect(
      rowView(undefined, undefined, { message: 'Marlin cannot mount on this OS yet.' }, undefined)
    ).toEqual(
      shown('down', {
        shows: { kind: 'failed', text: 'Marlin cannot mount on this OS yet.' },
      })
    );
  });

  it('mounts on click when nothing is known yet', () => {
    expect(rowView(undefined, undefined, null, undefined)).toEqual(shown('down'));
  });
});
