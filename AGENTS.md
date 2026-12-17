# Marlin: rules for agents

Marlin is a desktop file browser. The frontend is React + TypeScript + Tailwind in `src/`. The backend is Rust + Tauri 2 in `src-tauri/`.

This file holds the rules that always apply. Everything longer lives in the wiki under `docs/`. **Read [`docs/index.md`](docs/index.md) before you start a task**, then read the pages it routes you to. `CLAUDE.md` imports this file, so there is one rule set. Shared project skills live in [`.agents/skills/`](.agents/skills/).

## Read before you touch

| Task                                                                | Read first                                                 |
| ------------------------------------------------------------------- | ---------------------------------------------------------- |
| Anything, to find your way around                                   | [`docs/architecture.md`](docs/architecture.md)             |
| Remote storage: Google Drive, SMB, SFTP, archives, paste, drag/drop | [`docs/location-providers.md`](docs/location-providers.md) |
| Mounting remotes as native filesystems (epic #368)                  | `docs/location-providers.md`, then `docs/decisions/`       |
| Thumbnails                                                          | [`docs/thumbnails.md`](docs/thumbnails.md)                 |
| Writing or running tests, or checking a change in the real app      | [`docs/testing.md`](docs/testing.md)                       |
| Releases, signing, notarization                                     | [`docs/release-signing.md`](docs/release-signing.md)       |
| Adding a dependency, or upgrading one across a major version        | [`docs/licenses.md`](docs/licenses.md)                     |
| A design choice that later work must not reopen                     | [`docs/decisions/README.md`](docs/decisions/README.md)     |

## Commands

- `npm run tauri dev` starts the desktop app with hot reload.
- `npm run dev` starts the frontend alone in Vite.
- `npm run check` runs ESLint on changed files, Prettier, both TypeScript projects, and `cargo check` with warnings as errors. The pre-push hook runs it.
- `npm run test:run` runs the unit tests once.
- `npm run test:e2e` runs the Playwright tests. They start their own Vite server and mock Tauri, so the desktop app does not need to run.
- `npm run test:app` builds a test build of the real app and drives its window with the tests in `app-tests/`. It runs beside `npm run tauri dev`. CI runs it on Linux, not on macOS.
- `npm run test:rust` runs the Rust tests with warnings as errors: the app's, then those of every workspace crate but `marlin-smb`. The SFTP tests start OpenSSH's `sshd`: a Mac has it, and Linux needs `openssh-server`.
- `npm run check:licenses` checks the license of every npm package and Rust crate that ships. It needs cargo-about (see [`docs/licenses.md`](docs/licenses.md)). CI runs it.
- `npm run install:cargo-about` installs cargo-about. `npm run check:licenses` and every build that makes a bundle (`npm run tauri build`) need it.
- `npm run format:fix` and `npm run lint:fix` fix formatting and lint errors.
- `npm run build:smb-sidecar` builds the SMB helper binary. It needs samba installed (see `README.md`).

## Before you call work done

1. Run `npm run check` and `npm run test:run`. Both must pass with no warnings.
2. If you changed Rust, run `npm run test:rust`. CI runs it too, on Linux, when a file under `src-tauri/` or `check.yml` changes. It must pass. It covers the app and every workspace crate but `marlin-smb`: most tests for `marlin-mount-client` are in `marlin-mount`. If you changed `marlin-smb`, or `provider.rs` or `sidecar.rs` in `marlin-smb-client`, also run `cargo test -p marlin-smb` in `src-tauri/`: it needs samba, holds the SMB mount provider's tests against a real server, and CI does not run it. On a Mac, also run `src-tauri/crates/marlin-smb/test-in-docker.sh` for Linux. If you changed `marlin-fuse`, `marlin-gdrive`, `marlin-sftp`, `provider.rs` or `sidecar.rs` in `marlin-smb-client`, or the `Adapter` or `Session` trait, `adapter.rs`, or `providers.rs` in `marlin-mount`, run `src-tauri/crates/marlin-fuse/test-in-docker.sh`: CI does not run the tests that mount, and the Linux code is compiled out on a Mac. For the same changes, also run `src-tauri/crates/marlin-fuse/test-on-mac.sh` on a Mac with macFUSE and Homebrew's samba: CI does not run the macOS mount tests. If you changed `get_fs_info`, how a listing reads a folder, or `transfer` or `replace` in `fs_utils.rs`, or `copy_in_mount` in `mount_helper.rs`, or if you changed the Move to Trash rule (`has_os_trash`, `NoTrash`, or `trash_items` in `commands.rs`), also run `src-tauri/test-in-docker.sh`: CI does not run the tests that mount. If you changed how the helper finds or clears a dead mount, also run `src-tauri/crates/marlin-mount/test-sweep.sh` on a Mac. If you changed `delete_entry.rs` or the version of `remove_dir_all`, also run `cargo test --lib delete_entry` in `src-tauri/` on Windows: CI does not run the Windows tests.
3. If you changed `src/` or `e2e/`, run `npm run test:e2e`.
4. If the change can only be seen in the running app (Rust and the frontend working together, the folder watcher, a real listing or file operation), see it work there: write or extend a test in `app-tests/` and run `npm run test:app`. CI runs the same tests on Linux. [`docs/testing.md`](docs/testing.md#real-app-tests) says how.
5. Update the wiki page that covers what you changed (see "Keeping the wiki true").
6. If a check above is out of reach, as "Fix what you find" defines it, list it under "Not checked" in the PR.

## Never kill the dev server

`npm run tauri dev` reloads TypeScript changes at once and rebuilds and restarts on Rust changes. Do not kill it or search for its PID. If you think it needs a restart, ask the developer.

## Branch size

One branch makes one semantic change. A reviewer must be able to hold the whole branch in their head. Drive-by fixes (see "Fix what you find") go in the same branch. They count toward the ceiling, not toward the layer count.

- **Ceiling:** about 10 files and 1,300 added lines that a person has to read. Lockfiles, generated files, renames, and deletions do not count.
- **Count the layers before you branch:** a Rust backend module, the Tauri command surface (`commands.rs`, `lib.rs`, `src/types/`), the Zustand store, components or windows, CI or packaging, and code for one more operating system. Assume the real work is twice what the issue says.
- **Two layers or fewer and under the ceiling:** go.
- **More than that:** stop before you branch. Split the work into spec issues, where each issue is one branch and names what blocks it. Start the first one.
- **A branch that grows past the ceiling midway:** stop. Move the drive-by fixes to one branch of their own first. If the branch is still over, park it as a reference, file the issues it should have been, and restart the first piece on a fresh branch.
- Branch from the latest `origin/master`, never from another feature branch.

## Fix what you find

Work on this code the way a mechanic works on an airplane. A mechanic who finds a defect does not close the panel and walk away. Expect to find defects as you work.

- **A defect is something that is wrong:** the code, a test, or a page does not do or say what it should. Code you would have written another way, a missing feature, and a rough spot that a wiki page already lists are not defects.
- **Fix every defect you find, in the branch you are on.** This covers a bug, a wrong comment, dead code, a stale doc line, a broken link, and a failing or flaky test. Fix the cause: do not skip, delete, or loosen a test to make it pass. Test the fix like any other change (see [`docs/testing.md`](docs/testing.md)).
- **The size ceiling never stops a fix in the lines this branch adds or changes, or one a review of the branch finds.** Any other fix is a "drive-by" and counts toward the ceiling (see "Branch size").
- **Leave a defect unfixed in two cases only,** and track it in an issue:
  - The fix needs a decision that is not yours: a behavior a user sees with no clear intent, or a record in `docs/decisions/`.
  - Working out the fix needs another operating system you cannot run, or a real server or account you cannot reach.
- **When only the check is out of reach, make the fix.** List the check under "Not checked" in the PR. A slow check, or one that needs a tool you can install, is not out of reach. Ask the developer for a hand test you cannot do.
- **"Rare", "pre-existing", "Low", "P3", the size of the fix, and an open issue are never reasons to leave a defect.** When a fix resolves an open issue, close it from the PR.
- **If this branch made the defect, ask whoever gave you the work before you leave it.**
- **To track a defect,** add the evidence (file, line, and what is wrong) to its open issue, or file one. List the issue under "Not fixed" in the PR, with its case.
- **A review or an investigation changes nothing.** Report each defect to whoever asked. File it only when no branch will fix it.
- Never patch on top of a patch. If adding a feature needs contortions, redesign that piece first. Less code is better code.

## Code conventions

**TypeScript and React**

- Strict mode. Keep types precise.
- 2-space indent. Function components with hooks.
- Components are PascalCase (`FileGrid.tsx`). Hooks are `useX.ts`. Stores are `useXStore.ts`. Shared types live in `src/types/index.ts`.
- Import with the `@/` alias instead of long relative paths.
- Style with Tailwind utility classes.

**Rust**

- Expose a function to the frontend with `#[tauri::command]` and register it in `src-tauri/src/lib.rs`.
- Return `Result`. Use async for I/O.
- Put platform code behind `#[cfg(target_os = "...")]`.
- Warnings fail the check. Fix them, do not silence them.

**Security**

- Request only the Tauri capabilities you use (`src-tauri/capabilities/`).
- Never commit secrets. Never put credentials or tokens in paths, logs, or error messages.
- Do not hardcode user paths.

## Commits and pull requests

- Prefix the subject: `feat:`, `fix:`, `refactor:`, `docs:`, `chore:`. Keep it under 50 characters.
- A PR links its issue, says which platforms you tested, and shows a screenshot for any UI change.
- A PR lists each drive-by fix under a "Drive-by" heading.
- A PR lists each check that was out of reach under "Not checked".
- A PR lists each defect you found that it leaves unfixed under "Not fixed", with its issue and case.

## Keeping the wiki true

The wiki follows the LLM wiki pattern: the code is the source, the pages in `docs/` are the compiled knowledge, and this file is the schema that says how to maintain them.

- **Read:** start at `docs/index.md`. It lists every page with one line on what it answers.
- **Write:** when a change makes a page wrong, fix the page in the same branch. When you learn something a future reader would have to rediscover, add it to the page that owns the topic.
- **One topic per page.** A page states what the code does today, not how it got there. Git history is the log.
- **Every page names the files it covers** and the date someone last checked it against the code.
- **Every page is in the index.** A new page gets an index line in the same branch.
- **Link, do not copy.** If two pages need the same fact, one owns it and the other links to it.
- **Decisions** go in `docs/decisions/` as numbered records. **Old plans** in `docs/plans/` are frozen history. Never treat them as current, and never edit them.
- **Lint when you pass through:** if you read a page and find a claim the code no longer supports, a dead file path, or two pages that disagree, fix it in your branch.
