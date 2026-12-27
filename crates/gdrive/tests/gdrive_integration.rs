use std::sync::Arc;

use bytes::Bytes;
use chrono::Utc;
use drivevfs_core::credentials::{CredentialStore, MemoryCredentialStore};
use drivevfs_core::gdoc::GOOGLE_DOC_MIME;
use drivevfs_core::model::{
    ChangeEvent, NodeKind, OAuthTokens, ResumableUploadInit, UploadChunkResult,
};
use drivevfs_gdrive::{
    build_http_client_for_url, run_pkce_loopback_login_with_options, GDriveClient, RetryPolicy,
    TokenManager,
};
use drivevfs_mock_gdrive::MockGDriveServer;

async fn setup_client(srv: &MockGDriveServer) -> (GDriveClient, Arc<MemoryCredentialStore>) {
    let creds = Arc::new(MemoryCredentialStore::new());
    creds
        .save_tokens(
            "acc1",
            &OAuthTokens {
                access_token: "initial-token".into(),
                refresh_token: "refresh-tok".into(),
                expires_at: Utc::now().timestamp() + 3600,
            },
        )
        .await
        .unwrap();
    let http = build_http_client_for_url(&srv.base_url()).unwrap();
    let tokens = Arc::new(TokenManager::new(
        http.clone(),
        srv.base_url(),
        "cid".into(),
        None,
        "acc1".into(),
        creds.clone(),
    ));
    let client = GDriveClient::new(http, srv.base_url(), tokens, RetryPolicy::fast_for_tests());
    (client, creds)
}

#[tokio::test]
async fn full_listing_changes_and_special_node_types() {
    let srv = MockGDriveServer::start().await;
    let root = srv.root_id();
    srv.seed_shared_drive("drive-1", "Team Engineering");
    srv.seed_file("f1", &root, "data.bin", b"0123456789abcdef".to_vec(), true);
    srv.seed_gdoc("g1", &root, "Spec", GOOGLE_DOC_MIME, "https://docs.google.com/d/g1");
    srv.seed_shortcut("s1", &root, "link-to-f1", "f1");
    srv.seed_shared_with_me("swm1", "shared.txt", b"hi".to_vec(), false);

    let (client, _) = setup_client(&srv).await;
    let about = client.get_about().await.unwrap();
    assert_eq!(about.root_remote_id, root);

    let drives = client.list_shared_drives().await.unwrap();
    assert_eq!(drives.len(), 1);
    assert_eq!(drives[0].name, "Team Engineering");

    let token = client.fetch_start_page_token().await.unwrap();
    let page = client.list_all_files(None).await.unwrap();
    assert_eq!(page.files.len(), 4);

    let gdoc = page.files.iter().find(|f| f.remote_id == "g1").unwrap();
    assert_eq!(gdoc.kind, NodeKind::GoogleDocStub);
    let sc = page.files.iter().find(|f| f.remote_id == "s1").unwrap();
    assert_eq!(sc.kind, NodeKind::Shortcut);
    assert_eq!(sc.target_remote_id.as_deref(), Some("f1"));
    let swm = page.files.iter().find(|f| f.remote_id == "swm1").unwrap();
    assert!(swm.shared_with_me);
    assert!(!swm.can_edit);

    // Range GET
    let slice = client.get_range("f1", 4, 9).await.unwrap();
    assert_eq!(slice.as_ref(), b"456789");

    // Changes tracking
    srv.mutate_remote_file("f1", b"changed!".to_vec());
    srv.remove_remote_file("swm1");
    let chg = client.list_changes(&token).await.unwrap();
    assert_eq!(chg.changes.len(), 2);
    assert!(matches!(&chg.changes[0], ChangeEvent::Upsert(n) if n.remote_id == "f1"));
    assert!(matches!(&chg.changes[1], ChangeEvent::Remove { remote_id } if remote_id == "swm1"));
    assert!(chg.new_start_page_token.is_some());
}

#[tokio::test]
async fn resumable_upload_recovers_after_mid_upload_drop() {
    let srv = MockGDriveServer::start().await;
    let root = srv.root_id();
    let (client, _) = setup_client(&srv).await;

    let payload = b"AAAABBBBCCCC".to_vec(); // 12 bytes in 4-byte chunks
    let sess = client
        .start_resumable_upload(&ResumableUploadInit {
            remote_id: None,
            parent_remote_id: root.clone(),
            name: "resumed.bin".into(),
            mime_type: "application/octet-stream".into(),
            total_size: payload.len() as u64,
            modified_time: None,
        })
        .await
        .unwrap();

    // First chunk succeeds; second chunk drops with 503
    srv.inject_upload_drop_after_chunks(1);
    let r1 = client
        .upload_chunk(&sess, 0, 12, Bytes::copy_from_slice(&payload[0..4]))
        .await
        .unwrap();
    assert!(matches!(r1, UploadChunkResult::InProgress { next_offset: 4 }));

    let r2_err = client
        .upload_chunk(&sess, 4, 12, Bytes::copy_from_slice(&payload[4..8]))
        .await;
    assert!(r2_err.is_err());

    // Recover using 308 offset query
    let off = client.query_upload_offset(&sess, 12).await.unwrap();
    assert!(matches!(off, UploadChunkResult::InProgress { next_offset: 4 }));

    let r2 = client
        .upload_chunk(&sess, 4, 12, Bytes::copy_from_slice(&payload[4..8]))
        .await
        .unwrap();
    assert!(matches!(r2, UploadChunkResult::InProgress { next_offset: 8 }));

    let r3 = client
        .upload_chunk(&sess, 8, 12, Bytes::copy_from_slice(&payload[8..12]))
        .await
        .unwrap();
    let UploadChunkResult::Complete(remote) = r3 else {
        panic!("expected Complete");
    };
    assert_eq!(srv.get_file_bytes(&remote.remote_id).unwrap(), payload);
    assert_eq!(
        remote.md5.as_deref(),
        Some(format!("{:x}", md5::compute(&payload)).as_str())
    );
}

#[tokio::test]
async fn retries_on_429_and_refreshes_on_401() {
    let srv = MockGDriveServer::start().await;
    srv.set_required_bearer(Some("valid-after-refresh"));
    srv.set_refreshed_token("valid-after-refresh");
    srv.inject_status_on_next("/drive/v3/about", 429, Some(0), 2);

    let (client, creds) = setup_client(&srv).await;
    let about = client.get_about().await.unwrap();
    assert_eq!(about.root_remote_id, srv.root_id());

    let updated = creds.load_tokens("acc1").await.unwrap().unwrap();
    assert_eq!(updated.access_token, "valid-after-refresh");
}

#[tokio::test]
async fn paginates_shared_drives_and_preserves_modified_time() {
    let srv = MockGDriveServer::start().await;
    let root = srv.root_id();
    for i in 1..=5 {
        srv.seed_shared_drive(&format!("d-{i}"), &format!("Drive {i}"));
    }
    srv.set_drives_page_size(2);

    let (client, _) = setup_client(&srv).await;
    let drives = client.list_shared_drives().await.unwrap();
    assert_eq!(drives.len(), 5);
    assert_eq!(drives[4].name, "Drive 5");

    let target_mtime = 1_700_000_000i64;
    let payload = b"hello mtime!".to_vec();
    let sess = client
        .start_resumable_upload(&ResumableUploadInit {
            remote_id: None,
            parent_remote_id: root,
            name: "dated.txt".into(),
            mime_type: "text/plain".into(),
            total_size: payload.len() as u64,
            modified_time: Some(target_mtime),
        })
        .await
        .unwrap();
    let res = client
        .upload_chunk(&sess, 0, payload.len() as u64, Bytes::from(payload))
        .await
        .unwrap();
    let UploadChunkResult::Complete(node) = res else {
        panic!("expected Complete");
    };
    assert_eq!(node.mtime, target_mtime);

    let updated_mtime = 1_710_000_000i64;
    let patched = client.update_mtime(&node.remote_id, updated_mtime).await.unwrap();
    assert_eq!(patched.mtime, updated_mtime);
}

#[tokio::test]
async fn upload_chunk_refreshes_expired_token_inline() {
    let srv = MockGDriveServer::start().await;
    let root = srv.root_id();
    let (client, creds) = setup_client(&srv).await;

    let payload = b"AAAABBBB".to_vec();
    let sess = client
        .start_resumable_upload(&ResumableUploadInit {
            remote_id: None,
            parent_remote_id: root,
            name: "refresh-mid.bin".into(),
            mime_type: "application/octet-stream".into(),
            total_size: payload.len() as u64,
            modified_time: None,
        })
        .await
        .unwrap();

    let r1 = client
        .upload_chunk(&sess, 0, 8, Bytes::copy_from_slice(&payload[0..4]))
        .await
        .unwrap();
    assert!(matches!(r1, UploadChunkResult::InProgress { next_offset: 4 }));

    // Expire bearer before chunk 2; upload_chunk must refresh inline and complete.
    srv.set_required_bearer(Some("fresh-chunk-token"));
    srv.set_refreshed_token("fresh-chunk-token");
    let r2 = client
        .upload_chunk(&sess, 4, 8, Bytes::copy_from_slice(&payload[4..8]))
        .await
        .unwrap();
    assert!(matches!(r2, UploadChunkResult::Complete(_)));
    let stored = creds.load_tokens("acc1").await.unwrap().unwrap();
    assert_eq!(stored.access_token, "fresh-chunk-token");
}

#[tokio::test]
async fn oauth_loopback_ignores_favicon_and_preconnect() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    let srv = MockGDriveServer::start().await;
    let http = build_http_client_for_url(&srv.base_url()).unwrap();
    let creds = Arc::new(MemoryCredentialStore::new());
    let (url_tx, url_rx) = tokio::sync::oneshot::channel();

    let base = srv.base_url();
    let creds_clone = creds.clone();
    let login_task = tokio::spawn(async move {
        run_pkce_loopback_login_with_options(
            &http,
            &base,
            Some(&format!("{base}/auth")),
            "cid",
            None,
            "oauth-acc",
            creds_clone.as_ref(),
            false,
            std::time::Duration::from_secs(5),
            Some(url_tx),
        )
        .await
    });

    let auth_url_str = url_rx.await.unwrap();
    let auth_url = url::Url::parse(&auth_url_str).unwrap();
    let mut redirect = None;
    let mut state = None;
    for (k, v) in auth_url.query_pairs() {
        match k.as_ref() {
            "redirect_uri" => redirect = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            _ => {}
        }
    }
    let redirect_url = url::Url::parse(&redirect.unwrap()).unwrap();
    let addr = format!("127.0.0.1:{}", redirect_url.port().unwrap());

    // 1. Empty speculative preconnect
    {
        let stream = TcpStream::connect(&addr).await.unwrap();
        drop(stream);
    }
    // 2. Browser /favicon.ico request
    {
        let mut stream = TcpStream::connect(&addr).await.unwrap();
        stream
            .write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut buf = [0u8; 256];
        let n = stream.read(&mut buf).await.unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("404"));
    }
    // 3. Real OAuth callback
    {
        let mut stream = TcpStream::connect(&addr).await.unwrap();
        let req = format!(
            "GET /?code=abc123&state={} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            state.unwrap()
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = [0u8; 512];
        let n = stream.read(&mut buf).await.unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("200 OK"));
    }

    let tokens = login_task.await.unwrap().unwrap();
    assert_eq!(tokens.access_token, "refreshed-access-token");
    assert!(creds.load_tokens("oauth-acc").await.unwrap().is_some());
}
