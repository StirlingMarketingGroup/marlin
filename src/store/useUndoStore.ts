import { create } from 'zustand';
import { invoke } from '@tauri-apps/api/core';
import { useToastStore } from './useToastStore';
import type { PasteResult, TrashPathsResponse, UndoTrashResponse } from '../types';

export interface UndoMoveRecord {
  type: 'move';
  files: Array<{ originalPath: string; currentPath: string }>;
}

export interface UndoCopyRecord {
  type: 'copy';
  copiedPaths: string[]; // Will be trashed on undo
}

export interface UndoRenameRecord {
  type: 'rename';
  originalPath: string;
  newPath: string;
}

export interface UndoTrashRecord {
  type: 'trash';
  undoToken: string;
  trashedPaths: string[];
}

export type UndoRecord = UndoMoveRecord | UndoCopyRecord | UndoRenameRecord | UndoTrashRecord;

export interface UndoStackEntry {
  id: string;
  record: UndoRecord;
  createdAt: number;
  description: string;
}

const MAX_STACK_SIZE = 10;
const UNDO_TTL_MS = 5 * 60 * 1000; // 5 minutes

interface UndoState {
  stack: UndoStackEntry[];
  undoInProgress: boolean;
  pushUndo: (record: UndoRecord, description: string) => string;
  popUndo: () => UndoStackEntry | undefined;
  removeById: (id: string) => void;
  executeUndo: () => Promise<void>;
  executeUndoEntry: (id: string) => Promise<void>;
  getValidStack: () => UndoStackEntry[];
}

// Helper to generate unique IDs
const generateId = () => crypto.randomUUID();

// An undo that fails the same way on every try. Its entry leaves the stack, so it does not block the undos under it.
class CannotUndoError extends Error {}

// Execute the undo for a specific record (internal helper)
// Returns the paths it put back, for the view to reveal
async function executeUndoRecordInternal(record: UndoRecord): Promise<string[]> {
  switch (record.type) {
    case 'move': {
      // Move files back to their original locations
      const restoredPaths: string[] = [];
      for (const file of record.files) {
        await invoke('move_file', {
          fromPath: file.currentPath,
          toPath: file.originalPath,
        });
        restoredPaths.push(file.originalPath);
      }
      return restoredPaths;
    }
    case 'copy': {
      // Send copied files to trash
      const response = await invoke<TrashPathsResponse>('trash_paths', {
        paths: record.copiedPaths,
      });
      // A refusal can pass once the user grants access, so that undo stays.
      if (response.noTrash === 'refused') {
        throw new Error('The copies could not be moved to the Trash.');
      }
      // Without a Trash a delete would be final, and after a Merge `copiedPaths` holds the whole destination folder with the files that were there before (#712).
      if (response.noTrash) {
        throw new CannotUndoError(
          'The copies are in a folder with no Trash, so they were left in place.'
        );
      }
      return [];
    }
    case 'rename': {
      // Rename back to original name
      await invoke('rename_file', {
        fromPath: record.newPath,
        toPath: record.originalPath,
      });
      return [record.originalPath];
    }
    case 'trash': {
      // Restore from trash using the undo token. `undo_trash` spends the token even when the restore fails, so no retry can work.
      try {
        const result = await invoke<UndoTrashResponse>('undo_trash', { token: record.undoToken });
        return result.restored;
      } catch (error) {
        throw new CannotUndoError(error instanceof Error ? error.message : String(error));
      }
    }
  }
}

// Runs the undo, refreshes the open folder, and reveals what came back.
async function executeUndoRecordAndRefresh(record: UndoRecord): Promise<void> {
  const restoredPaths = await executeUndoRecordInternal(record);

  // Dynamically import useAppStore to avoid circular dependency
  const { useAppStore } = await import('./useAppStore');
  const appStore = useAppStore.getState();

  if (appStore.currentPath?.includes('://')) {
    await appStore.refreshCurrentDirectory();
  } else {
    await appStore.refreshCurrentDirectoryStreaming();
  }

  appStore.revealInOpenFolder(restoredPaths);
}

/** A toast's Undo button. While another undo runs, the click does nothing and the button stays. */
export function undoFromToast(undoId: string, toastId: string): void {
  if (useUndoStore.getState().undoInProgress) return;
  useToastStore.getState().removeToast(toastId);
  void useUndoStore.getState().executeUndoEntry(undoId);
}

/**
 * Says how many Google Docs and other Google files a cut kept in Google Drive,
 * with a link to each at the destination. A paste or drop says it whatever else
 * happened, a cancel included.
 */
export function showLinksKeptToast(
  linksKept: number,
  toastStore: ReturnType<typeof useToastStore.getState>
): void {
  if (linksKept === 0) return;
  toastStore.addToast({
    type: 'info',
    message:
      linksKept === 1
        ? 'A Google Doc or other Google file stayed in Google Drive. Marlin copied a link to it.'
        : `${linksKept} Google Docs or other Google files stayed in Google Drive. Marlin copied a link to each.`,
    duration: 8000,
  });
}

/**
 * Builds the undo record for a paste or a drop and shows a toast with an Undo
 * button. Each source is matched to one pasted path, so two sources with the
 * same name never share one. A cut gives the items that stayed in Google Drive
 * no undo, and with nothing else to undo the toast has no Undo button.
 */
export function pushUndoAndShowToast(
  result: Pick<PasteResult, 'pastedPaths' | 'keptPaths'>,
  isCut: boolean,
  sourcePaths: string[],
  toastStore: ReturnType<typeof useToastStore.getState>
): void {
  const count = result.pastedPaths.length;
  const verb = isCut ? 'Moved' : 'Copied';
  const messageText = `${verb} ${count} item${count !== 1 ? 's' : ''}`;

  // A kept item's source is still there, so a move back would find its name taken.
  const undoable = isCut
    ? result.pastedPaths.filter((path) => !result.keptPaths.includes(path))
    : result.pastedPaths;
  if (undoable.length === 0) {
    toastStore.addToast({ type: 'success', message: messageText, duration: 8000 });
    return;
  }

  const undoStore = useUndoStore.getState();
  let undoId: string;

  if (isCut) {
    const files: Array<{ originalPath: string; currentPath: string }> = [];
    const available = [...undoable];
    for (const originalPath of sourcePaths) {
      const fileName = originalPath.split('/').pop() ?? originalPath;
      const idx = available.findIndex((p) => p.endsWith('/' + fileName));
      if (idx !== -1) {
        files.push({ originalPath, currentPath: available[idx] });
        available.splice(idx, 1);
      }
    }
    undoId = undoStore.pushUndo({ type: 'move', files }, messageText);
  } else {
    undoId = undoStore.pushUndo({ type: 'copy', copiedPaths: result.pastedPaths }, messageText);
  }

  let toastId = '';
  toastId = toastStore.addToast({
    type: 'success',
    message: messageText,
    duration: 8000,
    action: {
      label: 'Undo',
      onClick: () => undoFromToast(undoId, toastId),
    },
  });
}

export const useUndoStore = create<UndoState>((set, get) => ({
  stack: [],
  undoInProgress: false,

  pushUndo: (record, description) => {
    const id = generateId();
    const entry: UndoStackEntry = {
      id,
      record,
      createdAt: Date.now(),
      description,
    };

    set((state) => {
      // Filter out expired entries and add new one
      const now = Date.now();
      const validEntries = state.stack.filter((e) => now - e.createdAt < UNDO_TTL_MS);

      // Keep only the most recent entries if we're at max
      const trimmed =
        validEntries.length >= MAX_STACK_SIZE
          ? validEntries.slice(-(MAX_STACK_SIZE - 1))
          : validEntries;

      return { stack: [...trimmed, entry] };
    });

    return id;
  },

  popUndo: () => {
    const state = get();
    const now = Date.now();

    // Find the most recent valid entry (not expired)
    const validStack = state.stack.filter((e) => now - e.createdAt < UNDO_TTL_MS);

    if (validStack.length === 0) {
      // Clean up expired entries
      set({ stack: [] });
      return undefined;
    }

    const entry = validStack[validStack.length - 1];

    // Remove the entry from the stack
    set({ stack: validStack.slice(0, -1) });

    return entry;
  },

  removeById: (id) => {
    set((state) => ({
      stack: state.stack.filter((e) => e.id !== id),
    }));
  },

  getValidStack: () => {
    const now = Date.now();
    return get().stack.filter((e) => now - e.createdAt < UNDO_TTL_MS);
  },

  executeUndo: async () => {
    if (get().undoInProgress) return;

    const validStack = get().getValidStack();
    if (validStack.length === 0) {
      set({ stack: [] });
      useToastStore
        .getState()
        .addToast({ type: 'info', message: 'Nothing to undo.', duration: 3000 });
      return;
    }

    await get().executeUndoEntry(validStack[validStack.length - 1].id);
  },

  // Runs one entry's undo: the latest for Cmd+Z, or the one a toast's Undo button names.
  // The entry stays on the stack until its undo is done, or fails in a way no retry can fix.
  executeUndoEntry: async (id) => {
    const entry = get()
      .getValidStack()
      .find((e) => e.id === id);
    if (get().undoInProgress || !entry) return;

    set({ undoInProgress: true });
    const toastStore = useToastStore.getState();
    try {
      await executeUndoRecordAndRefresh(entry.record);
      get().removeById(id);
      toastStore.addToast({
        type: 'success',
        message: `Undone: ${entry.description}`,
        duration: 4000,
      });
    } catch (error) {
      if (error instanceof CannotUndoError) {
        get().removeById(id);
      }
      const message = error instanceof Error ? error.message : String(error);
      toastStore.addToast({ type: 'error', message: `Undo failed: ${message}`, duration: 6000 });
    } finally {
      set({ undoInProgress: false });
    }
  },
}));

// Expose store for e2e testing (dev only)
if (typeof window !== 'undefined' && import.meta.env.DEV) {
  (window as unknown as { __UNDO_STORE__: typeof useUndoStore }).__UNDO_STORE__ = useUndoStore;
}
