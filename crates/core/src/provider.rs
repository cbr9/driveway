use async_trait::async_trait;
use bytes::Bytes;

use crate::error::CoreResult;
use crate::model::{
    AccountInfo, ChangeListPage, FileListPage, RemoteNode, ResumableUploadInit, SharedDrive,
    UploadChunkResult, UploadSession,
};

#[async_trait]
pub trait CloudProvider: Send + Sync {
    async fn get_about(&self) -> CoreResult<AccountInfo>;

    async fn list_shared_drives(&self) -> CoreResult<Vec<SharedDrive>>;

    async fn fetch_start_page_token(&self) -> CoreResult<String>;

    async fn list_all_files(&self, page_token: Option<&str>) -> CoreResult<FileListPage>;

    async fn list_changes(&self, page_token: &str) -> CoreResult<ChangeListPage>;

    async fn get_metadata(&self, remote_id: &str) -> CoreResult<RemoteNode>;

    async fn get_range(&self, remote_id: &str, start: u64, end_inclusive: u64)
        -> CoreResult<Bytes>;

    async fn create_folder(&self, parent_remote_id: &str, name: &str) -> CoreResult<RemoteNode>;

    async fn start_resumable_upload(&self, init: &ResumableUploadInit) -> CoreResult<UploadSession>;

    async fn upload_chunk(
        &self,
        session: &UploadSession,
        offset: u64,
        total_size: u64,
        chunk: Bytes,
    ) -> CoreResult<UploadChunkResult>;

    async fn query_upload_offset(
        &self,
        session: &UploadSession,
        total_size: u64,
    ) -> CoreResult<UploadChunkResult>;

    async fn rename_or_move(
        &self,
        remote_id: &str,
        new_name: Option<&str>,
        old_parent_remote_id: Option<&str>,
        new_parent_remote_id: Option<&str>,
    ) -> CoreResult<RemoteNode>;

    async fn trash_file(&self, remote_id: &str) -> CoreResult<()>;
}
