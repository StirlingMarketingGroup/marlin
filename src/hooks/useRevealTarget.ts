import { useEffect, type RefObject } from 'react';
import type { Virtualizer } from '@tanstack/react-virtual';
import type { FileItem } from '@/types';
import { useAppStore } from '@/store/useAppStore';
import { isInFolder, withSlashes } from '@/utils/pathUtils';

export function useRevealTarget(
  filteredFiles: FileItem[],
  containerRef: RefObject<HTMLElement | null>,
  virtualizer: Virtualizer<HTMLDivElement, Element>,
  itemsPerRow: number
): void {
  const files = useAppStore((state) => state.files);
  const currentPath = useAppStore((state) => state.currentPath);
  const pendingReveal = useAppStore((state) => state.pendingReveal);
  const isMetadataComplete = useAppStore((state) => state.isMetadataComplete);
  const setSelectedFiles = useAppStore((state) => state.setSelectedFiles);
  const setSelectionAnchor = useAppStore((state) => state.setSelectionAnchor);
  const setSelectionLead = useAppStore((state) => state.setSelectionLead);
  const setPendingReveal = useAppStore((state) => state.setPendingReveal);
  const revealNamedItem = useAppStore((state) => state.revealNamedItem);

  // A file address opened its folder. The listing can name the folder another way than the
  // address did, so the item is found by its name among the open folder's items. A disk that
  // ignores case or Unicode form can hold `Café.pdf` for a typed `café.pdf`, so with no exact
  // name, a name that differs only in those counts. That waits for the whole listing, because
  // the exact name can come in a later batch.
  useEffect(() => {
    if (!pendingReveal || !('name' in pendingReveal)) return;
    const { name } = pendingReveal;
    const inFolder = files.filter((file) => isInFolder(file.path, currentPath));
    const loose = (text: string) => text.normalize('NFC').toLowerCase();
    const item =
      inFolder.find((file) => file.name === name) ??
      (isMetadataComplete ? inFolder.find((file) => loose(file.name) === loose(name)) : undefined);
    // The user named this one item, so the view shows it this visit even while hidden files are
    // off, as Finder does.
    if (item) revealNamedItem(item.path);
  }, [pendingReveal, currentPath, files, isMetadataComplete, revealNamedItem]);

  useEffect(() => {
    if (!pendingReveal || !('paths' in pendingReveal)) return;
    // Sizes and dates arrive last and can reorder the list, so the order is right only then.
    if (!isMetadataComplete) return;

    // On Windows, currentPath uses `/` and a listed path uses `\`.
    const targets = new Set(pendingReveal.paths.map((path) => withSlashes(path)));
    // The folder watcher can list a drop's items over two reads. Wait for all of them, or only the
    // first would be selected.
    const listed = files.filter((file) => targets.has(withSlashes(file.path)));
    if (listed.length < targets.size) return;

    // The view can leave targets out: a hidden file no address named, or a name the filter does
    // not match. While it shows none of them they stay, so turning hidden files on still selects
    // them.
    const shown = filteredFiles.filter((file) => targets.has(withSlashes(file.path)));
    if (shown.length === 0) return;

    const first = shown[0];
    const index = filteredFiles.indexOf(first);
    setSelectedFiles(shown.map((file) => file.path));
    // As select-all does: the anchor on the first, the lead on the last.
    setSelectionAnchor(first.path);
    setSelectionLead(shown[shown.length - 1].path);

    requestAnimationFrame(() => {
      const container = containerRef.current;
      if (container) {
        const nodes = container.querySelectorAll<HTMLElement>('[data-file-item="true"]');
        for (const el of nodes) {
          if (el.getAttribute('data-file-path') === first.path) {
            el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
            return;
          }
        }
      }
      // The row is not rendered, so only the virtualizer can reach it.
      virtualizer.scrollToIndex(Math.floor(index / itemsPerRow), { align: 'center' });
    });

    setPendingReveal(undefined);
  }, [
    pendingReveal,
    isMetadataComplete,
    filteredFiles,
    files,
    containerRef,
    virtualizer,
    itemsPerRow,
    setSelectedFiles,
    setSelectionAnchor,
    setSelectionLead,
    setPendingReveal,
  ]);
}
