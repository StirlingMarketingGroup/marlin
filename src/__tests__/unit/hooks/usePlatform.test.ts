import { afterEach, describe, expect, it, vi } from 'vitest';

async function platformFor(userAgent: string, platform: string) {
  vi.resetModules();
  vi.stubGlobal('navigator', { userAgent, platform });
  const { getPlatform } = await import('@/hooks/usePlatform');
  return getPlatform();
}

describe('getPlatform', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('reads Windows from the user agent and the platform', async () => {
    const platform = await platformFor(
      'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko)',
      'Win32'
    );

    expect(platform.isWindows).toBe(true);
    expect(platform.isMac).toBe(false);
    expect(platform.isLinux).toBe(false);
  });

  it('reads macOS from the user agent and the platform', async () => {
    const platform = await platformFor(
      'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)',
      'MacIntel'
    );

    expect(platform.isMac).toBe(true);
    expect(platform.isWindows).toBe(false);
  });

  it('an agent that says darwin is not Windows', async () => {
    const platform = await platformFor('Marlin/1.0 (darwin)', '');

    expect(platform.isWindows).toBe(false);
  });

  it('reads Linux from the user agent and the platform', async () => {
    const platform = await platformFor(
      'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko)',
      'Linux x86_64'
    );

    expect(platform.isLinux).toBe(true);
    expect(platform.isWindows).toBe(false);
  });
});
