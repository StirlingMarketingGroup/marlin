import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { cleanup, render, screen, fireEvent } from '@testing-library/react';
import { invoke } from '@tauri-apps/api/core';
import userEvent from '@testing-library/user-event';
import { usePlatform } from '@/hooks/usePlatform';
import type { ConflictFileInfo, ConflictPayload } from '@/types';
import { useConflictStore } from '@/store/useConflictStore';
import ConflictWindow from '../ConflictWindow';

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async () => () => {}),
}));

const { mockClose } = vi.hoisted(() => ({ mockClose: vi.fn() }));

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ close: mockClose }),
}));

vi.mock('@/hooks/usePlatform', () => ({
  getPlatform: vi.fn(() => ({ isMac: false, isWindows: false, isLinux: true })),
  usePlatform: vi.fn(() => ({ isMac: false, isWindows: false, isLinux: true })),
}));

const linux = { isMac: false, isWindows: false, isLinux: true };
const windows = { isMac: false, isWindows: true, isLinux: false };

const mockInvoke = vi.mocked(invoke);

function file(path: string, name: string): ConflictFileInfo {
  return {
    name,
    path,
    size: 1,
    modified: '2026-11-30T12:00:00.000Z',
    isDirectory: false,
    extension: null,
  };
}

function conflict(path: string, name: string, destinationPath = path): ConflictPayload {
  return {
    conflictId: 'c1',
    source: file(path, name),
    destination: file(destinationPath, name),
    conflictIndex: 0,
    remainingItems: 0,
    operation: 'copy',
  };
}

function chooseRename(name: string) {
  fireEvent.click(screen.getByRole('radio', { name: /Rename to/ }));
  fireEvent.change(screen.getByPlaceholderText('Enter new name...'), {
    target: { value: name },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Continue' }));
}

describe('ConflictWindow', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockInvoke.mockResolvedValue(undefined);
    mockClose.mockResolvedValue(undefined);
    vi.mocked(usePlatform).mockReturnValue(linux);
    useConflictStore.getState().reset();
  });

  afterEach(() => {
    cleanup();
    useConflictStore.getState().reset();
  });

  it('keeps a backslash in a rename on Linux', () => {
    useConflictStore.getState().setConflict(conflict('/jobs/ACME\\Proofs', 'ACME\\Proofs'));
    render(<ConflictWindow />);

    chooseRename('ACME\\Proofs (2)');

    expect(mockInvoke).toHaveBeenCalledWith('resolve_conflict', {
      resolution: expect.objectContaining({ customName: 'ACME\\Proofs (2)' }),
    });
  });

  it('refuses a tab, ., or .. as a rename and turns Continue off', () => {
    for (const name of ['proof\t2.pdf', '.', '..']) {
      useConflictStore.getState().setConflict(conflict('/jobs/proof.pdf', 'proof.pdf'));
      render(<ConflictWindow />);

      chooseRename(name);

      expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
      expect(mockInvoke).not.toHaveBeenCalledWith('resolve_conflict', expect.anything());
      cleanup();
    }
  });

  it('lets Enter on Cancel All cancel rather than continue', async () => {
    const user = userEvent.setup();
    useConflictStore.getState().setConflict(conflict('/jobs/proof.pdf', 'proof.pdf'));
    render(<ConflictWindow />);
    fireEvent.click(screen.getByRole('radio', { name: /Skip/ }));

    screen.getByRole('button', { name: 'Cancel All' }).focus();
    await user.keyboard('{Enter}');

    expect(mockClose).toHaveBeenCalledTimes(1);
    expect(mockInvoke).not.toHaveBeenCalledWith('resolve_conflict', expect.anything());
  });

  it('refuses a backslash or a drive prefix in a rename on Windows, toward a local folder or a provider', () => {
    vi.mocked(usePlatform).mockReturnValue(windows);
    for (const destination of ['C:\\jobs\\ACME', 'sftp://me@files.example/jobs/ACME']) {
      for (const name of ['a\\b', 'D:proof.pdf']) {
        useConflictStore
          .getState()
          .setConflict(conflict('C:\\jobs\\incoming', 'incoming', destination));
        render(<ConflictWindow />);

        chooseRename(name);

        expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
        expect(mockInvoke).not.toHaveBeenCalledWith('resolve_conflict', expect.anything());
        cleanup();
      }
    }
  });
});
