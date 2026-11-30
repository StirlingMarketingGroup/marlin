pub mod auth;
pub mod provider;
pub mod url_parser;

pub use auth::{add_google_account, get_google_accounts, remove_google_account, GoogleAccountInfo};
pub use provider::GoogleDriveProvider;

use super::Location;

/// The account of a `gdrive://` address. An address with none is refused.
pub(crate) fn account(location: &Location) -> Result<&str, String> {
    location
        .authority()
        .filter(|account| !account.is_empty())
        .ok_or_else(|| "Google Drive path missing account".to_string())
}

/// The account and the path of a `gdrive://` address, the path as the listing gave it.
pub fn parse_gdrive_uri(raw: &str) -> Result<(String, String), String> {
    let location = Location::parse(raw)?;
    if location.scheme() != "gdrive" {
        return Err("Invalid Google Drive path (expected gdrive://)".to_string());
    }
    let email = account(&location)?;
    Ok((email.to_string(), location.path().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_gdrive_uri_keeps_the_name() {
        for (raw, email, path) in [
            (
                "gdrive://a@b.com/My Drive/Proof.pdf#2",
                "a@b.com",
                "/My Drive/Proof.pdf#2",
            ),
            (
                "gdrive://a@b.com/My Drive/What?.pdf",
                "a@b.com",
                "/My Drive/What?.pdf",
            ),
            (
                "gdrive://a@b.com/My Drive/100%.pdf",
                "a@b.com",
                "/My Drive/100%.pdf",
            ),
            (
                "gdrive://a@b.com/My Drive/My File.pdf",
                "a@b.com",
                "/My Drive/My File.pdf",
            ),
            (
                "gdrive://alice:secret@example.com/My Drive/Proof.pdf",
                "alice@example.com",
                "/My Drive/Proof.pdf",
            ),
            (
                "gdrive://a@b.com/My Drive/Proof%20Final.pdf",
                "a@b.com",
                "/My Drive/Proof%20Final.pdf",
            ),
            (
                "gdrive://user@example.com/Shared with me/doc.pdf",
                "user@example.com",
                "/Shared with me/doc.pdf",
            ),
            (
                "gdrive://a@b.co/My Drive/folder/sub folder/file name.png",
                "a@b.co",
                "/My Drive/folder/sub folder/file name.png",
            ),
            ("gdrive://a@b.com", "a@b.com", "/"),
        ] {
            assert_eq!(
                parse_gdrive_uri(raw).unwrap(),
                (email.to_string(), path.to_string()),
                "{raw}"
            );
        }
    }

    #[test]
    fn parse_gdrive_uri_rejects_a_bad_address() {
        assert!(parse_gdrive_uri("sftp://a@b.com/x").is_err());
        assert!(parse_gdrive_uri("not-a-url").is_err());
        assert_eq!(
            parse_gdrive_uri("gdrive:///Proof.pdf").unwrap_err(),
            "Google Drive path missing account"
        );
    }
}
