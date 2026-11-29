use std::fmt;

/// A failure from the core or from a provider. Adapters map these onto an `errno` or an `NTSTATUS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VfsError {
    NotFound,
    AccessDenied,
    ReadOnly,
    Conflict,
    NotAFolder,
    IsAFolder,
    NotEmpty,
    NoSpace,
    /// The sign-in is gone and the user must sign in again. One of these marks the whole mount.
    SignInNeeded,
    TimedOut,
    /// The remote cannot be reached.
    Offline,
    /// The remote cannot serve this item. Use this, not `Other`, for a failure of one item.
    NotSupported,
    StaleHandle,
    /// A failure of the remote that no other variant names, or of a spool file. A remote failure here is never about one item: a mount's owner counts those against the whole mount. The text must hold no credential, token, file contents, or file name: the mount helper logs it.
    Other(String),
}

impl VfsError {
    /// Whether the remote refused a write in a way that waiting does not change: access denied or not supported (decision 0008, choice 5). An upload stops on it, and the question before a new file takes it as a no (decision 0014).
    pub fn refuses_for_good(&self) -> bool {
        matches!(self, Self::AccessDenied | Self::NotSupported)
    }
}

impl fmt::Display for VfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFound => "not found",
            Self::AccessDenied => "access denied",
            Self::ReadOnly => "read-only",
            Self::Conflict => "conflict",
            Self::NotAFolder => "not a folder",
            Self::IsAFolder => "is a folder",
            Self::NotEmpty => "not empty",
            Self::NoSpace => "no space",
            Self::SignInNeeded => "sign-in needed",
            Self::TimedOut => "timed out",
            Self::Offline => "offline",
            Self::NotSupported => "not supported",
            Self::StaleHandle => "stale handle",
            Self::Other(text) => text,
        })
    }
}

impl std::error::Error for VfsError {}
