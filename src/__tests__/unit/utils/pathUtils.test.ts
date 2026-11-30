import { afterEach, describe, it, expect, vi } from 'vitest';
import { getPlatform } from '@/hooks/usePlatform';
import {
  basename,
  folderKey,
  folderPrefix,
  isInFolder,
  normalizePath,
  parentPath,
  resolveTypedPath,
  storedPath,
} from '../../../utils/pathUtils';
import { buildArchiveUri } from '../../../utils/archiveUri';

vi.mock('@/hooks/usePlatform', () => ({
  getPlatform: vi.fn(() => ({ isMac: false, isWindows: false, isLinux: true })),
}));

const linux = { isMac: false, isWindows: false, isLinux: true };
const windows = { isMac: false, isWindows: true, isLinux: false };

describe('pathUtils', () => {
  afterEach(() => {
    vi.mocked(getPlatform).mockReturnValue(linux);
  });

  describe('basename', () => {
    it('should extract filename from Unix path', () => {
      expect(basename('/Users/test/file.txt')).toBe('file.txt');
    });

    it('should extract filename from Windows path', () => {
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(basename('C:\\Users\\test\\file.txt')).toBe('file.txt');
    });

    it('should handle mixed slashes', () => {
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(basename('C:\\Users/test\\file.txt')).toBe('file.txt');
    });

    it('should handle trailing slashes', () => {
      expect(basename('/Users/test/folder/')).toBe('folder');
    });

    it('should handle root path', () => {
      expect(basename('/')).toBe('/');
    });

    it('should handle empty string', () => {
      expect(basename('')).toBe('');
    });

    it('should handle filename only', () => {
      expect(basename('file.txt')).toBe('file.txt');
    });

    it('should handle Windows drive root', () => {
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(basename('C:\\')).toBe('C:');
    });

    it('keeps a backslash that is part of a name', () => {
      expect(basename('/a/ACME\\Proofs')).toBe('ACME\\Proofs');
    });

    it('splits a backslash on Windows', () => {
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(basename('/a/ACME\\Proofs')).toBe('Proofs');
    });
  });

  describe('parentPath', () => {
    it('returns the folder that holds a path', () => {
      expect(parentPath('/a/b')).toBe('/a');
      expect(parentPath('/a')).toBe('/');
      expect(parentPath('/a/b/')).toBe('/a');
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(parentPath('C:\\Users\\me')).toBe('C:/Users');
      vi.mocked(getPlatform).mockReturnValue(linux);
      expect(parentPath('smb://server/share/folder')).toBe('smb://server/share');
      expect(parentPath('smb://server/share')).toBe('smb://server');
    });

    it('has no parent at a root', () => {
      vi.mocked(getPlatform).mockReturnValue(windows);
      for (const root of [
        '',
        '/',
        'C:',
        'C:\\',
        'smb://server',
        'smb://server/',
        'gdrive://me@example.com/',
      ]) {
        expect(parentPath(root)).toBeUndefined();
      }
    });

    it('keeps a backslash that is part of a name', () => {
      expect(parentPath('/a/ACME\\Proofs')).toBe('/a');
    });

    it('splits a backslash on Windows', () => {
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(parentPath('/a/ACME\\Proofs')).toBe('/a/ACME');
      expect(parentPath('C:\\a\\b')).toBe('C:/a');
    });

    it("gives a drive's root, not the bare drive, for an item at its top", () => {
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(parentPath('E:\\Jobs')).toBe('E:/');
    });

    it('leaves a backslash in a provider address on Windows', () => {
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(parentPath('gdrive://me@example.com/My Drive/ACME\\Proofs')).toBe(
        'gdrive://me@example.com/My Drive'
      );
    });

    it('returns the parent folder inside an archive', () => {
      expect(parentPath(buildArchiveUri('/a/pack.zip', '/inner/deep'))).toBe(
        buildArchiveUri('/a/pack.zip', '/inner')
      );
      expect(parentPath(buildArchiveUri('/a/pack.zip', '/inner'))).toBe(
        buildArchiveUri('/a/pack.zip', '/')
      );
    });

    it('returns the folder that holds the archive file at an archive root', () => {
      expect(parentPath(buildArchiveUri('/a/pack.zip', '/'))).toBe('/a');
      expect(parentPath(buildArchiveUri('smb://server/share/pack.zip', '/'))).toBe(
        'smb://server/share'
      );
    });

    it('returns the folder that holds a nested archive file', () => {
      const innerFile = buildArchiveUri('/a/outer.zip', '/dir/inner.zip');

      expect(parentPath(buildArchiveUri(innerFile, '/'))).toBe(
        buildArchiveUri('/a/outer.zip', '/dir')
      );
    });
  });

  describe('resolveTypedPath', () => {
    it('reads a pasted address with spaces around it as Enter does', () => {
      expect(resolveTypedPath(' smb://alice:secret@nas/share/ ')).toBe('smb://nas/share/');
      expect(resolveTypedPath(' sftp://alice:secret@host/home')).toBe('sftp://alice@host/home');
    });

    it('expands a backslash after ~ only on Windows', () => {
      expect(resolveTypedPath('~\\Documents', '/home/me')).toBe('~\\Documents');
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(resolveTypedPath('~\\Documents', 'C:\\Users\\me')).toBe('C:\\Users\\me\\Documents');
    });
  });

  describe('folderKey', () => {
    it('keeps a drive root as the drive and a slash', () => {
      expect(folderKey('/a/b/')).toBe('/a/b');
      expect(folderKey('/')).toBe('/');
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(folderKey('E:\\')).toBe('E:/');
      expect(folderKey('E:')).toBe('E:/');
      expect(folderKey('E:\\Jobs\\')).toBe('E:/Jobs');
    });
  });

  describe('folderPrefix', () => {
    it('keeps the separators the path is written with', () => {
      expect(folderPrefix('/proof.pdf')).toBe('/');
      expect(folderPrefix('/jobs/ACME\\Proofs/draft.pdf')).toBe('/jobs/ACME\\Proofs/');
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(folderPrefix('E:\\proof.pdf')).toBe('E:\\');
      expect(folderPrefix('C:\\test\\old.txt')).toBe('C:\\test\\');
    });
  });

  describe('normalizePath', () => {
    it('keeps a share as two slashes, also when more were typed', () => {
      expect(normalizePath('//fileserver/artwork/')).toBe('//fileserver/artwork');
      expect(normalizePath('///fileserver//artwork')).toBe('//fileserver/artwork');
    });
  });

  describe('storedPath', () => {
    it('keeps a provider address as the backend wrote it and normalizes a local path', () => {
      expect(
        storedPath({
          raw: 'sftp://alice@files.example/team',
          scheme: 'sftp',
          authority: 'alice@files.example',
          path: '/team',
          displayPath: '/team',
        })
      ).toBe('sftp://alice@files.example/team');
      expect(
        storedPath({
          raw: 'file:///test/Proofs%20/',
          scheme: 'file',
          path: '/test/Proofs /',
          displayPath: '/test/Proofs /',
        })
      ).toBe('/test/Proofs ');
    });
  });

  describe('isInFolder', () => {
    it('matches an item at a root', () => {
      expect(isInFolder('/a.txt', '/')).toBe(true);
      vi.mocked(getPlatform).mockReturnValue(windows);
      expect(isInFolder('E:\\a.txt', 'E:\\')).toBe(true);
      expect(isInFolder('E:\\a.txt', 'E:/')).toBe(true);
      expect(isInFolder('E:\\Jobs\\a.txt', 'E:\\')).toBe(false);
    });
  });
});
