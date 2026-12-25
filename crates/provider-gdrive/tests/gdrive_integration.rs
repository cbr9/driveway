use std::sync::Arc;

use bytes::Bytes;
use chrono::Utc;
use drivevfs_core::credentials::{CredentialStore, MemoryCredentialStore};
use drivevfs_core::gdoc::GOOGLE_DOC_MIME;
use drivevfs_core::model::{
    ChangeEvent, NodeKind, OAuthTokens, ResumableUploadInit, UploadChunkResult,
};
use drivevfs_core::provider::CloudProvider;
use drivevfs_mock_gdrive::MockGDriveServer;
use drivevfs_provider_gdrive::{
    build_http_client_for_url, GDriveProvider, RetryPolicy, TokenManager,
};

async fn setup_provider(srv: &MockGDriveServer) -> (GDriveProvider, Arc<MemoryCredentialStore>) {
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
    let provider = GDriveProvider::new(http, srv.base_url(), tokens, RetryPolicy::fast_for_tests());
    (provider, creds)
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

    let (provider, _) = setup_provider(&srv).await;
    let about = provider.get_about().await.unwrap();
    assert_eq!(about.root_remote_id, root);

    let drives = provider.list_shared_drives().await.unwrap();
    assert_eq!(drives.len(), 1);
    assert_eq!(drives[0].name, "Team Engineering");

    let token = provider.fetch_start_page_token().await.unwrap();
    let page = provider.list_all_files(None).await.unwrap();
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
    let slice = provider.get_range("f1", 4, 9).await.unwrap();
    assert_eq!(slice.as_ref(), b"456789");

    // Changes tracking
    srv.mutate_remote_file("f1", b"changed!".to_vec());
    srv.remove_remote_file("swm1");
    let chg = provider.list_changes(&token).await.unwrap();
    assert_eq!(chg.changes.len(), 2);
    assert!(matches!(&chg.changes[0], ChangeEvent::Upsert(n) if n.remote_id == "f1"));
    assert!(matches!(&chg.changes[1], ChangeEvent::Remove { remote_id } if remote_id == "swm1"));
    assert!(chg.new_start_page_token.is_some());
}

#[tokio::test]
async fn resumable_upload_recovers_after_mid_upload_drop() {
    let srv = MockGDriveServer::start().await;
    let root = srv.root_id();
    let (provider, _) = setup_provider(&srv).await;

    let payload = b"AAAABBBBCCCC".to_vec(); // 12 bytes in 4-byte chunks
    let sess = provider
        .start_resumable_upload(&ResumableUploadInit {
            remote_id: None,
            parent_remote_id: root.clone(),
            name: "resumed.bin".into(),
            mime_type: "application/octet-stream".into(),
            total_size: payload.len() as u64,
        })
        .await
        .unwrap();

    // First chunk succeeds; second chunk drops with 503
    srv.inject_upload_drop_after_chunks(1);
    let r1 = provider
        .upload_chunk(&sess, 0, 12, Bytes::copy_from_slice(&payload[0..4]))
        .await
        .unwrap();
    assert!(matches!(r1, UploadChunkResult::InProgress { next_offset: 4 }));

    let r2_err = provider
        .upload_chunk(&sess, 4, 12, Bytes::copy_from_slice(&payload[4..8]))
        .await;
    assert!(r2_err.is_err());

    // Recover using 308 offset query
    let off = provider.query_upload_offset(&sess, 12).await.unwrap();
    assert!(matches!(off, UploadChunkResult::InProgress { next_offset: 4 }));

    let r2 = provider
        .upload_chunk(&sess, 4, 12, Bytes::copy_from_slice(&payload[4..8]))
        .await
        .unwrap();
    assert!(matches!(r2, UploadChunkResult::InProgress { next_offset: 8 }));

    let r3 = provider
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

    let (provider, creds) = setup_provider(&srv).await;
    let about = provider.get_about().await.unwrap();
    assert_eq!(about.root_remote_id, srv.root_id());

    let updated = creds.load_tokens("acc1").await.unwrap().unwrap();
    assert_eq!(updated.access_token, "valid-after-refresh");
}
