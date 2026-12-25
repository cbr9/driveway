#[cfg(target_os = "linux")]
use std::path::PathBuf;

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
            Self::Conflict => "Attention: open conflicts",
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
    let color = badge.color_rgba();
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
                data.extend_from_slice(&[30, 35, 42, 255]);
            } else {
                data.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    data
}

#[cfg(target_os = "linux")]
pub fn render_tray_icon(badge: TrayBadge, size: i32) -> ksni::Icon {
    let rgba = render_tray_rgba(badge, size.max(1) as u32);
    let mut data = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        // Convert RGBA -> ARGB32 for StatusNotifierItem
        data.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
    }
    ksni::Icon {
        width: size,
        height: size,
        data,
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
pub struct DriveTray {
    pub badge: TrayBadge,
    pub status_text: String,
    pub paused: bool,
    pub mount_point: Option<PathBuf>,
    pub socket_path: PathBuf,
}

#[cfg(target_os = "linux")]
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
        self.status_text = format!("drivevfs: {}", self.badge.label());
    }
}

#[cfg(target_os = "linux")]
impl ksni::Tray for DriveTray {
    fn id(&self) -> String {
        "drivevfs".into()
    }

    fn title(&self) -> String {
        "drivevfs".into()
    }

    fn status(&self) -> ksni::Status {
        match self.badge {
            TrayBadge::Conflict => ksni::Status::NeedsAttention,
            _ => ksni::Status::Active,
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![render_tray_icon(self.badge, 24)]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "drivevfs".into(),
            description: self.status_text.clone(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<ksni::menu::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};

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
                        let target = mnt_path.to_string_lossy();
                        let _ = drivevfs_core::platform::open_with_system(&target);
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
                        let _ = drivevfs_ipc::IpcClient::new(s).sync_now(None).await;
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
                        let _ = drivevfs_ipc::IpcClient::new(s)
                            .set_paused(None, next_paused)
                            .await;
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

#[cfg(target_os = "linux")]
pub async fn spawn_tray_graceful(socket_path: PathBuf) -> Option<ksni::Handle<DriveTray>> {
    use ksni::TrayMethods;

    let tray = DriveTray::new(socket_path);
    match tray.spawn().await {
        Ok(handle) => Some(handle),
        Err(e) => {
            tracing::warn!(
                error = %e,
                "StatusNotifierItem tray unavailable; continuing without tray icon"
            );
            None
        }
    }
}

#[cfg(target_os = "macos")]
pub mod macos {
    use std::path::PathBuf;

    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

    use super::{render_tray_rgba, TrayBadge};

    const MAC_ICON_SIZE: u32 = 22;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum MacTrayAction {
        OpenFolder(PathBuf),
        SyncNow,
        SetPaused(bool),
        Quit,
    }

    pub struct MacTray {
        tray: TrayIcon,
        status_item: MenuItem,
        open_item: MenuItem,
        sync_item: MenuItem,
        pause_item: MenuItem,
        quit_item: MenuItem,
        badge: TrayBadge,
        status_text: String,
        paused: bool,
        mount_point: Option<PathBuf>,
        pub socket_path: PathBuf,
    }

    impl MacTray {
        /// Must be created on the main thread after the AppKit event loop has started.
        pub fn new(socket_path: PathBuf) -> Result<Self, String> {
            let status_text = "drivevfs: Starting…".to_string();
            let status_item = MenuItem::new(&status_text, false, None);
            let open_item = MenuItem::new("Open Drive Folder", false, None);
            let sync_item = MenuItem::new("Sync Now", true, None);
            let pause_item = MenuItem::new("Pause Sync", true, None);
            let quit_item = MenuItem::new("Quit", true, None);
            let sep = PredefinedMenuItem::separator();

            let menu = Menu::new();
            menu.append(&status_item).map_err(|e| e.to_string())?;
            menu.append(&open_item).map_err(|e| e.to_string())?;
            menu.append(&sync_item).map_err(|e| e.to_string())?;
            menu.append(&pause_item).map_err(|e| e.to_string())?;
            menu.append(&sep).map_err(|e| e.to_string())?;
            menu.append(&quit_item).map_err(|e| e.to_string())?;

            let icon = Icon::from_rgba(
                render_tray_rgba(TrayBadge::Idle, MAC_ICON_SIZE),
                MAC_ICON_SIZE,
                MAC_ICON_SIZE,
            )
            .map_err(|e| e.to_string())?;

            let tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("drivevfs")
                .with_icon(icon)
                .build()
                .map_err(|e| e.to_string())?;

            Ok(Self {
                tray,
                status_item,
                open_item,
                sync_item,
                pause_item,
                quit_item,
                badge: TrayBadge::Idle,
                status_text,
                paused: false,
                mount_point: None,
                socket_path,
            })
        }

        pub fn update_from_status(
            &mut self,
            online: bool,
            paused: bool,
            syncing: bool,
            conflicts: usize,
            mount_point: Option<PathBuf>,
        ) {
            let new_badge = TrayBadge::from_status(online, paused, syncing, conflicts);
            let new_status = format!("drivevfs: {}", new_badge.label());

            if new_badge != self.badge {
                if let Ok(icon) = Icon::from_rgba(
                    render_tray_rgba(new_badge, MAC_ICON_SIZE),
                    MAC_ICON_SIZE,
                    MAC_ICON_SIZE,
                ) {
                    let _ = self.tray.set_icon(Some(icon));
                }
                self.badge = new_badge;
            }

            if new_status != self.status_text {
                self.status_item.set_text(&new_status);
                let _ = self.tray.set_tooltip(Some(&new_status));
                self.status_text = new_status;
            }

            if paused != self.paused {
                self.pause_item.set_text(if paused {
                    "Resume Sync"
                } else {
                    "Pause Sync"
                });
                self.paused = paused;
            }

            if mount_point != self.mount_point {
                self.open_item.set_enabled(mount_point.is_some());
                self.mount_point = mount_point;
            }
        }

        pub fn poll_events(&self) -> Vec<MacTrayAction> {
            let mut actions = Vec::new();
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                let id = event.id();
                if id == self.open_item.id() {
                    if let Some(ref mnt) = self.mount_point {
                        actions.push(MacTrayAction::OpenFolder(mnt.clone()));
                    }
                } else if id == self.sync_item.id() {
                    actions.push(MacTrayAction::SyncNow);
                } else if id == self.pause_item.id() {
                    actions.push(MacTrayAction::SetPaused(!self.paused));
                } else if id == self.quit_item.id() {
                    actions.push(MacTrayAction::Quit);
                }
            }
            actions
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
            let center_idx = (12 * 24 + 12) * 4;
            assert_eq!(&rgba[center_idx..center_idx + 4], &badge.color_rgba());
            assert!(!badge.label().is_empty());
        }
    }

    #[cfg(target_os = "linux")]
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
            let center_idx = (12 * 24 + 12) * 4;
            assert_eq!(&icon.data[center_idx..center_idx + 4], &badge.color_argb());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn updates_badge_priority_and_builds_menu() {
        use ksni::Tray;

        let mut tray = DriveTray::new(PathBuf::from("/tmp/test.sock"));
        tray.update_from_status(true, false, true, 0, Some(PathBuf::from("/tmp/mnt")));
        assert_eq!(tray.badge, TrayBadge::Syncing);
        tray.update_from_status(false, true, true, 2, Some(PathBuf::from("/tmp/mnt")));
        assert_eq!(tray.badge, TrayBadge::Conflict);
        assert_eq!(tray.status(), ksni::Status::NeedsAttention);
        assert!(tray.menu().len() >= 5);
    }
}
