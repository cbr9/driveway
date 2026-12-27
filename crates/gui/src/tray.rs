use std::path::PathBuf;

use ksni::menu::{MenuItem, StandardItem};
use ksni::{Icon, Status, ToolTip, Tray, TrayMethods};
use tracing::warn;

use driveway_core::mime::MY_DRIVE_WEB_URL;
use driveway_ipc::IpcClient;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayBadge {
    Idle,
    Syncing,
    Offline,
    Conflict,
    Paused,
}

impl TrayBadge {
    pub fn color_rgba(self) -> [u8; 4] {
        match self {
            Self::Idle => [46, 204, 113, 255],     // green
            Self::Syncing => [52, 152, 219, 255],  // blue
            Self::Offline => [149, 165, 166, 255], // gray
            Self::Conflict => [231, 76, 60, 255],  // red
            Self::Paused => [241, 196, 15, 255],   // amber
        }
    }

    pub fn color_argb(self) -> [u8; 4] {
        let [r, g, b, a] = self.color_rgba();
        [a, r, g, b]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle — up to date",
            Self::Syncing => "Syncing…",
            Self::Offline => "Offline",
            Self::Conflict => "Attention: conflicts, deletions, or sign-in required",
            Self::Paused => "Paused",
        }
    }

    pub fn from_status(online: bool, paused: bool, syncing: bool, conflicts: usize) -> Self {
        if conflicts > 0 {
            Self::Conflict
        } else if paused {
            Self::Paused
        } else if !online {
            Self::Offline
        } else if syncing {
            Self::Syncing
        } else {
            Self::Idle
        }
    }
}

pub fn render_tray_rgba(badge: TrayBadge, size: u32) -> Vec<u8> {
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    let badge_color = badge.color_rgba();
    let body_fill = [235u8, 240, 248, 255];
    let body_edge = [36u8, 42, 52, 255];
    let s = size as f32;

    // Folder silhouette bounds (scaled to icon size)
    let f_left = s * 0.12;
    let f_right = s * 0.84;
    let f_top = s * 0.24;
    let f_bottom = s * 0.80;
    let tab_right = s * 0.44;
    let tab_top = s * 0.14;
    let border = (s * 0.05).max(1.0);

    // Status badge dot centered in bottom-right corner
    let dot_cx = s * 0.75;
    let dot_cy = s * 0.75;
    let dot_inner_r = s * 0.18;
    let dot_outer_r = s * 0.24;

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = x as f32 - (size as f32 * 0.75);
            let dy = y as f32 - (size as f32 * 0.75);
            let dot_dist = (dx * dx + dy * dy).sqrt();
            if dot_dist <= dot_inner_r {
                data.extend_from_slice(&badge_color);
                continue;
            }
            if dot_dist <= dot_outer_r {
                data.extend_from_slice(&body_edge);
                continue;
            }
            let _ = (dot_cx, dot_cy);

            let in_main = fx >= f_left && fx <= f_right && fy >= f_top && fy <= f_bottom;
            let in_tab = fx >= f_left && fx <= tab_right && fy >= tab_top && fy <= f_top + border;
            if in_main || in_tab {
                let near_edge = (fx - f_left) < border
                    || (f_right - fx) < border
                    || (f_bottom - fy) < border
                    || (in_tab && (fy - tab_top) < border)
                    || (in_main && !in_tab && (fy - f_top) < border)
                    || (in_tab && (tab_right - fx) < border && fy < f_top);
                if near_edge {
                    data.extend_from_slice(&body_edge);
                } else {
                    data.extend_from_slice(&body_fill);
                }
            } else {
                data.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    data
}

pub fn render_tray_icon(badge: TrayBadge, size: i32) -> Icon {
    let rgba = render_tray_rgba(badge, size.max(1) as u32);
    let mut data = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        // Convert RGBA -> ARGB32 for StatusNotifierItem
        data.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
    }
    Icon {
        width: size,
        height: size,
        data,
    }
}

#[derive(Clone)]
pub struct DriveTray {
    pub badge: TrayBadge,
    pub status_text: String,
    pub paused: bool,
    pub mount_point: Option<PathBuf>,
    pub socket_path: PathBuf,
    pub ui_tx: Option<async_channel::Sender<TrayCommand>>,
}

impl DriveTray {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            badge: TrayBadge::Idle,
            status_text: "driveway: Starting…".into(),
            paused: false,
            mount_point: None,
            socket_path,
            ui_tx: None,
        }
    }

    pub fn with_ui_channel(mut self, tx: async_channel::Sender<TrayCommand>) -> Self {
        self.ui_tx = Some(tx);
        self
    }

    pub fn update_from_status(
        &mut self,
        online: bool,
        paused: bool,
        syncing: bool,
        conflicts: usize,
        mount_point: Option<PathBuf>,
    ) {
        self.paused = paused;
        self.mount_point = mount_point;
        self.badge = TrayBadge::from_status(online, paused, syncing, conflicts);
        self.status_text = format!("driveway: {}", self.badge.label());
    }
}

impl Tray for DriveTray {
    fn id(&self) -> String {
        "driveway".into()
    }

    fn title(&self) -> String {
        "driveway".into()
    }

    fn status(&self) -> Status {
        match self.badge {
            TrayBadge::Conflict => Status::NeedsAttention,
            _ => Status::Active,
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![render_tray_icon(self.badge, 24)]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "driveway".into(),
            description: self.status_text.clone(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        if let Some(ref tx) = self.ui_tx {
            let _ = tx.try_send(TrayCommand::ShowWindow);
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items: Vec<MenuItem<Self>> = vec![StandardItem {
            label: self.status_text.clone(),
            enabled: false,
            ..Default::default()
        }
        .into()];

        if let Some(ref ui_tx) = self.ui_tx {
            let tx_open = ui_tx.clone();
            items.push(
                StandardItem {
                    label: "Open driveway".into(),
                    activate: Box::new(move |_| {
                        let _ = tx_open.try_send(TrayCommand::ShowWindow);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        if let Some(ref mnt) = self.mount_point {
            let mnt_path = mnt.clone();
            items.push(
                StandardItem {
                    label: "Open Google Drive Folder".into(),
                    activate: Box::new(move |_| {
                        let _ = std::process::Command::new("xdg-open").arg(&mnt_path).spawn();
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        items.push(
            StandardItem {
                label: "Open My Drive on Web".into(),
                activate: Box::new(|_| {
                    let _ = std::process::Command::new("xdg-open")
                        .arg(MY_DRIVE_WEB_URL)
                        .spawn();
                }),
                ..Default::default()
            }
            .into(),
        );

        let sock_backup = self.socket_path.clone();
        items.push(
            StandardItem {
                label: "Back Up Folders Now".into(),
                activate: Box::new(move |_| {
                    let s = sock_backup.clone();
                    tokio::spawn(async move {
                        let _ = IpcClient::new(s).run_backups_now(None).await;
                    });
                }),
                ..Default::default()
            }
            .into(),
        );

        let sock_sync = self.socket_path.clone();
        items.push(
            StandardItem {
                label: "Sync Now".into(),
                activate: Box::new(move |_| {
                    let s = sock_sync.clone();
                    tokio::spawn(async move {
                        let _ = IpcClient::new(s).sync_now(None).await;
                    });
                }),
                ..Default::default()
            }
            .into(),
        );

        let sock_pause = self.socket_path.clone();
        let next_paused = !self.paused;
        let pause_label = if self.paused {
            "Resume Sync"
        } else {
            "Pause Sync"
        };
        items.push(
            StandardItem {
                label: pause_label.into(),
                activate: Box::new(move |_| {
                    let s = sock_pause.clone();
                    tokio::spawn(async move {
                        let _ = IpcClient::new(s).set_paused(None, next_paused).await;
                    });
                }),
                ..Default::default()
            }
            .into(),
        );

        items.push(MenuItem::Separator);
        let ui_tx_quit = self.ui_tx.clone();
        items.push(
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(move |_| {
                    if let Some(ref tx) = ui_tx_quit {
                        let _ = tx.try_send(TrayCommand::Quit);
                    } else {
                        std::process::exit(0);
                    }
                }),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

pub async fn spawn_tray_graceful(
    socket_path: PathBuf,
    ui_tx: Option<async_channel::Sender<TrayCommand>>,
) -> Option<ksni::Handle<DriveTray>> {
    let mut tray = DriveTray::new(socket_path);
    if let Some(tx) = ui_tx {
        tray = tray.with_ui_channel(tx);
    }
    match tray.spawn().await {
        Ok(handle) => Some(handle),
        Err(e) => {
            warn!(error = %e, "StatusNotifierItem tray unavailable; continuing without tray icon");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_rgba_tray_icons_and_labels_for_all_states() {
        for badge in [
            TrayBadge::Idle,
            TrayBadge::Syncing,
            TrayBadge::Offline,
            TrayBadge::Conflict,
            TrayBadge::Paused,
        ] {
            let rgba = render_tray_rgba(badge, 24);
            assert_eq!(rgba.len(), 24 * 24 * 4);
            let dot_idx = (18 * 24 + 18) * 4;
            assert_eq!(&rgba[dot_idx..dot_idx + 4], &badge.color_rgba());
            // Center contains crisp light folder silhouette glyph.
            let body_idx = (12 * 24 + 12) * 4;
            assert_eq!(&rgba[body_idx..body_idx + 4], &[235, 240, 248, 255]);
            assert!(!badge.label().is_empty());
        }
    }

    #[test]
    fn renders_argb32_tray_icons_for_all_states() {
        for badge in [
            TrayBadge::Idle,
            TrayBadge::Syncing,
            TrayBadge::Offline,
            TrayBadge::Conflict,
            TrayBadge::Paused,
        ] {
            let icon = render_tray_icon(badge, 24);
            assert_eq!(icon.width, 24);
            assert_eq!(icon.height, 24);
            assert_eq!(icon.data.len(), 24 * 24 * 4);
            let dot_idx = (18 * 24 + 18) * 4;
            assert_eq!(&icon.data[dot_idx..dot_idx + 4], &badge.color_argb());
        }
    }

    #[test]
    fn updates_badge_priority_and_builds_menu() {
        let (tx, _rx) = async_channel::unbounded();
        let mut tray = DriveTray::new(PathBuf::from("/tmp/test.sock")).with_ui_channel(tx);
        tray.update_from_status(true, false, true, 0, Some(PathBuf::from("/tmp/mnt")));
        assert_eq!(tray.badge, TrayBadge::Syncing);
        tray.update_from_status(false, true, true, 2, Some(PathBuf::from("/tmp/mnt")));
        assert_eq!(tray.badge, TrayBadge::Conflict);
        assert_eq!(tray.status(), Status::NeedsAttention);
        assert!(tray.menu().len() >= 8);
    }
}
