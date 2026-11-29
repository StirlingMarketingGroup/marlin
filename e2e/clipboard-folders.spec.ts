import { test, expect, type Page } from '@playwright/test';
import { emitMenu, getTauriMockScript, MOCK_DOWNLOADS_DIR, MOCK_HOME_DIR } from './tauri-mocks';

const docs = `${MOCK_HOME_DIR}/Documents`;
const invoices = `${docs}/Invoices`;

// The arguments of each call to `cmd`, in order.
const callArgs = (page: Page, cmd: string) =>
  page.evaluate((command) => {
    const log =
      (window as unknown as { __TAURI_INVOKE_LOG__?: { cmd: string; args?: unknown }[] })
        .__TAURI_INVOKE_LOG__ ?? [];
    return log.flatMap((entry) => (entry.cmd === command ? [entry.args] : []));
  }, cmd);

const openFolder = async (page: Page, folder: string, row: string) => {
  const pathInput = page.locator('[data-testid="path-input"]');
  await expect(pathInput).toBeVisible({ timeout: 15000 });
  await pathInput.click();
  await pathInput.fill(folder);
  await pathInput.press('Enter');
  await expect(page.locator(`[data-testid="file-item"][data-name="${row}"]`).first()).toBeVisible({
    timeout: 5000,
  });
};

test.beforeEach(async ({ page }) => {
  await page.addInitScript(getTauriMockScript());
  await page.goto('/');
  await openFolder(page, docs, 'Invoices');
});

test('the copy and cut keys put a folder on the clipboard, and only without Shift', async ({
  page,
}) => {
  await page.locator('[data-testid="file-item"][data-name="Invoices"]').click();

  await page.keyboard.press('Control+Shift+c');
  await page.keyboard.press('Control+Shift+x');

  await page.keyboard.press('Control+c');
  await expect
    .poll(() => callArgs(page, 'clipboard_copy_files'))
    .toEqual([{ paths: [invoices], isCut: false }]);

  await page.keyboard.press('Control+x');
  await expect
    .poll(() => callArgs(page, 'clipboard_copy_files'))
    .toEqual([
      { paths: [invoices], isCut: false },
      { paths: [invoices], isCut: true },
    ]);
});

test('the context menu events copy, cut, and paste a folder', async ({ page }) => {
  await page.locator('[data-testid="file-item"][data-name="Invoices"]').click();

  await emitMenu(page, 'menu:copy_files');
  await expect
    .poll(() => callArgs(page, 'clipboard_copy_files'))
    .toEqual([{ paths: [invoices], isCut: false }]);

  await emitMenu(page, 'menu:cut_files');
  await expect
    .poll(() => callArgs(page, 'clipboard_copy_files'))
    .toEqual([
      { paths: [invoices], isCut: false },
      { paths: [invoices], isCut: true },
    ]);

  await page.evaluate((folder) => {
    (window as unknown as { __MOCK_CLIPBOARD__: unknown }).__MOCK_CLIPBOARD__ = {
      hasFiles: true,
      hasImage: false,
      filePaths: [folder],
      isCut: false,
    };
  }, invoices);
  await openFolder(page, MOCK_DOWNLOADS_DIR, 'sample.pdf');

  await emitMenu(page, 'menu:paste_files');
  await expect
    .poll(() => callArgs(page, 'paste_items_to_location'))
    .toEqual([{ destination: MOCK_DOWNLOADS_DIR, sourcePaths: [invoices], isCut: false }]);
});
