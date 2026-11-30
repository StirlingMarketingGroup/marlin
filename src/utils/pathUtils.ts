import { getPlatform } from '@/hooks/usePlatform';
import { buildArchiveUri, isArchiveUri, parseArchiveUri } from '@/utils/archiveUri';
import type { LocationSummary } from '@/types';

/** Whether `path` is a provider address such as `sftp://host/folder`. */
export function hasUriScheme(path: string): boolean {
  return /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(path);
}

/** Whether a backslash separates the parts of `path`: only in a native path on Windows. A provider address always uses `/`. */
export function isNativeWindowsPath(path: string): boolean {
  return getPlatform().isWindows && !hasUriScheme(path);
}

/** A path with `/` between its parts. A provider address is left as it is. */
export function withSlashes(path: string): string {
  return isNativeWindowsPath(path) ? path.replace(/\\/g, '/') : path;
}

/**
 * A folder as two folders are compared: `/` between its parts and no trailing slash. A drive's
 * root is `C:/`, because `C:` alone means the drive's current folder.
 */
export function folderKey(path: string): string {
  const key = withSlashes(path).replace(/\/+$/, '') || '/';
  return /^[A-Za-z]:$/.test(key) ? `${key}/` : key;
}

/** The folder of `path` as `path` writes it: its text up to and including its last separator. */
export function folderPrefix(path: string): string {
  return path.slice(0, withSlashes(path).lastIndexOf('/') + 1);
}

/** A location in the form the store keeps it. */
export const normalizePath = (raw: string): string => {
  if (!raw.trim()) return '/';

  // Check for URI scheme (e.g., gdrive://, smb://, s3://)
  // URI format: scheme://authority/path
  const uriMatch = raw.match(/^([a-zA-Z][a-zA-Z0-9+.-]*):\/\//);
  if (uriMatch) {
    // For URIs, preserve scheme and authority, only normalize path portion
    const scheme = uriMatch[1];
    const afterScheme = raw.slice(uriMatch[0].length);
    const slashIdx = afterScheme.indexOf('/');
    if (slashIdx === -1) {
      // Just scheme://authority with no path
      return raw;
    }
    const authority = afterScheme.slice(0, slashIdx);
    const pathPart = afterScheme.slice(slashIdx);
    // Clean up the path part (remove double slashes, etc.) but keep it simple
    const cleanPath = pathPart.replace(/\/+/g, '/').replace(/\/$/, '') || '/';
    return `${scheme}://${authority}${cleanPath}`;
  }

  let path = withSlashes(raw);
  let drivePrefix = '';

  if (/^[A-Za-z]:/.test(path)) {
    drivePrefix = path.slice(0, 2);
    path = path.slice(2);
  }

  // The root: `/` after a drive, `//` for a share (also when more slashes were typed), `/`, or
  // none for a relative path.
  let rootPrefix = '';
  if (drivePrefix) {
    rootPrefix = '/';
  } else if (path.startsWith('//')) {
    rootPrefix = '//';
  } else if (path.startsWith('/')) {
    rootPrefix = '/';
  }
  path = path.replace(/^\/+/, '');

  const segments: string[] = [];
  for (const segment of path.split('/')) {
    if (!segment || segment === '.') continue;
    if (segment === '..') {
      if (segments.length > 0) {
        segments.pop();
      } else if (!drivePrefix && !rootPrefix) {
        segments.push(segment);
      }
      continue;
    }
    segments.push(segment);
  }

  let normalized = segments.join('/');

  if (drivePrefix) {
    normalized = `${drivePrefix}/${normalized}`;
    if (!segments.length) normalized = `${drivePrefix}/`;
  } else if (rootPrefix) {
    normalized = `${rootPrefix}${normalized}`;
    if (!segments.length) normalized = rootPrefix || '/';
  } else if (!normalized) {
    normalized = '.';
  }

  const driveRoot = drivePrefix ? `${drivePrefix}/` : null;
  if (driveRoot && normalized === driveRoot) {
    return driveRoot;
  }

  if (normalized.length > 1 && normalized.endsWith('/')) {
    normalized = normalized.slice(0, -1);
  }

  if (!normalized) return '/';
  return normalized;
};

/** The address the store keeps for a listed folder, and the key its preferences are saved under. */
export function storedPath(location: LocationSummary): string {
  return location.scheme === 'file'
    ? normalizePath(location.displayPath || location.path)
    : location.raw;
}

/**
 * Extract the filename/basename from a path.
 * A backslash separates only in a native Windows path (`withSlashes`).
 */
export function basename(path: string): string {
  if (!path) return '';
  const segments = withSlashes(path).split('/').filter(Boolean);
  return segments.length > 0 ? segments[segments.length - 1] : path;
}

/**
 * The folder that holds `path`, or undefined at a root: `/`, a Windows drive,
 * or the root of a remote such as `smb://server`.
 */
export function parentPath(path: string): string | undefined {
  if (isArchiveUri(path)) {
    const archive = parseArchiveUri(path);
    if (!archive) return undefined;
    // The root of an archive stands for the archive file, so the folder above it holds that file.
    if (archive.path === '/') return parentPath(archive.src);
    return buildArchiveUri(archive.src, archive.path.slice(0, archive.path.lastIndexOf('/')));
  }
  if (!path || path === '/') return undefined;
  const normalized = folderKey(path);
  if (normalized === '/') return undefined;
  if (/^[A-Za-z]:\/$/.test(normalized)) return undefined;
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^/]*$/.test(normalized)) return undefined;
  const lastSlash = normalized.lastIndexOf('/');
  return lastSlash <= 0 ? '/' : folderKey(normalized.slice(0, lastSlash));
}

/** Whether `path` is an item of `folder`. */
export function isInFolder(path: string, folder: string): boolean {
  const parent = parentPath(path);
  return parent !== undefined && folderKey(parent) === folderKey(folder);
}

/**
 * The `server/share/folder` part of an SMB address, however it was written:
 * \\server\share\folder, smb://server/share/folder, or either with mixed slashes.
 * A user name and password before an @ are dropped, so they never reach a path or a saved server name.
 */
export function smbServerAndFolders(address: string): string {
  return address
    .replace(/^smb:/i, '')
    .replace(/\\/g, '/')
    .replace(/^\/+/, '')
    .replace(/^[^/]*@/, '');
}

/**
 * Turn text a person typed into a location Marlin can open.
 * Spaces around the text are dropped, so a pasted address reads the same as a typed one.
 * `~` is the home folder, as in a shell.
 * Windows writes a share as \\server\share\folder. Marlin opens it as smb://server/share/folder.
 * An smb: address typed with backslashes means the same thing. On Windows a \\ path is native.
 * A password in an sftp: address is dropped: Marlin keeps sign-ins in the keychain, not in paths,
 * logs, or the saved last folder. The user name stays, because it picks the saved server. A user
 * name may hold an @, so the host starts after the last one.
 */
export function resolveTypedPath(text: string, homeDir?: string): string {
  const typed = text.trim();
  const home = getPlatform().isWindows ? /^~($|[\\/])/ : /^~($|\/)/;
  if (homeDir && home.test(typed)) {
    return homeDir + typed.slice(1);
  }
  if (/^smb:/i.test(typed) || (!getPlatform().isWindows && typed.startsWith('\\\\'))) {
    return `smb://${smbServerAndFolders(typed)}`;
  }
  const sftp = /^(sftp:\/\/)([^/]*)@(.*)$/i.exec(typed);
  if (sftp && sftp[2].includes(':')) {
    return `${sftp[1]}${sftp[2].slice(0, sftp[2].indexOf(':'))}@${sftp[3]}`;
  }
  return typed;
}
