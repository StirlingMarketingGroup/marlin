//! A fake Google for Marlin's tests only: the Drive API, the token endpoint, the sign-in page, the user info, and resumable uploads of new files.
//! `app-tests/` runs it through the program in `src/main.rs`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const MODIFIED: &str = "2020-01-02T03:04:05.678Z";

/// Each upload is one PUT, answered after this wait, so a test sees the file uploading.
const UPLOAD_TIME: Duration = Duration::from_secs(2);

/// The one account the sign-in page returns. No name and no picture, so the app fetches nothing else.
pub const USER_EMAIL: &str = "app-test@example.com";

pub struct FakeFile {
    pub id: &'static str,
    pub name: &'static str,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

/// How the Drive API answers. The token endpoint answers the same in every case.
pub enum Drive {
    Up,
    /// Every call answers 503.
    Down,
    /// Every call answers 403 with a reason that is not a rate limit, as a Workspace policy that blocks the app does.
    Forbidden,
}

pub struct GoogleState {
    pub access_token: String,
    /// The one refresh token the fake Google accepts.
    pub refresh_token: String,
    pub rejected: bool,
    pub drive: Drive,
    pub files: Vec<FakeFile>,
    /// The folder shared with the account from another user's My Drive, so it has no parent the account can see.
    pub shared_folder: FakeFile,
    /// The files inside `shared_folder`.
    pub shared_files: Vec<FakeFile>,
    /// Session id to file name, so the upload's PUT can answer with the name the POST sent.
    pub uploads: HashMap<String, String>,
    /// The next id handed out by `generateIds`. The first new file is `new-1`.
    pub next_id: u32,
}

impl GoogleState {
    fn new() -> Self {
        Self {
            access_token: "access-1".to_string(),
            refresh_token: "refresh-1".to_string(),
            rejected: false,
            drive: Drive::Up,
            files: vec![
                FakeFile {
                    id: "big",
                    name: "big.bin",
                    mime: "application/octet-stream",
                    bytes: pattern(300_000),
                },
                FakeFile {
                    id: "same-1",
                    name: "same.txt",
                    mime: "application/octet-stream",
                    bytes: b"one".to_vec(),
                },
                FakeFile {
                    id: "same-2",
                    name: "same.txt",
                    mime: "application/octet-stream",
                    bytes: b"two".to_vec(),
                },
                FakeFile {
                    id: "slash",
                    name: "a/b.txt",
                    mime: "application/octet-stream",
                    bytes: b"slash".to_vec(),
                },
                FakeFile {
                    id: "doc",
                    name: "Notes",
                    mime: "application/vnd.google-apps.document",
                    bytes: Vec::new(),
                },
            ],
            shared_folder: FakeFile {
                id: "shared-folder",
                name: "Plans",
                mime: "application/vnd.google-apps.folder",
                bytes: Vec::new(),
            },
            shared_files: vec![FakeFile {
                id: "nested",
                name: "nested.txt",
                mime: "application/octet-stream",
                bytes: b"shared bytes".to_vec(),
            }],
            uploads: HashMap::new(),
            next_id: 1,
        }
    }
}

struct FakeGoogle {
    state: Arc<Mutex<GoogleState>>,
    /// The server's own address. A request's URL is built from `http://localhost` and does not carry the server's port.
    uri: String,
}

pub fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|index| (index % 251) as u8).collect()
}

fn file_json(file: &FakeFile) -> Value {
    json!({
        "id": file.id,
        "name": file.name,
        "mimeType": file.mime,
        "size": file.bytes.len().to_string(),
        "modifiedTime": MODIFIED,
        "trashed": false,
    })
}

impl Respond for FakeGoogle {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let path = request.url.path();
        let method = request.method.as_str();
        let mut state = self.state.lock().unwrap();
        if method == "GET" && path == "/auth" {
            let redirect_uri = request
                .url
                .query_pairs()
                .find(|(key, _)| key == "redirect_uri")
                .map(|(_, value)| value.into_owned());
            let Some(redirect_uri) = redirect_uri else {
                return ResponseTemplate::new(400);
            };
            // The fake user picks the account at once.
            return ResponseTemplate::new(302)
                .insert_header("Location", format!("{redirect_uri}?code=code-1"));
        }
        if method == "POST" && path == "/token" {
            // A form body. The values the tests send need no decoding.
            let fields: HashMap<&str, &str> = std::str::from_utf8(&request.body)
                .unwrap_or("")
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .collect();
            let refused =
                ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"}));
            if state.rejected {
                return refused;
            }
            // A token only for the code the sign-in page gave, or for the one refresh token the fake knows.
            return match fields.get("grant_type") {
                Some(&"authorization_code") if fields.get("code") == Some(&"code-1") => {
                    ResponseTemplate::new(200).set_body_json(json!({
                        "access_token": state.access_token,
                        "refresh_token": state.refresh_token,
                        "expires_in": 3600,
                    }))
                }
                Some(&"refresh_token")
                    if fields.get("refresh_token") == Some(&state.refresh_token.as_str()) =>
                {
                    ResponseTemplate::new(200).set_body_json(json!({
                        "access_token": state.access_token,
                        "expires_in": 3600,
                    }))
                }
                _ => refused,
            };
        }
        let authorization = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if authorization != format!("Bearer {}", state.access_token) {
            return ResponseTemplate::new(401);
        }
        if method == "GET" && path == "/userinfo" {
            return ResponseTemplate::new(200).set_body_json(json!({"email": USER_EMAIL}));
        }
        match state.drive {
            Drive::Up => {}
            Drive::Down => return ResponseTemplate::new(503),
            Drive::Forbidden => {
                return ResponseTemplate::new(403)
                    .set_body_json(json!({"error": {"errors": [{"reason": "domainPolicy"}]}}))
            }
        }
        if method == "POST" && path == "/upload/files" {
            let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
            let id = body.get("id").and_then(Value::as_str).map(str::to_string);
            let name = body.get("name").and_then(Value::as_str).map(str::to_string);
            let (Some(id), Some(name)) = (id, name) else {
                return ResponseTemplate::new(400);
            };
            let location = format!("{}/upload-session/{id}", self.uri);
            state.uploads.insert(id, name);
            return ResponseTemplate::new(200).insert_header("Location", location);
        }
        if method == "PUT" {
            if let Some(id) = path.strip_prefix("/upload-session/") {
                let Some(name) = state.uploads.remove(id) else {
                    return ResponseTemplate::new(404);
                };
                return ResponseTemplate::new(200)
                    .set_body_json(json!({
                        "id": id,
                        "name": name,
                        "mimeType": "application/octet-stream",
                        "size": request.body.len().to_string(),
                        "modifiedTime": MODIFIED,
                        "headRevisionId": "1",
                        "trashed": false,
                    }))
                    .set_delay(UPLOAD_TIME);
            }
        }
        if method != "GET" {
            return ResponseTemplate::new(404);
        }
        if path == "/drives" {
            return ResponseTemplate::new(200).set_body_json(json!({"drives": []}));
        }
        if path == "/about" {
            return ResponseTemplate::new(200).set_body_json(json!({
                "storageQuota": {"limit": "1000", "usage": "400"}
            }));
        }
        let query: HashMap<String, String> = request
            .url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        if path == "/files" {
            let q = query.get("q").map(String::as_str).unwrap_or("");
            if q == "sharedWithMe = true and trashed = false" {
                let folder = file_json(&state.shared_folder);
                return ResponseTemplate::new(200).set_body_json(json!({ "files": [folder] }));
            }
            if q == format!(
                "'{}' in parents and trashed = false",
                state.shared_folder.id
            ) {
                let files: Vec<_> = state.shared_files.iter().map(file_json).collect();
                return ResponseTemplate::new(200).set_body_json(json!({ "files": files }));
            }
            if !q.contains("'root' in parents") {
                return ResponseTemplate::new(200).set_body_json(json!({"files": []}));
            }
            let (shown, next) = if query.get("pageToken").map(String::as_str) == Some("page-2") {
                (&state.files[2..], None)
            } else {
                (&state.files[..2], Some("page-2"))
            };
            let mut body = json!({
                "files": shown.iter().map(file_json).collect::<Vec<_>>(),
            });
            if let Some(next) = next {
                body["nextPageToken"] = json!(next);
            }
            return ResponseTemplate::new(200).set_body_json(body);
        }
        if path == "/files/generateIds" {
            let id = format!("new-{}", state.next_id);
            state.next_id += 1;
            return ResponseTemplate::new(200).set_body_json(json!({ "ids": [id] }));
        }
        let Some(id) = path.strip_prefix("/files/") else {
            return ResponseTemplate::new(404);
        };
        if id == "root" {
            return ResponseTemplate::new(200).set_body_json(json!({
                "id": "root",
                "name": "My Drive",
                "mimeType": "application/vnd.google-apps.folder",
                "modifiedTime": MODIFIED,
                "trashed": false,
            }));
        }
        let Some(file) = state
            .files
            .iter()
            .chain(&state.shared_files)
            .chain([&state.shared_folder])
            .find(|file| file.id == id)
        else {
            return ResponseTemplate::new(404);
        };
        if query.get("alt").map(String::as_str) != Some("media") {
            let mut body = file_json(file);
            // Google names the parents the account can see, and the helper's `locate` climbs them. The shared folder has none, as a folder from another user's My Drive. Listings leave parents out, so the Shared with me listing keeps only that folder.
            if state.files.iter().any(|item| item.id == id) {
                body["parents"] = json!(["root"]);
            } else if state.shared_files.iter().any(|item| item.id == id) {
                body["parents"] = json!([state.shared_folder.id]);
            }
            return ResponseTemplate::new(200).set_body_json(body);
        }
        if file.mime.starts_with("application/vnd.google-apps.") {
            return ResponseTemplate::new(403)
                .set_body_json(json!({"error": {"errors": [{"reason": "fileNotDownloadable"}]}}));
        }
        let range = request
            .headers
            .get("range")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        let Some(rest) = range.strip_prefix("bytes=") else {
            return ResponseTemplate::new(404);
        };
        let Some((start, end)) = rest.split_once('-') else {
            return ResponseTemplate::new(404);
        };
        let (Ok(start), Ok(end)) = (start.parse::<u64>(), end.parse::<u64>()) else {
            return ResponseTemplate::new(404);
        };
        let len = file.bytes.len() as u64;
        if start >= len {
            return ResponseTemplate::new(416);
        }
        let end = end.min(len - 1);
        ResponseTemplate::new(206)
            .set_body_bytes(file.bytes[start as usize..=end as usize].to_vec())
    }
}

pub async fn start() -> (MockServer, Arc<Mutex<GoogleState>>) {
    let server = MockServer::start().await;
    let state = Arc::new(Mutex::new(GoogleState::new()));
    Mock::given(any())
        .respond_with(FakeGoogle {
            state: Arc::clone(&state),
            uri: server.uri(),
        })
        .mount(&server)
        .await;
    (server, state)
}
