use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use adw::prelude::*;
use chrono::Utc;
use driveway_core::config::{
    default_cache_dir, default_data_dir, inspect_config_path, AccountConfig, Config,
    DEFAULT_API_BASE_URL, DEFAULT_OAUTH_BASE_URL,
};
use driveway_core::credentials::{CredentialStore, FileCredentialStore};
use driveway_core::mime::{drive_web_url, MY_DRIVE_WEB_URL};
use driveway_core::model::{
    ConflictResolution, LocalState, NodeKind, PendingDeletionAction, TransferDirection,
    TransferState,
};
use driveway_gdrive::{
    build_http_client_for_url, run_pkce_loopback_login_with_options, KeyringCredentialStore,
    DEFAULT_OAUTH_TIMEOUT,
};
use driveway_ipc::{BackupFolderStatus, ConfigInfo, IpcClient, IpcEvent, NodeSummary};
use gtk::gdk;
use gtk::glib;
use gtk4 as gtk;
use libadwaita as adw;

use crate::format::{format_bytes, format_relative_time, path_breadcrumbs};
use crate::state::{FileFilter, GuiPrefs, GuiState, Message, Tab, ThemePreference};
use crate::tray::TrayCommand;

const APP_ID: &str = "dev.driveway.Gui";

const CUSTOM_CSS: &str = r#"
.drive-pill {
    border-radius: 999px;
    padding: 2px 10px;
    font-size: 0.78em;
    font-weight: 600;
}
.pill-pinned {
    background-color: alpha(@success_color, 0.16);
    color: @success_color;
}
.pill-cached {
    background-color: alpha(@accent_bg_color, 0.16);
    color: @accent_bg_color;
}
.pill-cloud {
    background-color: alpha(@view_fg_color, 0.10);
    color: alpha(@view_fg_color, 0.78);
}
.pill-dirty {
    background-color: alpha(@warning_color, 0.18);
    color: @warning_color;
}
.pill-conflict {
    background-color: alpha(@error_color, 0.16);
    color: @error_color;
}
.pill-muted {
    background-color: alpha(@view_fg_color, 0.08);
    color: alpha(@view_fg_color, 0.65);
}
.nav-badge {
    border-radius: 999px;
    padding: 1px 7px;
    font-size: 0.75em;
    font-weight: 700;
    min-width: 18px;
}
.quota-caption {
    font-size: 0.8em;
    opacity: 0.72;
}
.conflict-preview {
    font-size: 0.86em;
    opacity: 0.88;
}
"#;

struct Widgets {
    toast_overlay: adw::ToastOverlay,
    content_title: adw::WindowTitle,
    account_dropdown: gtk::DropDown,
    account_model: gtk::StringList,
    add_account_btn: gtk::Button,
    status_pill: gtk::Label,
    sidebar_list: gtk::ListBox,
    activity_badge: gtk::Label,
    conflicts_badge: gtk::Label,
    deletions_badge: gtk::Label,
    quota_bar: gtk::ProgressBar,
    quota_label: gtk::Label,
    open_folder_btn: gtk::Button,
    open_web_btn: gtk::Button,
    pause_btn: gtk::Button,
    auth_banner: adw::Banner,
    config_banner: adw::Banner,
    search_toggle: gtk::ToggleButton,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    global_search_btn: gtk::ToggleButton,
    filter_buttons: Vec<(FileFilter, gtk::ToggleButton)>,
    stack: gtk::Stack,
    // Files page
    up_btn: gtk::Button,
    breadcrumbs_box: gtk::Box,
    files_inner_stack: gtk::Stack,
    files_status: adw::StatusPage,
    files_list: gtk::ListBox,
    // Backups page
    empty_add_backup_btn: gtk::Button,
    backups_inner_stack: gtk::Stack,
    backups_box: gtk::Box,
    // Activity page
    activity_inner_stack: gtk::Stack,
    activity_status: adw::StatusPage,
    activity_box: gtk::Box,
    // Conflicts page
    conflicts_inner_stack: gtk::Stack,
    conflicts_box: gtk::Box,
    // Deletions page
    deletions_inner_stack: gtk::Stack,
    deletions_box: gtk::Box,
    // Settings page
    config_path_row: adw::ActionRow,
    config_mode_pill: gtk::Label,
    config_target_row: adw::ActionRow,
    theme_row: adw::ComboRow,
    account_email_row: adw::ActionRow,
    account_mount_row: adw::ActionRow,
    mount_open_btn: gtk::Button,
    mount_move_btn: gtk::Button,
    account_status_row: adw::ActionRow,
    account_quota_row: adw::ActionRow,
    add_account_settings_btn: gtk::Button,
    sign_out_btn: gtk::Button,
    confirm_deletions_row: adw::SwitchRow,
    shared_drives_row: adw::SwitchRow,
    shared_with_me_row: adw::SwitchRow,
    poll_interval_spin: adw::SpinRow,
    max_upload_spin: adw::SpinRow,
    max_download_spin: adw::SpinRow,
    apply_sync_btn: gtk::Button,
    cache_dir_row: adw::ActionRow,
    cache_move_btn: gtk::Button,
    cache_open_btn: gtk::Button,
    cache_total_row: adw::ActionRow,
    cache_pinned_row: adw::ActionRow,
    cache_dirty_row: adw::ActionRow,
    cache_evictable_row: adw::ActionRow,
    preset_buttons: Vec<gtk::Button>,
    high_spin: adw::SpinRow,
    low_spin: adw::SpinRow,
    apply_limits_btn: gtk::Button,
}

struct UiOptions {
    config_path: PathBuf,
    initial_theme: ThemePreference,
    persist_prefs: bool,
    send_notifications: bool,
}

struct Controller {
    app: adw::Application,
    window: adw::ApplicationWindow,
    state: RefCell<GuiState>,
    widgets: Widgets,
    rt: Arc<tokio::runtime::Runtime>,
    tx: async_channel::Sender<Message>,
    suppress: Cell<bool>,
    account_ids: RefCell<Vec<String>>,
    config_path: PathBuf,
    persist_prefs: bool,
    send_notifications: bool,
}

pub fn run(
    socket_path: PathBuf,
    config_path: PathBuf,
    tray_rx: Option<async_channel::Receiver<TrayCommand>>,
    tray_active: Arc<AtomicBool>,
) -> Result<(), Box<dyn std::error::Error>> {
    let rt = Arc::new(tokio::runtime::Runtime::new()?);
    let app = adw::Application::builder().application_id(APP_ID).build();
    let prefs = GuiPrefs::load_from(&GuiPrefs::default_path());
    let file_theme = Config::load_or_default(&config_path)
        .ok()
        .and_then(|c| c.theme)
        .and_then(|t| ThemePreference::from_str_opt(&t));
    let tray_rx_slot: Rc<RefCell<Option<async_channel::Receiver<TrayCommand>>>> =
        Rc::new(RefCell::new(tray_rx));

    let sock_for_activate = socket_path;
    let cfg_for_activate = config_path;
    let rt_for_activate = rt;
    let initial_theme = file_theme.unwrap_or(prefs.theme);
    app.connect_activate(move |app| {
        if let Some(win) = app.active_window() {
            win.set_visible(true);
            win.present();
            return;
        }
        load_css();
        let (window, _ctrl) = build_ui(
            app,
            sock_for_activate.clone(),
            rt_for_activate.clone(),
            UiOptions {
                config_path: cfg_for_activate.clone(),
                initial_theme,
                persist_prefs: true,
                send_notifications: true,
            },
        );
        if let Some(rx) = tray_rx_slot.borrow_mut().take() {
            let tray_flag = tray_active.clone();
            window.connect_close_request(move |w| {
                if tray_flag.load(Ordering::Relaxed) {
                    w.set_visible(false);
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            let win_handle = window.clone();
            let app_handle = app.clone();
            glib::spawn_future_local(async move {
                while let Ok(cmd) = rx.recv().await {
                    match cmd {
                        TrayCommand::ShowWindow => {
                            win_handle.set_visible(true);
                            win_handle.present();
                        }
                        TrayCommand::Quit => {
                            app_handle.quit();
                            break;
                        }
                    }
                }
            });
        }
    });

    // Pass empty argv so clap flags (--socket, --config, --no-tray) are not rejected by GApplication.
    let exit = app.run_with_args::<&str>(&[]);
    if exit != glib::ExitCode::SUCCESS {
        tracing::warn!(?exit, "GTK application exited with non-zero status");
    }
    Ok(())
}

pub struct ScreenshotSpec {
    pub tab: Tab,
    pub theme: ThemePreference,
    pub output_path: PathBuf,
}

/// Renders the real GTK4/libadwaita window offscreen via `WidgetPaintable` + `CairoRenderer`
/// for each requested `(tab, theme)` pair and writes PNG files.
pub fn capture_screenshots(
    socket_path: PathBuf,
    specs: Vec<ScreenshotSpec>,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::time::Duration;

    let rt = Arc::new(tokio::runtime::Runtime::new()?);
    let app = adw::Application::builder()
        .application_id("dev.driveway.Gui.Screenshot")
        .build();
    let capture_error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let pending_specs: Rc<RefCell<Option<Vec<ScreenshotSpec>>>> =
        Rc::new(RefCell::new(Some(specs)));

    let err_slot = capture_error.clone();
    app.connect_activate(move |app| {
        let Some(specs) = pending_specs.borrow_mut().take() else {
            return;
        };
        load_css();
        let (window, ctrl) = build_ui(
            app,
            socket_path.clone(),
            rt.clone(),
            UiOptions {
                config_path: socket_path.with_extension("toml"),
                initial_theme: ThemePreference::Dark,
                persist_prefs: false,
                send_notifications: false,
            },
        );
        ctrl.widgets
            .stack
            .set_transition_type(gtk::StackTransitionType::None);
        ctrl.widgets
            .backups_inner_stack
            .set_transition_type(gtk::StackTransitionType::None);
        ctrl.widgets
            .files_inner_stack
            .set_transition_type(gtk::StackTransitionType::None);
        ctrl.widgets
            .activity_inner_stack
            .set_transition_type(gtk::StackTransitionType::None);
        ctrl.widgets
            .conflicts_inner_stack
            .set_transition_type(gtk::StackTransitionType::None);
        ctrl.widgets
            .deletions_inner_stack
            .set_transition_type(gtk::StackTransitionType::None);

        let app_handle = app.clone();
        let err_ref = err_slot.clone();
        glib::spawn_future_local(async move {
            // Wait for initial IPC refresh and first Wayland layout pass.
            glib::timeout_future(Duration::from_millis(700)).await;

            for spec in specs {
                handle_message(&ctrl, Message::SetTheme(spec.theme));
                handle_message(&ctrl, Message::SwitchTab(spec.tab));
                glib::timeout_future(Duration::from_millis(450)).await;

                if let Err(e) = snapshot_window_to_png(&window, &spec.output_path) {
                    *err_ref.borrow_mut() = Some(format!(
                        "failed capturing {:?}: {e}",
                        spec.output_path
                    ));
                    break;
                }
                tracing::info!(path = ?spec.output_path, "captured screenshot");
            }
            app_handle.quit();
        });
    });

    app.run_with_args::<&str>(&[]);
    if let Some(err) = capture_error.borrow_mut().take() {
        return Err(err.into());
    }
    Ok(())
}

fn snapshot_window_to_png(
    window: &adw::ApplicationWindow,
    output_path: &std::path::Path,
) -> Result<(), String> {
    let w = window.width().max(1080) as f64;
    let h = window.height().max(700) as f64;
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, w, h);
    let node = snapshot
        .to_node()
        .ok_or_else(|| "window snapshot produced no render node".to_string())?;

    let renderer = gtk::gsk::CairoRenderer::new();
    renderer
        .realize_for_display(&gtk::prelude::WidgetExt::display(window))
        .map_err(|e| format!("renderer realize failed: {e}"))?;
    let viewport = gtk::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
    let texture = renderer.render_texture(&node, Some(&viewport));
    let save_res = texture
        .save_to_png(output_path)
        .map_err(|e| format!("save_to_png failed: {e}"));
    renderer.unrealize();
    save_res
}

fn load_css() {
    if let Some(display) = gdk::Display::default() {
        let provider = gtk::CssProvider::new();
        provider.load_from_string(CUSTOM_CSS);
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn build_ui(
    app: &adw::Application,
    socket_path: PathBuf,
    rt: Arc<tokio::runtime::Runtime>,
    opts: UiOptions,
) -> (adw::ApplicationWindow, Rc<Controller>) {
    let (tx, rx) = async_channel::unbounded::<Message>();

    // --- Sidebar ---
    let sidebar_header = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("driveway", "Google Drive"))
        .build();

    let account_model = gtk::StringList::new(&[]);
    let account_dropdown = gtk::DropDown::builder()
        .model(&account_model)
        .hexpand(true)
        .visible(false)
        .build();
    let add_account_btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Connect Google Account")
        .valign(gtk::Align::Center)
        .build();
    let account_footer = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .margin_top(6)
        .build();
    account_footer.append(&account_dropdown);
    account_footer.append(&add_account_btn);

    let status_pill = gtk::Label::builder()
        .label("Connecting…")
        .halign(gtk::Align::Start)
        .css_classes(["drive-pill", "pill-muted"])
        .build();

    let sidebar_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["navigation-sidebar"])
        .vexpand(true)
        .build();

    let activity_badge = make_badge("pill-cached");
    let conflicts_badge = make_badge("pill-conflict");
    let deletions_badge = make_badge("pill-dirty");
    sidebar_list.append(&make_nav_row("folder-symbolic", "Files", None));
    sidebar_list.append(&make_nav_row("drive-harddisk-symbolic", "Backups", None));
    sidebar_list.append(&make_nav_row(
        "network-transmit-receive-symbolic",
        "Activity",
        Some(&activity_badge),
    ));
    sidebar_list.append(&make_nav_row(
        "dialog-warning-symbolic",
        "Conflicts",
        Some(&conflicts_badge),
    ));
    sidebar_list.append(&make_nav_row(
        "user-trash-symbolic",
        "Deletions",
        Some(&deletions_badge),
    ));
    sidebar_list.append(&make_nav_row("emblem-system-symbolic", "Settings", None));

    let quota_bar = gtk::ProgressBar::builder().hexpand(true).build();
    let quota_label = gtk::Label::builder()
        .label("Storage unavailable")
        .halign(gtk::Align::Start)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["quota-caption"])
        .build();
    let quota_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(8)
        .build();
    quota_box.append(&quota_bar);
    quota_box.append(&quota_label);

    let sidebar_body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_start(12)
        .margin_end(12)
        .margin_top(8)
        .margin_bottom(12)
        .build();
    sidebar_body.append(&status_pill);
    sidebar_body.append(&sidebar_list);
    sidebar_body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    sidebar_body.append(&quota_box);
    sidebar_body.append(&account_footer);

    let sidebar_toolbar = adw::ToolbarView::new();
    sidebar_toolbar.add_top_bar(&sidebar_header);
    sidebar_toolbar.set_content(Some(&sidebar_body));

    let sidebar_page = adw::NavigationPage::builder()
        .title("driveway")
        .child(&sidebar_toolbar)
        .build();

    // --- Content HeaderBar ---
    let content_title = adw::WindowTitle::new("Files", "/");
    let open_folder_btn = gtk::Button::builder()
        .icon_name("folder-open-symbolic")
        .tooltip_text("Open Google Drive Folder")
        .sensitive(false)
        .build();
    let open_web_btn = gtk::Button::builder()
        .icon_name("web-browser-symbolic")
        .tooltip_text("Open My Drive on Web")
        .build();
    let sync_btn = gtk::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text("Sync Now")
        .build();
    let pause_btn = gtk::Button::builder()
        .icon_name("media-playback-pause-symbolic")
        .tooltip_text("Pause Sync")
        .build();
    let search_toggle = gtk::ToggleButton::builder()
        .icon_name("system-search-symbolic")
        .tooltip_text("Search Files (Ctrl+F / Ctrl+Shift+F)")
        .build();

    let sidebar_toggle_btn = gtk::Button::builder()
        .icon_name("sidebar-show-symbolic")
        .tooltip_text("Show Sidebar")
        .visible(false)
        .build();
    let content_header = adw::HeaderBar::builder()
        .title_widget(&content_title)
        .build();
    content_header.pack_start(&sidebar_toggle_btn);
    content_header.pack_end(&search_toggle);
    content_header.pack_end(&sync_btn);
    content_header.pack_end(&pause_btn);
    content_header.pack_end(&open_web_btn);
    content_header.pack_end(&open_folder_btn);

    let auth_banner = adw::Banner::builder()
        .title("Google session expired — sign in again to resume syncing")
        .button_label("Sign In Again")
        .revealed(false)
        .build();
    let config_banner = adw::Banner::builder()
        .title("Configuration is read-only — edit your Nix configuration to change settings")
        .revealed(false)
        .build();

    // --- Files Page ---
    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text("Filter files in current folder…")
        .hexpand(true)
        .build();
    let global_search_btn = gtk::ToggleButton::builder()
        .label("All Drive")
        .tooltip_text("Search entire Google Drive (Ctrl+Shift+F)")
        .build();
    let filter_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .css_classes(["linked"])
        .build();
    let mut filter_buttons = Vec::new();
    let mut first_group_btn: Option<gtk::ToggleButton> = None;
    for filter in FileFilter::ALL {
        let btn = gtk::ToggleButton::builder()
            .label(filter.label())
            .active(*filter == FileFilter::All)
            .build();
        if let Some(ref first) = first_group_btn {
            btn.set_group(Some(first));
        } else {
            first_group_btn = Some(btn.clone());
        }
        filter_box.append(&btn);
        filter_buttons.push((*filter, btn));
    }

    let search_inner = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(10)
        .margin_start(12)
        .margin_end(12)
        .build();
    search_inner.append(&search_entry);
    search_inner.append(&global_search_btn);
    search_inner.append(&filter_box);

    let search_bar = gtk::SearchBar::builder().child(&search_inner).build();
    search_bar.connect_entry(&search_entry);
    search_toggle
        .bind_property("active", &search_bar, "search-mode-enabled")
        .bidirectional()
        .sync_create()
        .build();

    let up_btn = gtk::Button::builder()
        .icon_name("go-previous-symbolic")
        .tooltip_text("Go Up")
        .css_classes(["flat"])
        .sensitive(false)
        .build();
    let breadcrumbs_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(2)
        .hexpand(true)
        .build();
    let open_folder_web_btn = gtk::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name("web-browser-symbolic")
                .label("Drive Web")
                .build(),
        )
        .tooltip_text("Open current folder in Google Drive Web")
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build();
    let crumb_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .margin_start(16)
        .margin_end(16)
        .margin_top(10)
        .margin_bottom(6)
        .build();
    crumb_row.append(&up_btn);
    crumb_row.append(&breadcrumbs_box);
    crumb_row.append(&open_folder_web_btn);

    let files_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .valign(gtk::Align::Start)
        .css_classes(["boxed-list"])
        .build();
    let files_clamp = adw::Clamp::builder()
        .maximum_size(960)
        .margin_start(16)
        .margin_end(16)
        .margin_top(6)
        .margin_bottom(24)
        .child(&files_list)
        .build();
    let files_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&files_clamp)
        .build();
    let files_status = adw::StatusPage::builder()
        .icon_name("folder-symbolic")
        .title("Connecting to drivewayd…")
        .description("Start drivewayd to browse and pin files on demand.")
        .build();
    let files_inner_stack = gtk::Stack::new();
    files_inner_stack.add_named(&files_status, Some("empty"));
    files_inner_stack.add_named(&files_scroll, Some("list"));
    files_inner_stack.set_visible_child_name("empty");

    let files_page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    files_page.append(&search_bar);
    files_page.append(&crumb_row);
    files_page.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    files_page.append(&files_inner_stack);

    // --- Backups Page ---
    let backups_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .build();
    let backups_clamp = adw::Clamp::builder()
        .maximum_size(860)
        .margin_start(16)
        .margin_end(16)
        .margin_top(18)
        .margin_bottom(24)
        .child(&backups_box)
        .build();
    let backups_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&backups_clamp)
        .build();
    let empty_add_backup_btn = gtk::Button::builder()
        .label("Add Local Folder…")
        .halign(gtk::Align::Center)
        .css_classes(["suggested-action", "pill"])
        .build();
    let backups_status = adw::StatusPage::builder()
        .icon_name("drive-harddisk-symbolic")
        .title("No Local Folders Backed Up")
        .description(
            "Back up individual local folders like ~/Documents or ~/Pictures to Google Drive without moving them into your FUSE mount.",
        )
        .child(&empty_add_backup_btn)
        .build();
    let backups_inner_stack = gtk::Stack::new();
    backups_inner_stack.add_named(&backups_status, Some("empty"));
    backups_inner_stack.add_named(&backups_scroll, Some("list"));
    backups_inner_stack.set_visible_child_name("empty");

    // --- Activity Page ---
    let activity_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .build();
    let activity_clamp = adw::Clamp::builder()
        .maximum_size(860)
        .margin_start(16)
        .margin_end(16)
        .margin_top(18)
        .margin_bottom(24)
        .child(&activity_box)
        .build();
    let activity_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&activity_clamp)
        .build();
    let activity_status = adw::StatusPage::builder()
        .icon_name("emblem-ok-symbolic")
        .title("All Caught Up")
        .description("No active uploads or downloads.")
        .build();
    let activity_inner_stack = gtk::Stack::new();
    activity_inner_stack.add_named(&activity_status, Some("empty"));
    activity_inner_stack.add_named(&activity_scroll, Some("list"));
    activity_inner_stack.set_visible_child_name("empty");

    // --- Conflicts Page ---
    let conflicts_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .build();
    let conflicts_clamp = adw::Clamp::builder()
        .maximum_size(860)
        .margin_start(16)
        .margin_end(16)
        .margin_top(18)
        .margin_bottom(24)
        .child(&conflicts_box)
        .build();
    let conflicts_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&conflicts_clamp)
        .build();
    let conflicts_status = adw::StatusPage::builder()
        .icon_name("emblem-ok-symbolic")
        .title("No Conflicts")
        .description("Local and remote files are in sync.")
        .build();
    let conflicts_inner_stack = gtk::Stack::new();
    conflicts_inner_stack.add_named(&conflicts_status, Some("empty"));
    conflicts_inner_stack.add_named(&conflicts_scroll, Some("list"));
    conflicts_inner_stack.set_visible_child_name("empty");

    // --- Deletions Page ---
    let deletions_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .build();
    let deletions_clamp = adw::Clamp::builder()
        .maximum_size(860)
        .margin_start(16)
        .margin_end(16)
        .margin_top(18)
        .margin_bottom(24)
        .child(&deletions_box)
        .build();
    let deletions_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&deletions_clamp)
        .build();
    let deletions_status = adw::StatusPage::builder()
        .icon_name("emblem-ok-symbolic")
        .title("No Pending Deletions")
        .description(
            "Deleted synced files ask for confirmation here before removing them from Google Drive.",
        )
        .build();
    let deletions_inner_stack = gtk::Stack::new();
    deletions_inner_stack.add_named(&deletions_status, Some("empty"));
    deletions_inner_stack.add_named(&deletions_scroll, Some("list"));
    deletions_inner_stack.set_visible_child_name("empty");

    // --- Settings Page ---
    let settings_page = adw::PreferencesPage::new();

    let config_group = adw::PreferencesGroup::builder()
        .title("Configuration")
        .build();
    let config_path_row = plain_action_row("Config File", "—");
    let config_mode_pill = gtk::Label::builder()
        .label("Writable")
        .valign(gtk::Align::Center)
        .css_classes(["drive-pill", "pill-pinned"])
        .build();
    config_path_row.add_suffix(&config_mode_pill);
    let config_target_row = plain_action_row("Linked Store Path", "—");
    config_target_row.set_visible(false);
    config_group.add(&config_path_row);
    config_group.add(&config_target_row);
    settings_page.add(&config_group);

    let appearance_group = adw::PreferencesGroup::builder()
        .title("Appearance")
        .build();
    let theme_model = gtk::StringList::new(&["System", "Light", "Dark"]);
    let theme_row = adw::ComboRow::builder()
        .title("Color Scheme")
        .subtitle("Follow desktop color scheme automatically or choose a fixed theme")
        .model(&theme_model)
        .selected(0)
        .build();
    appearance_group.add(&theme_row);
    settings_page.add(&appearance_group);

    let account_group = adw::PreferencesGroup::builder()
        .title("Google Account &amp; Mount")
        .build();
    let account_email_row = plain_action_row("Email", "—");
    let account_mount_row = plain_action_row("Mount Point", "—");
    let mount_btn_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .valign(gtk::Align::Center)
        .build();
    let mount_move_btn = gtk::Button::builder()
        .label("Move…")
        .tooltip_text("Relocate Google Drive folder")
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    let mount_open_btn = gtk::Button::builder()
        .label("Open")
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    mount_btn_box.append(&mount_move_btn);
    mount_btn_box.append(&mount_open_btn);
    account_mount_row.add_suffix(&mount_btn_box);
    let account_status_row = plain_action_row("Sync Status", "Offline");
    let account_quota_row = plain_action_row("Google Drive Storage", "—");
    let add_account_row = adw::ActionRow::builder()
        .title("Add Google Account…")
        .subtitle("Connect another account via OAuth2 PKCE")
        .build();
    let add_account_settings_btn = gtk::Button::builder()
        .label("Connect")
        .valign(gtk::Align::Center)
        .build();
    add_account_row.add_suffix(&add_account_settings_btn);
    let sign_out_row = adw::ActionRow::builder()
        .title("Sign Out")
        .subtitle("Remove credentials and unmount account")
        .build();
    let sign_out_btn = gtk::Button::builder()
        .label("Sign Out")
        .valign(gtk::Align::Center)
        .css_classes(["destructive-action"])
        .sensitive(false)
        .build();
    sign_out_row.add_suffix(&sign_out_btn);
    account_group.add(&account_email_row);
    account_group.add(&account_mount_row);
    account_group.add(&account_status_row);
    account_group.add(&account_quota_row);
    account_group.add(&add_account_row);
    account_group.add(&sign_out_row);
    settings_page.add(&account_group);

    let sync_group = adw::PreferencesGroup::builder()
        .title("Sync &amp; Behavior")
        .description("Live sync preferences persisted to config.toml.")
        .build();
    let confirm_deletions_row = adw::SwitchRow::builder()
        .title("Confirm Deletions")
        .subtitle("Hold local deletions in the Deletions tab before trashing on Drive")
        .active(true)
        .sensitive(false)
        .build();
    let shared_drives_row = adw::SwitchRow::builder()
        .title("Include Shared Drives")
        .subtitle("Expose Team / Shared Drives under /Shared Drives")
        .active(true)
        .sensitive(false)
        .build();
    let shared_with_me_row = adw::SwitchRow::builder()
        .title("Include Shared with Me")
        .subtitle("Expose shared items under /Shared with Me")
        .active(true)
        .sensitive(false)
        .build();
    let poll_interval_spin = adw::SpinRow::with_range(5.0, 3600.0, 5.0);
    poll_interval_spin.set_title("Poll Interval (seconds)");
    poll_interval_spin.set_subtitle("How often to check Google Drive changes.list");
    poll_interval_spin.set_value(15.0);
    poll_interval_spin.set_sensitive(false);
    sync_group.add(&confirm_deletions_row);
    sync_group.add(&shared_drives_row);
    sync_group.add(&shared_with_me_row);
    sync_group.add(&poll_interval_spin);
    settings_page.add(&sync_group);

    let bandwidth_group = adw::PreferencesGroup::builder()
        .title("Bandwidth Limits")
        .description("Throttle background uploads and downloads (0 = unlimited).")
        .build();
    let max_upload_spin = adw::SpinRow::with_range(0.0, 1_048_576.0, 128.0);
    max_upload_spin.set_title("Max Upload Speed (KiB/s)");
    max_upload_spin.set_subtitle("0 disables upload throttling");
    max_upload_spin.set_value(0.0);
    max_upload_spin.set_sensitive(false);
    let max_download_spin = adw::SpinRow::with_range(0.0, 1_048_576.0, 128.0);
    max_download_spin.set_title("Max Download Speed (KiB/s)");
    max_download_spin.set_subtitle("0 disables download throttling");
    max_download_spin.set_value(0.0);
    max_download_spin.set_sensitive(false);
    let apply_sync_row = plain_action_row("Save Sync & Bandwidth Limits", "Apply poll interval and speed caps immediately");
    let apply_sync_btn = gtk::Button::builder()
        .label("Apply")
        .valign(gtk::Align::Center)
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    apply_sync_row.add_suffix(&apply_sync_btn);
    bandwidth_group.add(&max_upload_spin);
    bandwidth_group.add(&max_download_spin);
    bandwidth_group.add(&apply_sync_row);
    settings_page.add(&bandwidth_group);

    let cache_group = adw::PreferencesGroup::builder()
        .title("Local Cache")
        .description("Sparse 512 KiB HTTP Range blocks protected while pinned, dirty, or open.")
        .build();
    let cache_dir_row = plain_action_row("Cache Location", "—");
    let cache_dir_btn_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .valign(gtk::Align::Center)
        .build();
    let cache_move_btn = gtk::Button::builder()
        .label("Move…")
        .tooltip_text("Relocate local cache folder (works across drives)")
        .valign(gtk::Align::Center)
        .build();
    let cache_open_btn = gtk::Button::builder()
        .label("Open")
        .tooltip_text("Open local cache folder")
        .valign(gtk::Align::Center)
        .build();
    cache_dir_btn_box.append(&cache_move_btn);
    cache_dir_btn_box.append(&cache_open_btn);
    cache_dir_row.add_suffix(&cache_dir_btn_box);
    let cache_total_row = plain_action_row("Total Cached", "—");
    let cache_pinned_row = plain_action_row("Pinned Offline", "—");
    let cache_dirty_row = plain_action_row("Dirty (Pending Upload)", "—");
    let cache_evictable_row = plain_action_row("Evictable", "—");
    cache_group.add(&cache_dir_row);
    cache_group.add(&cache_total_row);
    cache_group.add(&cache_pinned_row);
    cache_group.add(&cache_dirty_row);
    cache_group.add(&cache_evictable_row);

    let preset_row = adw::ActionRow::builder()
        .title("Quick Limits")
        .subtitle("High / low watermarks")
        .build();
    let preset_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .css_classes(["linked"])
        .valign(gtk::Align::Center)
        .build();
    let presets: [(&str, u64, u64); 4] = [
        ("2 / 1 GiB", 2048, 1024),
        ("5 / 4 GiB", 5120, 4096),
        ("10 / 8 GiB", 10240, 8192),
        ("25 / 20 GiB", 25600, 20480),
    ];
    let mut preset_buttons = Vec::new();
    for (label, high_mb, low_mb) in presets {
        let btn = gtk::Button::with_label(label);
        preset_box.append(&btn);
        preset_buttons.push((btn, high_mb, low_mb));
    }
    let preset_btn_widgets: Vec<gtk::Button> =
        preset_buttons.iter().map(|(b, _, _)| b.clone()).collect();
    preset_row.add_suffix(&preset_box);
    cache_group.add(&preset_row);

    let high_spin = adw::SpinRow::with_range(64.0, 1_048_576.0, 64.0);
    high_spin.set_title("High Watermark (MiB)");
    high_spin.set_subtitle("Trigger LRU eviction when cache exceeds this size");
    high_spin.set_value(5120.0);

    let low_spin = adw::SpinRow::with_range(64.0, 1_048_576.0, 64.0);
    low_spin.set_title("Low Watermark (MiB)");
    low_spin.set_subtitle("Prune evictable chunks down to this target");
    low_spin.set_value(4096.0);

    let apply_limits_row = adw::ActionRow::builder()
        .title("Save Cache Limits")
        .build();
    let apply_limits_btn = gtk::Button::builder()
        .label("Apply")
        .valign(gtk::Align::Center)
        .css_classes(["suggested-action"])
        .build();
    apply_limits_row.add_suffix(&apply_limits_btn);

    let prune_row = adw::ActionRow::builder()
        .title("Prune Evictable Cache")
        .subtitle("Removes cached chunks while keeping pinned and dirty files safe")
        .build();
    let prune_btn = gtk::Button::builder()
        .label("Prune Now")
        .valign(gtk::Align::Center)
        .css_classes(["destructive-action"])
        .build();
    prune_row.add_suffix(&prune_btn);

    cache_group.add(&high_spin);
    cache_group.add(&low_spin);
    cache_group.add(&apply_limits_row);
    cache_group.add(&prune_row);
    settings_page.add(&cache_group);

    let stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .vexpand(true)
        .build();
    stack.add_named(&files_page, Some(Tab::Files.stack_name()));
    stack.add_named(&backups_inner_stack, Some(Tab::Backups.stack_name()));
    stack.add_named(&activity_inner_stack, Some(Tab::Activity.stack_name()));
    stack.add_named(&conflicts_inner_stack, Some(Tab::Conflicts.stack_name()));
    stack.add_named(&deletions_inner_stack, Some(Tab::Deletions.stack_name()));
    stack.add_named(&settings_page, Some(Tab::Settings.stack_name()));

    let content_toolbar = adw::ToolbarView::new();
    content_toolbar.add_top_bar(&content_header);
    content_toolbar.add_top_bar(&auth_banner);
    content_toolbar.add_top_bar(&config_banner);
    content_toolbar.set_content(Some(&stack));

    let content_page = adw::NavigationPage::builder()
        .title("Files")
        .child(&content_toolbar)
        .build();

    let split_view = adw::NavigationSplitView::builder()
        .sidebar(&sidebar_page)
        .content(&content_page)
        .min_sidebar_width(240.0)
        .max_sidebar_width(300.0)
        .build();

    {
        let sv = split_view.clone();
        sidebar_toggle_btn.connect_clicked(move |_| {
            sv.set_show_content(false);
        });
    }
    {
        let stb = sidebar_toggle_btn.clone();
        split_view.connect_collapsed_notify(move |sv| {
            stb.set_visible(sv.is_collapsed());
        });
    }

    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&split_view));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("driveway")
        .default_width(1080)
        .default_height(700)
        .content(&toast_overlay)
        .build();

    if let Ok(cond) = adw::BreakpointCondition::parse("max-width: 680sp") {
        let bp = adw::Breakpoint::new(cond);
        bp.add_setter(&split_view, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(bp);
    }

    if let Some(first_row) = sidebar_list.row_at_index(0) {
        sidebar_list.select_row(Some(&first_row));
    }

    let local_cfg_status = inspect_config_path(&opts.config_path);
    let local_cfg = Config::load_or_default(&opts.config_path).ok();
    let initial_cfg_info = ConfigInfo {
        config_path: local_cfg_status.config_path,
        resolved_path: local_cfg_status.resolved_path,
        read_only: local_cfg_status.read_only,
        nix_managed: local_cfg_status.nix_managed,
        reason: local_cfg_status.reason,
        cache_dir: local_cfg
            .as_ref()
            .map(|c| c.cache_dir.clone())
            .unwrap_or_else(default_cache_dir)
            .to_string_lossy()
            .into_owned(),
        data_dir: local_cfg
            .as_ref()
            .map(|c| c.data_dir.clone())
            .unwrap_or_else(default_data_dir)
            .to_string_lossy()
            .into_owned(),
        managed_theme: local_cfg.and_then(|c| c.theme),
    };
    let mut init_state = GuiState::new(socket_path.clone()).with_config_info(initial_cfg_info);
    init_state.theme_mode = opts.initial_theme;

    let ctrl = Rc::new(Controller {
        app: app.clone(),
        window: window.clone(),
        state: RefCell::new(init_state),
        widgets: Widgets {
            toast_overlay,
            content_title,
            account_dropdown,
            account_model,
            add_account_btn,
            status_pill,
            sidebar_list,
            activity_badge,
            conflicts_badge,
            deletions_badge,
            quota_bar,
            quota_label,
            open_folder_btn,
            open_web_btn,
            pause_btn,
            auth_banner,
            config_banner,
            search_toggle,
            search_bar,
            search_entry,
            global_search_btn,
            filter_buttons,
            stack,
            up_btn,
            breadcrumbs_box,
            files_inner_stack,
            files_status,
            files_list,
            empty_add_backup_btn,
            backups_inner_stack,
            backups_box,
            activity_inner_stack,
            activity_status,
            activity_box,
            conflicts_inner_stack,
            conflicts_box,
            deletions_inner_stack,
            deletions_box,
            config_path_row,
            config_mode_pill,
            config_target_row,
            theme_row,
            account_email_row,
            account_mount_row,
            mount_open_btn,
            mount_move_btn,
            account_status_row,
            account_quota_row,
            add_account_settings_btn,
            sign_out_btn,
            confirm_deletions_row,
            shared_drives_row,
            shared_with_me_row,
            poll_interval_spin,
            max_upload_spin,
            max_download_spin,
            apply_sync_btn,
            cache_dir_row,
            cache_move_btn,
            cache_open_btn,
            cache_total_row,
            cache_pinned_row,
            cache_dirty_row,
            cache_evictable_row,
            preset_buttons: preset_btn_widgets,
            high_spin,
            low_spin,
            apply_limits_btn,
        },
        rt: rt.clone(),
        tx: tx.clone(),
        suppress: Cell::new(false),
        account_ids: RefCell::new(Vec::new()),
        config_path: opts.config_path,
        persist_prefs: opts.persist_prefs,
        send_notifications: opts.send_notifications,
    });

    // --- Wire signals ---
    {
        let c = ctrl.clone();
        let sv = split_view.clone();
        ctrl.widgets.sidebar_list.connect_row_selected(move |_, row| {
            if c.suppress.get() {
                return;
            }
            if let Some(r) = row {
                handle_message(&c, Message::SwitchTab(Tab::from_index(r.index())));
                if sv.is_collapsed() {
                    sv.set_show_content(true);
                }
            }
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.account_dropdown.connect_selected_notify(move |dd| {
            if c.suppress.get() {
                return;
            }
            let idx = dd.selected() as usize;
            let maybe_id = c.account_ids.borrow().get(idx).cloned();
            if let Some(id) = maybe_id {
                handle_message(&c, Message::SelectAccount(id));
            }
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.open_folder_btn.connect_clicked(move |_| {
            handle_message(&c, Message::OpenMountFolder);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.open_web_btn.connect_clicked(move |_| {
            handle_message(&c, Message::OpenMyDriveWeb);
        });
    }
    {
        let c = ctrl.clone();
        open_folder_web_btn.connect_clicked(move |_| {
            handle_message(&c, Message::OpenCurrentFolderWeb);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.auth_banner.connect_button_clicked(move |_| {
            handle_message(&c, Message::ReauthenticateAccount);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.mount_open_btn.connect_clicked(move |_| {
            handle_message(&c, Message::OpenMountFolder);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.mount_move_btn.connect_clicked(move |_| {
            handle_message(&c, Message::MoveMountFolder);
        });
    }
    {
        let c = ctrl.clone();
        sync_btn.connect_clicked(move |_| {
            handle_message(&c, Message::SyncNow);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.pause_btn.connect_clicked(move |_| {
            handle_message(&c, Message::TogglePause);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.search_entry.connect_search_changed(move |entry| {
            if c.suppress.get() {
                return;
            }
            handle_message(&c, Message::SearchChanged(entry.text().to_string()));
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.global_search_btn.connect_toggled(move |b| {
            if c.suppress.get() {
                return;
            }
            handle_message(&c, Message::ToggleGlobalSearch(b.is_active()));
        });
    }
    for (filter, btn) in &ctrl.widgets.filter_buttons {
        let c = ctrl.clone();
        let f = *filter;
        btn.connect_toggled(move |b| {
            if c.suppress.get() || !b.is_active() {
                return;
            }
            handle_message(&c, Message::SetFileFilter(f));
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.up_btn.connect_clicked(move |_| {
            handle_message(&c, Message::NavigateUp);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.theme_row.connect_selected_notify(move |row| {
            if c.suppress.get() {
                return;
            }
            let pref = ThemePreference::from_index(row.selected());
            handle_message(&c, Message::SetTheme(pref));
        });
    }
    for (btn, high_mb, low_mb) in preset_buttons {
        let c = ctrl.clone();
        btn.connect_clicked(move |_| {
            handle_message(&c, Message::ApplyPresetLimits { high_mb, low_mb });
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.high_spin.connect_value_notify(move |s| {
            if c.suppress.get() {
                return;
            }
            let val = s.value().round() as u64;
            c.state.borrow_mut().high_mb_input = val.to_string();
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.low_spin.connect_value_notify(move |s| {
            if c.suppress.get() {
                return;
            }
            let val = s.value().round() as u64;
            c.state.borrow_mut().low_mb_input = val.to_string();
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.apply_limits_btn.connect_clicked(move |_| {
            handle_message(&c, Message::ApplyCacheLimits);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.cache_move_btn.connect_clicked(move |_| {
            handle_message(&c, Message::MoveCacheFolder);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.cache_open_btn.connect_clicked(move |_| {
            handle_message(&c, Message::OpenCacheFolder);
        });
    }
    {
        let c = ctrl.clone();
        prune_btn.connect_clicked(move |_| {
            handle_message(&c, Message::PruneCache);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.add_account_btn.connect_clicked(move |_| {
            handle_message(&c, Message::ShowConnectAccountDialog);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.empty_add_backup_btn.connect_clicked(move |_| {
            handle_message(&c, Message::AddBackupFolder);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.add_account_settings_btn.connect_clicked(move |_| {
            handle_message(&c, Message::ShowConnectAccountDialog);
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.sign_out_btn.connect_clicked(move |_| {
            let label = c
                .state
                .borrow()
                .active_account_status()
                .map(|a| {
                    if a.email.is_empty() {
                        a.account_id.clone()
                    } else {
                        format!("{} ({})", a.account_id, a.email)
                    }
                })
                .unwrap_or_else(|| "this account".into());
            let alert = adw::AlertDialog::new(
                Some("Sign Out of Google Account?"),
                Some(&format!(
                    "Remove stored OAuth credentials and unmount '{label}'? Cloud files in Google Drive will not be deleted."
                )),
            );
            alert.add_responses(&[("cancel", "Cancel"), ("signout", "Sign Out")]);
            alert.set_response_appearance("signout", adw::ResponseAppearance::Destructive);
            alert.set_default_response(Some("cancel"));
            alert.set_close_response("cancel");
            let c_resp = c.clone();
            alert.choose(
                Some(&c.window),
                gtk::gio::Cancellable::NONE,
                move |resp| {
                    if resp == "signout" {
                        handle_message(&c_resp, Message::SignOutAccount);
                    }
                },
            );
        });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets
            .confirm_deletions_row
            .connect_active_notify(move |row| {
                if c.suppress.get() {
                    return;
                }
                handle_message(
                    &c,
                    Message::UpdateAccountSettings {
                        confirm_deletions: Some(row.is_active()),
                        include_shared_drives: None,
                        include_shared_with_me: None,
                        poll_interval_secs: None,
                        max_upload_kbps: None,
                        max_download_kbps: None,
                    },
                );
            });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets
            .shared_drives_row
            .connect_active_notify(move |row| {
                if c.suppress.get() {
                    return;
                }
                handle_message(
                    &c,
                    Message::UpdateAccountSettings {
                        confirm_deletions: None,
                        include_shared_drives: Some(row.is_active()),
                        include_shared_with_me: None,
                        poll_interval_secs: None,
                        max_upload_kbps: None,
                        max_download_kbps: None,
                    },
                );
            });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets
            .shared_with_me_row
            .connect_active_notify(move |row| {
                if c.suppress.get() {
                    return;
                }
                handle_message(
                    &c,
                    Message::UpdateAccountSettings {
                        confirm_deletions: None,
                        include_shared_drives: None,
                        include_shared_with_me: Some(row.is_active()),
                        poll_interval_secs: None,
                        max_upload_kbps: None,
                        max_download_kbps: None,
                    },
                );
            });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets
            .poll_interval_spin
            .connect_value_notify(move |s| {
                if c.suppress.get() {
                    return;
                }
                c.state.borrow_mut().poll_interval_secs = s.value().round().max(5.0) as u64;
            });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets
            .max_upload_spin
            .connect_value_notify(move |s| {
                if c.suppress.get() {
                    return;
                }
                c.state.borrow_mut().max_upload_kbps = s.value().round().max(0.0) as u64;
            });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets
            .max_download_spin
            .connect_value_notify(move |s| {
                if c.suppress.get() {
                    return;
                }
                c.state.borrow_mut().max_download_kbps = s.value().round().max(0.0) as u64;
            });
    }
    {
        let c = ctrl.clone();
        ctrl.widgets.apply_sync_btn.connect_clicked(move |_| {
            let (poll, up, down) = {
                let st = c.state.borrow();
                (st.poll_interval_secs, st.max_upload_kbps, st.max_download_kbps)
            };
            handle_message(
                &c,
                Message::UpdateAccountSettings {
                    confirm_deletions: None,
                    include_shared_drives: None,
                    include_shared_with_me: None,
                    poll_interval_secs: Some(poll),
                    max_upload_kbps: Some(up),
                    max_download_kbps: Some(down),
                },
            );
        });
    }

    // Keyboard shortcuts: Ctrl+F local filter, Ctrl+Shift+F global search, Alt+Left parent dir, Ctrl+R / F5 sync.
    {
        let key_ctrl = gtk::EventControllerKey::new();
        let c = ctrl.clone();
        let se = ctrl.widgets.search_entry.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let has_ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let has_shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            let has_alt = mods.contains(gdk::ModifierType::ALT_MASK);
            if has_ctrl && has_shift && (key == gdk::Key::f || key == gdk::Key::F) {
                if c.state.borrow().tab != Tab::Files {
                    handle_message(&c, Message::SwitchTab(Tab::Files));
                }
                c.widgets.search_bar.set_search_mode(true);
                handle_message(&c, Message::ToggleGlobalSearch(true));
                se.grab_focus();
                return glib::Propagation::Stop;
            } else if has_ctrl && (key == gdk::Key::f || key == gdk::Key::F) {
                if c.state.borrow().tab == Tab::Files {
                    let next = !c.widgets.search_bar.is_search_mode();
                    c.widgets.search_bar.set_search_mode(next);
                    if next {
                        se.grab_focus();
                    }
                    return glib::Propagation::Stop;
                }
            } else if has_alt && key == gdk::Key::Left {
                if c.state.borrow().tab == Tab::Files {
                    handle_message(&c, Message::NavigateUp);
                    return glib::Propagation::Stop;
                }
            } else if (has_ctrl && (key == gdk::Key::r || key == gdk::Key::R))
                || key == gdk::Key::F5
            {
                handle_message(&c, Message::SyncNow);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key_ctrl);
    }

    // Persistent IPC push event subscription (with reconnect backoff).
    {
        let ev_sock = socket_path;
        let ev_tx = tx;
        rt.spawn(async move {
            let client = IpcClient::new(ev_sock);
            loop {
                match client.subscribe_events().await {
                    Ok(mut events) => {
                        let _ = ev_tx.send(Message::RefreshAll).await;
                        while let Some(ev) = events.recv().await {
                            if ev_tx.send(Message::IpcEventReceived(ev)).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(_) => {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        continue;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        });
    }

    // Consume IPC results sent from the Tokio runtime on the GTK main loop.
    let c_loop = ctrl.clone();
    glib::spawn_future_local(async move {
        while let Ok(msg) = rx.recv().await {
            handle_message(&c_loop, msg);
        }
    });

    // Lightweight 30-second fallback refresh for quota and cache statistics.
    let c_tick = ctrl.clone();
    glib::timeout_add_seconds_local(30, move || {
        handle_message(&c_tick, Message::Tick);
        glib::ControlFlow::Continue
    });

    apply_color_scheme(opts.initial_theme);
    render(&ctrl);
    refresh_all(&ctrl);
    window.present();
    (window, ctrl)
}

fn make_nav_row(icon_name: &str, label: &str, badge: Option<&gtk::Label>) -> gtk::ListBoxRow {
    let row_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(10)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();
    let img = gtk::Image::from_icon_name(icon_name);
    let lbl = gtk::Label::builder()
        .label(label)
        .halign(gtk::Align::Start)
        .hexpand(true)
        .build();
    row_box.append(&img);
    row_box.append(&lbl);
    if let Some(b) = badge {
        row_box.append(b);
    }
    gtk::ListBoxRow::builder().child(&row_box).build()
}

fn make_badge(pill_class: &str) -> gtk::Label {
    gtk::Label::builder()
        .label("0")
        .visible(false)
        .valign(gtk::Align::Center)
        .css_classes(["nav-badge", pill_class])
        .build()
}

fn plain_action_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.set_subtitle(subtitle);
    row
}

fn apply_color_scheme(pref: ThemePreference) {
    let scheme = match pref {
        ThemePreference::System => adw::ColorScheme::Default,
        ThemePreference::Light => adw::ColorScheme::ForceLight,
        ThemePreference::Dark => adw::ColorScheme::ForceDark,
    };
    adw::StyleManager::default().set_color_scheme(scheme);
}

fn show_toast(ctrl: &Controller, text: &str) {
    let toast = adw::Toast::new(text);
    toast.set_timeout(3);
    ctrl.widgets.toast_overlay.add_toast(toast);
}

fn spawn_ipc<F, Fut>(ctrl: &Controller, task_fn: F)
where
    F: FnOnce(IpcClient) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Message> + Send + 'static,
{
    let sock = ctrl.state.borrow().socket_path.clone();
    let tx = ctrl.tx.clone();
    ctrl.rt.spawn(async move {
        let msg = task_fn(IpcClient::new(sock)).await;
        let _ = tx.send(msg).await;
    });
}

fn refresh_all(ctrl: &Controller) {
    let (acc, path) = {
        let st = ctrl.state.borrow();
        (st.selected_account.clone(), st.current_path.clone())
    };
    spawn_ipc(ctrl, |c| async move {
        Message::StatusLoaded(c.status(None).await.map_err(|e| e.to_string()))
    });
    let a_dir = acc.clone();
    spawn_ipc(ctrl, move |c| async move {
        Message::DirLoaded(c.list_dir(a_dir, path).await.map_err(|e| e.to_string()))
    });
    let a_bk = acc.clone();
    spawn_ipc(ctrl, move |c| async move {
        Message::BackupsLoaded(c.list_backups(a_bk).await.map_err(|e| e.to_string()))
    });
    let a_tr = acc.clone();
    spawn_ipc(ctrl, move |c| async move {
        Message::TransfersLoaded(c.transfers(a_tr).await.map_err(|e| e.to_string()))
    });
    let a_cf = acc.clone();
    spawn_ipc(ctrl, move |c| async move {
        Message::ConflictsLoaded(c.conflicts(a_cf).await.map_err(|e| e.to_string()))
    });
    let a_del = acc;
    spawn_ipc(ctrl, move |c| async move {
        Message::DeletionsLoaded(c.pending_deletions(a_del).await.map_err(|e| e.to_string()))
    });
    spawn_ipc(ctrl, |c| async move {
        Message::CacheStatsLoaded(c.cache_stats(None).await.map_err(|e| e.to_string()))
    });
    spawn_ipc(ctrl, |c| async move {
        Message::ConfigInfoLoaded(c.config_info().await.map_err(|e| e.to_string()))
    });
}

fn refresh_dir(ctrl: &Controller) {
    let (acc, path) = {
        let st = ctrl.state.borrow();
        (st.selected_account.clone(), st.current_path.clone())
    };
    spawn_ipc(ctrl, move |c| async move {
        Message::DirLoaded(c.list_dir(acc, path).await.map_err(|e| e.to_string()))
    });
}

fn trigger_global_search(ctrl: &Controller) {
    let (acc, query, active) = {
        let st = ctrl.state.borrow();
        (
            st.selected_account.clone(),
            st.search_query.trim().to_string(),
            st.global_search,
        )
    };
    if !active || query.is_empty() {
        return;
    }
    spawn_ipc(ctrl, move |c| async move {
        Message::SearchResultsLoaded(
            c.search(acc, query, Some(100))
                .await
                .map_err(|e| e.to_string()),
        )
    });
}

fn send_auth_notification(ctrl: &Controller, account_id: &str) {
    if !ctrl.send_notifications {
        return;
    }
    let notif = gtk::gio::Notification::new("Google Drive Sign-In Required");
    notif.set_body(Some(&format!(
        "Session expired for account '{account_id}'. Open driveway to sign in again."
    )));
    ctrl.app
        .send_notification(Some(&format!("auth-{account_id}")), &notif);
}

fn handle_message(ctrl: &Rc<Controller>, msg: Message) {
    let prev_auth: HashMap<String, bool> = ctrl
        .state
        .borrow()
        .accounts
        .iter()
        .map(|a| (a.account_id.clone(), a.auth_required))
        .collect();

    ctrl.state.borrow_mut().apply_pure(&msg);

    match msg {
        Message::Tick | Message::RefreshAll => refresh_all(ctrl),
        Message::SelectAccount(_) | Message::NavigateDir(_) | Message::NavigateUp => {
            refresh_dir(ctrl);
        }
        Message::SearchChanged(_) | Message::ToggleGlobalSearch(true) => {
            trigger_global_search(ctrl);
        }
        Message::SetTheme(pref) => {
            apply_color_scheme(pref);
            if ctrl.persist_prefs {
                let _ = (GuiPrefs { theme: pref }).save_to(&GuiPrefs::default_path());
            }
        }
        Message::OpenMyDriveWeb => match std::process::Command::new("xdg-open")
            .arg(MY_DRIVE_WEB_URL)
            .spawn()
        {
            Ok(_) => show_toast(ctrl, "Opened My Drive in browser"),
            Err(e) => show_toast(ctrl, &format!("Could not open browser: {e}")),
        },
        Message::OpenCurrentFolderWeb => {
            let url = ctrl.state.borrow().current_folder_web_url();
            match std::process::Command::new("xdg-open").arg(&url).spawn() {
                Ok(_) => show_toast(ctrl, "Opened folder in Google Drive"),
                Err(e) => show_toast(ctrl, &format!("Could not open browser: {e}")),
            }
        }
        Message::OpenInDrive(url) => match std::process::Command::new("xdg-open").arg(&url).spawn()
        {
            Ok(_) => show_toast(ctrl, "Opened in Google Drive"),
            Err(e) => show_toast(ctrl, &format!("Could not open browser: {e}")),
        },
        Message::CopyDriveLink(url) => {
            if let Some(display) = gdk::Display::default() {
                display.clipboard().set_text(&url);
                show_toast(ctrl, "Copied Google Drive link");
            }
        }
        Message::ShowFileDetails(node) => show_file_details_dialog(ctrl, &node),
        Message::EditBackup(backup) => show_edit_backup_dialog(ctrl, &backup),
        Message::SaveBackupEdit {
            backup_id,
            remote_path,
            mirror_deletions,
            excludes,
        } => {
            let acc = ctrl.state.borrow().selected_account.clone();
            let remote_opt = (!remote_path.trim().is_empty()).then(|| remote_path.trim().to_string());
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .update_backup(acc, backup_id.clone(), remote_opt, Some(mirror_deletions), Some(excludes))
                    .await
                    .map(|_| format!("Updated backup '{backup_id}'"))
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::ReauthenticateAccount => reauthenticate_active_account(ctrl),
        Message::SignOutAccount => {
            if ctrl.state.borrow().config_info.read_only {
                show_toast(ctrl, "Configuration is read-only — remove account in your config file");
            } else {
                sign_out_active_account(ctrl);
            }
        }
        Message::UpdateAccountSettings {
            confirm_deletions,
            include_shared_drives,
            include_shared_with_me,
            poll_interval_secs,
            max_upload_kbps,
            max_download_kbps,
        } => {
            let acc = ctrl.state.borrow().selected_account.clone();
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .update_account_settings(
                        acc,
                        confirm_deletions,
                        include_shared_drives,
                        include_shared_with_me,
                        poll_interval_secs,
                        max_upload_kbps,
                        max_download_kbps,
                    )
                    .await
                    .map(|_| "Saved account settings".to_string())
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::ShowConnectAccountDialog => {
            if ctrl.state.borrow().config_info.read_only {
                show_toast(ctrl, "Configuration is read-only — declare accounts in your config file");
            } else {
                show_connect_account_dialog(ctrl);
            }
        }
        Message::ConfigInfoLoaded(Ok(ref info)) => {
            if info.read_only {
                if let Some(pref) = info
                    .managed_theme
                    .as_deref()
                    .and_then(ThemePreference::from_str_opt)
                {
                    apply_color_scheme(pref);
                }
            }
        }
        Message::StatusLoaded(Ok(ref accounts)) => {
            for acc in accounts {
                let was = prev_auth.get(&acc.account_id).copied().unwrap_or(false);
                if acc.auth_required && !was {
                    send_auth_notification(ctrl, &acc.account_id);
                }
            }
        }
        Message::IpcEventReceived(ev) => match ev {
            IpcEvent::ConflictDetected(rec) => {
                if ctrl.send_notifications {
                    let notif = gtk::gio::Notification::new("Sync Conflict Detected");
                    notif.set_body(Some(&rec.local_path));
                    ctrl.app
                        .send_notification(Some(&format!("conflict-{}", rec.id)), &notif);
                }
            }
            IpcEvent::DeletionPending(rec) => {
                if ctrl.send_notifications {
                    let notif = gtk::gio::Notification::new("Confirm Google Drive Deletion");
                    notif.set_body(Some(&format!(
                        "{} — open Deletions to delete from Drive or restore",
                        rec.local_path
                    )));
                    ctrl.app
                        .send_notification(Some(&format!("deletion-{}", rec.id)), &notif);
                }
                refresh_dir(ctrl);
            }
            IpcEvent::StatusChanged {
                account_id,
                auth_required,
                ..
            } => {
                let was = prev_auth.get(&account_id).copied().unwrap_or(false);
                if auth_required && !was {
                    send_auth_notification(ctrl, &account_id);
                }
            }
            IpcEvent::BackupsChanged
            | IpcEvent::AccountsChanged
            | IpcEvent::ConflictResolved { .. }
            | IpcEvent::DeletionResolved { .. } => refresh_all(ctrl),
            IpcEvent::TransferUpdated(_) | IpcEvent::TransferRemoved { .. } => {}
        },
        Message::PinToggle {
            path,
            pin,
            recursive,
        } => {
            let acc = ctrl.state.borrow().selected_account.clone();
            spawn_ipc(ctrl, move |c| async move {
                let res = if pin {
                    c.pin(acc, path.clone(), recursive)
                        .await
                        .map(|n| format!("Pinned {path} ({n} file(s))"))
                } else {
                    c.unpin(acc, path.clone(), recursive)
                        .await
                        .map(|n| format!("Unpinned {path} ({n} file(s))"))
                };
                Message::ActionDone(res.map_err(|e| e.to_string()))
            });
        }
        Message::ResolveConflict {
            conflict_id,
            resolution,
        } => {
            let acc = ctrl.state.borrow().selected_account.clone();
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .resolve_conflict(acc, conflict_id, resolution)
                    .await
                    .map(|_| format!("Resolved conflict #{conflict_id}"))
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::ResolveDeletion {
            deletion_id,
            action,
        } => {
            let acc = ctrl.state.borrow().selected_account.clone();
            let done_msg = match action {
                PendingDeletionAction::ConfirmDelete => format!("Deleted item #{deletion_id} from Drive"),
                PendingDeletionAction::Restore => format!("Restored item #{deletion_id}"),
            };
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .resolve_deletion(acc, deletion_id, action)
                    .await
                    .map(|_| done_msg)
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::ResolveAllDeletions(action) => {
            let (acc, ids): (Option<String>, Vec<i64>) = {
                let st = ctrl.state.borrow();
                (
                    st.selected_account.clone(),
                    st.pending_deletions.iter().map(|d| d.id).collect(),
                )
            };
            if !ids.is_empty() {
                let count = ids.len();
                spawn_ipc(ctrl, move |c| async move {
                    for id in ids {
                        if let Err(e) = c.resolve_deletion(acc.clone(), id, action).await {
                            return Message::ActionDone(Err(e.to_string()));
                        }
                    }
                    let done_msg = match action {
                        PendingDeletionAction::ConfirmDelete => {
                            format!("Deleted {count} item(s) from Google Drive")
                        }
                        PendingDeletionAction::Restore => format!("Restored {count} item(s)"),
                    };
                    Message::ActionDone(Ok(done_msg))
                });
            }
        }
        Message::MoveMountFolder => {
            let dialog = gtk::FileDialog::builder()
                .title("Choose New Google Drive Folder")
                .modal(true)
                .build();
            if let Some(parent) = ctrl
                .state
                .borrow()
                .active_account_status()
                .and_then(|a| PathBuf::from(&a.mount_point).parent().map(PathBuf::from))
                .filter(|p| p.exists())
            {
                dialog.set_initial_folder(Some(&gtk::gio::File::for_path(parent)));
            }
            let c = ctrl.clone();
            dialog.select_folder(
                Some(&ctrl.window),
                gtk::gio::Cancellable::NONE,
                move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            handle_message(&c, Message::MoveMountConfirmed(path));
                        }
                    }
                },
            );
        }
        Message::MoveMountConfirmed(new_path) => {
            let acc = ctrl.state.borrow().selected_account.clone();
            let path_str = new_path.to_string_lossy().into_owned();
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .move_mount(acc, path_str.clone())
                    .await
                    .map(|_| format!("Moved Google Drive folder to {path_str}"))
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::AddBackupFolder => {
            let dialog = gtk::FileDialog::builder()
                .title("Choose Local Folder to Back Up")
                .modal(true)
                .build();
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.exists()) {
                dialog.set_initial_folder(Some(&gtk::gio::File::for_path(home)));
            }
            let c = ctrl.clone();
            dialog.select_folder(
                Some(&ctrl.window),
                gtk::gio::Cancellable::NONE,
                move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            handle_message(&c, Message::AddBackupConfirmed(path));
                        }
                    }
                },
            );
        }
        Message::AddBackupConfirmed(path) => {
            let acc = ctrl.state.borrow().selected_account.clone();
            let path_str = path.to_string_lossy().into_owned();
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .add_backup(acc, path_str, None, false, None)
                    .await
                    .map(|b| format!("Backing up {} → {}", b.local_path, b.remote_path))
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::RemoveBackup(backup_id) => {
            let acc = ctrl.state.borrow().selected_account.clone();
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .remove_backup(acc, backup_id.clone())
                    .await
                    .map(|_| format!("Stopped backing up '{backup_id}' (cloud files kept)"))
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::ToggleBackupEnabled { backup_id, enabled } => {
            let acc = ctrl.state.borrow().selected_account.clone();
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .set_backup_enabled(acc, backup_id.clone(), enabled)
                    .await
                    .map(|_| {
                        if enabled {
                            format!("Enabled backup '{backup_id}'")
                        } else {
                            format!("Paused backup '{backup_id}'")
                        }
                    })
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::RunBackupsNow => {
            let acc = ctrl.state.borrow().selected_account.clone();
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .run_backups_now(acc)
                    .await
                    .map(|_| "Backup scan completed".to_string())
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::SyncNow => {
            let acc = ctrl.state.borrow().selected_account.clone();
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .sync_now(acc)
                    .await
                    .map(|_| "Sync completed".to_string())
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::TogglePause => {
            let (acc, next_paused) = {
                let st = ctrl.state.borrow();
                let paused = st
                    .active_account_status()
                    .map(|a| a.paused)
                    .unwrap_or(false);
                (st.selected_account.clone(), !paused)
            };
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .set_paused(acc, next_paused)
                    .await
                    .map(|_| {
                        if next_paused {
                            "Sync paused".to_string()
                        } else {
                            "Sync resumed".to_string()
                        }
                    })
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::ApplyCacheLimits => {
            let parsed = ctrl.state.borrow().parse_cache_limits();
            match parsed {
                Ok((high, low)) => {
                    spawn_ipc(ctrl, move |c| async move {
                        let res = c
                            .set_cache_limits(high, low)
                            .await
                            .map(|_| "Updated cache watermarks".to_string())
                            .map_err(|e| e.to_string());
                        Message::ActionDone(res)
                    });
                }
                Err(err) => {
                    ctrl.state.borrow_mut().status_banner = err.clone();
                    ctrl.state.borrow_mut().banner_is_error = true;
                    show_toast(ctrl, &err);
                }
            }
        }
        Message::ApplyPresetLimits { high_mb, low_mb } => {
            let high = high_mb * 1024 * 1024;
            let low = low_mb * 1024 * 1024;
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .set_cache_limits(high, low)
                    .await
                    .map(|_| format!("Cache limits set to {high_mb} / {low_mb} MiB"))
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::PruneCache => {
            let acc = ctrl.state.borrow().selected_account.clone();
            spawn_ipc(ctrl, move |c| async move {
                Message::Pruned(c.cache_prune(acc, None).await.map_err(|e| e.to_string()))
            });
        }
        Message::MoveCacheFolder => {
            let dialog = gtk::FileDialog::builder()
                .title("Choose New Local Cache Folder")
                .modal(true)
                .build();
            let cache_parent = PathBuf::from(&ctrl.state.borrow().config_info.cache_dir)
                .parent()
                .map(PathBuf::from)
                .filter(|p| p.exists());
            if let Some(parent) = cache_parent {
                dialog.set_initial_folder(Some(&gtk::gio::File::for_path(parent)));
            }
            let c = ctrl.clone();
            dialog.select_folder(
                Some(&ctrl.window),
                gtk::gio::Cancellable::NONE,
                move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            handle_message(&c, Message::MoveCacheConfirmed(path));
                        }
                    }
                },
            );
        }
        Message::MoveCacheConfirmed(new_path) => {
            let path_str = new_path.to_string_lossy().into_owned();
            show_toast(ctrl, "Moving local cache…");
            spawn_ipc(ctrl, move |c| async move {
                let res = c
                    .move_cache(path_str.clone())
                    .await
                    .map(|_| format!("Moved local cache to {path_str}"))
                    .map_err(|e| e.to_string());
                Message::ActionDone(res)
            });
        }
        Message::OpenCacheFolder => {
            let cache_dir = ctrl.state.borrow().config_info.cache_dir.clone();
            if cache_dir.is_empty() {
                show_toast(ctrl, "Cache folder path unavailable");
            } else {
                match std::process::Command::new("xdg-open").arg(&cache_dir).spawn() {
                    Ok(_) => show_toast(ctrl, &format!("Opened {cache_dir}")),
                    Err(e) => show_toast(ctrl, &format!("Could not open folder: {e}")),
                }
            }
        }
        Message::OpenMountFolder => {
            let maybe_mnt = ctrl
                .state
                .borrow()
                .active_account_status()
                .map(|a| a.mount_point.clone());
            match maybe_mnt {
                Some(mnt) => match std::process::Command::new("xdg-open").arg(&mnt).spawn() {
                    Ok(_) => show_toast(ctrl, &format!("Opened {mnt}")),
                    Err(e) => show_toast(ctrl, &format!("Could not open folder: {e}")),
                },
                None => show_toast(ctrl, "No active account mount point available"),
            }
        }
        Message::ActionDone(Ok(text)) => {
            show_toast(ctrl, &text);
            refresh_all(ctrl);
        }
        Message::ActionDone(Err(err)) => {
            show_toast(ctrl, &format!("Error: {err}"));
        }
        Message::Pruned(Ok(r)) => {
            show_toast(
                ctrl,
                &format!(
                    "Pruned {} ({} chunks)",
                    format_bytes(r.freed_bytes),
                    r.removed_chunks
                ),
            );
            refresh_all(ctrl);
        }
        Message::Pruned(Err(err)) => {
            show_toast(ctrl, &format!("Prune failed: {err}"));
        }
        _ => {}
    }

    render(ctrl);
}

fn render(ctrl: &Rc<Controller>) {
    ctrl.suppress.set(true);
    let st = ctrl.state.borrow();
    let w = &ctrl.widgets;

    // Header & stack
    let tab_index = Tab::ALL
        .iter()
        .position(|t| *t == st.tab)
        .unwrap_or(0) as i32;
    if let Some(row) = w.sidebar_list.row_at_index(tab_index) {
        w.sidebar_list.select_row(Some(&row));
    }
    w.content_title.set_title(st.tab.title());
    let subtitle = match st.tab {
        Tab::Files => st.current_path.as_str(),
        Tab::Backups => "Back up local folders into My Drive",
        Tab::Activity => "Active uploads & downloads",
        Tab::Conflicts => "Resolve divergent edits",
        Tab::Deletions => "Confirm removal from Google Drive or restore",
        Tab::Settings => "Appearance, account & cache",
    };
    w.content_title.set_subtitle(subtitle);
    w.stack.set_visible_child_name(st.tab.stack_name());
    let on_files = st.tab == Tab::Files;
    w.search_toggle.set_visible(on_files);
    if !on_files && w.search_bar.is_search_mode() {
        w.search_bar.set_search_mode(false);
    }

    // Account selector
    let new_ids: Vec<String> = st.accounts.iter().map(|a| a.account_id.clone()).collect();
    if *ctrl.account_ids.borrow() != new_ids {
        let old_len = w.account_model.n_items();
        let labels: Vec<String> = st
            .accounts
            .iter()
            .map(|a| {
                if a.email.is_empty() {
                    a.account_id.clone()
                } else {
                    format!("{} ({})", a.account_id, a.email)
                }
            })
            .collect();
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        w.account_model.splice(0, old_len, &label_refs);
        *ctrl.account_ids.borrow_mut() = new_ids.clone();
    }
    w.account_dropdown.set_visible(!new_ids.is_empty());
    if let Some(sel) = st.selected_account.as_deref() {
        if let Some(pos) = new_ids.iter().position(|id| id == sel) {
            w.account_dropdown.set_selected(pos as u32);
        }
    }

    // Live status pill
    let active_auth_required = st
        .active_account_status()
        .is_some_and(|a| a.auth_required);
    w.auth_banner.set_revealed(active_auth_required);

    let cfg_ro = st.config_info.read_only;
    let ro_tip = if st.config_info.nix_managed {
        "Managed declaratively via Nix configuration"
    } else {
        "Configuration file is read-only"
    };
    if cfg_ro {
        w.config_banner.set_title(if st.config_info.nix_managed {
            "Managed by Nix (read-only) — edit your Nix configuration to change settings"
        } else {
            "Configuration file is read-only — editing settings is disabled"
        });
    }
    w.config_banner
        .set_revealed(cfg_ro && matches!(st.tab, Tab::Settings | Tab::Backups));
    w.add_account_btn.set_sensitive(!cfg_ro);
    w.add_account_btn.set_tooltip_text(Some(if cfg_ro {
        ro_tip
    } else {
        "Connect Google Account"
    }));
    let (pill_text, pill_class) = if !st.connected {
        ("Disconnected", "pill-muted")
    } else if active_auth_required {
        ("Sign-in Required", "pill-conflict")
    } else if !st.conflicts.is_empty() {
        ("Attention: Conflicts", "pill-conflict")
    } else if !st.pending_deletions.is_empty() {
        ("Confirm Deletions", "pill-dirty")
    } else if let Some(acc) = st.active_account_status() {
        if acc.paused {
            ("Paused", "pill-dirty")
        } else if !acc.online {
            ("Offline", "pill-muted")
        } else if acc.syncing {
            ("Syncing…", "pill-cached")
        } else {
            ("Up to date", "pill-pinned")
        }
    } else {
        ("Connected", "pill-pinned")
    };
    set_pill(&w.status_pill, pill_text, pill_class);

    w.global_search_btn.set_active(st.global_search);
    w.search_entry.set_placeholder_text(Some(if st.global_search {
        "Search entire Google Drive…"
    } else {
        "Filter files in current folder…"
    }));

    // Sidebar badges
    update_badge(&w.activity_badge, st.transfers.len());
    update_badge(&w.conflicts_badge, st.conflicts.len());
    update_badge(&w.deletions_badge, st.pending_deletions.len());

    // Header buttons
    w.open_folder_btn
        .set_sensitive(st.active_account_status().is_some());
    let paused = st
        .active_account_status()
        .map(|a| a.paused)
        .unwrap_or(false);
    w.pause_btn.set_icon_name(if paused {
        "media-playback-start-symbolic"
    } else {
        "media-playback-pause-symbolic"
    });
    w.pause_btn.set_tooltip_text(Some(if paused {
        "Resume Sync"
    } else {
        "Pause Sync"
    }));

    // Quota bar in sidebar
    if let Some(acc) = st.active_account_status() {
        if let Some(limit) = acc.quota_limit.filter(|l| *l > 0) {
            let frac = (acc.quota_usage as f64 / limit as f64).clamp(0.0, 1.0);
            w.quota_bar.set_fraction(frac);
            w.quota_label.set_label(&format!(
                "{} of {} used",
                format_bytes(acc.quota_usage),
                format_bytes(limit)
            ));
        } else {
            w.quota_bar.set_fraction(0.0);
            w.quota_label
                .set_label(&format!("{} used", format_bytes(acc.quota_usage)));
        }
    } else {
        w.quota_bar.set_fraction(0.0);
        w.quota_label.set_label("Storage unavailable");
    }

    // Filter chips state
    for (f, btn) in &w.filter_buttons {
        btn.set_active(*f == st.file_filter);
    }

    // Files view
    render_files_view(ctrl, &st);
    // Backups view
    render_backups_view(ctrl, &st);
    // Activity view
    render_activity_view(&st, w);
    // Conflicts view
    render_conflicts_view(ctrl, &st);
    // Deletions view
    render_deletions_view(ctrl, &st);
    // Settings view
    render_settings_view(&st, w);

    ctrl.suppress.set(false);
}

fn render_files_view(ctrl: &Rc<Controller>, st: &GuiState) {
    let w = &ctrl.widgets;
    w.up_btn.set_sensitive(st.current_path != "/");

    clear_box(&w.breadcrumbs_box);
    let crumbs = path_breadcrumbs(&st.current_path);
    let last_idx = crumbs.len().saturating_sub(1);
    for (idx, (label, path)) in crumbs.into_iter().enumerate() {
        if idx > 0 {
            let sep = gtk::Label::new(Some("/"));
            sep.set_opacity(0.45);
            w.breadcrumbs_box.append(&sep);
        }
        let btn = gtk::Button::builder()
            .label(&label)
            .css_classes(if idx == last_idx {
                vec!["flat", "heading"]
            } else {
                vec!["flat"]
            })
            .build();
        let c = ctrl.clone();
        btn.connect_clicked(move |_| {
            handle_message(&c, Message::NavigateDir(path.clone()));
        });
        w.breadcrumbs_box.append(&btn);
    }

    w.files_list.remove_all();
    let filtered = st.filtered_entries();
    let show_parent_path = st.global_search && !st.search_query.trim().is_empty();
    if !st.connected {
        w.files_status.set_icon_name(Some("network-offline-symbolic"));
        w.files_status.set_title("Disconnected");
        w.files_status.set_description(Some(&st.status_banner));
        w.files_inner_stack.set_visible_child_name("empty");
        return;
    }
    if filtered.is_empty() {
        w.files_status.set_icon_name(Some("folder-symbolic"));
        if show_parent_path {
            w.files_status.set_title("No Matching Files");
            w.files_status
                .set_description(Some("No items across Google Drive matched your search query."));
        } else if st.entries.is_empty() {
            w.files_status.set_title("Folder is Empty");
            w.files_status
                .set_description(Some("No synced items in this directory yet."));
        } else {
            w.files_status.set_title("No Matching Files");
            w.files_status
                .set_description(Some("Try adjusting your search query or filter."));
        }
        w.files_inner_stack.set_visible_child_name("empty");
        return;
    }

    for node in filtered {
        w.files_list
            .append(&build_file_row(ctrl, node, show_parent_path));
    }
    w.files_inner_stack.set_visible_child_name("list");
}

fn build_file_row(
    ctrl: &Rc<Controller>,
    node: &NodeSummary,
    show_parent_path: bool,
) -> adw::ActionRow {
    let icon_name = match node.kind {
        NodeKind::Folder | NodeKind::VirtualFolder => "folder-symbolic",
        NodeKind::GoogleDocStub => "x-office-document-symbolic",
        NodeKind::Shortcut => "emblem-symbolic-link-symbolic",
        NodeKind::File => "text-x-generic-symbolic",
    };

    let mut sub_parts = Vec::new();
    if show_parent_path {
        let parent = node
            .path
            .rsplit_once('/')
            .map(|(p, _)| if p.is_empty() { "/" } else { p })
            .unwrap_or("/");
        sub_parts.push(parent.to_string());
    }
    match node.kind {
        NodeKind::Folder => sub_parts.push("Folder".to_string()),
        NodeKind::VirtualFolder => sub_parts.push("Virtual Folder".to_string()),
        NodeKind::GoogleDocStub => sub_parts.push("Google Doc".to_string()),
        NodeKind::Shortcut => sub_parts.push("Shortcut".to_string()),
        NodeKind::File => sub_parts.push(format_bytes(node.size)),
    }
    if node.read_only {
        sub_parts.push("Read-only".to_string());
    }

    let row = adw::ActionRow::builder()
        .title(&node.name)
        .subtitle(sub_parts.join(" · "))
        .build();
    row.set_use_markup(false);
    row.add_prefix(&gtk::Image::from_icon_name(icon_name));

    let (state_text, state_class) = match node.local_state {
        LocalState::Pinned => ("Pinned", "pill-pinned"),
        LocalState::Cached => ("Cached", "pill-cached"),
        LocalState::CloudOnly => ("Cloud Only", "pill-cloud"),
        LocalState::Dirty => ("Dirty", "pill-dirty"),
        LocalState::Syncing => ("Syncing", "pill-cached"),
        LocalState::Conflict => ("Conflict", "pill-conflict"),
    };
    let pill = gtk::Label::builder()
        .label(state_text)
        .valign(gtk::Align::Center)
        .css_classes(["drive-pill", state_class])
        .build();
    row.add_suffix(&pill);

    let web_url = node
        .web_view_link
        .clone()
        .or_else(|| drive_web_url(node.kind, &node.remote_id, None));
    if let Some(target_url) = web_url {
        let tooltip = match node.kind {
            NodeKind::File => "Preview in Google Drive",
            NodeKind::Folder | NodeKind::VirtualFolder => "Open Folder in Google Drive",
            NodeKind::GoogleDocStub => "Open in Google Docs",
            NodeKind::Shortcut => "Open in Google Drive",
        };
        let open_btn = gtk::Button::builder()
            .icon_name("web-browser-symbolic")
            .tooltip_text(tooltip)
            .css_classes(["flat"])
            .valign(gtk::Align::Center)
            .build();
        let c = ctrl.clone();
        open_btn.connect_clicked(move |_| {
            handle_message(&c, Message::OpenInDrive(target_url.clone()));
        });
        row.add_suffix(&open_btn);
    }

    let info_btn = gtk::Button::builder()
        .icon_name("dialog-information-symbolic")
        .tooltip_text("File Details")
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build();
    {
        let c = ctrl.clone();
        let node_c = node.clone();
        info_btn.connect_clicked(move |_| {
            handle_message(&c, Message::ShowFileDetails(node_c.clone()));
        });
    }
    row.add_suffix(&info_btn);

    if matches!(node.kind, NodeKind::File | NodeKind::Folder) {
        let pin_btn = gtk::Button::builder()
            .label(if node.pinned { "Unpin" } else { "Pin" })
            .valign(gtk::Align::Center)
            .tooltip_text(if node.pinned {
                "Allow cache eviction"
            } else {
                "Keep available offline"
            })
            .build();
        let c = ctrl.clone();
        let path = node.path.clone();
        let next_pin = !node.pinned;
        let recursive = node.kind == NodeKind::Folder;
        pin_btn.connect_clicked(move |_| {
            handle_message(
                &c,
                Message::PinToggle {
                    path: path.clone(),
                    pin: next_pin,
                    recursive,
                },
            );
        });
        row.add_suffix(&pin_btn);
    }

    row.set_activatable(true);
    if node.kind.is_dir() {
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let c = ctrl.clone();
        let target_path = node.path.clone();
        row.connect_activated(move |_| {
            handle_message(&c, Message::NavigateDir(target_path.clone()));
        });
    } else {
        let c = ctrl.clone();
        let node_c = node.clone();
        row.connect_activated(move |_| {
            handle_message(&c, Message::ShowFileDetails(node_c.clone()));
        });
    }

    row
}

fn render_backups_view(ctrl: &Rc<Controller>, st: &GuiState) {
    let editable = !st.config_info.read_only;
    let ro_tip = if st.config_info.nix_managed {
        "Managed declaratively via Nix configuration"
    } else {
        "Configuration file is read-only"
    };
    ctrl.widgets.empty_add_backup_btn.set_sensitive(editable);
    ctrl.widgets
        .empty_add_backup_btn
        .set_tooltip_text(if editable { None } else { Some(ro_tip) });

    clear_box(&ctrl.widgets.backups_box);
    if st.backups.is_empty() {
        ctrl.widgets.backups_inner_stack.set_visible_child_name("empty");
        return;
    }

    let summary_group = adw::PreferencesGroup::builder()
        .title("Local Folder Backups")
        .description(
            "Selected folders stay on your local disk and continuously back up into My Drive (/Backups/&lt;host&gt;/...).",
        )
        .build();
    let summary_row = adw::ActionRow::builder()
        .title(format!("{} folder(s) backed up", st.backups.len()))
        .build();
    let action_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .valign(gtk::Align::Center)
        .build();
    let add_btn = gtk::Button::builder()
        .label("Add Local Folder…")
        .css_classes(["suggested-action"])
        .sensitive(editable)
        .tooltip_text(if editable {
            "Back up a local folder to My Drive"
        } else {
            ro_tip
        })
        .build();
    {
        let c = ctrl.clone();
        add_btn.connect_clicked(move |_| {
            handle_message(&c, Message::AddBackupFolder);
        });
    }
    let run_btn = gtk::Button::builder()
        .label("Back Up Now")
        .build();
    {
        let c = ctrl.clone();
        run_btn.connect_clicked(move |_| {
            handle_message(&c, Message::RunBackupsNow);
        });
    }
    action_box.append(&add_btn);
    action_box.append(&run_btn);
    summary_row.add_suffix(&action_box);
    summary_group.add(&summary_row);
    ctrl.widgets.backups_box.append(&summary_group);

    let items_group = adw::PreferencesGroup::builder()
        .title("Backed Up Folders")
        .build();
    let now = Utc::now().timestamp();
    for b in &st.backups {
        let state_text = if let Some(ref err) = b.last_error {
            format!("Error: {err}")
        } else if !b.enabled {
            "Paused".to_string()
        } else if let Some(ts) = b.last_scan_at {
            format!("Scanned {}", format_relative_time(ts, now))
        } else {
            "Pending scan".to_string()
        };
        let mut sub = format!(
            "→ {} · {} file(s) · {state_text}",
            b.remote_path, b.tracked_files
        );
        if !b.excludes.is_empty() {
            sub.push_str(&format!(" · {} exclude(s)", b.excludes.len()));
        }
        let row = plain_action_row(&b.local_path, &sub);
        row.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));

        let controls = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .valign(gtk::Align::Center)
            .build();
        let edit_btn = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .css_classes(["flat"])
            .valign(gtk::Align::Center)
            .sensitive(editable)
            .tooltip_text(if editable {
                "Edit backup folder & exclude patterns"
            } else {
                ro_tip
            })
            .build();
        {
            let c = ctrl.clone();
            let b_c = b.clone();
            edit_btn.connect_clicked(move |_| {
                handle_message(&c, Message::EditBackup(b_c.clone()));
            });
        }
        let sw = gtk::Switch::builder()
            .active(b.enabled)
            .valign(gtk::Align::Center)
            .sensitive(editable)
            .tooltip_text(if editable {
                "Enable or pause folder backup"
            } else {
                ro_tip
            })
            .build();
        {
            let c = ctrl.clone();
            let id = b.id.clone();
            sw.connect_active_notify(move |switch| {
                if c.suppress.get() {
                    return;
                }
                handle_message(
                    &c,
                    Message::ToggleBackupEnabled {
                        backup_id: id.clone(),
                        enabled: switch.is_active(),
                    },
                );
            });
        }
        let rm_btn = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .css_classes(["flat"])
            .valign(gtk::Align::Center)
            .sensitive(editable)
            .tooltip_text(if editable {
                "Stop backing up folder (keeps files on Drive)"
            } else {
                ro_tip
            })
            .build();
        {
            let c = ctrl.clone();
            let id = b.id.clone();
            rm_btn.connect_clicked(move |_| {
                handle_message(&c, Message::RemoveBackup(id.clone()));
            });
        }
        controls.append(&edit_btn);
        controls.append(&sw);
        controls.append(&rm_btn);
        row.add_suffix(&controls);
        items_group.add(&row);
    }
    ctrl.widgets.backups_box.append(&items_group);
    ctrl.widgets.backups_inner_stack.set_visible_child_name("list");
}

fn render_activity_view(st: &GuiState, w: &Widgets) {
    clear_box(&w.activity_box);
    if st.transfers.is_empty() {
        w.activity_status.set_title(if st.connected {
            "All Caught Up"
        } else {
            "Disconnected"
        });
        w.activity_status.set_description(Some(if st.connected {
            "No active uploads or downloads."
        } else {
            "Reconnect to drivewayd to monitor live transfers."
        }));
        w.activity_inner_stack.set_visible_child_name("empty");
        return;
    }

    let total_done: u64 = st.transfers.iter().map(|t| t.bytes_done).sum();
    let total_size: u64 = st.transfers.iter().map(|t| t.bytes_total).sum();
    let summary_group = adw::PreferencesGroup::builder()
        .title("Summary")
        .build();
    summary_group.add(&plain_action_row(
        &format!("{} active transfer(s)", st.transfers.len()),
        &format!("{} of {}", format_bytes(total_done), format_bytes(total_size)),
    ));
    w.activity_box.append(&summary_group);

    let group = adw::PreferencesGroup::builder()
        .title("Transfers")
        .build();
    for tr in &st.transfers {
        let icon = match tr.direction {
            TransferDirection::Upload => "go-up-symbolic",
            TransferDirection::Download => "go-down-symbolic",
        };
        let state_str = match tr.state {
            TransferState::Queued => "Queued",
            TransferState::Active => "Transferring",
            TransferState::Retrying => "Retrying",
            TransferState::Failed => "Failed",
        };
        let mut sub = format!(
            "{state_str} · {} / {}",
            format_bytes(tr.bytes_done),
            format_bytes(tr.bytes_total)
        );
        if let Some(ref err) = tr.error {
            sub.push_str(&format!(" · {err}"));
        }
        let row = plain_action_row(&tr.path, &sub);
        row.add_prefix(&gtk::Image::from_icon_name(icon));

        let bar = gtk::ProgressBar::builder()
            .width_request(140)
            .valign(gtk::Align::Center)
            .fraction(if tr.bytes_total > 0 {
                (tr.bytes_done as f64 / tr.bytes_total as f64).clamp(0.0, 1.0)
            } else {
                0.0
            })
            .build();
        row.add_suffix(&bar);
        group.add(&row);
    }
    w.activity_box.append(&group);
    w.activity_inner_stack.set_visible_child_name("list");
}

fn render_conflicts_view(ctrl: &Rc<Controller>, st: &GuiState) {
    clear_box(&ctrl.widgets.conflicts_box);
    if st.conflicts.is_empty() {
        ctrl.widgets.conflicts_inner_stack.set_visible_child_name("empty");
        return;
    }

    let now = Utc::now().timestamp();
    for conflict in &st.conflicts {
        let group = adw::PreferencesGroup::builder()
            .title(glib::markup_escape_text(&conflict.local_path))
            .description(glib::markup_escape_text(&format!(
                "Detected {}",
                format_relative_time(conflict.detected_at, now)
            )))
            .build();

        let local_sub = format!(
            "Revision: {} · MD5: {}",
            conflict.base_revision_id.as_deref().unwrap_or("none"),
            conflict.local_md5.as_deref().unwrap_or("none")
        );
        let remote_sub = format!(
            "Revision: {} · MD5: {}",
            conflict.remote_revision_id.as_deref().unwrap_or("none"),
            conflict.remote_md5.as_deref().unwrap_or("none")
        );
        group.add(&plain_action_row("Local Version", &local_sub));
        group.add(&plain_action_row("Remote Version", &remote_sub));

        let (prev_sub, prev_body) = preview_local_changes(&conflict.staging_path);
        let expander = adw::ExpanderRow::builder()
            .title("Preview Local Changes")
            .subtitle(&prev_sub)
            .build();
        expander.set_use_markup(false);
        expander.set_expanded(st.conflicts.len() == 1);
        let prev_label = gtk::Label::builder()
            .label(&prev_body)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .margin_start(14)
            .margin_end(14)
            .margin_top(10)
            .margin_bottom(10)
            .css_classes(["monospace", "conflict-preview"])
            .build();
        let prev_row = gtk::ListBoxRow::builder()
            .activatable(false)
            .selectable(false)
            .child(&prev_label)
            .build();
        expander.add_row(&prev_row);
        group.add(&expander);

        let action_row = adw::ActionRow::builder()
            .title("Resolve Conflict")
            .build();
        let btn_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();

        for (label, resolution, class) in [
            ("Keep Local", ConflictResolution::KeepLocal, Some("suggested-action")),
            ("Keep Remote", ConflictResolution::KeepRemote, Some("destructive-action")),
            ("Keep Both", ConflictResolution::KeepBoth, None),
        ] {
            let btn = gtk::Button::with_label(label);
            if let Some(cls) = class {
                btn.add_css_class(cls);
            }
            let c = ctrl.clone();
            let cid = conflict.id;
            btn.connect_clicked(move |_| {
                handle_message(
                    &c,
                    Message::ResolveConflict {
                        conflict_id: cid,
                        resolution,
                    },
                );
            });
            btn_box.append(&btn);
        }
        action_row.add_suffix(&btn_box);
        group.add(&action_row);

        ctrl.widgets.conflicts_box.append(&group);
    }

    ctrl.widgets.conflicts_inner_stack.set_visible_child_name("list");
}

fn render_deletions_view(ctrl: &Rc<Controller>, st: &GuiState) {
    clear_box(&ctrl.widgets.deletions_box);
    if st.pending_deletions.is_empty() {
        ctrl.widgets.deletions_inner_stack.set_visible_child_name("empty");
        return;
    }

    let summary_group = adw::PreferencesGroup::builder()
        .title("Pending Deletions")
        .description("Files removed locally are paused before trashing in Google Drive.")
        .build();
    let summary_row = adw::ActionRow::builder()
        .title(format!(
            "{} item(s) awaiting confirmation",
            st.pending_deletions.len()
        ))
        .build();
    let bulk_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .valign(gtk::Align::Center)
        .build();

    let restore_all_btn = gtk::Button::builder()
        .label("Restore All")
        .css_classes(["suggested-action"])
        .build();
    {
        let c = ctrl.clone();
        restore_all_btn.connect_clicked(move |_| {
            handle_message(
                &c,
                Message::ResolveAllDeletions(PendingDeletionAction::Restore),
            );
        });
    }
    let delete_all_btn = gtk::Button::builder()
        .label("Delete All")
        .css_classes(["destructive-action"])
        .build();
    {
        let c = ctrl.clone();
        delete_all_btn.connect_clicked(move |_| {
            handle_message(
                &c,
                Message::ResolveAllDeletions(PendingDeletionAction::ConfirmDelete),
            );
        });
    }
    bulk_box.append(&restore_all_btn);
    bulk_box.append(&delete_all_btn);
    summary_row.add_suffix(&bulk_box);
    summary_group.add(&summary_row);
    ctrl.widgets.deletions_box.append(&summary_group);

    let items_group = adw::PreferencesGroup::builder()
        .title("Deleted Items")
        .build();
    let now = Utc::now().timestamp();
    for rec in &st.pending_deletions {
        let icon_name = if rec.kind == NodeKind::Folder {
            "folder-symbolic"
        } else {
            "text-x-generic-symbolic"
        };
        let kind_or_size = if rec.kind == NodeKind::Folder {
            "Folder".to_string()
        } else {
            format_bytes(rec.size)
        };
        let sub = format!(
            "{kind_or_size} · Deleted {}",
            format_relative_time(rec.detected_at, now)
        );
        let row = plain_action_row(&rec.local_path, &sub);
        row.add_prefix(&gtk::Image::from_icon_name(icon_name));

        let btn_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();
        let restore_btn = gtk::Button::builder()
            .label("Restore")
            .css_classes(["suggested-action"])
            .build();
        {
            let c = ctrl.clone();
            let id = rec.id;
            restore_btn.connect_clicked(move |_| {
                handle_message(
                    &c,
                    Message::ResolveDeletion {
                        deletion_id: id,
                        action: PendingDeletionAction::Restore,
                    },
                );
            });
        }
        let delete_btn = gtk::Button::builder()
            .label("Delete from Drive")
            .css_classes(["destructive-action"])
            .build();
        {
            let c = ctrl.clone();
            let id = rec.id;
            delete_btn.connect_clicked(move |_| {
                handle_message(
                    &c,
                    Message::ResolveDeletion {
                        deletion_id: id,
                        action: PendingDeletionAction::ConfirmDelete,
                    },
                );
            });
        }
        btn_box.append(&restore_btn);
        btn_box.append(&delete_btn);
        row.add_suffix(&btn_box);
        items_group.add(&row);
    }
    ctrl.widgets.deletions_box.append(&items_group);
    ctrl.widgets.deletions_inner_stack.set_visible_child_name("list");
}

fn render_settings_view(st: &GuiState, w: &Widgets) {
    let editable = !st.config_info.read_only;
    let ro_tip = if st.config_info.nix_managed {
        "Managed declaratively via Nix configuration"
    } else {
        "Configuration file is read-only"
    };

    w.config_path_row.set_subtitle(if st.config_info.config_path.is_empty() {
        "—"
    } else {
        st.config_info.config_path.as_str()
    });
    if st.config_info.nix_managed {
        set_pill(&w.config_mode_pill, "Nix (Read-Only)", "pill-cached");
    } else if st.config_info.read_only {
        set_pill(&w.config_mode_pill, "Read-Only", "pill-dirty");
    } else {
        set_pill(&w.config_mode_pill, "Writable", "pill-pinned");
    }
    if let Some(ref resolved) = st.config_info.resolved_path {
        if resolved != &st.config_info.config_path {
            w.config_target_row.set_subtitle(resolved);
            w.config_target_row.set_visible(true);
        } else {
            w.config_target_row.set_visible(false);
        }
    } else {
        w.config_target_row.set_visible(false);
    }

    let theme_locked = !editable && st.config_info.managed_theme.is_some();
    w.theme_row.set_sensitive(!theme_locked);
    w.theme_row.set_tooltip_text(if theme_locked {
        Some(ro_tip)
    } else {
        None
    });
    w.theme_row.set_selected(st.theme_mode.to_index());

    let has_account = st.active_account_status().is_some();
    w.mount_open_btn.set_sensitive(has_account);
    w.mount_move_btn.set_sensitive(has_account && editable);
    w.mount_move_btn.set_tooltip_text(Some(if editable {
        "Relocate Google Drive folder"
    } else {
        ro_tip
    }));
    w.add_account_settings_btn.set_sensitive(editable);
    w.add_account_settings_btn
        .set_tooltip_text(if editable { None } else { Some(ro_tip) });
    w.sign_out_btn.set_sensitive(has_account && editable);
    w.sign_out_btn
        .set_tooltip_text(if editable { None } else { Some(ro_tip) });

    let acc_editable = has_account && editable;
    w.confirm_deletions_row.set_sensitive(acc_editable);
    w.shared_drives_row.set_sensitive(acc_editable);
    w.shared_with_me_row.set_sensitive(acc_editable);
    w.poll_interval_spin.set_sensitive(acc_editable);
    w.max_upload_spin.set_sensitive(acc_editable);
    w.max_download_spin.set_sensitive(acc_editable);
    w.apply_sync_btn.set_sensitive(acc_editable);
    w.apply_sync_btn
        .set_tooltip_text(if editable { None } else { Some(ro_tip) });

    w.cache_dir_row.set_subtitle(if st.config_info.cache_dir.is_empty() {
        "—"
    } else {
        st.config_info.cache_dir.as_str()
    });
    w.cache_open_btn
        .set_sensitive(!st.config_info.cache_dir.is_empty());
    w.cache_move_btn.set_sensitive(editable);
    w.cache_move_btn.set_tooltip_text(Some(if editable {
        "Relocate local cache folder (works across drives)"
    } else {
        ro_tip
    }));
    for btn in &w.preset_buttons {
        btn.set_sensitive(editable);
        btn.set_tooltip_text(if editable { None } else { Some(ro_tip) });
    }
    w.high_spin.set_sensitive(editable);
    w.low_spin.set_sensitive(editable);
    w.apply_limits_btn.set_sensitive(editable);
    w.apply_limits_btn
        .set_tooltip_text(if editable { None } else { Some(ro_tip) });

    if let Some(acc) = st.active_account_status() {
        w.account_email_row.set_subtitle(if acc.email.is_empty() {
            acc.account_id.as_str()
        } else {
            acc.email.as_str()
        });
        w.account_mount_row.set_subtitle(&acc.mount_point);
        let status_desc = if acc.auth_required {
            "Session expired — sign in again"
        } else if acc.paused {
            "Paused"
        } else if !acc.online {
            "Offline"
        } else if acc.syncing {
            "Syncing"
        } else {
            "Online · Up to date"
        };
        w.account_status_row.set_subtitle(status_desc);
        let quota_desc = match acc.quota_limit {
            Some(limit) => format!(
                "{} / {}",
                format_bytes(acc.quota_usage),
                format_bytes(limit)
            ),
            None => format!("{} used", format_bytes(acc.quota_usage)),
        };
        w.account_quota_row.set_subtitle(&quota_desc);
        w.confirm_deletions_row.set_active(acc.confirm_deletions);
        w.shared_drives_row.set_active(acc.include_shared_drives);
        w.shared_with_me_row.set_active(acc.include_shared_with_me);
        w.poll_interval_spin
            .set_value(st.poll_interval_secs.clamp(5, 3600) as f64);
        w.max_upload_spin.set_value(st.max_upload_kbps as f64);
        w.max_download_spin.set_value(st.max_download_kbps as f64);
    } else {
        w.account_email_row.set_subtitle("—");
        w.account_mount_row.set_subtitle("—");
        w.account_status_row.set_subtitle("Disconnected");
        w.account_quota_row.set_subtitle("—");
    }

    if let Some(cs) = st.active_cache_stats() {
        w.cache_total_row.set_subtitle(&format!(
            "{} ({} chunk(s))",
            format_bytes(cs.total_bytes),
            cs.chunk_count
        ));
        w.cache_pinned_row
            .set_subtitle(&format_bytes(cs.pinned_bytes));
        w.cache_dirty_row
            .set_subtitle(&format_bytes(cs.dirty_bytes));
        w.cache_evictable_row
            .set_subtitle(&format_bytes(cs.evictable_bytes));
    } else {
        w.cache_total_row.set_subtitle("—");
        w.cache_pinned_row.set_subtitle("—");
        w.cache_dirty_row.set_subtitle("—");
        w.cache_evictable_row.set_subtitle("—");
    }

    if let Ok(high) = st.high_mb_input.trim().parse::<f64>() {
        w.high_spin.set_value(high);
    }
    if let Ok(low) = st.low_mb_input.trim().parse::<f64>() {
        w.low_spin.set_value(low);
    }
}

fn set_pill(label: &gtk::Label, text: &str, class: &str) {
    label.set_label(text);
    for cls in [
        "pill-pinned",
        "pill-cached",
        "pill-cloud",
        "pill-dirty",
        "pill-conflict",
        "pill-muted",
    ] {
        label.remove_css_class(cls);
    }
    label.add_css_class(class);
}

fn update_badge(label: &gtk::Label, count: usize) {
    label.set_visible(count > 0);
    if count > 0 {
        label.set_label(&count.to_string());
    }
}

fn clear_box(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn preview_local_changes(path: &str) -> (String, String) {
    let Ok(bytes) = std::fs::read(path) else {
        return (
            "File preview unavailable".into(),
            "Local backup file could not be read.".into(),
        );
    };
    let size_str = format_bytes(bytes.len() as u64);
    match std::str::from_utf8(&bytes) {
        Ok(text) => {
            let trimmed = text.trim_end();
            let mut snippet: String = trimmed.chars().take(400).collect();
            if trimmed.chars().count() > 400 {
                snippet.push('…');
            }
            if snippet.is_empty() {
                (size_str, "(empty file)".into())
            } else {
                (size_str, snippet)
            }
        }
        Err(_) => (size_str.clone(), format!("Binary file ({size_str})")),
    }
}

fn show_file_details_dialog(ctrl: &Rc<Controller>, node: &NodeSummary) {
    let dialog = adw::Dialog::builder()
        .title(&node.name)
        .content_width(480)
        .content_height(520)
        .build();

    let header = adw::HeaderBar::new();
    let group = adw::PreferencesGroup::builder().title("File Details").build();

    let kind_label = match node.kind {
        NodeKind::Folder => "Folder",
        NodeKind::VirtualFolder => "Virtual Folder",
        NodeKind::GoogleDocStub => "Google Doc",
        NodeKind::Shortcut => "Shortcut",
        NodeKind::File => "File",
    };
    let state_label = match node.local_state {
        LocalState::Pinned => "Pinned Offline",
        LocalState::Cached => "Cached",
        LocalState::CloudOnly => "Cloud Only",
        LocalState::Dirty => "Dirty (Pending Upload)",
        LocalState::Syncing => "Syncing",
        LocalState::Conflict => "Conflict",
    };
    let size_text = if node.kind.is_dir() {
        "—".to_string()
    } else {
        format_bytes(node.size)
    };
    let cached_text = if node.kind == NodeKind::File && node.size > 0 {
        let pct = ((node.cached_bytes as f64 / node.size as f64) * 100.0).clamp(0.0, 100.0);
        format!("{} ({pct:.0}%)", format_bytes(node.cached_bytes))
    } else {
        format_bytes(node.cached_bytes)
    };
    let modified_text = if node.mtime > 0 {
        format_relative_time(node.mtime, Utc::now().timestamp())
    } else {
        "—".to_string()
    };

    group.add(&plain_action_row("Path", &node.path));
    group.add(&plain_action_row("Kind", kind_label));
    group.add(&plain_action_row("Size", &size_text));
    group.add(&plain_action_row("Cached Locally", &cached_text));
    group.add(&plain_action_row("Local State", state_label));
    group.add(&plain_action_row(
        "Permissions",
        if node.read_only { "Read-only" } else { "Read / Write" },
    ));
    group.add(&plain_action_row("Modified", &modified_text));
    group.add(&plain_action_row("Remote ID", &node.remote_id));
    group.add(&plain_action_row(
        "Revision",
        node.revision_id.as_deref().unwrap_or("—"),
    ));
    group.add(&plain_action_row(
        "MD5 Checksum",
        node.md5.as_deref().unwrap_or("—"),
    ));

    let page = adw::PreferencesPage::new();
    page.add(&group);

    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&page)
        .build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scroll));

    let web_url = node
        .web_view_link
        .clone()
        .or_else(|| drive_web_url(node.kind, &node.remote_id, None));
    if let Some(url) = web_url {
        let btn_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::End)
            .margin_start(16)
            .margin_end(16)
            .margin_top(8)
            .margin_bottom(14)
            .build();
        let copy_btn = gtk::Button::builder()
            .label("Copy Drive Link")
            .css_classes(["pill"])
            .build();
        {
            let c = ctrl.clone();
            let u = url.clone();
            copy_btn.connect_clicked(move |_| {
                handle_message(&c, Message::CopyDriveLink(u.clone()));
            });
        }
        let open_btn = gtk::Button::builder()
            .label("Open in Drive Web")
            .css_classes(["suggested-action", "pill"])
            .build();
        {
            let c = ctrl.clone();
            open_btn.connect_clicked(move |_| {
                handle_message(&c, Message::OpenInDrive(url.clone()));
            });
        }
        btn_box.append(&copy_btn);
        btn_box.append(&open_btn);
        toolbar.add_bottom_bar(&btn_box);
    }

    dialog.set_child(Some(&toolbar));
    dialog.present(Some(&ctrl.window));
}

fn show_edit_backup_dialog(ctrl: &Rc<Controller>, backup: &BackupFolderStatus) {
    let dialog = adw::Dialog::builder()
        .title("Edit Backup Folder")
        .content_width(480)
        .content_height(440)
        .build();

    let header = adw::HeaderBar::new();
    let group = adw::PreferencesGroup::builder()
        .title("Backup Settings")
        .description("Changes reload the inotify watcher and apply on the next scan.")
        .build();
    group.add(&plain_action_row("Local Folder", &backup.local_path));

    let remote_row = adw::EntryRow::builder()
        .title("Remote Drive Path")
        .build();
    remote_row.set_text(&backup.remote_path);

    let mirror_row = adw::SwitchRow::builder()
        .title("Mirror Local Deletions")
        .subtitle("Route deleted local files into the Deletions queue")
        .active(backup.mirror_deletions)
        .build();

    let excludes_row = adw::EntryRow::builder()
        .title("Exclude Patterns (comma-separated)")
        .build();
    excludes_row.set_text(&backup.excludes.join(", "));

    group.add(&remote_row);
    group.add(&mirror_row);
    group.add(&excludes_row);

    let page = adw::PreferencesPage::new();
    page.add(&group);

    let btn_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .halign(gtk::Align::End)
        .margin_start(16)
        .margin_end(16)
        .margin_top(8)
        .margin_bottom(14)
        .build();
    let save_btn = gtk::Button::builder()
        .label("Save")
        .css_classes(["suggested-action", "pill"])
        .build();
    {
        let c = ctrl.clone();
        let dlg = dialog.clone();
        let id = backup.id.clone();
        save_btn.connect_clicked(move |_| {
            let remote_path = remote_row.text().trim().to_string();
            let mirror_deletions = mirror_row.is_active();
            let excludes: Vec<String> = excludes_row
                .text()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            dlg.close();
            handle_message(
                &c,
                Message::SaveBackupEdit {
                    backup_id: id.clone(),
                    remote_path,
                    mirror_deletions,
                    excludes,
                },
            );
        });
    }
    btn_box.append(&save_btn);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&page));
    toolbar.add_bottom_bar(&btn_box);
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(&ctrl.window));
}

fn reauthenticate_active_account(ctrl: &Rc<Controller>) {
    let Some(account_id) = ctrl.state.borrow().selected_account.clone() else {
        show_connect_account_dialog(ctrl);
        return;
    };
    let cfg_path = ctrl.config_path.clone();
    let cfg_check = Config::load_or_default(&cfg_path).ok();
    let acc_cfg = cfg_check
        .as_ref()
        .and_then(|c| c.accounts.iter().find(|a| a.id == account_id))
        .cloned();
    let Some(acc_cfg) = acc_cfg else {
        if ctrl.state.borrow().config_info.read_only {
            show_toast(ctrl, "Account not found in read-only configuration");
        } else {
            show_toast(ctrl, "Account config not found — connect account again");
            show_connect_account_dialog(ctrl);
        }
        return;
    };
    let client_id = match acc_cfg.resolved_oauth_client_id() {
        Ok(id) if !id.is_empty() => id,
        Ok(_) => {
            if ctrl.state.borrow().config_info.read_only {
                show_toast(ctrl, "Missing OAuth Client ID in read-only config");
            } else {
                show_toast(ctrl, "Missing OAuth Client ID — connect account again");
                show_connect_account_dialog(ctrl);
            }
            return;
        }
        Err(e) => {
            show_toast(ctrl, &format!("OAuth Client ID error: {e}"));
            return;
        }
    };
    let client_secret = match acc_cfg.resolved_oauth_client_secret() {
        Ok(s) => s,
        Err(e) => {
            show_toast(ctrl, &format!("OAuth Client Secret error: {e}"));
            return;
        }
    };

    show_toast(ctrl, "Opening browser to sign in again…");
    let sock = ctrl.state.borrow().socket_path.clone();
    let tx = ctrl.tx.clone();
    ctrl.rt.spawn(async move {
        let res: Result<String, String> = async {
            let cfg = Config::load_or_default(&cfg_path).map_err(|e| e.to_string())?;
            let creds: Arc<dyn CredentialStore> = if acc_cfg.use_file_keyring {
                Arc::new(FileCredentialStore::new(cfg.keyring_dir()))
            } else {
                Arc::new(KeyringCredentialStore::new())
            };
            let http = build_http_client_for_url(&acc_cfg.oauth_base_url)
                .map_err(|e| e.to_string())?;
            run_pkce_loopback_login_with_options(
                &http,
                &acc_cfg.oauth_base_url,
                None,
                &client_id,
                client_secret.as_deref(),
                &acc_cfg.id,
                creds.as_ref(),
                true,
                DEFAULT_OAUTH_TIMEOUT,
                None,
            )
            .await
            .map_err(|e| e.to_string())?;
            let client = IpcClient::new(sock);
            let _ = client.sync_now(Some(acc_cfg.id.clone())).await;
            Ok(format!("Signed in again as '{}'", acc_cfg.id))
        }
        .await;
        let _ = tx.send(Message::ActionDone(res)).await;
    });
}

fn sign_out_active_account(ctrl: &Rc<Controller>) {
    let Some(account_id) = ctrl.state.borrow().selected_account.clone() else {
        return;
    };
    let cfg_path = ctrl.config_path.clone();
    let sock = ctrl.state.borrow().socket_path.clone();
    let tx = ctrl.tx.clone();
    ctrl.rt.spawn(async move {
        let res: Result<String, String> = async {
            let mut cfg = Config::load_or_default(&cfg_path).map_err(|e| e.to_string())?;
            let use_file = cfg
                .accounts
                .iter()
                .find(|a| a.id == account_id)
                .map(|a| a.use_file_keyring)
                .unwrap_or(false);
            let creds: Arc<dyn CredentialStore> = if use_file {
                Arc::new(FileCredentialStore::new(cfg.keyring_dir()))
            } else {
                Arc::new(KeyringCredentialStore::new())
            };
            let _ = creds.delete_tokens(&account_id).await;
            cfg.accounts.retain(|a| a.id != account_id);
            cfg.save(&cfg_path).map_err(|e| e.to_string())?;
            let _ = IpcClient::new(sock).reload_config().await;
            Ok(format!("Signed out of account '{account_id}'"))
        }
        .await;
        let _ = tx.send(Message::ActionDone(res)).await;
    });
}

fn show_connect_account_dialog(ctrl: &Rc<Controller>) {
    let dialog = adw::Dialog::builder()
        .title("Connect Google Account")
        .content_width(480)
        .content_height(520)
        .build();

    let header = adw::HeaderBar::new();
    let existing_ids: Vec<String> = ctrl
        .state
        .borrow()
        .accounts
        .iter()
        .map(|a| a.account_id.clone())
        .collect();
    let default_id = if !existing_ids.iter().any(|id| id == "personal") {
        "personal".to_string()
    } else {
        (2..100)
            .map(|n| format!("account-{n}"))
            .find(|cand| !existing_ids.iter().any(|id| id == cand))
            .unwrap_or_else(|| "google".into())
    };
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let default_mount = home.join(if default_id == "personal" {
        "GoogleDrive".to_string()
    } else {
        format!("GoogleDrive-{default_id}")
    });

    let id_row = adw::EntryRow::builder().title("Account ID").build();
    id_row.set_text(&default_id);
    let client_id_row = adw::EntryRow::builder()
        .title("Google OAuth Client ID")
        .build();
    let client_secret_row = adw::PasswordEntryRow::builder()
        .title("OAuth Client Secret (Optional)")
        .build();
    let mount_row = adw::EntryRow::builder().title("Mount Point").build();
    mount_row.set_text(&default_mount.to_string_lossy());
    let file_keyring_row = adw::SwitchRow::builder()
        .title("Use File Keyring")
        .subtitle("Fallback when Secret Service / KWallet is unavailable")
        .build();

    let form_group = adw::PreferencesGroup::builder()
        .title("Google Drive OAuth (Desktop PKCE)")
        .description(
            "Free with your own Google Cloud Desktop OAuth Client ID (Testing mode — no CASA fee).",
        )
        .build();
    form_group.add(&id_row);
    form_group.add(&client_id_row);
    form_group.add(&client_secret_row);
    form_group.add(&mount_row);
    form_group.add(&file_keyring_row);

    let status_group = adw::PreferencesGroup::builder()
        .title("Authorization")
        .visible(false)
        .build();
    let status_row = adw::ActionRow::builder()
        .title("Waiting for browser sign-in…")
        .subtitle("Complete consent in your browser window")
        .build();
    let spinner = gtk::Spinner::new();
    spinner.start();
    status_row.add_prefix(&spinner);
    let copy_url_btn = gtk::Button::builder()
        .label("Copy URL")
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    status_row.add_suffix(&copy_url_btn);
    status_group.add(&status_row);

    let auth_url_slot: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    {
        let slot = auth_url_slot.clone();
        copy_url_btn.connect_clicked(move |_| {
            if let Some(ref url) = *slot.borrow() {
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(url);
                }
            }
        });
    }

    let sign_in_btn = gtk::Button::builder()
        .label("Sign In with Google")
        .halign(gtk::Align::End)
        .css_classes(["suggested-action", "pill"])
        .build();

    let page = adw::PreferencesPage::new();
    page.add(&form_group);
    page.add(&status_group);

    let btn_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .halign(gtk::Align::End)
        .margin_start(16)
        .margin_end(16)
        .margin_top(8)
        .margin_bottom(16)
        .build();
    btn_box.append(&sign_in_btn);

    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&page)
        .build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scroll));
    toolbar.add_bottom_bar(&btn_box);
    dialog.set_child(Some(&toolbar));

    let ctrl_c = ctrl.clone();
    let dialog_c = dialog.clone();
    sign_in_btn.connect_clicked(move |btn| {
        let account_id = id_row.text().trim().to_string();
        let client_id = client_id_row.text().trim().to_string();
        let secret_text = client_secret_row.text().trim().to_string();
        let client_secret = (!secret_text.is_empty()).then_some(secret_text);
        let mount_point = PathBuf::from(mount_row.text().trim());
        let use_file_keyring = file_keyring_row.is_active();

        if account_id.is_empty() || client_id.is_empty() {
            status_group.set_visible(true);
            status_row.set_title("Missing required fields");
            status_row.set_subtitle("Enter both Account ID and OAuth Client ID.");
            return;
        }

        btn.set_sensitive(false);
        status_group.set_visible(true);
        status_row.set_title("Waiting for browser sign-in…");
        status_row.set_subtitle("Complete Google OAuth consent in your browser.");

        let cfg_path = ctrl_c.config_path.clone();
        let sock = ctrl_c.state.borrow().socket_path.clone();
        let (url_tx, url_rx) = tokio::sync::oneshot::channel::<String>();
        let (done_tx, done_rx) = async_channel::bounded::<Result<String, String>>(1);

        ctrl_c.rt.spawn(async move {
            let res: Result<String, String> = async {
                let mut cfg = Config::load_or_default(&cfg_path).map_err(|e| e.to_string())?;
                let creds: Arc<dyn CredentialStore> = if use_file_keyring {
                    Arc::new(FileCredentialStore::new(cfg.keyring_dir()))
                } else {
                    Arc::new(KeyringCredentialStore::new())
                };
                let http = build_http_client_for_url(DEFAULT_OAUTH_BASE_URL)
                    .map_err(|e| e.to_string())?;
                run_pkce_loopback_login_with_options(
                    &http,
                    DEFAULT_OAUTH_BASE_URL,
                    None,
                    &client_id,
                    client_secret.as_deref(),
                    &account_id,
                    creds.as_ref(),
                    true,
                    DEFAULT_OAUTH_TIMEOUT,
                    Some(url_tx),
                )
                .await
                .map_err(|e| e.to_string())?;

                cfg.upsert_account(AccountConfig {
                    id: account_id.clone(),
                    email: String::new(),
                    mount_point,
                    oauth_client_id: client_id,
                    oauth_client_id_file: None,
                    oauth_client_secret: client_secret,
                    oauth_client_secret_file: None,
                    api_base_url: DEFAULT_API_BASE_URL.into(),
                    oauth_base_url: DEFAULT_OAUTH_BASE_URL.into(),
                    include_shared_drives: true,
                    include_shared_with_me: true,
                    read_only: false,
                    use_file_keyring,
                    confirm_deletions: true,
                    backup_folders: Vec::new(),
                });
                cfg.save(&cfg_path).map_err(|e| e.to_string())?;
                let _ = IpcClient::new(sock).reload_config().await;
                Ok(account_id)
            }
            .await;
            let _ = done_tx.send(res).await;
        });

        let slot = auth_url_slot.clone();
        let copy_btn = copy_url_btn.clone();
        glib::spawn_future_local(async move {
            if let Ok(url) = url_rx.await {
                *slot.borrow_mut() = Some(url);
                copy_btn.set_sensitive(true);
            }
        });

        let btn_done = btn.clone();
        let status_row_done = status_row.clone();
        let dlg_done = dialog_c.clone();
        let c_done = ctrl_c.clone();
        glib::spawn_future_local(async move {
            if let Ok(res) = done_rx.recv().await {
                match res {
                    Ok(acc_id) => {
                        dlg_done.close();
                        show_toast(&c_done, &format!("Connected account '{acc_id}'"));
                        refresh_all(&c_done);
                    }
                    Err(err) => {
                        btn_done.set_sensitive(true);
                        status_row_done.set_title("Sign-in failed");
                        status_row_done.set_subtitle(&err);
                    }
                }
            }
        });
    });

    dialog.present(Some(&ctrl.window));
}
