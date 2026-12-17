#!/usr/bin/env node
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';

const TAG_PATTERN = /^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/;
const SHA_PATTERN = /^[0-9a-f]{40}$/;
const REPOSITORY_PATTERN = /^[^/\s]+\/[^/\s]+$/;

export function parseTag(tag) {
  if (typeof tag !== 'string' || !TAG_PATTERN.test(tag)) {
    throw new Error('Expected a release tag such as v1.2.3.');
  }
  return { tag, version: tag.slice(1) };
}

function tagCommit(tag) {
  try {
    const commit = execFileSync(
      'git',
      ['rev-parse', '--verify', '--quiet', `refs/tags/${tag}^{commit}`],
      {
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'ignore'],
      }
    );
    return commit.trim();
  } catch (error) {
    if (error.status !== 1) throw error;
    return null;
  }
}

export function planRelease(env, event, resolveTag = tagCommit) {
  const {
    GITHUB_EVENT_NAME: name,
    GITHUB_REF: ref,
    GITHUB_SHA: sha,
    GITHUB_REPOSITORY: repository,
  } = env;
  if (ref !== 'refs/heads/master') {
    throw new Error(`Releases require refs/heads/master (got ${ref})`);
  }
  if (!SHA_PATTERN.test(sha ?? '') || !REPOSITORY_PATTERN.test(repository ?? '')) {
    throw new Error('Invalid SHA or repository');
  }

  if (name === 'workflow_run') {
    const run = event?.workflow_run;
    if (
      run?.path !== '.github/workflows/release-tag.yml' ||
      run.event !== 'push' ||
      run.conclusion !== 'success'
    ) {
      throw new Error('Untrusted or unsuccessful triggering workflow');
    }
    if (run.repository?.full_name !== repository || run.head_repository?.full_name !== repository) {
      throw new Error('Refusing foreign repository');
    }
    const { tag } = parseTag(run.head_branch);
    if (run.head_sha !== sha || resolveTag(tag) !== sha) {
      throw new Error(`Tag ${tag} does not match master SHA`);
    }
    return { tag, createTag: false };
  }

  if (name === 'workflow_dispatch') {
    const { GITHUB_ACTOR: actor, GITHUB_TRIGGERING_ACTOR: trigger } = env;
    if (!actor || actor.endsWith('[bot]') || trigger?.endsWith('[bot]')) {
      throw new Error('Bot dispatch rejected');
    }
    const { tag } = parseTag(event?.inputs?.tag);
    const tagSha = resolveTag(tag);
    if (tagSha && tagSha !== sha) throw new Error(`Tag ${tag} already points to ${tagSha}`);
    return { tag, createTag: !tagSha };
  }

  throw new Error(`Unsupported release event: ${name}`);
}

function applyVersion(tag) {
  const { version } = parseTag(tag);
  for (const file of ['package.json', 'package-lock.json', 'src-tauri/tauri.conf.json']) {
    const data = JSON.parse(fs.readFileSync(file, 'utf8'));
    data.version = version;
    if (file === 'package-lock.json') {
      if (!data.packages?.['']) throw new Error('package-lock.json missing packages[""]');
      data.packages[''].version = version;
    }
    fs.writeFileSync(file, `${JSON.stringify(data, null, 2)}\n`);
  }
  return version;
}

if (import.meta.main) {
  const [command, argument, ...rest] = process.argv.slice(2);
  if (command === 'plan' && argument === undefined) {
    const event = JSON.parse(fs.readFileSync(process.env.GITHUB_EVENT_PATH, 'utf8'));
    const { tag, createTag } = planRelease(process.env, event);
    if (createTag) {
      const api = `repos/${process.env.GITHUB_REPOSITORY}/git/refs`;
      const parameters = [
        'api',
        api,
        '--method',
        'POST',
        '-f',
        `ref=refs/tags/${tag}`,
        '-f',
        `sha=${process.env.GITHUB_SHA}`,
      ];
      execFileSync('gh', parameters, { stdio: 'inherit' });
    }
    fs.appendFileSync(process.env.GITHUB_OUTPUT, `release_tag=${tag}\n`);
  } else if (command === 'apply' && argument !== undefined && rest.length === 0) {
    console.log(`Set release version to ${applyVersion(argument)}`);
  } else {
    console.error('Usage: set-release-version.mjs <plan | apply <vMAJOR.MINOR.PATCH>>');
    process.exit(1);
  }
}
