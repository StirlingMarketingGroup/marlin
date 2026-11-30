import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import ContextMenu from '../ContextMenu';
import { useAppStore } from '@/store/useAppStore';
import { buildArchiveUri } from '@/utils/archiveUri';

vi.mock('@/store/useAppStore', () => ({
  useAppStore: vi.fn(),
}));

vi.mock('@tauri-apps/plugin-os', () => ({
  platform: () => 'linux',
}));

describe('ContextMenu', () => {
  const writeText = vi.fn();

  beforeEach(() => {
    vi.clearAllMocks();
    Object.defineProperty(navigator, 'clipboard', {
      value: { writeText },
      configurable: true,
    });

    const path = buildArchiveUri('/tmp/a.zip', '/dir/report.txt ');
    const state = {
      files: [
        {
          name: 'report.txt ',
          path,
          is_directory: false,
          is_hidden: false,
          is_symlink: false,
        },
      ],
      selectedFiles: [path],
      globalPreferences: {},
      currentPath: '',
      directoryPreferences: {},
      filterText: '',
      updateDirectoryPreferences: vi.fn(),
      toggleHiddenFiles: vi.fn(),
      toggleFoldersFirst: vi.fn(),
      beginRenameSelected: vi.fn(),
      openSelected: vi.fn(),
      navigateTo: vi.fn(),
      extractArchive: vi.fn(),
      trashSelected: vi.fn(),
      deleteSelectedPermanently: vi.fn(),
      putSelectionOnClipboard: vi.fn(),
      pasteFiles: vi.fn(),
      createNewFolder: vi.fn(),
      createNewFile: vi.fn(),
      compressSelectedToZip: vi.fn(),
      syncClipboardState: vi.fn(),
      canPasteFiles: false,
      canPasteImage: false,
    };
    (useAppStore as unknown as ReturnType<typeof vi.fn>).mockImplementation(
      (selector?: (s: typeof state) => unknown) => {
        if (selector) return selector(state);
        return state;
      }
    );
    Object.assign(useAppStore, { getState: () => state });
  });

  it('copies the listed name', () => {
    render(<ContextMenu x={0} y={0} isFileContext onRequestClose={vi.fn()} />);

    fireEvent.click(screen.getByRole('button', { name: 'Copy File Name' }));

    expect(writeText).toHaveBeenCalledWith('report.txt ');
  });
});
