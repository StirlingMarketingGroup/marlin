import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { selectLinuxAsset, selectMacAsset } from './install.mjs';

const SCRIPT = path.resolve('scripts/install.sh');
const tempDirs = [];

const toAssets = (names, tag = 'v0.1.28') =>
  names.map((name) => ({
    name,
    browser_download_url: `https://github.com/StirlingMarketingGroup/marlin/releases/download/${tag}/${name}`,
  }));

const RELEASE_ASSETS = toAssets([
  'marlin_0.1.28_macos_arm64.dmg',
  'marlin_0.1.28_macos_amd64.dmg',
  'marlin_0.1.28_linux_amd64.AppImage',
  'marlin_0.1.28_linux_amd64.deb',
  'marlin_0.1.28_linux_arm64.deb',
]);
const UNIVERSAL_MAC_DMG = toAssets(['marlin_0.1.0_universal.dmg'], 'v0.1.0');
const AARCH64_LINUX_APPIMAGE = toAssets(['marlin_0.1.0_linux_aarch64.AppImage'], 'v0.1.0');

function runInstallSh({ osName, archName, tag = 'v0.1.28', assets = RELEASE_ASSETS }) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'marlin-install-sh-'));
  tempDirs.push(dir);
  const binDir = path.join(dir, 'bin');
  fs.mkdirSync(binDir);
  const logFile = path.join(dir, 'calls.log');
  const jsonPath = path.join(dir, 'release.json');
  fs.writeFileSync(jsonPath, JSON.stringify({ tag_name: tag, assets }));

  const stub = (name, body) =>
    fs.writeFileSync(path.join(binDir, name), `#!/usr/bin/env bash\n${body}\n`, { mode: 0o755 });

  stub('uname', `[[ "$1" == "-m" ]] && echo "${archName}" || echo "${osName}"`);
  stub(
    'curl',
    `echo "curl $*" >> "${logFile}"\n[[ "$*" == *"api.github.com"* ]] && cat "${jsonPath}" && exit 0\nexit 42`
  );
  stub('hdiutil', `echo "hdiutil $*" >> "${logFile}"; exit 1`);
  stub('sudo', `echo "sudo $*" >> "${logFile}"; exit 1`);

  const result = spawnSync('bash', [SCRIPT], {
    env: { ...process.env, PATH: `${binDir}:${process.env.PATH}` },
    encoding: 'utf8',
  });
  return { ...result, calls: fs.existsSync(logFile) ? fs.readFileSync(logFile, 'utf8') : '' };
}

afterEach(() => {
  while (tempDirs.length) fs.rmSync(tempDirs.pop(), { recursive: true, force: true });
});

describe('install.mjs asset selection', () => {
  it.each([
    ['arm64', RELEASE_ASSETS, 'marlin_0.1.28_macos_arm64.dmg'],
    ['x64', RELEASE_ASSETS, 'marlin_0.1.28_macos_amd64.dmg'],
    ['arm64', UNIVERSAL_MAC_DMG, 'marlin_0.1.0_universal.dmg'],
    ['x64', UNIVERSAL_MAC_DMG, 'marlin_0.1.0_universal.dmg'],
    ['ia32', RELEASE_ASSETS, undefined],
  ])('macOS %s chooses a DMG (case %#)', (arch, assets, expected) => {
    expect(selectMacAsset(assets, arch)?.name).toBe(expected);
  });

  it.each([
    ['x64', RELEASE_ASSETS, 'marlin_0.1.28_linux_amd64.AppImage', 'marlin_0.1.28_linux_amd64.deb'],
    ['arm64', RELEASE_ASSETS, undefined, 'marlin_0.1.28_linux_arm64.deb'],
    ['arm64', AARCH64_LINUX_APPIMAGE, 'marlin_0.1.0_linux_aarch64.AppImage', undefined],
  ])('Linux %s chooses packages (case %#)', (arch, assets, appImage, deb) => {
    const match = selectLinuxAsset(assets, arch);
    expect(match?.appImage?.name).toBe(appImage);
    expect(match?.deb?.name).toBe(deb);
  });

  it('returns null for unsupported Linux arch', () => {
    expect(selectLinuxAsset(RELEASE_ASSETS, 'ia32')).toBeNull();
  });
});

describe('install.sh asset selection', () => {
  it.each([
    ['Darwin', 'arm64', 'v0.1.28', RELEASE_ASSETS, 'marlin_0.1.28_macos_arm64.dmg'],
    ['Darwin', 'x86_64', 'v0.1.28', RELEASE_ASSETS, 'marlin_0.1.28_macos_amd64.dmg'],
    ['Darwin', 'arm64', 'v0.1.0', UNIVERSAL_MAC_DMG, 'marlin_0.1.0_universal.dmg'],
    ['Linux', 'x86_64', 'v0.1.28', RELEASE_ASSETS, 'marlin_0.1.28_linux_amd64.AppImage'],
    ['Linux', 'aarch64', 'v0.1.0', AARCH64_LINUX_APPIMAGE, 'marlin_0.1.0_linux_aarch64.AppImage'],
  ])(
    '%s %s chooses a download for %s without installing',
    (osName, archName, tag, assets, expected) => {
      const result = runInstallSh({ osName, archName, tag, assets });
      expect(result.calls).toContain(expected);
      expect(result.calls).not.toContain('hdiutil');
      expect(result.calls).not.toContain('sudo');
    }
  );

  it('reports the .deb URL on Linux aarch64 when no AppImage exists', () => {
    const result = runInstallSh({ osName: 'Linux', archName: 'aarch64' });
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain('marlin_0.1.28_linux_arm64.deb');
    expect(result.stderr).toMatch(/\.deb|Debian/i);
    expect(result.calls).not.toContain('marlin_0.1.28_linux_arm64.deb');
  });
});
