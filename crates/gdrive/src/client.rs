use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, LOCATION, RANGE, RETRY_AFTER};
use reqwest::{Method, Response, StatusCode};
use serde_json::json;

use driveway_core::config::DEFAULT_API_BASE_URL;
use driveway_core::error::{CoreError, CoreResult};
use driveway_core::gdoc::GOOGLE_FOLDER_MIME;
use driveway_core::model::{
    AccountInfo, ChangeEvent, ChangeListPage, FileListPage, RemoteNode, ResumableUploadInit,
    SharedDrive, UploadChunkResult, UploadSession,
};

use crate::oauth::TokenManager;
use crate::retry::RetryPolicy;
use crate::types::{
    AboutResponse, ChangesResponse, DriveFile, DrivesResponse, FileListResponse,
    StartPageTokenResponse, DRIVE_FILE_FIELDS,
};

pub fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "::1" | "[::1]"))
}

pub fn build_http_client_for_url(base_url: &str) -> CoreResult<reqwest::Client> {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(120));
    if is_loopback_url(base_url) {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| CoreError::Other(format!("failed building HTTP client: {e}")))
}

pub fn build_http_client() -> CoreResult<reqwest::Client> {
    build_http_client_for_url(DEFAULT_API_BASE_URL)
}

pub struct GDriveClient {
    http: reqwest::Client,
    api_base_url: String,
    tokens: Arc<TokenManager>,
    retry: RetryPolicy,
}

impl GDriveClient {
    pub fn new(
        http: reqwest::Client,
        api_base_url: String,
        tokens: Arc<TokenManager>,
        retry: RetryPolicy,
    ) -> Self {
        Self {
            http,
            api_base_url: api_base_url.trim_end_matches('/').to_string(),
            tokens,
            retry,
        }
    }

    async fn send_authed<F>(&self, build: F) -> CoreResult<Response>
    where
        F: Fn(&reqwest::Client, &str) -> reqwest::RequestBuilder,
    {
        self.retry
            .run(|| async {
                let token = self.tokens.access_token().await?;
                let resp = build(&self.http, &token).send().await.map_err(map_reqwest_err)?;
                if resp.status() == StatusCode::UNAUTHORIZED {
                    let refreshed = self.tokens.force_refresh(&token).await?;
                    let retry_resp = build(&self.http, &refreshed)
                        .send()
                        .await
                        .map_err(map_reqwest_err)?;
                    return check_status_or_return(retry_resp).await;
                }
                check_status_or_return(resp).await
            })
            .await
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.api_base_url)
    }
}

fn map_reqwest_err(e: reqwest::Error) -> CoreError {
    if e.is_connect() || e.is_timeout() || e.is_request() {
        CoreError::Offline(format!("network error: {e}"))
    } else {
        CoreError::Api(format!("http error: {e}"))
    }
}

fn parse_retry_after(resp: &Response) -> Option<Duration> {
    resp.headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .map(Duration::from_secs)
}

async fn check_status_or_return(resp: Response) -> CoreResult<Response> {
    let status = resp.status();
    if status.is_success() || status == StatusCode::PERMANENT_REDIRECT {
        return Ok(resp);
    }
    let retry_after = parse_retry_after(&resp);
    let body = resp.text().await.unwrap_or_default();

    Err(match status {
        StatusCode::NOT_FOUND => CoreError::NotFound(body),
        StatusCode::UNAUTHORIZED => CoreError::AuthRequired(body),
        StatusCode::FORBIDDEN => {
            if body.contains("rateLimitExceeded") || body.contains("userRateLimitExceeded") {
                CoreError::RateLimited {
                    retry_after,
                    message: body,
                }
            } else {
                CoreError::PermissionDenied(body)
            }
        }
        StatusCode::TOO_MANY_REQUESTS => CoreError::RateLimited {
            retry_after,
            message: body,
        },
        StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED => CoreError::Conflict(body),
        StatusCode::BAD_GATEWAY
        | StatusCode::SERVICE_UNAVAILABLE
        | StatusCode::GATEWAY_TIMEOUT
        | StatusCode::INTERNAL_SERVER_ERROR => CoreError::Offline(format!("{status}: {body}")),
        _ => CoreError::Api(format!("unexpected status {status}: {body}")),
    })
}

fn parse_range_header_end(resp: &Response) -> u64 {
    let Some(val) = resp.headers().get(RANGE).and_then(|v| v.to_str().ok()) else {
        return 0;
    };
    let Some(spec) = val.strip_prefix("bytes=") else {
        return 0;
    };
    let Some((_, end_s)) = spec.split_once('-') else {
        return 0;
    };
    end_s.parse::<u64>().map(|e| e + 1).unwrap_or(0)
}

impl GDriveClient {
    pub async fn get_about(&self) -> CoreResult<AccountInfo> {
        let url = self.url("/drive/v3/about");
        let resp = self
            .send_authed(|http, tok| {
                http.get(&url)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .query(&[("fields", "user(emailAddress),storageQuota(limit,usage),rootId")])
            })
            .await?;
        let parsed: AboutResponse = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("about decode: {e}")))?;

        let root_remote_id = match parsed.root_id {
            Some(id) => id,
            None => {
                // Real Google Drive API resolves `root` alias via GET /files/root?fields=id
                let root_url = self.url("/drive/v3/files/root");
                let root_resp = self
                    .send_authed(|http, tok| {
                        http.get(&root_url)
                            .header(AUTHORIZATION, format!("Bearer {tok}"))
                            .query(&[("fields", "id")])
                    })
                    .await?;
                let rf: serde_json::Value = root_resp
                    .json()
                    .await
                    .map_err(|e| CoreError::Api(format!("root id decode: {e}")))?;
                rf.get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("root")
                    .to_string()
            }
        };

        let quota = parsed.storage_quota;
        Ok(AccountInfo {
            email: parsed
                .user
                .and_then(|u| u.email_address)
                .unwrap_or_default(),
            root_remote_id,
            quota_limit: quota
                .as_ref()
                .and_then(|q| q.limit.as_deref())
                .and_then(|s| s.parse::<u64>().ok()),
            quota_usage: quota
                .as_ref()
                .and_then(|q| q.usage.as_deref())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0),
        })
    }

    pub async fn list_shared_drives(&self) -> CoreResult<Vec<SharedDrive>> {
        let url = self.url("/drive/v3/drives");
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let tok_owned = page_token.clone();
            let resp = self
                .send_authed(|http, tok| {
                    let mut req = http
                        .get(&url)
                        .header(AUTHORIZATION, format!("Bearer {tok}"))
                        .query(&[("pageSize", "100")]);
                    if let Some(ref pt) = tok_owned {
                        req = req.query(&[("pageToken", pt.as_str())]);
                    }
                    req
                })
                .await?;
            let parsed: DrivesResponse = resp
                .json()
                .await
                .map_err(|e| CoreError::Api(format!("drives decode: {e}")))?;
            all.extend(parsed.drives.into_iter().map(Into::into));
            page_token = parsed.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        Ok(all)
    }

    pub async fn fetch_start_page_token(&self) -> CoreResult<String> {
        let url = self.url("/drive/v3/changes/startPageToken");
        let resp = self
            .send_authed(|http, tok| {
                http.get(&url)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .query(&[("supportsAllDrives", "true")])
            })
            .await?;
        let parsed: StartPageTokenResponse = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("startPageToken decode: {e}")))?;
        Ok(parsed.start_page_token)
    }

    pub async fn list_all_files(&self, page_token: Option<&str>) -> CoreResult<FileListPage> {
        let url = self.url("/drive/v3/files");
        let fields = format!("nextPageToken,files({DRIVE_FILE_FIELDS})");
        let tok_owned = page_token.map(str::to_string);
        let resp = self
            .send_authed(|http, tok| {
                let mut req = http
                    .get(&url)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .query(&[
                        ("pageSize", "1000"),
                        ("corpora", "allDrives"),
                        ("supportsAllDrives", "true"),
                        ("includeItemsFromAllDrives", "true"),
                        ("q", "trashed = false"),
                        ("fields", fields.as_str()),
                    ]);
                if let Some(ref pt) = tok_owned {
                    req = req.query(&[("pageToken", pt.as_str())]);
                }
                req
            })
            .await?;
        let parsed: FileListResponse = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("files list decode: {e}")))?;
        Ok(FileListPage {
            files: parsed.files.into_iter().map(Into::into).collect(),
            next_page_token: parsed.next_page_token,
        })
    }

    pub async fn list_changes(&self, page_token: &str) -> CoreResult<ChangeListPage> {
        let url = self.url("/drive/v3/changes");
        let fields = format!("nextPageToken,newStartPageToken,changes(fileId,removed,file({DRIVE_FILE_FIELDS}))");
        let resp = self
            .send_authed(|http, tok| {
                http.get(&url)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .query(&[
                        ("pageToken", page_token),
                        ("pageSize", "1000"),
                        ("corpora", "allDrives"),
                        ("supportsAllDrives", "true"),
                        ("includeItemsFromAllDrives", "true"),
                        ("fields", fields.as_str()),
                    ])
            })
            .await?;
        let parsed: ChangesResponse = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("changes decode: {e}")))?;
        let changes = parsed
            .changes
            .into_iter()
            .map(|c| {
                if c.removed {
                    ChangeEvent::Remove { remote_id: c.file_id }
                } else if let Some(file) = c.file {
                    if file.trashed {
                        ChangeEvent::Remove { remote_id: file.id }
                    } else {
                        ChangeEvent::Upsert(file.into())
                    }
                } else {
                    ChangeEvent::Remove { remote_id: c.file_id }
                }
            })
            .collect();
        Ok(ChangeListPage {
            changes,
            next_page_token: parsed.next_page_token,
            new_start_page_token: parsed.new_start_page_token,
        })
    }

    pub async fn get_metadata(&self, remote_id: &str) -> CoreResult<RemoteNode> {
        let url = self.url(&format!("/drive/v3/files/{remote_id}"));
        let resp = self
            .send_authed(|http, tok| {
                http.get(&url)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .query(&[
                        ("supportsAllDrives", "true"),
                        ("fields", DRIVE_FILE_FIELDS),
                    ])
            })
            .await?;
        let file: DriveFile = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("metadata decode: {e}")))?;
        Ok(file.into())
    }

    pub async fn get_range(&self, remote_id: &str, start: u64, end_inclusive: u64) -> CoreResult<Bytes> {
        let url = self.url(&format!("/drive/v3/files/{remote_id}"));
        let range_hdr = format!("bytes={start}-{end_inclusive}");
        let resp = self
            .send_authed(|http, tok| {
                http.get(&url)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .header(RANGE, &range_hdr)
                    .query(&[("alt", "media"), ("supportsAllDrives", "true")])
            })
            .await?;
        resp.bytes()
            .await
            .map_err(|e| CoreError::Offline(format!("range read error: {e}")))
    }

    pub async fn create_folder(&self, parent_remote_id: &str, name: &str) -> CoreResult<RemoteNode> {
        let url = self.url("/drive/v3/files");
        let body = json!({
            "name": name,
            "mimeType": GOOGLE_FOLDER_MIME,
            "parents": [parent_remote_id]
        });
        let resp = self
            .send_authed(|http, tok| {
                http.post(&url)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .query(&[
                        ("supportsAllDrives", "true"),
                        ("fields", DRIVE_FILE_FIELDS),
                    ])
                    .json(&body)
            })
            .await?;
        let file: DriveFile = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("create_folder decode: {e}")))?;
        Ok(file.into())
    }

    pub async fn start_resumable_upload(&self, init: &ResumableUploadInit) -> CoreResult<UploadSession> {
        let mut body_map = serde_json::Map::new();
        body_map.insert("name".into(), json!(init.name));
        if let Some(epoch) = init.modified_time {
            if let Some(dt) = chrono::DateTime::from_timestamp(epoch, 0) {
                body_map.insert("modifiedTime".into(), json!(dt.to_rfc3339()));
            }
        }
        let (method, url) = if let Some(ref remote_id) = init.remote_id {
            (
                Method::PATCH,
                self.url(&format!("/upload/drive/v3/files/{remote_id}")),
            )
        } else {
            body_map.insert("mimeType".into(), json!(init.mime_type));
            body_map.insert("parents".into(), json!([init.parent_remote_id]));
            (Method::POST, self.url("/upload/drive/v3/files"))
        };
        let body = serde_json::Value::Object(body_map);

        let resp = self
            .send_authed(|http, tok| {
                http.request(method.clone(), &url)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .header("X-Upload-Content-Type", &init.mime_type)
                    .header("X-Upload-Content-Length", init.total_size.to_string())
                    .query(&[
                        ("uploadType", "resumable"),
                        ("supportsAllDrives", "true"),
                        ("fields", DRIVE_FILE_FIELDS),
                    ])
                    .json(&body)
            })
            .await?;

        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| CoreError::Api("missing Location header on resumable init".into()))?;
        Ok(UploadSession {
            upload_uri: location.to_string(),
        })
    }

    pub async fn upload_chunk(
        &self,
        session: &UploadSession,
        offset: u64,
        total_size: u64,
        chunk: Bytes,
    ) -> CoreResult<UploadChunkResult> {
        let end = offset + chunk.len() as u64 - 1;
        let content_range = format!("bytes {offset}-{end}/{total_size}");
        let chunk_len = chunk.len();
        let token = self.tokens.access_token().await?;
        let resp = self
            .http
            .put(&session.upload_uri)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_LENGTH, chunk_len.to_string())
            .header(CONTENT_RANGE, &content_range)
            .body(chunk.clone())
            .send()
            .await
            .map_err(map_reqwest_err)?;

        let resp = if resp.status() == StatusCode::UNAUTHORIZED {
            let refreshed = self.tokens.force_refresh(&token).await?;
            let retry_resp = self
                .http
                .put(&session.upload_uri)
                .header(AUTHORIZATION, format!("Bearer {refreshed}"))
                .header(CONTENT_TYPE, "application/octet-stream")
                .header(CONTENT_LENGTH, chunk_len.to_string())
                .header(CONTENT_RANGE, &content_range)
                .body(chunk)
                .send()
                .await
                .map_err(map_reqwest_err)?;
            check_status_or_return(retry_resp).await?
        } else {
            check_status_or_return(resp).await?
        };
        if resp.status() == StatusCode::PERMANENT_REDIRECT {
            return Ok(UploadChunkResult::InProgress {
                next_offset: parse_range_header_end(&resp),
            });
        }
        let file: DriveFile = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("upload complete decode: {e}")))?;
        Ok(UploadChunkResult::Complete(file.into()))
    }

    pub async fn query_upload_offset(
        &self,
        session: &UploadSession,
        total_size: u64,
    ) -> CoreResult<UploadChunkResult> {
        let content_range = format!("bytes */{total_size}");
        let resp = self
            .send_authed(|http, tok| {
                http.put(&session.upload_uri)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .header(CONTENT_LENGTH, "0")
                    .header(CONTENT_RANGE, &content_range)
            })
            .await?;
        if resp.status() == StatusCode::PERMANENT_REDIRECT {
            return Ok(UploadChunkResult::InProgress {
                next_offset: parse_range_header_end(&resp),
            });
        }
        let file: DriveFile = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("upload offset decode: {e}")))?;
        Ok(UploadChunkResult::Complete(file.into()))
    }

    pub async fn rename_or_move(
        &self,
        remote_id: &str,
        new_name: Option<&str>,
        old_parent_remote_id: Option<&str>,
        new_parent_remote_id: Option<&str>,
    ) -> CoreResult<RemoteNode> {
        let url = self.url(&format!("/drive/v3/files/{remote_id}"));
        let mut body = serde_json::Map::new();
        if let Some(name) = new_name {
            body.insert("name".into(), json!(name));
        }
        let add = new_parent_remote_id.map(str::to_string);
        let rem = old_parent_remote_id.map(str::to_string);
        let body_val = serde_json::Value::Object(body);
        let resp = self
            .send_authed(|http, tok| {
                let mut req = http
                    .patch(&url)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .query(&[
                        ("supportsAllDrives", "true"),
                        ("fields", DRIVE_FILE_FIELDS),
                    ])
                    .json(&body_val);
                if let (Some(ref a), Some(ref r)) = (&add, &rem) {
                    if a != r {
                        req = req.query(&[("addParents", a.as_str()), ("removeParents", r.as_str())]);
                    }
                }
                req
            })
            .await?;
        let file: DriveFile = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("rename_or_move decode: {e}")))?;
        Ok(file.into())
    }

    pub async fn update_mtime(&self, remote_id: &str, mtime_epoch: i64) -> CoreResult<RemoteNode> {
        let url = self.url(&format!("/drive/v3/files/{remote_id}"));
        let dt = chrono::DateTime::from_timestamp(mtime_epoch, 0)
            .ok_or_else(|| CoreError::InvalidConfig(format!("invalid mtime epoch: {mtime_epoch}")))?;
        let body = json!({ "modifiedTime": dt.to_rfc3339() });
        let resp = self
            .send_authed(|http, tok| {
                http.patch(&url)
                    .header(AUTHORIZATION, format!("Bearer {tok}"))
                    .query(&[
                        ("supportsAllDrives", "true"),
                        ("fields", DRIVE_FILE_FIELDS),
                    ])
                    .json(&body)
            })
            .await?;
        let file: DriveFile = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("update_mtime decode: {e}")))?;
        Ok(file.into())
    }

    pub async fn trash_file(&self, remote_id: &str) -> CoreResult<()> {
        let url = self.url(&format!("/drive/v3/files/{remote_id}"));
        let body = json!({ "trashed": true });
        self.send_authed(|http, tok| {
            http.patch(&url)
                .header(AUTHORIZATION, format!("Bearer {tok}"))
                .query(&[("supportsAllDrives", "true")])
                .json(&body)
        })
        .await?;
        Ok(())
    }
}
