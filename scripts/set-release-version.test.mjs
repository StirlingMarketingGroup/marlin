import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { parseTag, planRelease } from './set-release-version.mjs';

const SCRIPT = path.resolve('scripts/set-release-version.mjs');
const MASTER_SHA = 'a'.repeat(40);
const OTHER_SHA = 'b'.repeat(40);
const REPOSITORY = 'StirlingMarketingGroup/marlin';
const directories = [];
const read = (directory, file) => JSON.parse(fs.readFileSync(path.join(directory, file), 'utf8'));

function fixture() {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'marlin-ver-'));
  directories.push(directory);
  fs.mkdirSync(path.join(directory, 'src-tauri'));
  const write = (file, data) => fs.writeFileSync(path.join(directory, file), JSON.stringify(data));
  write('package.json', { name: 'm', version: '0.1.0', private: true });
  write('package-lock.json', {
    name: 'm',
    version: '0.1.0',
    packages: { '': { version: '0.1.0', license: 'MIT' }, 'node_modules/a': { version: '1.0.0' } },
  });
  write('src-tauri/tauri.conf.json', { productName: 'Marlin', version: '0.1.0' });
  return directory;
}

afterEach(() => {
  while (directories.length) fs.rmSync(directories.pop(), { recursive: true, force: true });
});

describe('parseTag', () => {
  it('accepts exact semver tags and rejects invalid or injected values', () => {
    for (const tag of ['v0.0.0', 'v0.1.29', 'v10.20.30']) {
      expect(parseTag(tag)).toEqual({ tag, version: tag.slice(1) });
    }
    const bad = [
      '1.2.3',
      'v1.2',
      'v1.2.3.4',
      'v01.2.3',
      'v1.02.3',
      'v1.2.03',
      'v1.2.3-rc.1',
      'v1.2.3+1',
      ' v1.2.3',
      'v1.2.3;id',
      '$(id)',
      'plan',
      '--dir',
      '',
      'v1.2.3\nrelease_tag=v9.9.9',
      null,
      123,
    ];
    for (const tag of bad) expect(() => parseTag(tag)).toThrow();
  });
});

describe('apply CLI', () => {
  it('updates all three files, preserves metadata, and is idempotent', () => {
    const directory = fixture();
    execFileSync(process.execPath, [SCRIPT, 'apply', 'v0.2.0'], { cwd: directory });
    expect(read(directory, 'package.json')).toEqual({ name: 'm', version: '0.2.0', private: true });
    const lock = read(directory, 'package-lock.json');
    expect([lock.version, lock.packages[''].version, lock.packages[''].license]).toEqual([
      '0.2.0',
      '0.2.0',
      'MIT',
    ]);
    expect(lock.packages['node_modules/a'].version).toBe('1.0.0');
    expect(read(directory, 'src-tauri/tauri.conf.json')).toEqual({
      productName: 'Marlin',
      version: '0.2.0',
    });
    const snapshot = fs.readFileSync(path.join(directory, 'package-lock.json'), 'utf8');
    execFileSync(process.execPath, [SCRIPT, 'apply', 'v0.2.0'], { cwd: directory });
    expect(fs.readFileSync(path.join(directory, 'package-lock.json'), 'utf8')).toBe(snapshot);
  });

  it.each(['v01.2.3', 'plan', '--plan'])('rejects %s without modifying files', (tag) => {
    const directory = fixture();
    const before = fs.readFileSync(path.join(directory, 'package.json'), 'utf8');
    expect(() =>
      execFileSync(process.execPath, [SCRIPT, 'apply', tag], { cwd: directory, stdio: 'pipe' })
    ).toThrow();
    expect(fs.readFileSync(path.join(directory, 'package.json'), 'utf8')).toBe(before);
  });
});

describe('planRelease', () => {
  const workflowEnvironment = (overrides = {}) => ({
    GITHUB_EVENT_NAME: 'workflow_run',
    GITHUB_REF: 'refs/heads/master',
    GITHUB_SHA: MASTER_SHA,
    GITHUB_REPOSITORY: REPOSITORY,
    GITHUB_ACTOR: 'maintainer',
    GITHUB_TRIGGERING_ACTOR: 'maintainer',
    ...overrides,
  });
  const tagEvent = (overrides = {}) => ({
    workflow_run: {
      path: '.github/workflows/release-tag.yml',
      event: 'push',
      conclusion: 'success',
      head_branch: 'v0.1.29',
      head_sha: MASTER_SHA,
      head_repository: { full_name: REPOSITORY },
      repository: { full_name: REPOSITORY },
      ...overrides,
    },
  });
  const manualEnvironment = (overrides = {}) =>
    workflowEnvironment({ GITHUB_EVENT_NAME: 'workflow_dispatch', ...overrides });
  const manualEvent = (tag = 'v0.1.29') => ({ inputs: { tag } });

  it('plans valid workflow_run and workflow_dispatch events', () => {
    expect(planRelease(workflowEnvironment(), tagEvent(), () => MASTER_SHA)).toMatchObject({
      tag: 'v0.1.29',
      createTag: false,
    });
    expect(planRelease(manualEnvironment(), manualEvent(), () => null)).toMatchObject({
      tag: 'v0.1.29',
      createTag: true,
    });
    expect(planRelease(manualEnvironment(), manualEvent(), () => MASTER_SHA)).toMatchObject({
      tag: 'v0.1.29',
      createTag: false,
    });
  });

  it.each([
    ['non-master ref', manualEnvironment({ GITHUB_REF: 'refs/heads/feat' }), manualEvent(), null],
    ['tag ref', workflowEnvironment({ GITHUB_REF: 'refs/tags/v0.1.29' }), tagEvent(), MASTER_SHA],
    ['bad sha', workflowEnvironment({ GITHUB_SHA: 'deadbeef' }), tagEvent(), MASTER_SHA],
    ['bad repo', workflowEnvironment({ GITHUB_REPOSITORY: 'bad repo' }), tagEvent(), MASTER_SHA],
    ['pull_request', manualEnvironment({ GITHUB_EVENT_NAME: 'pull_request' }), manualEvent(), null],
    ['push', manualEnvironment({ GITHUB_EVENT_NAME: 'push' }), manualEvent(), null],
    [
      'wrong workflow',
      workflowEnvironment(),
      tagEvent({ path: '.github/workflows/other.yml' }),
      MASTER_SHA,
    ],
    ['failed run', workflowEnvironment(), tagEvent({ conclusion: 'failure' }), MASTER_SHA],
    ['non-push run', workflowEnvironment(), tagEvent({ event: 'workflow_dispatch' }), MASTER_SHA],
    [
      'foreign head repo',
      workflowEnvironment(),
      tagEvent({ head_repository: { full_name: 'x/y' } }),
      MASTER_SHA,
    ],
    [
      'foreign repo',
      workflowEnvironment(),
      tagEvent({ repository: { full_name: 'x/y' } }),
      MASTER_SHA,
    ],
    ['missing tag', workflowEnvironment(), tagEvent(), null],
    ['head_sha mismatch', workflowEnvironment(), tagEvent({ head_sha: OTHER_SHA }), MASTER_SHA],
    ['tag sha mismatch', workflowEnvironment(), tagEvent(), OTHER_SHA],
    ['bad run tag', workflowEnvironment(), tagEvent({ head_branch: 'v01.2.3' }), MASTER_SHA],
    ['moving tag', manualEnvironment(), manualEvent(), OTHER_SHA],
    ['bot actor', manualEnvironment({ GITHUB_ACTOR: 'github-actions[bot]' }), manualEvent(), null],
    [
      'bot trigger',
      manualEnvironment({ GITHUB_TRIGGERING_ACTOR: 'dependabot[bot]' }),
      manualEvent(),
      null,
    ],
    ['empty actor', manualEnvironment({ GITHUB_ACTOR: '' }), manualEvent(), null],
    ['injected tag', manualEnvironment(), manualEvent('v0.1.29\nrelease_tag=v9.9.9'), null],
  ])('rejects %s', (_name, env, event, tagSha) => {
    expect(() => planRelease(env, event, () => tagSha)).toThrow();
  });
});
