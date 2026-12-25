pub const GOOGLE_DOC_MIME: &str = "application/vnd.google-apps.document";
pub const GOOGLE_SHEET_MIME: &str = "application/vnd.google-apps.spreadsheet";
pub const GOOGLE_SLIDES_MIME: &str = "application/vnd.google-apps.presentation";
pub const GOOGLE_DRAWING_MIME: &str = "application/vnd.google-apps.drawing";
pub const GOOGLE_FORM_MIME: &str = "application/vnd.google-apps.form";
pub const GOOGLE_FOLDER_MIME: &str = "application/vnd.google-apps.folder";
pub const GOOGLE_SHORTCUT_MIME: &str = "application/vnd.google-apps.shortcut";

pub fn is_google_doc_mime(mime: &str) -> bool {
    mime.starts_with("application/vnd.google-apps.")
        && mime != GOOGLE_FOLDER_MIME
        && mime != GOOGLE_SHORTCUT_MIME
}

pub fn gdoc_desktop_filename(name: &str) -> String {
    if name.ends_with(".desktop") {
        name.to_string()
    } else {
        format!("{name}.desktop")
    }
}

pub fn gdoc_icon_name(mime_type: &str) -> &'static str {
    match mime_type {
        GOOGLE_DOC_MIME => "x-office-document",
        GOOGLE_SHEET_MIME => "x-office-spreadsheet",
        GOOGLE_SLIDES_MIME => "x-office-presentation",
        GOOGLE_DRAWING_MIME => "image-x-generic",
        _ => "text-html",
    }
}

pub fn render_gdoc_desktop_stub(
    name: &str,
    mime_type: &str,
    web_view_link: Option<&str>,
    remote_id: &str,
) -> Vec<u8> {
    let fallback_url = format!("https://drive.google.com/open?id={remote_id}");
    let url = web_view_link.unwrap_or(&fallback_url);
    let safe_name = name.replace(['\r', '\n'], " ");
    let icon = gdoc_icon_name(mime_type);
    format!(
        "[Desktop Entry]\nType=Link\nVersion=1.0\nName={safe_name}\nURL={url}\nIcon={icon}\nComment=Google Drive web document ({mime_type})\n"
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_google_doc_mimes() {
        assert!(is_google_doc_mime(GOOGLE_DOC_MIME));
        assert!(is_google_doc_mime(GOOGLE_SHEET_MIME));
        assert!(is_google_doc_mime(GOOGLE_SLIDES_MIME));
        assert!(!is_google_doc_mime(GOOGLE_FOLDER_MIME));
        assert!(!is_google_doc_mime(GOOGLE_SHORTCUT_MIME));
        assert!(!is_google_doc_mime("application/pdf"));
    }

    #[test]
    fn renders_desktop_stub_deterministically() {
        let a = render_gdoc_desktop_stub(
            "Roadmap",
            GOOGLE_DOC_MIME,
            Some("https://docs.google.com/document/d/abc/edit"),
            "abc",
        );
        let b = render_gdoc_desktop_stub(
            "Roadmap",
            GOOGLE_DOC_MIME,
            Some("https://docs.google.com/document/d/abc/edit"),
            "abc",
        );
        assert_eq!(a, b);
        let s = String::from_utf8(a).unwrap();
        assert!(s.contains("[Desktop Entry]"));
        assert!(s.contains("Type=Link"));
        assert!(s.contains("Name=Roadmap"));
        assert!(s.contains("URL=https://docs.google.com/document/d/abc/edit"));
    }

    #[test]
    fn appends_desktop_extension_once() {
        assert_eq!(gdoc_desktop_filename("Plan"), "Plan.desktop");
        assert_eq!(gdoc_desktop_filename("Plan.desktop"), "Plan.desktop");
    }
}
