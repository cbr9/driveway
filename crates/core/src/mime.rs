use crate::model::{NodeKind, SHARED_DRIVES_REMOTE_ID, SHARED_WITH_ME_REMOTE_ID};

pub const MY_DRIVE_WEB_URL: &str = "https://drive.google.com/drive/my-drive";
pub const SHARED_WITH_ME_WEB_URL: &str = "https://drive.google.com/drive/shared-with-me";
pub const SHARED_DRIVES_WEB_URL: &str = "https://drive.google.com/drive/shared-drives";

/// Infers a reasonable MIME type from a filename's extension for Google Drive uploads
/// so thumbnails and inline web previews work properly.
pub fn infer_mime_type(name: &str) -> &'static str {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return "application/octet-stream";
    };
    match ext.to_ascii_lowercase().as_str() {
        // Images
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "heic" => "image/heic",
        // Documents & text
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "toml" => "application/toml",
        "yaml" | "yml" => "application/yaml",
        "xml" => "application/xml",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "ts" => "text/typescript",
        "rs" => "text/x-rust",
        "py" => "text/x-python",
        "sh" => "text/x-shellscript",
        "c" | "h" => "text/x-c",
        "cpp" => "text/x-c++",
        "go" => "text/x-go",
        "java" => "text/x-java-source",
        "nix" => "text/plain",
        // Office
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "rtf" => "application/rtf",
        // Video
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        // Audio
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "opus" => "audio/opus",
        "m4a" => "audio/mp4",
        // Archives
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "gz" => "application/gzip",
        "xz" => "application/x-xz",
        "zst" => "application/zstd",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        _ => "application/octet-stream",
    }
}

/// Returns the Google Drive Web UI URL for a node (opening folders directly in Drive
/// and regular files in the Drive web previewer).
pub fn drive_web_url(
    kind: NodeKind,
    remote_id: &str,
    web_view_link: Option<&str>,
) -> Option<String> {
    if remote_id == SHARED_WITH_ME_REMOTE_ID {
        return Some(SHARED_WITH_ME_WEB_URL.to_string());
    }
    if remote_id == SHARED_DRIVES_REMOTE_ID {
        return Some(SHARED_DRIVES_WEB_URL.to_string());
    }
    if remote_id.starts_with("local:") {
        return None;
    }
    if let Some(link) = web_view_link.filter(|s| !s.trim().is_empty()) {
        return Some(link.to_string());
    }
    match kind {
        NodeKind::Folder => Some(format!("https://drive.google.com/drive/folders/{remote_id}")),
        NodeKind::File => Some(format!("https://drive.google.com/file/d/{remote_id}/view")),
        NodeKind::GoogleDocStub => Some(format!("https://docs.google.com/open?id={remote_id}")),
        NodeKind::VirtualFolder => Some(MY_DRIVE_WEB_URL.to_string()),
        NodeKind::Shortcut => Some(format!("https://drive.google.com/open?id={remote_id}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_common_mime_types_case_insensitively() {
        assert_eq!(infer_mime_type("photo.PNG"), "image/png");
        assert_eq!(infer_mime_type("report.pdf"), "application/pdf");
        assert_eq!(infer_mime_type("clip.mp4"), "video/mp4");
        assert_eq!(infer_mime_type("notes.md"), "text/markdown");
        assert_eq!(infer_mime_type("archive.tar.gz"), "application/gzip");
        assert_eq!(infer_mime_type("README"), "application/octet-stream");
        assert_eq!(infer_mime_type("blob.unknownext"), "application/octet-stream");
    }

    #[test]
    fn builds_drive_web_urls_for_all_node_kinds() {
        assert_eq!(
            drive_web_url(NodeKind::VirtualFolder, SHARED_WITH_ME_REMOTE_ID, None).as_deref(),
            Some(SHARED_WITH_ME_WEB_URL)
        );
        assert_eq!(
            drive_web_url(NodeKind::VirtualFolder, SHARED_DRIVES_REMOTE_ID, None).as_deref(),
            Some(SHARED_DRIVES_WEB_URL)
        );
        assert_eq!(
            drive_web_url(NodeKind::File, "local:123", None),
            None
        );
        assert_eq!(
            drive_web_url(NodeKind::File, "abc", Some("https://custom.example/view")).as_deref(),
            Some("https://custom.example/view")
        );
        assert_eq!(
            drive_web_url(NodeKind::Folder, "fld42", None).as_deref(),
            Some("https://drive.google.com/drive/folders/fld42")
        );
        assert_eq!(
            drive_web_url(NodeKind::File, "fil42", None).as_deref(),
            Some("https://drive.google.com/file/d/fil42/view")
        );
        assert_eq!(
            drive_web_url(NodeKind::GoogleDocStub, "doc42", None).as_deref(),
            Some("https://docs.google.com/open?id=doc42")
        );
    }
}
