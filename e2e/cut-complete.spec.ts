import { test, expect, type Page } from '@playwright/test';
import { emitEvent, getTauriMockScript, MOCK_HOME_DIR, openFolder } from './tauri-mocks';

const docs = `${MOCK_HOME_DIR}/Documents`;
const notes = `${docs}/notes.txt`;
// An older cut from this folder, which another window pasted.
const older = `${docs}/older.txt`;

// How many times the app has read `folder`.
const reads = (page: Page, folder: string) =>
  page.evaluate((dir) => {
    const log =
      (window as unknown as { __TAURI_INVOKE_LOG__?: { cmd: string; args?: { path?: string } }[] })
        .__TAURI_INVOKE_LOG__ ?? [];
    return log.filter(
      (entry) => entry.cmd === 'read_directory_streaming_command' && entry.args?.path === dir
    ).length;
  }, folder);

// What the backend answers for the clipboard.
const setClipboard = (page: Page, cutItems: string[]) =>
  page.evaluate((items) => {
    (window as unknown as { __MOCK_CLIPBOARD__: unknown }).__MOCK_CLIPBOARD__ = {
      hasFiles: items.length > 0,
      hasImage: false,
      filePaths: items,
      isCut: items.length > 0,
      cutItems: items.map((path) => ({ path })),
    };
  }, cutItems);

const row = (page: Page) => page.locator('[data-testid="file-item"][data-name="notes.txt"]');

test.beforeEach(async ({ page }) => {
  await page.addInitScript(getTauriMockScript());
  await page.goto('/');
  await openFolder(page, docs, 'Invoices');
  await row(page).click();
  await setClipboard(page, [notes]);
  await page.keyboard.press('Control+x');
  // The cut look is opacity-50 on the row. A hidden row is opacity-60, and notes.txt is not hidden.
  await expect(row(page)).toHaveClass(/opacity-50/);
  await expect(row(page)).not.toHaveClass(/opacity-60/);
});

test("another window's paste of an older cut keeps this window's newer cut", async ({ page }) => {
  const before = await reads(page, docs);

  await emitEvent(page, 'clipboard:cut_complete', { movedPaths: [older] });

  // The listener reads the clipboard before it lists the folder again, so the look is settled.
  await expect.poll(() => reads(page, docs)).toBeGreaterThan(before);
  await expect(row(page)).toHaveClass(/opacity-50/);
});

test("another window's paste of this window's cut ends its look and lists the folder again", async ({
  page,
}) => {
  const before = await reads(page, docs);
  await setClipboard(page, []);

  await emitEvent(page, 'clipboard:cut_complete', { movedPaths: [notes] });

  await expect(row(page)).not.toHaveClass(/opacity-50/);
  await expect.poll(() => reads(page, docs)).toBeGreaterThan(before);
});

test('a window drops a cut look the clipboard no longer holds when it gets focus', async ({
  page,
}) => {
  await setClipboard(page, []);
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));

  await expect(row(page)).not.toHaveClass(/opacity-50/);
});
