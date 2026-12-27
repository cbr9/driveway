use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpListener;
use uuid::Uuid;

use drivevfs_core::gdoc::{GOOGLE_FOLDER_MIME, GOOGLE_SHORTCUT_MIME};

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub range: Option<String>,
    pub content_range: Option<String>,
    pub authorization: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MockFile {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub parents: Vec<String>,
    pub drive_id: Option<String>,
    pub content: Vec<u8>,
    pub created_time: DateTime<Utc>,
    pub modified_time: DateTime<Utc>,
    pub md5: Option<String>,
    pub revision: u64,
    pub trashed: bool,
    pub can_edit: bool,
    pub shortcut_target_id: Option<String>,
    pub web_view_link: Option<String>,
    pub shared_with_me: bool,
}

impl MockFile {
    fn to_json(&self) -> serde_json::Value {
        let mut obj = json!({
            "id": self.id,
            "name": self.name,
            "mimeType": self.mime_type,
            "parents": self.parents,
            "createdTime": self.created_time.to_rfc3339(),
            "modifiedTime": self.modified_time.to_rfc3339(),
            "headRevisionId": format!("rev-{}", self.revision),
            "version": self.revision.to_string(),
            "trashed": self.trashed,
            "capabilities": {
                "canEdit": self.can_edit,
                "canTrash": self.can_edit,
                "canRename": self.can_edit
            }
        });
        if self.mime_type != GOOGLE_FOLDER_MIME
            && self.mime_type != GOOGLE_SHORTCUT_MIME
            && !drivevfs_core::gdoc::is_google_doc_mime(&self.mime_type)
        {
            obj["size"] = json!(self.content.len().to_string());
            if let Some(ref md5) = self.md5 {
                obj["md5Checksum"] = json!(md5);
            }
        }
        if let Some(ref did) = self.drive_id {
            obj["driveId"] = json!(did);
        }
        if let Some(ref target) = self.shortcut_target_id {
            obj["shortcutDetails"] = json!({
                "targetId": target,
                "targetMimeType": "application/octet-stream"
            });
        }
        if let Some(ref link) = self.web_view_link {
            obj["webViewLink"] = json!(link);
        }
        if self.shared_with_me {
            obj["sharedWithMeTime"] = json!(self.modified_time.to_rfc3339());
        }
        obj
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MockDrive {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
struct MockChange {
    token: u64,
    file_id: String,
    removed: bool,
    file_snapshot: Option<MockFile>,
}

#[derive(Debug, Clone)]
struct UploadSessionState {
    target_id: Option<String>,
    parent_id: String,
    name: String,
    mime_type: String,
    total_size: Option<u64>,
    modified_time: Option<DateTime<Utc>>,
    buf: Vec<u8>,
}

#[derive(Debug, Clone)]
struct FaultRule {
    path_prefix: String,
    status_code: u16,
    retry_after_secs: Option<u64>,
    remaining: usize,
}

struct MockInner {
    base_url: String,
    email: String,
    root_id: String,
    files: HashMap<String, MockFile>,
    drives: Vec<MockDrive>,
    changes: Vec<MockChange>,
    next_change_token: u64,
    sessions: HashMap<String, UploadSessionState>,
    requests: Vec<RecordedRequest>,
    offline: bool,
    required_bearer: Option<String>,
    faults: Vec<FaultRule>,
    upload_drop_after_chunks: Option<usize>,
    upload_chunks_seen: usize,
    next_refreshed_token: String,
    range_delay_ms: u64,
    drives_page_size: Option<usize>,
}

impl MockInner {
    fn record_change(&mut self, file_id: String, removed: bool, snapshot: Option<MockFile>) {
        let token = self.next_change_token;
        self.next_change_token += 1;
        self.changes.push(MockChange {
            token,
            file_id,
            removed,
            file_snapshot: snapshot,
        });
    }

    fn check_fault(&mut self, path: &str) -> Option<Response> {
        if self.offline {
            return Some(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"error": {"code": 503, "message": "mock offline"}})),
                )
                    .into_response(),
            );
        }
        if let Some(pos) = self
            .faults
            .iter()
            .position(|f| f.remaining > 0 && path.starts_with(&f.path_prefix))
        {
            let rule = &mut self.faults[pos];
            rule.remaining -= 1;
            let status = StatusCode::from_u16(rule.status_code)
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let retry_after = rule.retry_after_secs;
            if rule.remaining == 0 {
                self.faults.remove(pos);
            }
            let mut resp = (
                status,
                Json(json!({"error": {"code": status.as_u16(), "message": "injected fault"}})),
            )
                .into_response();
            if let Some(secs) = retry_after {
                if let Ok(hv) = HeaderValue::from_str(&secs.to_string()) {
                    resp.headers_mut().insert(header::RETRY_AFTER, hv);
                }
            }
            return Some(resp);
        }
        None
    }

    fn check_auth(&self, headers: &HeaderMap) -> Option<Response> {
        let expected = self.required_bearer.as_ref()?;
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let expected_hdr = format!("Bearer {expected}");
        if auth == Some(expected_hdr.as_str()) {
            None
        } else {
            Some(
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": {"code": 401, "message": "invalid token"}})),
                )
                    .into_response(),
            )
        }
    }

    fn record_req(&mut self, method: &Method, uri: &Uri, headers: &HeaderMap) {
        self.requests.push(RecordedRequest {
            method: method.to_string(),
            path: uri.path().to_string(),
            query: uri.query().map(str::to_string),
            range: headers
                .get(header::RANGE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            content_range: headers
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            authorization: headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
        });
    }
}

#[derive(Clone)]
pub struct MockGDriveServer {
    inner: Arc<Mutex<MockInner>>,
    base_url: String,
    _shutdown: Arc<tokio::sync::oneshot::Sender<()>>,
}

impl MockGDriveServer {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let inner = Arc::new(Mutex::new(MockInner {
            base_url: base_url.clone(),
            email: "test@example.com".into(),
            root_id: "root-drive-id".into(),
            files: HashMap::new(),
            drives: Vec::new(),
            changes: Vec::new(),
            next_change_token: 1,
            sessions: HashMap::new(),
            requests: Vec::new(),
            offline: false,
            required_bearer: None,
            faults: Vec::new(),
            upload_drop_after_chunks: None,
            upload_chunks_seen: 0,
            next_refreshed_token: "refreshed-access-token".into(),
            range_delay_ms: 0,
            drives_page_size: None,
        }));

        let app = Router::new()
            .route("/drive/v3/about", get(handle_about))
            .route("/drive/v3/drives", get(handle_list_drives))
            .route(
                "/drive/v3/changes/startPageToken",
                get(handle_start_page_token),
            )
            .route("/drive/v3/changes", get(handle_list_changes))
            .route("/drive/v3/files", get(handle_list_files).post(handle_create_file))
            .route(
                "/drive/v3/files/{id}",
                get(handle_get_file).patch(handle_patch_file),
            )
            .route("/upload/drive/v3/files", post(handle_start_upload_new))
            .route("/upload/drive/v3/files/{id}", patch(handle_start_upload_update))
            .route("/upload/session/{sid}", put(handle_upload_chunk))
            .route("/oauth2/token", post(handle_oauth_token))
            .with_state(inner.clone());

        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await;
        });

        Self {
            inner,
            base_url,
            _shutdown: Arc::new(tx),
        }
    }

    pub fn base_url(&self) -> String {
        self.base_url.clone()
    }

    pub fn root_id(&self) -> String {
        self.inner.lock().unwrap().root_id.clone()
    }

    pub fn set_offline(&self, offline: bool) {
        self.inner.lock().unwrap().offline = offline;
    }

    pub fn set_required_bearer(&self, token: Option<&str>) {
        let mut inner = self.inner.lock().unwrap();
        inner.required_bearer = token.map(str::to_string);
    }

    pub fn set_refreshed_token(&self, token: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.next_refreshed_token = token.to_string();
    }

    pub fn set_range_delay_ms(&self, ms: u64) {
        self.inner.lock().unwrap().range_delay_ms = ms;
    }

    pub fn set_drives_page_size(&self, size: usize) {
        self.inner.lock().unwrap().drives_page_size = Some(size.max(1));
    }

    pub fn inject_status_on_next(
        &self,
        path_prefix: &str,
        status_code: u16,
        retry_after_secs: Option<u64>,
        count: usize,
    ) {
        self.inner.lock().unwrap().faults.push(FaultRule {
            path_prefix: path_prefix.to_string(),
            status_code,
            retry_after_secs,
            remaining: count,
        });
    }

    pub fn inject_upload_drop_after_chunks(&self, count: usize) {
        let mut inner = self.inner.lock().unwrap();
        inner.upload_drop_after_chunks = Some(count);
        inner.upload_chunks_seen = 0;
    }

    pub fn clear_upload_drop(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.upload_drop_after_chunks = None;
        inner.upload_chunks_seen = 0;
    }

    pub fn seed_file(
        &self,
        id: &str,
        parent_id: &str,
        name: &str,
        bytes: Vec<u8>,
        can_edit: bool,
    ) {
        let mut inner = self.inner.lock().unwrap();
        let now = Utc::now();
        let md5 = format!("{:x}", md5::compute(&bytes));
        let file = MockFile {
            id: id.into(),
            name: name.into(),
            mime_type: "application/octet-stream".into(),
            parents: vec![parent_id.into()],
            drive_id: None,
            content: bytes,
            created_time: now,
            modified_time: now,
            md5: Some(md5),
            revision: 1,
            trashed: false,
            can_edit,
            shortcut_target_id: None,
            web_view_link: None,
            shared_with_me: false,
        };
        inner.files.insert(id.into(), file.clone());
        inner.record_change(id.into(), false, Some(file));
    }

    pub fn seed_folder(&self, id: &str, parent_id: &str, name: &str, can_edit: bool) {
        let mut inner = self.inner.lock().unwrap();
        let now = Utc::now();
        let file = MockFile {
            id: id.into(),
            name: name.into(),
            mime_type: GOOGLE_FOLDER_MIME.into(),
            parents: vec![parent_id.into()],
            drive_id: None,
            content: Vec::new(),
            created_time: now,
            modified_time: now,
            md5: None,
            revision: 1,
            trashed: false,
            can_edit,
            shortcut_target_id: None,
            web_view_link: None,
            shared_with_me: false,
        };
        inner.files.insert(id.into(), file.clone());
        inner.record_change(id.into(), false, Some(file));
    }

    pub fn seed_gdoc(
        &self,
        id: &str,
        parent_id: &str,
        name: &str,
        mime_type: &str,
        web_view_link: &str,
    ) {
        let mut inner = self.inner.lock().unwrap();
        let now = Utc::now();
        let file = MockFile {
            id: id.into(),
            name: name.into(),
            mime_type: mime_type.into(),
            parents: vec![parent_id.into()],
            drive_id: None,
            content: Vec::new(),
            created_time: now,
            modified_time: now,
            md5: None,
            revision: 1,
            trashed: false,
            can_edit: false,
            shortcut_target_id: None,
            web_view_link: Some(web_view_link.into()),
            shared_with_me: false,
        };
        inner.files.insert(id.into(), file.clone());
        inner.record_change(id.into(), false, Some(file));
    }

    pub fn seed_shortcut(&self, id: &str, parent_id: &str, name: &str, target_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        let now = Utc::now();
        let file = MockFile {
            id: id.into(),
            name: name.into(),
            mime_type: GOOGLE_SHORTCUT_MIME.into(),
            parents: vec![parent_id.into()],
            drive_id: None,
            content: Vec::new(),
            created_time: now,
            modified_time: now,
            md5: None,
            revision: 1,
            trashed: false,
            can_edit: false,
            shortcut_target_id: Some(target_id.into()),
            web_view_link: None,
            shared_with_me: false,
        };
        inner.files.insert(id.into(), file.clone());
        inner.record_change(id.into(), false, Some(file));
    }

    pub fn seed_shared_drive(&self, id: &str, name: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.drives.push(MockDrive {
            id: id.into(),
            name: name.into(),
        });
    }

    pub fn seed_shared_drive_file(
        &self,
        drive_id: &str,
        id: &str,
        parent_id: &str,
        name: &str,
        bytes: Vec<u8>,
    ) {
        let mut inner = self.inner.lock().unwrap();
        let now = Utc::now();
        let md5 = format!("{:x}", md5::compute(&bytes));
        let file = MockFile {
            id: id.into(),
            name: name.into(),
            mime_type: "application/octet-stream".into(),
            parents: vec![parent_id.into()],
            drive_id: Some(drive_id.into()),
            content: bytes,
            created_time: now,
            modified_time: now,
            md5: Some(md5),
            revision: 1,
            trashed: false,
            can_edit: true,
            shortcut_target_id: None,
            web_view_link: None,
            shared_with_me: false,
        };
        inner.files.insert(id.into(), file.clone());
        inner.record_change(id.into(), false, Some(file));
    }

    pub fn seed_shared_with_me(&self, id: &str, name: &str, bytes: Vec<u8>, can_edit: bool) {
        let mut inner = self.inner.lock().unwrap();
        let now = Utc::now();
        let md5 = format!("{:x}", md5::compute(&bytes));
        let file = MockFile {
            id: id.into(),
            name: name.into(),
            mime_type: "application/octet-stream".into(),
            parents: Vec::new(),
            drive_id: None,
            content: bytes,
            created_time: now,
            modified_time: now,
            md5: Some(md5),
            revision: 1,
            trashed: false,
            can_edit,
            shortcut_target_id: None,
            web_view_link: None,
            shared_with_me: true,
        };
        inner.files.insert(id.into(), file.clone());
        inner.record_change(id.into(), false, Some(file));
    }

    pub fn mutate_remote_file(&self, id: &str, new_bytes: Vec<u8>) {
        let mut inner = self.inner.lock().unwrap();
        let md5 = format!("{:x}", md5::compute(&new_bytes));
        let snap = {
            let f = inner.files.get_mut(id).expect("missing remote file");
            f.content = new_bytes;
            f.md5 = Some(md5);
            f.revision += 1;
            f.modified_time = Utc::now();
            f.clone()
        };
        inner.record_change(id.into(), false, Some(snap));
    }

    pub fn remove_remote_file(&self, id: &str) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(f) = inner.files.get_mut(id) {
            f.trashed = true;
            f.revision += 1;
        }
        inner.record_change(id.into(), true, None);
    }

    pub fn get_file_bytes(&self, id: &str) -> Option<Vec<u8>> {
        self.inner
            .lock()
            .unwrap()
            .files
            .get(id)
            .map(|f| f.content.clone())
    }

    pub fn get_file_by_name(&self, parent_id: &str, name: &str) -> Option<MockFile> {
        self.inner
            .lock()
            .unwrap()
            .files
            .values()
            .find(|f| !f.trashed && f.name == name && f.parents.iter().any(|p| p == parent_id))
            .cloned()
    }

    pub fn all_files(&self) -> Vec<MockFile> {
        self.inner.lock().unwrap().files.values().cloned().collect()
    }

    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.inner.lock().unwrap().requests.clone()
    }

    pub fn clear_requests(&self) {
        self.inner.lock().unwrap().requests.clear();
    }
}

async fn handle_about(
    State(state): State<Arc<Mutex<MockInner>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut inner = state.lock().unwrap();
    inner.record_req(&method, &uri, &headers);
    if let Some(r) = inner.check_fault(uri.path()) {
        return r;
    }
    if let Some(r) = inner.check_auth(&headers) {
        return r;
    }
    let usage: usize = inner.files.values().map(|f| f.content.len()).sum();
    Json(json!({
        "user": { "emailAddress": inner.email },
        "storageQuota": {
            "limit": (15u64 * 1024 * 1024 * 1024).to_string(),
            "usage": usage.to_string()
        },
        "rootId": inner.root_id
    }))
    .into_response()
}

async fn handle_list_drives(
    State(state): State<Arc<Mutex<MockInner>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(q): Query<FilesQuery>,
) -> Response {
    let mut inner = state.lock().unwrap();
    inner.record_req(&method, &uri, &headers);
    if let Some(r) = inner.check_fault(uri.path()) {
        return r;
    }
    if let Some(r) = inner.check_auth(&headers) {
        return r;
    }
    let offset: usize = q
        .page_token
        .as_deref()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let page_size = inner.drives_page_size.or(q.page_size).unwrap_or(100).max(1);
    let total = inner.drives.len();
    let end = (offset + page_size).min(total);
    let page: Vec<MockDrive> = inner.drives[offset.min(total)..end].to_vec();
    let mut resp = json!({ "drives": page });
    if end < total {
        resp["nextPageToken"] = json!(end.to_string());
    }
    Json(resp).into_response()
}

async fn handle_start_page_token(
    State(state): State<Arc<Mutex<MockInner>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut inner = state.lock().unwrap();
    inner.record_req(&method, &uri, &headers);
    if let Some(r) = inner.check_fault(uri.path()) {
        return r;
    }
    if let Some(r) = inner.check_auth(&headers) {
        return r;
    }
    Json(json!({ "startPageToken": inner.next_change_token.to_string() })).into_response()
}

#[derive(Deserialize)]
struct ChangesQuery {
    #[serde(rename = "pageToken")]
    page_token: Option<String>,
    #[serde(rename = "pageSize")]
    page_size: Option<usize>,
}

async fn handle_list_changes(
    State(state): State<Arc<Mutex<MockInner>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(q): Query<ChangesQuery>,
) -> Response {
    let mut inner = state.lock().unwrap();
    inner.record_req(&method, &uri, &headers);
    if let Some(r) = inner.check_fault(uri.path()) {
        return r;
    }
    if let Some(r) = inner.check_auth(&headers) {
        return r;
    }

    let start_tok: u64 = q
        .page_token
        .as_deref()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let page_size = q.page_size.unwrap_or(100).max(1);
    let matching: Vec<MockChange> = inner
        .changes
        .iter()
        .filter(|c| c.token >= start_tok)
        .cloned()
        .collect();

    let slice_end = matching.len().min(page_size);
    let page = &matching[..slice_end];
    let changes_json: Vec<serde_json::Value> = page
        .iter()
        .map(|c| {
            let mut item = json!({
                "fileId": c.file_id,
                "removed": c.removed
            });
            if let Some(ref f) = c.file_snapshot {
                item["file"] = f.to_json();
            }
            item
        })
        .collect();

    if slice_end < matching.len() {
        let next_tok = matching[slice_end].token;
        Json(json!({
            "changes": changes_json,
            "nextPageToken": next_tok.to_string()
        }))
        .into_response()
    } else {
        Json(json!({
            "changes": changes_json,
            "newStartPageToken": inner.next_change_token.to_string()
        }))
        .into_response()
    }
}

#[derive(Deserialize)]
struct FilesQuery {
    #[serde(rename = "pageSize")]
    page_size: Option<usize>,
    #[serde(rename = "pageToken")]
    page_token: Option<String>,
}

async fn handle_list_files(
    State(state): State<Arc<Mutex<MockInner>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(q): Query<FilesQuery>,
) -> Response {
    let mut inner = state.lock().unwrap();
    inner.record_req(&method, &uri, &headers);
    if let Some(r) = inner.check_fault(uri.path()) {
        return r;
    }
    if let Some(r) = inner.check_auth(&headers) {
        return r;
    }

    let mut all: Vec<MockFile> = inner.files.values().cloned().collect();
    all.sort_by(|a, b| a.id.cmp(&b.id));
    let offset: usize = q
        .page_token
        .as_deref()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let page_size = q.page_size.unwrap_or(100).max(1);
    let end = (offset + page_size).min(all.len());
    let files_json: Vec<serde_json::Value> = all[offset.min(all.len())..end]
        .iter()
        .map(MockFile::to_json)
        .collect();

    let mut resp = json!({ "files": files_json });
    if end < all.len() {
        resp["nextPageToken"] = json!(end.to_string());
    }
    Json(resp).into_response()
}

#[derive(Deserialize)]
struct CreateFileBody {
    name: String,
    #[serde(rename = "mimeType")]
    mime_type: Option<String>,
    parents: Option<Vec<String>>,
}

async fn handle_create_file(
    State(state): State<Arc<Mutex<MockInner>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateFileBody>,
) -> Response {
    let mut inner = state.lock().unwrap();
    inner.record_req(&method, &uri, &headers);
    if let Some(r) = inner.check_fault(uri.path()) {
        return r;
    }
    if let Some(r) = inner.check_auth(&headers) {
        return r;
    }

    let id = format!("srv-{}", Uuid::new_v4().simple());
    let now = Utc::now();
    let parents = body.parents.unwrap_or_else(|| vec![inner.root_id.clone()]);
    let mime = body
        .mime_type
        .unwrap_or_else(|| "application/octet-stream".into());
    let file = MockFile {
        id: id.clone(),
        name: body.name,
        mime_type: mime,
        parents,
        drive_id: None,
        content: Vec::new(),
        created_time: now,
        modified_time: now,
        md5: Some(format!("{:x}", md5::compute(b""))),
        revision: 1,
        trashed: false,
        can_edit: true,
        shortcut_target_id: None,
        web_view_link: None,
        shared_with_me: false,
    };
    inner.files.insert(id.clone(), file.clone());
    inner.record_change(id, false, Some(file.clone()));
    (StatusCode::OK, Json(file.to_json())).into_response()
}

#[derive(Deserialize)]
struct GetFileQuery {
    alt: Option<String>,
}

async fn handle_get_file(
    State(state): State<Arc<Mutex<MockInner>>>,
    Path(id): Path<String>,
    Query(q): Query<GetFileQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (file, delay_ms) = {
        let mut inner = state.lock().unwrap();
        inner.record_req(&method, &uri, &headers);
        if let Some(r) = inner.check_fault(uri.path()) {
            return r;
        }
        if let Some(r) = inner.check_auth(&headers) {
            return r;
        }

        if id == "root" {
            let root_id = inner.root_id.clone();
            return Json(json!({
                "id": root_id,
                "name": "My Drive",
                "mimeType": GOOGLE_FOLDER_MIME
            }))
            .into_response();
        }

        let Some(file) = inner.files.get(&id).cloned() else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"code": 404, "message": "file not found"}})),
            )
                .into_response();
        };

        (file, inner.range_delay_ms)
    };

    if q.alt.as_deref() == Some("media") {
        if delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
        let total = file.content.len() as u64;
        if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
            if let Some((start, end_opt)) = parse_http_range(range_hdr) {
                if total == 0 || start >= total {
                    return (
                        StatusCode::RANGE_NOT_SATISFIABLE,
                        [(header::CONTENT_RANGE, format!("bytes */{total}"))],
                    )
                        .into_response();
                }
                let end = end_opt.unwrap_or(total - 1).min(total - 1);
                let slice = file.content[start as usize..=end as usize].to_vec();
                return (
                    StatusCode::PARTIAL_CONTENT,
                    [
                        (
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{total}"),
                        ),
                        (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                    ],
                    slice,
                )
                    .into_response();
            }
        }
        return (StatusCode::OK, file.content).into_response();
    }

    Json(file.to_json()).into_response()
}

fn parse_http_range(header_val: &str) -> Option<(u64, Option<u64>)> {
    let spec = header_val.strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    let start: u64 = start_s.parse().ok()?;
    let end = if end_s.is_empty() {
        None
    } else {
        Some(end_s.parse().ok()?)
    };
    Some((start, end))
}

#[derive(Deserialize)]
struct PatchFileQuery {
    #[serde(rename = "addParents")]
    add_parents: Option<String>,
    #[serde(rename = "removeParents")]
    remove_parents: Option<String>,
}

#[derive(Deserialize)]
struct PatchFileBody {
    name: Option<String>,
    trashed: Option<bool>,
    #[serde(rename = "modifiedTime")]
    modified_time: Option<String>,
}

async fn handle_patch_file(
    State(state): State<Arc<Mutex<MockInner>>>,
    Path(id): Path<String>,
    Query(q): Query<PatchFileQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<PatchFileBody>,
) -> Response {
    let mut inner = state.lock().unwrap();
    inner.record_req(&method, &uri, &headers);
    if let Some(r) = inner.check_fault(uri.path()) {
        return r;
    }
    if let Some(r) = inner.check_auth(&headers) {
        return r;
    }

    let snap = {
        let Some(f) = inner.files.get_mut(&id) else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"code": 404, "message": "not found"}})),
            )
                .into_response();
        };
        if let Some(name) = body.name {
            f.name = name;
        }
        if let Some(trashed) = body.trashed {
            f.trashed = trashed;
        }
        if let Some(ref rem) = q.remove_parents {
            for p in rem.split(',') {
                f.parents.retain(|existing| existing != p);
            }
        }
        if let Some(ref add) = q.add_parents {
            for p in add.split(',') {
                if !p.is_empty() && !f.parents.iter().any(|x| x == p) {
                    f.parents.push(p.to_string());
                }
            }
        }
        f.revision += 1;
        f.modified_time = body
            .modified_time
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);
        f.clone()
    };
    inner.record_change(id, snap.trashed, Some(snap.clone()));
    Json(snap.to_json()).into_response()
}

#[derive(Deserialize)]
struct StartUploadBody {
    name: Option<String>,
    #[serde(rename = "mimeType")]
    mime_type: Option<String>,
    parents: Option<Vec<String>>,
    #[serde(rename = "modifiedTime")]
    modified_time: Option<String>,
}

async fn handle_start_upload_new(
    State(state): State<Arc<Mutex<MockInner>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<StartUploadBody>,
) -> Response {
    start_upload_session(state, None, method, uri, headers, body)
}

async fn handle_start_upload_update(
    State(state): State<Arc<Mutex<MockInner>>>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<StartUploadBody>,
) -> Response {
    start_upload_session(state, Some(id), method, uri, headers, body)
}

fn start_upload_session(
    state: Arc<Mutex<MockInner>>,
    target_id: Option<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: StartUploadBody,
) -> Response {
    let mut inner = state.lock().unwrap();
    inner.record_req(&method, &uri, &headers);
    if let Some(r) = inner.check_fault(uri.path()) {
        return r;
    }
    if let Some(r) = inner.check_auth(&headers) {
        return r;
    }

    let total_size = headers
        .get("x-upload-content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    let parent_id = body
        .parents
        .and_then(|p| p.into_iter().next())
        .unwrap_or_else(|| inner.root_id.clone());

    let sid = Uuid::new_v4().simple().to_string();
    inner.sessions.insert(
        sid.clone(),
        UploadSessionState {
            target_id,
            parent_id,
            name: body.name.unwrap_or_else(|| "uploaded".into()),
            mime_type: body
                .mime_type
                .unwrap_or_else(|| "application/octet-stream".into()),
            total_size,
            modified_time: body
                .modified_time
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc)),
            buf: Vec::new(),
        },
    );

    let location = format!("{}/upload/session/{sid}", inner.base_url);
    (StatusCode::OK, [(header::LOCATION, location)]).into_response()
}

async fn handle_upload_chunk(
    State(state): State<Arc<Mutex<MockInner>>>,
    Path(sid): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut inner = state.lock().unwrap();
    inner.record_req(&method, &uri, &headers);
    if let Some(r) = inner.check_fault(uri.path()) {
        return r;
    }
    if let Some(r) = inner.check_auth(&headers) {
        return r;
    }

    let content_range = headers
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    // Status / offset query: `bytes */<total>`
    if let Some(total_s) = content_range.strip_prefix("bytes */") {
        let total: Option<u64> = if total_s == "*" {
            None
        } else {
            total_s.parse().ok()
        };
        let Some(sess) = inner.sessions.get(&sid) else {
            return (StatusCode::NOT_FOUND, "missing session").into_response();
        };
        let received = sess.buf.len() as u64;
        if total == Some(0) && received == 0 {
            return commit_upload_session(&mut inner, &sid);
        }
        if received > 0 {
            return (
                StatusCode::PERMANENT_REDIRECT,
                [(header::RANGE, format!("bytes=0-{}", received - 1))],
            )
                .into_response();
        }
        return StatusCode::PERMANENT_REDIRECT.into_response();
    }

    // Drop fault after N upload data chunks to exercise resumable recovery.
    if let Some(limit) = inner.upload_drop_after_chunks {
        if inner.upload_chunks_seen >= limit {
            inner.upload_drop_after_chunks = None;
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": {"code": 503, "message": "simulated mid-upload drop"}})),
            )
                .into_response();
        }
        inner.upload_chunks_seen += 1;
    }

    let Some((start, end, total)) = parse_content_range(content_range) else {
        return (StatusCode::BAD_REQUEST, "invalid Content-Range").into_response();
    };

    {
        let Some(sess) = inner.sessions.get_mut(&sid) else {
            return (StatusCode::NOT_FOUND, "missing session").into_response();
        };
        let received = sess.buf.len() as u64;
        if start != received {
            let mut resp = StatusCode::PERMANENT_REDIRECT.into_response();
            if received > 0 {
                if let Ok(hv) = HeaderValue::from_str(&format!("bytes=0-{}", received - 1)) {
                    resp.headers_mut().insert(header::RANGE, hv);
                }
            }
            return resp;
        }
        if body.len() as u64 != (end - start + 1) {
            return (StatusCode::BAD_REQUEST, "chunk length mismatch").into_response();
        }
        sess.buf.extend_from_slice(&body);
        sess.total_size = Some(total);
        if (sess.buf.len() as u64) < total {
            let end_idx = sess.buf.len() as u64 - 1;
            return (
                StatusCode::PERMANENT_REDIRECT,
                [(header::RANGE, format!("bytes=0-{end_idx}"))],
            )
                .into_response();
        }
    }

    commit_upload_session(&mut inner, &sid)
}

fn parse_content_range(s: &str) -> Option<(u64, u64, u64)> {
    let spec = s.strip_prefix("bytes ")?;
    let (range_part, total_part) = spec.split_once('/')?;
    let (start_s, end_s) = range_part.split_once('-')?;
    Some((start_s.parse().ok()?, end_s.parse().ok()?, total_part.parse().ok()?))
}

fn commit_upload_session(inner: &mut MockInner, sid: &str) -> Response {
    let sess = inner.sessions.remove(sid).expect("session must exist");
    let now = sess.modified_time.unwrap_or_else(Utc::now);
    let md5 = format!("{:x}", md5::compute(&sess.buf));

    let file = if let Some(target_id) = sess.target_id {
        let f = if let Some(existing) = inner.files.get_mut(&target_id) {
            existing.content = sess.buf;
            existing.md5 = Some(md5);
            existing.revision += 1;
            existing.modified_time = now;
            existing.clone()
        } else {
            return (StatusCode::NOT_FOUND, "target file missing").into_response();
        };
        inner.record_change(f.id.clone(), false, Some(f.clone()));
        f
    } else {
        let id = format!("srv-{}", Uuid::new_v4().simple());
        let f = MockFile {
            id: id.clone(),
            name: sess.name,
            mime_type: sess.mime_type,
            parents: vec![sess.parent_id],
            drive_id: None,
            content: sess.buf,
            created_time: now,
            modified_time: now,
            md5: Some(md5),
            revision: 1,
            trashed: false,
            can_edit: true,
            shortcut_target_id: None,
            web_view_link: None,
            shared_with_me: false,
        };
        inner.files.insert(id.clone(), f.clone());
        inner.record_change(id, false, Some(f.clone()));
        f
    };

    (StatusCode::OK, Json(file.to_json())).into_response()
}

async fn handle_oauth_token(
    State(state): State<Arc<Mutex<MockInner>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut inner = state.lock().unwrap();
    inner.record_req(&method, &uri, &headers);
    let access_token = inner.next_refreshed_token.clone();
    if inner.required_bearer.is_some() {
        inner.required_bearer = Some(access_token.clone());
    }
    Json(json!({
        "access_token": access_token,
        "refresh_token": "mock-refresh-token",
        "expires_in": 3600,
        "token_type": "Bearer"
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_range_headers() {
        assert_eq!(parse_http_range("bytes=0-1023"), Some((0, Some(1023))));
        assert_eq!(parse_http_range("bytes=512-"), Some((512, None)));
        assert_eq!(parse_http_range("items=0-5"), None);
    }

    #[test]
    fn parses_content_range_headers() {
        assert_eq!(parse_content_range("bytes 0-99/200"), Some((0, 99, 200)));
        assert_eq!(parse_content_range("bytes */200"), None);
    }

    #[tokio::test]
    async fn server_seeds_and_exposes_state() {
        let srv = MockGDriveServer::start().await;
        let root = srv.root_id();
        srv.seed_file("f1", &root, "hello.txt", b"hello world".to_vec(), true);
        assert_eq!(srv.get_file_bytes("f1").unwrap(), b"hello world");
        srv.mutate_remote_file("f1", b"updated".to_vec());
        assert_eq!(srv.get_file_bytes("f1").unwrap(), b"updated");
        assert_eq!(srv.get_file_by_name(&root, "hello.txt").unwrap().revision, 2);
    }
}
