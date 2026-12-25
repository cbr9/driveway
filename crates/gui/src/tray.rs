use std::path::PathBuf;

use ksni::menu::{MenuItem, StandardItem};
use ksni::{Icon, Status, ToolTip, Tray, TrayMethods};
use tracing::warn;

use drivevfs_ipc::IpcClient;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayBadge {
    Idle,
    Syncing,
    Offline,
    Conflict,
    Paused,
}

impl TrayBadge {
    pub fn color_argb(self) -> [u8; 4] {
        match self {
            Self::Idle => [255, 46, 204, 113],     // green
            Self::Syncing => [255, 52, 152, 219],  // blue
            Self::Offline => [255, 149, 165, 166], // gray
            Self::Conflict => [255, 231, 76, 60],  // red
            Self::Paused => [255, 241, 196, 15],   // amber
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle — up to date",
            Self::Syncing => "Syncing…",
            Self::Offline => "Offline",
            Self::Conflict => "Attention: open conflicts",
            Self::Paused => "Paused",
        }
    }
}

pub fn render_tray_icon(badge: TrayBadge, size: i32) -> Icon {
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    let color = badge.color_argb();
    let cx = (size as f32 - 1.0) / 2.0;
    let cy = (size as f32 - 1.0) / 2.0;
    let outer_r = (size as f32) * 0.44;
    let inner_r = (size as f32) * 0.34;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= inner_r {
                data.extend_from_slice(&color);
            } else if dist <= outer_r {
                // Dark crisp ring border
                data.extend_from_slice(&[255, 30, 35, 42]);
            } else {
                data.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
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
}

impl DriveTray {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            badge: TrayBadge::Idle,
            status_text: "drivevfs: Starting…".into(),
            paused: false,
            mount_point: None,
            socket_path,
        }
    }

    pub fn update_from_status(&mut self, online: bool, paused: bool, syncing: bool, conflicts: usize, mount_point: Option<PathBuf>) {
        self.paused = paused;
        self.mount_point = mount_point;
        self.badge = if conflicts > 0 {
            TrayBadge::Conflict
        } else if paused {
            TrayBadge::Paused
        } else if !online {
            TrayBadge::Offline
        } else if syncing {
            TrayBadge::Syncing
        } else {
            TrayBadge::Idle
        };
        self.status_text = format!("drivevfs: {}", self.badge.label());
    }
}

impl Tray for DriveTray {
    fn id(&self) -> String {
        "drivevfs".into()
    }

    fn title(&self) -> String {
        "drivevfs".into()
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
            title: "drivevfs".into(),
            description: self.status_text.clone(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items: Vec<MenuItem<Self>> = vec![StandardItem {
            label: self.status_text.clone(),
            enabled: false,
            ..Default::default()
        }
        .into()];

        if let Some(ref mnt) = self.mount_point {
            let mnt_path = mnt.clone();
            items.push(
                StandardItem {
                    label: "Open Drive Folder".into(),
                    activate: Box::new(move |_| {
                        let _ = std::process::Command::new("xdg-open").arg(&mnt_path).spawn();
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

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
        items.push(
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|_| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

pub async fn spawn_tray_graceful(socket_path: PathBuf) -> Option<ksni::Handle<DriveTray>> {
    let tray = DriveTray::new(socket_path);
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
            // Center pixel matches badge color
            let center_idx = (12 * 24 + 12) * 4;
            assert_eq!(&icon.data[center_idx..center_idx + 4], &badge.color_argb());
        }
    }

    #[test]
    fn updates_badge_priority_and_builds_menu() {
        let mut tray = DriveTray::new(PathBuf::from("/tmp/test.sock"));
        tray.update_from_status(true, false, true, 0, Some(PathBuf::from("/tmp/mnt")));
        assert_eq!(tray.badge, TrayBadge::Syncing);
        // Conflict overrides syncing/paused/offline
        tray.update_from_status(false, true, true, 2, Some(PathBuf::from("/tmp/mnt")));
        assert_eq!(tray.badge, TrayBadge::Conflict);
        assert_eq!(tray.status(), Status::NeedsAttention);
        assert!(tray.menu().len() >= 5);
    }
}
