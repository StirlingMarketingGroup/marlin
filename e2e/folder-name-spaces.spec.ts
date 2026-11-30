import { test, expect, type Page } from '@playwright/test';
import { getTauriMockScript, MOCK_SPACED_DIR, openFolder } from './tauri-mocks';

const spacedFolder = `${MOCK_SPACED_DIR}/Proofs `;

const renameInput = (page: Page) =>
  page.locator('[data-testid="file-item"][data-name="Proofs "] input');

// The arguments of each call to `cmd`, in order.
const callArgs = (page: Page, cmd: string) =>
  page.evaluate((command) => {
    const log =
      (
        window as unknown as {
          __TAURI_INVOKE_LOG__?: { cmd: string; args?: { path?: string } }[];
        }
      ).__TAURI_INVOKE_LOG__ ?? [];
    return log.flatMap((entry) => (entry.cmd === command ? [entry.args] : []));
  }, cmd);

test.beforeEach(async ({ page }) => {
  await page.addInitScript(getTauriMockScript());
  await page.goto('/');
  await openFolder(page, MOCK_SPACED_DIR, 'Proofs');
});

test('a folder whose name ends with a space opens as that folder', async ({ page }) => {
  await page.locator('[data-testid="file-item"][data-name="Proofs "]').dblclick();

  await expect
    .poll(async () => {
      const args = await callArgs(page, 'read_directory_streaming_command');
      return args.map((entry) => entry?.path ?? '').at(-1) ?? '';
    })
    .toBe(spacedFolder);
});

test('Enter on the open address leaves a final space', async ({ page }) => {
  await page.locator('[data-testid="file-item"][data-name="Proofs "]').dblclick();

  await expect
    .poll(async () => {
      const args = await callArgs(page, 'read_directory_streaming_command');
      return args.map((entry) => entry?.path ?? '').at(-1) ?? '';
    })
    .toBe(spacedFolder);

  const pathInput = page.locator('[data-testid="path-input"]');
  await pathInput.focus();
  const readsOfSpacedFolder = () =>
    callArgs(page, 'read_directory').then(
      (args) => args.filter((entry) => entry?.path === spacedFolder).length
    );
  const beforeEnter = await readsOfSpacedFolder();
  await pathInput.press('Enter');

  await expect(pathInput).not.toBeFocused();
  await expect(pathInput).toHaveValue(spacedFolder);
  await expect.poll(readsOfSpacedFolder).toBeGreaterThan(beforeEnter);

  const args = await callArgs(page, 'read_directory_streaming_command');
  expect(args.map((entry) => entry?.path ?? '')).not.toContain(`${MOCK_SPACED_DIR}/Proofs`);
});

test('Enter in the rename box without a change keeps a final space', async ({ page }) => {
  await page.locator('[data-testid="file-item"][data-name="Proofs "]').click();
  await page.keyboard.press('F2');
  await expect(renameInput(page)).toBeFocused();
  await expect(renameInput(page)).toHaveValue('Proofs ');
  await page.keyboard.press('Enter');
  await expect(renameInput(page)).toHaveCount(0);

  expect(await callArgs(page, 'rename_file')).toEqual([]);
  await expect(page.locator('[data-testid="file-item"][data-name="Proofs"]')).toBeVisible();
  await expect(page.locator('[data-testid="file-item"][data-name="Proofs "]')).toBeVisible();
});
