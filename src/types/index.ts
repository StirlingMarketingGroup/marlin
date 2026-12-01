export interface FileItem {
  name: string;
  path: string;
  size: number;
  modified: string; // ISO 8601 string from Rust DateTime<Utc>
  is_directory: boolean; // Match Rust snake_case
  is_hidden: boolean; // Match Rust snake_case
  is_symlink: boolean; // Match Rust snake_case
  is_git_repo: boolean; // Match Rust snake_case
  extension?: string;
  child_count?: number; // Shallow file count for directories
  image_width?: number; // Image dimensions (width in pixels)
  image_height?: number; // Image dimensions (height in pixels)
  remote_id?: string; // Remote file ID (e.g., Google Drive file ID)
  thumbnail_url?: string; // Remote thumbnail URL (e.g., Google Drive thumbnail link)
  download_url?: string; // Remote download URL (e.g., Google Drive web content link)
}

export interface LocationSummary {
  raw: string;
  scheme: string;
  authority?: string | null;
  path: string;
  displayPath: string;
}

export interface LocationCapabilities {
  scheme: string;
  displayName: string;
  canRead: boolean;
  canWrite: boolean;
  canCreateDirectories: boolean;
  canDelete: boolean;
  canRename: boolean;
  canCopy: boolean;
  canMove: boolean;
  supportsWatching: boolean;
  requiresExplicitRefresh: boolean;
}

export interface DirectoryListingResponse {
  location: LocationSummary;
  capabilities: LocationCapabilities;
  entries: FileItem[];
}

/** Response from starting a streaming directory read */
export interface StreamingDirectoryResponse {
  sessionId: string;
  location: LocationSummary;
  capabilities: LocationCapabilities;
}

/** A batch of files emitted during streaming directory reads */
export interface DirectoryBatch {
  sessionId: string;
  batchIndex: number;
  entries: FileItem[];
  isFinal: boolean;
  totalCount?: number | null;
}

/** Metadata update for a single file (sent after skeleton batch) */
export interface FileMetadataUpdate {
  path: string;
  size: number;
  modified: string; // ISO 8601 string
  isDirectory: boolean;
  isSymlink: boolean;
  isGitRepo: boolean;
  childCount?: number | null;
  imageWidth?: number | null;
  imageHeight?: number | null;
}

/** A batch of metadata updates for files already in the list */
export interface MetadataBatch {
  sessionId: string;
  updates: FileMetadataUpdate[];
  isFinal: boolean;
}

export interface ViewPreferences {
  viewMode: 'grid' | 'list' | 'details';
  sortBy: 'name' | 'size' | 'modified' | 'type';
  sortOrder: 'asc' | 'desc';
  showHidden: boolean;
  foldersFirst: boolean;
  // Grid (thumbnail) view tile size in px (min column width)
  gridSize?: number;
  theme?: Theme;
  darkThemeId?: string;
  lightThemeId?: string;
  customThemes?: ThemeDefinition[];
  accentColorMode?: 'system' | 'custom';
  accentColorCustom?: string;
}

export type DirectoryPreferencesMap = Record<string, Partial<ViewPreferences>>;

export interface DirectoryState {
  currentPath: string;
  files: FileItem[];
  loading: boolean;
  error?: string;
  preferences: ViewPreferences;
}

export type Theme = 'system' | 'dark' | 'light';

export type ThemeColorScheme = 'dark' | 'light';

export interface ThemeDefinition {
  id: string;
  name: string;
  author?: string;
  colorScheme: ThemeColorScheme;
  colors: {
    appDark: string;
    appDarker: string;
    appGray: string;
    appLight: string;
    accent: string;
    green: string;
    red: string;
    yellow: string;
    text: string;
    muted: string;
    border: string;
  };
}

export interface SystemDrive {
  name: string;
  path: string;
  drive_type: string;
  is_ejectable: boolean;
}

export interface DiskUsage {
  path: string;
  totalBytes: number;
  availableBytes: number;
}

export interface GitStatus {
  repositoryRoot: string;
  branch?: string;
  detached: boolean;
  ahead: number;
  behind: number;
  dirty: boolean;
  hasUntracked: boolean;
  remoteUrl?: string;
  remoteBranchUrl?: string;
}

export interface PinnedDirectory {
  name: string;
  path: string;
  pinned_at: string; // ISO 8601 string from Rust DateTime<Utc>
  is_git_repo: boolean;
  is_symlink: boolean;
}

export interface PersistedPreferences {
  lastDir?: string;
  globalPreferences?: Partial<ViewPreferences>;
  directoryPreferences?: DirectoryPreferencesMap;
}

export interface DirectoryChangeEventPayload {
  path: string;
  changeType: string;
  affectedFiles: string[];
  /** Full paths of affected files (for cache invalidation) */
  affectedPaths?: string[];
}

export interface FolderSizeProgressPayload {
  requestId: string;
  totalBytes: number;
  totalApparentBytes: number;
  totalItems: number;
  currentPath?: string | null;
  finished: boolean;
  cancelled: boolean;
  error?: string | null;
}

export interface FolderSizeTargetPayload {
  path: string;
  name: string;
  isDirectory: boolean;
}

export interface FolderSizeInitPayload {
  requestId: string;
  targets: FolderSizeTargetPayload[];
  autoStart: boolean;
  initialError?: string | null;
}

export interface ArchiveProgressPayload {
  fileName: string;
  destinationDir: string;
  format?: string;
}

export interface ArchiveProgressUpdatePayload {
  archiveName: string;
  entryName?: string;
  format?: string;
  finished?: boolean;
}

export interface CompressProgressPayload {
  archiveName: string;
  entryName?: string;
  completed: number;
  total: number;
  finished: boolean;
  error?: string;
}

export interface ClipboardProgressPayload {
  operation: string;
  destination: string;
  totalItems: number;
}

export interface ClipboardProgressUpdatePayload {
  operation?: string;
  destination?: string;
  currentItem?: string;
  completed: number;
  total: number;
  finished: boolean;
  error?: string;
}

/** Why Move to Trash left the items where they are. Move to Trash then asks whether to delete them in place; an undo of a copy says why and leaves the copies. */
export type NoTrash = 'refused' | 'remote' | 'googleDrive';

export interface TrashPathsResponse {
  trashed: string[];
  undoToken?: string;
  noTrash: NoTrash | null;
}

export interface UndoTrashResponse {
  restored: string[];
}

export interface DeleteItemPayload {
  path: string;
  name: string;
  isDirectory?: boolean;
}

export interface DeleteProgressPayload {
  requestId: string;
  totalItems: number;
  items: DeleteItemPayload[];
}

export interface DeleteProgressUpdatePayload {
  requestId: string;
  currentPath?: string;
  completed: number;
  total: number;
  finished: boolean;
  error?: string;
}

export interface DeletePathsResponse {
  deleted: string[];
}

// Google Drive Integration Types
export interface GoogleAccountInfo {
  email: string;
  displayName?: string | null;
  photoUrl?: string | null;
  mountName: string | null; // The folder name the account mounts at. Null only for the service account.
}

export interface ResolveGoogleDriveUrlResult {
  email: string;
  path: string;
  isFolder: boolean;
}

// SMB Network Share Types
export interface SmbServerInfo {
  hostname: string;
  username: string;
  domain?: string | null;
}

export interface SmbConnectInitPayload {
  initialHostname?: string | null;
  requestId: number;
}

// SFTP Server Types
export interface SftpServerInfo {
  hostname: string;
  port: number;
  username: string;
  authMethod: string;
  keyPath?: string | null;
}

export interface SftpUnknownHostKey {
  keyType: string;
  fingerprint: string;
  knownHostsPath: string;
}

export interface SftpConnectInitPayload {
  initialHostname?: string | null;
  initialPort?: number | null;
  initialUsername?: string | null;
  requestId: number;
}

// Clipboard Types

// A remote item's size and modified time (RFC 3339), read just before its copy was downloaded.
export interface Stamp {
  size: number;
  modified: string;
  // The stamp cannot vouch for the item, so the paste keeps it.
  racy?: boolean;
}

// One item of Marlin's cut: its address, and for a remote item its stamp.
export interface CutItem {
  path: string;
  stamp?: Stamp;
}

export interface ClipboardInfo {
  hasFiles: boolean;
  hasImage: boolean;
  filePaths: string[];
  isCut: boolean;
  // The items of Marlin's own cut while the clipboard still holds it: a remote item's address for
  // its temp copy, or a local item itself. A remote item carries its stamp. Empty otherwise.
  cutItems: CutItem[];
}

export interface PasteResult {
  pastedPaths: string[];
  /** The pasted paths of moved items that also stayed in their source, whole or in part, because they are or hold Google Drive link files (decision 0009, choice 8). Their move has no undo. */
  keptPaths: string[];
  /** How many Google Drive link files the moves copied and kept in their source. */
  linksKept: number;
  skippedCount: number;
  errorMessage?: string | null;
  cancelled: boolean;
}

export interface PasteImageResult {
  path: string;
}

// Conflict Resolution Types
export interface ConflictFileInfo {
  name: string;
  path: string;
  size: number;
  modified: string;
  isDirectory: boolean;
  extension?: string | null;
}

export interface ConflictPayload {
  conflictId: string;
  source: ConflictFileInfo;
  destination: ConflictFileInfo;
  conflictIndex: number;
  remainingItems: number;
  operation: string;
}

export type ConflictAction = 'replace' | 'skip' | 'keepBoth' | 'rename' | 'merge';

export interface ConflictResolution {
  conflictId: string;
  action: ConflictAction;
  customName?: string | null;
  applyToAll: boolean;
}

// Native mounts, as the marlin-mount helper reports them
export type MountState =
  | 'starting'
  | 'mounted'
  | 'degraded'
  | 'auth-required'
  | 'offline'
  | 'unmounting'
  | 'failed'
  | 'unmounted';

export interface MountError {
  code: number;
  message: string;
}

export type MountReadOnly = { reason: 'provider' } | { reason: 'spool'; message: string };

export interface MountStatus {
  provider: string;
  account: string;
  name: string;
  mountPoint: string;
  state: MountState;
  error?: MountError;
  readOnly?: MountReadOnly;
}

// A saved account the window mounts: the helper's provider and account, and the folder name stored with the account.
export interface SavedMount {
  provider: string;
  account: string;
  name: string;
}

export type UnsentFileState =
  | { state: 'open' }
  | { state: 'waiting' }
  | { state: 'uploading'; sent: number }
  | { state: 'failed'; error: string }
  | { state: 'refused'; error: string };

export type UnsentFile = {
  node: number;
  name: string;
  // The file's path in the mount, names joined with `/`. Missing when the helper does not know its folder.
  path?: string;
  size: number;
} & UnsentFileState;

export interface UnsentFiles {
  provider: string;
  account: string;
  mountId: string;
  files: UnsentFile[];
  unplaced: string[];
}

// What a failed mount command rejects with. `code` is the helper's error code, when the helper answered.
export interface MountCommandError {
  code?: number;
  message: string;
}

export interface DeadMount {
  name: string;
  mountPoint: string;
}

// What `identify_in_mount` found at a path in a mount. `ref` is the remote's own ID for the item, absent when it has none: the top of the mount, and a folder only the mount shows. A `new` file is only on this computer and has not reached the remote yet.
export type IdentifiedItem = { item: 'remote'; ref?: string } | { item: 'new' };

// The mount that holds a path, and the path inside it, as `find_mount` returns it.
export interface MountedPath {
  mount: MountStatus;
  path: string;
}

// Where an address opens, as the mount resolver answers it.
export type ResolvedAddress =
  | { kind: 'path'; path: string }
  | { kind: 'notMounted'; provider: string; account: string }
  | { kind: 'missing'; reason: string }
  | { kind: 'asIs' };
