use std::time::Duration;

use chrono::Utc;
use iced::widget::{
    button, column, container, horizontal_rule, progress_bar, row, scrollable, text, text_input,
    vertical_rule, Space,
};
use iced::{time, Alignment, Color, Element, Font, Length, Subscription, Task, Theme};

use drivevfs_core::model::{
    ConflictResolution, LocalState, NodeKind, TransferDirection, TransferState,
};
use drivevfs_ipc::{IpcClient, NodeSummary};

use crate::format::{format_bytes, format_relative_time, path_breadcrumbs};
use crate::icons::{self, icon};
use crate::state::{FileFilter, GuiState, Message, Tab};
use crate::theme::{self, PaletteTokens, ThemeMode};

const SIDEBAR_WIDTH: f32 = 240.0;

pub fn theme(state: &GuiState) -> Theme {
    theme::build_iced_theme(state.theme_mode)
}

pub fn subscription(_state: &GuiState) -> Subscription<Message> {
    time::every(Duration::from_secs(2)).map(|_| Message::Tick)
}

pub fn refresh_all_tasks(state: &GuiState) -> Task<Message> {
    let sock = state.socket_path.clone();
    let acc = state.selected_account.clone();
    let path = state.current_path.clone();

    let s1 = sock.clone();
    let t_status = Task::perform(
        async move {
            IpcClient::new(s1)
                .status(None)
                .await
                .map_err(|e| e.to_string())
        },
        Message::StatusLoaded,
    );
    let s2 = sock.clone();
    let a2 = acc.clone();
    let t_dir = Task::perform(
        async move {
            IpcClient::new(s2)
                .list_dir(a2, path)
                .await
                .map_err(|e| e.to_string())
        },
        Message::DirLoaded,
    );
    let s3 = sock.clone();
    let a3 = acc.clone();
    let t_tr = Task::perform(
        async move {
            IpcClient::new(s3)
                .transfers(a3)
                .await
                .map_err(|e| e.to_string())
        },
        Message::TransfersLoaded,
    );
    let s4 = sock.clone();
    let a4 = acc.clone();
    let t_cf = Task::perform(
        async move {
            IpcClient::new(s4)
                .conflicts(a4)
                .await
                .map_err(|e| e.to_string())
        },
        Message::ConflictsLoaded,
    );
    let s5 = sock;
    let t_cs = Task::perform(
        async move {
            IpcClient::new(s5)
                .cache_stats(None)
                .await
                .map_err(|e| e.to_string())
        },
        Message::CacheStatsLoaded,
    );

    Task::batch([t_status, t_dir, t_tr, t_cf, t_cs])
}

pub fn update(state: &mut GuiState, message: Message) -> Task<Message> {
    state.apply_pure(&message);

    match message {
        Message::Tick | Message::RefreshAll => refresh_all_tasks(state),
        Message::SelectAccount(_) | Message::NavigateDir(_) | Message::NavigateUp => {
            let sock = state.socket_path.clone();
            let acc = state.selected_account.clone();
            let path = state.current_path.clone();
            Task::perform(
                async move {
                    IpcClient::new(sock)
                        .list_dir(acc, path)
                        .await
                        .map_err(|e| e.to_string())
                },
                Message::DirLoaded,
            )
        }
        Message::PinToggle {
            path,
            pin,
            recursive,
        } => {
            let sock = state.socket_path.clone();
            let acc = state.selected_account.clone();
            Task::perform(
                async move {
                    let client = IpcClient::new(sock);
                    let res = if pin {
                        client.pin(acc, path.clone(), recursive).await
                    } else {
                        client.unpin(acc, path.clone(), recursive).await
                    };
                    res.map(|n| {
                        format!(
                            "{} {n} file(s) at {path}",
                            if pin { "Pinned" } else { "Unpinned" }
                        )
                    })
                    .map_err(|e| e.to_string())
                },
                Message::ActionDone,
            )
        }
        Message::ResolveConflict {
            conflict_id,
            resolution,
        } => {
            let sock = state.socket_path.clone();
            let acc = state.selected_account.clone();
            Task::perform(
                async move {
                    IpcClient::new(sock)
                        .resolve_conflict(acc, conflict_id, resolution)
                        .await
                        .map(|_| format!("Resolved conflict #{conflict_id}"))
                        .map_err(|e| e.to_string())
                },
                Message::ActionDone,
            )
        }
        Message::SyncNow => {
            let sock = state.socket_path.clone();
            let acc = state.selected_account.clone();
            Task::perform(
                async move {
                    IpcClient::new(sock)
                        .sync_now(acc)
                        .await
                        .map(|_| "Sync completed".to_string())
                        .map_err(|e| e.to_string())
                },
                Message::ActionDone,
            )
        }
        Message::TogglePause => {
            let next_paused = !state
                .active_account_status()
                .map(|a| a.paused)
                .unwrap_or(false);
            let sock = state.socket_path.clone();
            let acc = state.selected_account.clone();
            Task::perform(
                async move {
                    IpcClient::new(sock)
                        .set_paused(acc, next_paused)
                        .await
                        .map(|_| {
                            if next_paused {
                                "Sync paused".to_string()
                            } else {
                                "Sync resumed".to_string()
                            }
                        })
                        .map_err(|e| e.to_string())
                },
                Message::ActionDone,
            )
        }
        Message::ApplyCacheLimits => match state.parse_cache_limits() {
            Ok((high, low)) => {
                let sock = state.socket_path.clone();
                Task::perform(
                    async move {
                        IpcClient::new(sock)
                            .set_cache_limits(high, low)
                            .await
                            .map(|_| "Updated cache watermarks".to_string())
                            .map_err(|e| e.to_string())
                    },
                    Message::ActionDone,
                )
            }
            Err(e) => {
                state.status_banner = e;
                state.banner_is_error = true;
                Task::none()
            }
        },
        Message::ApplyPresetLimits { high_mb, low_mb } => {
            let high = high_mb * 1024 * 1024;
            let low = low_mb * 1024 * 1024;
            let sock = state.socket_path.clone();
            Task::perform(
                async move {
                    IpcClient::new(sock)
                        .set_cache_limits(high, low)
                        .await
                        .map(|_| format!("Cache limits set to {high_mb} / {low_mb} MiB"))
                        .map_err(|e| e.to_string())
                },
                Message::ActionDone,
            )
        }
        Message::PruneCache => {
            let sock = state.socket_path.clone();
            let acc = state.selected_account.clone();
            Task::perform(
                async move {
                    IpcClient::new(sock)
                        .cache_prune(acc, None)
                        .await
                        .map_err(|e| e.to_string())
                },
                Message::Pruned,
            )
        }
        Message::OpenMountFolder => {
            if let Some(acc) = state.active_account_status() {
                match std::process::Command::new("xdg-open")
                    .arg(&acc.mount_point)
                    .spawn()
                {
                    Ok(_) => {
                        state.status_banner = format!("Opened {}", acc.mount_point);
                        state.banner_is_error = false;
                    }
                    Err(e) => {
                        state.status_banner = format!("Could not open folder: {e}");
                        state.banner_is_error = true;
                    }
                }
            } else {
                state.status_banner = "No active account mount point available".into();
                state.banner_is_error = true;
            }
            Task::none()
        }
        Message::ActionDone(Ok(_)) | Message::Pruned(Ok(_)) => refresh_all_tasks(state),
        _ => Task::none(),
    }
}

pub fn view(state: &GuiState) -> Element<'_, Message> {
    let t = PaletteTokens::for_mode(state.theme_mode);

    let sidebar = view_sidebar(state, t);
    let main_body = match state.tab {
        Tab::Files => view_files_tab(state, t),
        Tab::Activity => view_activity_tab(state, t),
        Tab::Conflicts => view_conflicts_tab(state, t),
        Tab::Settings => view_settings_tab(state, t),
    };

    let dot_color = if state.banner_is_error {
        t.danger
    } else if state.connected {
        t.success
    } else {
        t.text_muted
    };
    let footer = container(
        row![
            status_dot(dot_color),
            text(&state.status_banner).size(12).color(t.text_secondary),
            Space::with_width(Length::Fill),
            text(if state.connected {
                "drivevfsd connected"
            } else {
                "offline"
            })
            .size(11)
            .color(t.text_muted),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding([8, 20])
    .width(Length::Fill)
    .style(theme::sidebar_style(t));

    let right_pane = column![
        container(main_body)
            .padding([20, 24])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::canvas_style(t)),
        horizontal_rule(1).style(theme::divider_style(t)),
        footer,
    ]
    .width(Length::Fill)
    .height(Length::Fill);

    row![
        sidebar,
        vertical_rule(1).style(theme::divider_style(t)),
        right_pane,
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn view_sidebar(state: &GuiState, t: PaletteTokens) -> Element<'_, Message> {
    let brand = row![
        container(icon(icons::CLOUD, 18.0, Color::WHITE))
            .width(36)
            .height(36)
            .center_x(36)
            .center_y(36)
            .style(theme::brand_badge_style(t)),
        column![
            text("drivevfs").size(17).font(Font {
                weight: iced::font::Weight::Bold,
                ..Default::default()
            }),
            text("On-Demand Drive").size(11).color(t.text_muted),
        ]
        .spacing(1),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let (pill_bg, pill_fg, pill_label) = sidebar_status_pill(state, t);
    let live_pill = container(
        row![
            status_dot(pill_fg),
            text(pill_label).size(12).color(pill_fg),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([5, 10])
    .width(Length::Fill)
    .style(theme::pill_style(pill_bg, pill_fg));

    let transfers_count = state.transfers.len();
    let conflicts_count = state.conflicts.len();

    let nav = column![
        nav_item(state, t, Tab::Files, icons::FOLDER, "Files", None),
        nav_item(
            state,
            t,
            Tab::Activity,
            icons::ACTIVITY,
            "Activity",
            (transfers_count > 0).then_some((transfers_count, t.info_soft, t.info)),
        ),
        nav_item(
            state,
            t,
            Tab::Conflicts,
            icons::ALERT,
            "Conflicts",
            (conflicts_count > 0).then_some((conflicts_count, t.danger_soft, t.danger)),
        ),
        nav_item(state, t, Tab::Settings, icons::SETTINGS, "Settings", None),
    ]
    .spacing(4);

    let quota_card = view_sidebar_quota_card(state, t);

    let paused = state
        .active_account_status()
        .map(|a| a.paused)
        .unwrap_or(false);
    let theme_icon = match state.theme_mode {
        ThemeMode::Dark => icons::SUN,
        ThemeMode::Light => icons::MOON,
    };

    let quick_actions = row![
        icon_action_btn(t, icons::REFRESH, Message::SyncNow),
        icon_action_btn(
            t,
            if paused { icons::PLAY } else { icons::PAUSE },
            Message::TogglePause,
        ),
        icon_action_btn(t, theme_icon, Message::ToggleTheme),
    ]
    .spacing(6)
    .width(Length::Fill);

    container(
        column![
            brand,
            live_pill,
            horizontal_rule(1).style(theme::divider_style(t)),
            nav,
            Space::with_height(Length::Fill),
            quota_card,
            quick_actions,
        ]
        .spacing(14)
        .height(Length::Fill),
    )
    .width(SIDEBAR_WIDTH)
    .height(Length::Fill)
    .padding(16)
    .style(theme::sidebar_style(t))
    .into()
}

fn view_sidebar_quota_card(state: &GuiState, t: PaletteTokens) -> Element<'_, Message> {
    let (title, subtitle, pct) = if let Some(acc) = state.active_account_status() {
        let name = if acc.email.is_empty() {
            acc.account_id.clone()
        } else {
            acc.email.clone()
        };
        let (sub, pct) = if let Some(limit) = acc.quota_limit.filter(|l| *l > 0) {
            (
                format!(
                    "{} of {} used",
                    format_bytes(acc.quota_usage),
                    format_bytes(limit)
                ),
                ((acc.quota_usage as f32 / limit as f32) * 100.0).clamp(0.0, 100.0),
            )
        } else {
            (format!("{} used", format_bytes(acc.quota_usage)), 0.0)
        };
        (name, sub, pct)
    } else {
        ("No account".to_string(), "Not connected".to_string(), 0.0)
    };

    let bar_color = if pct >= 90.0 { t.danger } else { t.accent };

    container(
        column![
            text(title).size(12).color(t.text_primary),
            text(subtitle).size(11).color(t.text_muted),
            progress_bar(0.0..=100.0, pct)
                .height(6)
                .style(theme::progress_style(t, bar_color)),
            button(
                row![
                    icon(icons::FOLDER_OPEN, 14.0, t.text_secondary),
                    text("Open Folder").size(12),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([6, 10])
            .width(Length::Fill)
            .style(theme::ghost_button_style(t))
            .on_press(Message::OpenMountFolder),
        ]
        .spacing(8),
    )
    .padding(12)
    .width(Length::Fill)
    .style(theme::card_style(t))
    .into()
}

fn nav_item<'a>(
    state: &GuiState,
    t: PaletteTokens,
    tab: Tab,
    svg_bytes: &'static [u8],
    label: &str,
    badge: Option<(usize, Color, Color)>,
) -> Element<'a, Message> {
    let active = state.tab == tab;
    let icon_color = if active { t.accent } else { t.text_secondary };
    let mut content = row![
        icon(svg_bytes, 16.0, icon_color),
        text(label.to_string()).size(14),
        Space::with_width(Length::Fill),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    if let Some((count, bg, fg)) = badge {
        content = content.push(
            container(text(count.to_string()).size(11).color(fg))
                .padding([2, 7])
                .style(theme::pill_style(bg, fg)),
        );
    }

    button(content)
        .padding([9, 12])
        .width(Length::Fill)
        .style(theme::nav_button_style(t, active))
        .on_press(Message::SwitchTab(tab))
        .into()
}

fn icon_action_btn<'a>(
    t: PaletteTokens,
    svg_bytes: &'static [u8],
    msg: Message,
) -> Element<'a, Message> {
    button(
        container(icon(svg_bytes, 15.0, t.text_secondary))
            .width(Length::Fill)
            .center_x(Length::Fill),
    )
    .padding([8, 10])
    .width(Length::Fill)
    .style(theme::secondary_button_style(t))
    .on_press(msg)
    .into()
}

fn sidebar_status_pill(state: &GuiState, t: PaletteTokens) -> (Color, Color, String) {
    if !state.connected {
        return (t.neutral_soft, t.text_muted, "Disconnected".into());
    }
    if !state.conflicts.is_empty() {
        return (
            t.danger_soft,
            t.danger,
            format!("{} Conflict(s)", state.conflicts.len()),
        );
    }
    if let Some(acc) = state.active_account_status() {
        if acc.paused {
            return (t.warning_soft, t.warning, "Sync Paused".into());
        }
        if !acc.online {
            return (t.neutral_soft, t.text_muted, "Offline".into());
        }
        if acc.syncing || !state.transfers.is_empty() {
            return (t.info_soft, t.info, "Syncing…".into());
        }
    }
    (t.success_soft, t.success, "Connected".into())
}

// --- Files Tab ---

fn view_files_tab(state: &GuiState, t: PaletteTokens) -> Element<'_, Message> {
    let total_count = state.entries.len();
    let pinned_count = state.entries.iter().filter(|e| e.pinned).count();

    let header = row![
        column![
            text("Files").size(24).font(Font {
                weight: iced::font::Weight::Bold,
                ..Default::default()
            }),
            text(format!("{total_count} item(s) • {pinned_count} pinned offline"))
                .size(13)
                .color(t.text_secondary),
        ]
        .spacing(2),
        Space::with_width(Length::Fill),
        button(
            row![
                icon(icons::FOLDER_OPEN, 14.0, t.text_primary),
                text("Open Folder").size(13),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([8, 12])
        .style(theme::secondary_button_style(t))
        .on_press(Message::OpenMountFolder),
        button(
            row![
                icon(icons::REFRESH, 14.0, Color::WHITE),
                text("Sync Now").size(13),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([8, 14])
        .style(theme::primary_button_style(t))
        .on_press(Message::SyncNow),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    // Breadcrumbs
    let crumbs = path_breadcrumbs(&state.current_path);
    let mut crumb_row = row![].spacing(4).align_y(Alignment::Center);
    for (i, (label, path)) in crumbs.iter().enumerate() {
        let is_current = i + 1 == crumbs.len();
        if i > 0 {
            crumb_row = crumb_row.push(icon(icons::CHEVRON_RIGHT, 14.0, t.text_muted));
        }
        crumb_row = crumb_row.push(
            button(text(label.clone()).size(13))
                .padding([4, 8])
                .style(theme::breadcrumb_button_style(t, is_current))
                .on_press(Message::NavigateDir(path.clone())),
        );
    }

    // Search + Filter Chips
    let search_bar = row![
        icon(icons::SEARCH, 15.0, t.text_muted),
        text_input("Filter files in this folder…", &state.search_query)
            .on_input(Message::SearchChanged)
            .padding([6, 10])
            .style(theme::input_style(t))
            .width(Length::Fill),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let mut search_controls = search_bar;
    if !state.search_query.is_empty() {
        search_controls = search_controls.push(
            button(text("Clear").size(12))
                .padding([6, 10])
                .style(theme::ghost_button_style(t))
                .on_press(Message::ClearSearch),
        );
    }

    let mut filter_row = row![].spacing(6).align_y(Alignment::Center);
    for &filter in FileFilter::ALL {
        let active = state.file_filter == filter;
        filter_row = filter_row.push(
            button(text(filter.label()).size(12))
                .padding([4, 12])
                .style(theme::filter_chip_style(t, active))
                .on_press(Message::SetFileFilter(filter)),
        );
    }

    let toolbar = container(column![crumb_row, search_controls, filter_row].spacing(10))
        .padding(14)
        .width(Length::Fill)
        .style(theme::card_style(t));

    // File list card
    let filtered = state.filtered_entries();
    let list_content: Element<'_, Message> = if filtered.is_empty() {
        let (title, desc) = if state.entries.is_empty() {
            (
                "This folder is empty",
                "Remote files synced from Google Drive will appear here.",
            )
        } else {
            (
                "No matching items",
                "Try clearing the search query or switching the filter chip.",
            )
        };
        empty_state(t, icons::FOLDER, t.text_muted, title, desc)
    } else {
        let header_row = row![
            text("Name").size(12).color(t.text_muted).width(Length::Fill),
            text("Status").size(12).color(t.text_muted).width(105),
            text("Size").size(12).color(t.text_muted).width(90),
            text("Offline").size(12).color(t.text_muted).width(96),
        ]
        .padding([4, 12])
        .spacing(12)
        .align_y(Alignment::Center);

        let mut rows_col = column![].spacing(6);
        for entry in filtered {
            rows_col = rows_col.push(file_row(entry, t));
        }

        column![
            header_row,
            horizontal_rule(1).style(theme::divider_style(t)),
            scrollable(rows_col.padding([8, 0])).height(Length::Fill),
        ]
        .spacing(4)
        .height(Length::Fill)
        .into()
    };

    let list_card = container(list_content)
        .padding(12)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::card_style(t));

    column![header, toolbar, list_card].spacing(14).into()
}

fn file_row<'a>(entry: &'a NodeSummary, t: PaletteTokens) -> Element<'a, Message> {
    let is_dir = entry.kind.is_dir();
    let (kind_icon, kind_color) = match entry.kind {
        NodeKind::Folder | NodeKind::VirtualFolder => (icons::FOLDER, t.warning),
        NodeKind::GoogleDocStub => (icons::DOC, t.accent),
        NodeKind::Shortcut => (icons::LINK, t.purple),
        NodeKind::File => (icons::FILE, t.info),
    };

    let mut name_group = row![icon(kind_icon, 16.0, kind_color)]
        .spacing(10)
        .align_y(Alignment::Center)
        .width(Length::Fill);

    if is_dir {
        name_group = name_group.push(
            button(text(&entry.name).size(13))
                .padding([2, 0])
                .style(theme::row_link_button_style(t))
                .on_press(Message::NavigateDir(entry.path.clone())),
        );
    } else {
        name_group = name_group.push(text(&entry.name).size(13).color(t.text_primary));
    }

    if entry.read_only {
        name_group = name_group.push(icon(icons::LOCK, 12.0, t.text_muted));
    }

    let (badge_bg, badge_fg, badge_text) = if entry.pinned {
        (t.success_soft, t.success, "Pinned")
    } else {
        match entry.local_state {
            LocalState::Pinned => (t.success_soft, t.success, "Pinned"),
            LocalState::Cached => (t.info_soft, t.info, "Cached"),
            LocalState::Dirty => (t.warning_soft, t.warning, "Dirty"),
            LocalState::Syncing => (t.info_soft, t.info, "Syncing"),
            LocalState::Conflict => (t.danger_soft, t.danger, "Conflict"),
            LocalState::CloudOnly => (t.neutral_soft, t.text_secondary, "Cloud Only"),
        }
    };

    let status_cell = container(
        container(text(badge_text).size(11).color(badge_fg))
            .padding([3, 9])
            .style(theme::pill_style(badge_bg, badge_fg)),
    )
    .width(105);

    let size_text = if is_dir {
        "—".to_string()
    } else {
        format_bytes(entry.size)
    };
    let size_cell = text(size_text).size(12).color(t.text_secondary).width(90);

    let (pin_icon, pin_label, pin_fg) = if entry.pinned {
        (icons::PIN_OFF, "Pinned", t.success)
    } else {
        (icons::PIN, "Pin", t.text_secondary)
    };

    let pin_btn = container(
        button(
            row![icon(pin_icon, 12.0, pin_fg), text(pin_label).size(12)]
                .spacing(5)
                .align_y(Alignment::Center),
        )
        .padding([4, 10])
        .style(theme::pin_button_style(t, entry.pinned))
        .on_press(Message::PinToggle {
            path: entry.path.clone(),
            pin: !entry.pinned,
            recursive: is_dir,
        }),
    )
    .width(96);

    container(
        row![name_group, status_cell, size_cell, pin_btn]
            .spacing(12)
            .align_y(Alignment::Center),
    )
    .padding([9, 12])
    .width(Length::Fill)
    .style(theme::row_item_style(t))
    .into()
}

// --- Activity Tab ---

fn view_activity_tab(state: &GuiState, t: PaletteTokens) -> Element<'_, Message> {
    let acc = state.active_account_status();
    let paused = acc.map(|a| a.paused).unwrap_or(false);
    let pending_uploads = acc.map(|a| a.pending_uploads).unwrap_or(0);
    let last_sync_str = acc
        .and_then(|a| a.last_sync_at)
        .map(|ts| format_relative_time(ts, Utc::now().timestamp()))
        .unwrap_or_else(|| "Never".into());
    let sync_state_str = if !state.connected {
        "Disconnected"
    } else if paused {
        "Paused"
    } else if acc.map(|a| a.syncing).unwrap_or(false) {
        "Syncing"
    } else if acc.map(|a| a.online).unwrap_or(false) {
        "Up to date"
    } else {
        "Offline"
    };

    let header = row![
        column![
            text("Activity").size(24).font(Font {
                weight: iced::font::Weight::Bold,
                ..Default::default()
            }),
            text("Live upload/download transfers and sync status")
                .size(13)
                .color(t.text_secondary),
        ]
        .spacing(2),
        Space::with_width(Length::Fill),
        button(
            row![
                icon(
                    if paused { icons::PLAY } else { icons::PAUSE },
                    14.0,
                    t.text_primary
                ),
                text(if paused { "Resume" } else { "Pause" }).size(13),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([8, 12])
        .style(theme::secondary_button_style(t))
        .on_press(Message::TogglePause),
        button(
            row![
                icon(icons::REFRESH, 14.0, Color::WHITE),
                text("Sync Now").size(13),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([8, 14])
        .style(theme::primary_button_style(t))
        .on_press(Message::SyncNow),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let kpis = row![
        kpi_card(
            t,
            "Sync State",
            sync_state_str,
            &format!("Last sync: {last_sync_str}"),
            if paused {
                t.warning
            } else if state.connected {
                t.success
            } else {
                t.text_muted
            },
        ),
        kpi_card(
            t,
            "Pending Uploads",
            &pending_uploads.to_string(),
            "Queued in SQLite",
            if pending_uploads > 0 {
                t.info
            } else {
                t.text_primary
            },
        ),
        kpi_card(
            t,
            "Active Transfers",
            &state.transfers.len().to_string(),
            "In progress now",
            if !state.transfers.is_empty() {
                t.accent
            } else {
                t.text_primary
            },
        ),
    ]
    .spacing(12);

    let list_area: Element<'_, Message> = if state.transfers.is_empty() {
        container(empty_state(
            t,
            icons::CHECK,
            t.success,
            "All caught up",
            "No active uploads or downloads right now.",
        ))
        .padding(20)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::card_style(t))
        .into()
    } else {
        let mut col = column![].spacing(10);
        for tr in &state.transfers {
            let pct = if tr.bytes_total > 0 {
                ((tr.bytes_done as f32 / tr.bytes_total as f32) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            let (dir_bg, dir_fg, dir_label) = match tr.direction {
                TransferDirection::Upload => (t.accent_soft, t.accent, "UPLOAD"),
                TransferDirection::Download => (t.info_soft, t.info, "DOWNLOAD"),
            };
            let bar_color = match tr.state {
                TransferState::Failed => t.danger,
                TransferState::Retrying => t.warning,
                _ => dir_fg,
            };

            let mut card_col = column![
                row![
                    container(text(dir_label).size(10).color(dir_fg))
                        .padding([2, 8])
                        .style(theme::pill_style(dir_bg, dir_fg)),
                    text(&tr.path).size(13).color(t.text_primary),
                    Space::with_width(Length::Fill),
                    text(format!("{pct:.0}%")).size(12).color(t.text_secondary),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                progress_bar(0.0..=100.0, pct)
                    .height(6)
                    .style(theme::progress_style(t, bar_color)),
                row![
                    text(format!(
                        "{} / {}",
                        format_bytes(tr.bytes_done),
                        format_bytes(tr.bytes_total)
                    ))
                    .size(11)
                    .color(t.text_muted),
                    Space::with_width(Length::Fill),
                    text(format!("{:?}", tr.state)).size(11).color(bar_color),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(8);

            if let Some(ref err) = tr.error {
                card_col = card_col.push(
                    container(text(err).size(11).color(t.danger))
                        .padding([5, 10])
                        .width(Length::Fill)
                        .style(theme::banner_style(t.danger_soft, t.danger, t.danger)),
                );
            }

            col = col.push(
                container(card_col)
                    .padding(14)
                    .width(Length::Fill)
                    .style(theme::card_style(t)),
            );
        }
        scrollable(col).height(Length::Fill).into()
    };

    column![header, kpis, list_area].spacing(16).into()
}

// --- Conflicts Tab ---

fn view_conflicts_tab(state: &GuiState, t: PaletteTokens) -> Element<'_, Message> {
    let header = column![
        text("Conflicts").size(24).font(Font {
            weight: iced::font::Weight::Bold,
            ..Default::default()
        }),
        text("Local edits never overwrite diverging remote revisions. Choose how to resolve each conflict.")
            .size(13)
            .color(t.text_secondary),
    ]
    .spacing(2);

    let body: Element<'_, Message> = if state.conflicts.is_empty() {
        container(empty_state(
            t,
            icons::CHECK,
            t.success,
            "No open conflicts",
            "Every local change is in sync with Google Drive.",
        ))
        .padding(20)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::card_style(t))
        .into()
    } else {
        let now = Utc::now().timestamp();
        let mut col = column![].spacing(12);
        for c in &state.conflicts {
            let detected = format_relative_time(c.detected_at, now);
            let card = container(
                column![
                    row![
                        container(text(format!("#{}", c.id)).size(11).color(t.danger))
                            .padding([3, 8])
                            .style(theme::pill_style(t.danger_soft, t.danger)),
                        icon(icons::ALERT, 16.0, t.danger),
                        text(&c.local_path).size(15).font(Font {
                            weight: iced::font::Weight::Semibold,
                            ..Default::default()
                        }),
                        Space::with_width(Length::Fill),
                        text(format!("Detected {detected}"))
                            .size(12)
                            .color(t.text_muted),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    row![
                        version_box(
                            t,
                            "Local Version",
                            c.local_md5.as_deref().unwrap_or("—"),
                            c.base_revision_id.as_deref().unwrap_or("—"),
                            t.warning,
                        ),
                        version_box(
                            t,
                            "Remote Version",
                            c.remote_md5.as_deref().unwrap_or("—"),
                            c.remote_revision_id.as_deref().unwrap_or("—"),
                            t.info,
                        ),
                    ]
                    .spacing(12),
                    row![
                        button(text("Keep Local").size(13))
                            .padding([7, 14])
                            .style(theme::primary_button_style(t))
                            .on_press(Message::ResolveConflict {
                                conflict_id: c.id,
                                resolution: ConflictResolution::KeepLocal,
                            }),
                        button(text("Keep Remote").size(13))
                            .padding([7, 14])
                            .style(theme::secondary_button_style(t))
                            .on_press(Message::ResolveConflict {
                                conflict_id: c.id,
                                resolution: ConflictResolution::KeepRemote,
                            }),
                        button(text("Keep Both").size(13))
                            .padding([7, 14])
                            .style(theme::success_button_style(t))
                            .on_press(Message::ResolveConflict {
                                conflict_id: c.id,
                                resolution: ConflictResolution::KeepBoth,
                            }),
                    ]
                    .spacing(10),
                ]
                .spacing(12),
            )
            .padding(16)
            .width(Length::Fill)
            .style(theme::conflict_card_style(t));

            col = col.push(card);
        }
        scrollable(col).height(Length::Fill).into()
    };

    column![header, body].spacing(16).into()
}

fn version_box<'a>(
    t: PaletteTokens,
    title: &'a str,
    md5: &'a str,
    rev: &'a str,
    accent: Color,
) -> Element<'a, Message> {
    container(
        column![
            text(title).size(12).color(accent).font(Font {
                weight: iced::font::Weight::Semibold,
                ..Default::default()
            }),
            text(format!("MD5: {md5}")).size(11).color(t.text_secondary),
            text(format!("Revision: {rev}"))
                .size(11)
                .color(t.text_muted),
        ]
        .spacing(4),
    )
    .padding(12)
    .width(Length::Fill)
    .style(theme::row_item_style(t))
    .into()
}

// --- Settings Tab ---

fn view_settings_tab(state: &GuiState, t: PaletteTokens) -> Element<'_, Message> {
    let header = column![
        text("Settings").size(24).font(Font {
            weight: iced::font::Weight::Bold,
            ..Default::default()
        }),
        text("Accounts, cache storage policy, and desktop appearance")
            .size(13)
            .color(t.text_secondary),
    ]
    .spacing(2);

    // Accounts Card
    let mut accounts_col = column![text("Accounts").size(15).font(Font {
        weight: iced::font::Weight::Semibold,
        ..Default::default()
    })]
    .spacing(10);

    if state.accounts.is_empty() {
        accounts_col = accounts_col.push(
            text("No accounts reported by drivevfsd yet.")
                .size(13)
                .color(t.text_muted),
        );
    } else {
        for a in &state.accounts {
            let is_sel = state.selected_account.as_deref() == Some(a.account_id.as_str());
            let (bg, fg, lbl) = if a.online {
                (t.success_soft, t.success, "Online")
            } else {
                (t.neutral_soft, t.text_muted, "Offline")
            };
            let select_btn = button(text(if is_sel { "Active" } else { "Select" }).size(12))
                .padding([5, 12]);
            let select_btn = if is_sel {
                select_btn.style(theme::primary_button_style(t))
            } else {
                select_btn.style(theme::secondary_button_style(t))
            }
            .on_press(Message::SelectAccount(a.account_id.clone()));

            let acc_row = row![
                column![
                    text(format!(
                        "{}  {}",
                        a.account_id,
                        if a.email.is_empty() {
                            ""
                        } else {
                            &a.email
                        }
                    ))
                    .size(13)
                    .color(t.text_primary),
                    text(&a.mount_point).size(11).color(t.text_muted),
                ]
                .spacing(2),
                Space::with_width(Length::Fill),
                container(text(lbl).size(11).color(fg))
                    .padding([3, 9])
                    .style(theme::pill_style(bg, fg)),
                select_btn,
            ]
            .spacing(10)
            .align_y(Alignment::Center);

            accounts_col = accounts_col.push(
                container(acc_row)
                    .padding([10, 12])
                    .width(Length::Fill)
                    .style(theme::row_item_style(t)),
            );
        }
    }
    let accounts_card = container(accounts_col)
        .padding(16)
        .width(Length::Fill)
        .style(theme::card_style(t));

    // Cache Breakdown Card
    let cache_card = if let Some(cs) = state.active_cache_stats() {
        let pct = if cs.high_watermark_bytes > 0 {
            ((cs.total_bytes as f32 / cs.high_watermark_bytes as f32) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let fill = if pct >= 90.0 {
            t.danger
        } else if pct >= 70.0 {
            t.warning
        } else {
            t.accent
        };

        container(
            column![
                row![
                    text("Cache Breakdown").size(15).font(Font {
                        weight: iced::font::Weight::Semibold,
                        ..Default::default()
                    }),
                    Space::with_width(Length::Fill),
                    text(format!("{} chunk(s)", cs.chunk_count))
                        .size(12)
                        .color(t.text_muted),
                ]
                .align_y(Alignment::Center),
                row![
                    kpi_card(t, "Total Cached", &format_bytes(cs.total_bytes), "On disk", t.accent),
                    kpi_card(t, "Pinned", &format_bytes(cs.pinned_bytes), "Protected", t.success),
                    kpi_card(t, "Dirty", &format_bytes(cs.dirty_bytes), "Pending upload", t.warning),
                    kpi_card(t, "Evictable", &format_bytes(cs.evictable_bytes), "LRU eligible", t.info),
                ]
                .spacing(10),
                progress_bar(0.0..=100.0, pct)
                    .height(6)
                    .style(theme::progress_style(t, fill)),
                text(format!(
                    "{pct:.0}% of {} high watermark (low watermark {})",
                    format_bytes(cs.high_watermark_bytes),
                    format_bytes(cs.low_watermark_bytes),
                ))
                .size(11)
                .color(t.text_muted),
            ]
            .spacing(12),
        )
        .padding(16)
        .width(Length::Fill)
        .style(theme::card_style(t))
    } else {
        container(
            column![
                text("Cache Breakdown").size(15).font(Font {
                    weight: iced::font::Weight::Semibold,
                    ..Default::default()
                }),
                text("Waiting for cache telemetry from drivevfsd…")
                    .size(13)
                    .color(t.text_muted),
            ]
            .spacing(6),
        )
        .padding(16)
        .width(Length::Fill)
        .style(theme::card_style(t))
    };

    // Cache Policy Card
    let policy_card = container(
        column![
            text("Cache Policy").size(15).font(Font {
                weight: iced::font::Weight::Semibold,
                ..Default::default()
            }),
            row![
                text("Presets:").size(12).color(t.text_secondary),
                preset_btn(t, "1 GiB", 1024, 768),
                preset_btn(t, "5 GiB", 5120, 4096),
                preset_btn(t, "10 GiB", 10240, 8192),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                column![
                    text("High watermark (MiB)").size(11).color(t.text_muted),
                    text_input("5120", &state.high_mb_input)
                        .on_input(Message::HighMbChanged)
                        .padding([7, 10])
                        .style(theme::input_style(t))
                        .width(120),
                ]
                .spacing(4),
                column![
                    text("Low watermark (MiB)").size(11).color(t.text_muted),
                    text_input("4096", &state.low_mb_input)
                        .on_input(Message::LowMbChanged)
                        .padding([7, 10])
                        .style(theme::input_style(t))
                        .width(120),
                ]
                .spacing(4),
                Space::with_width(Length::Fill),
                button(text("Save Limits").size(13))
                    .padding([8, 14])
                    .style(theme::primary_button_style(t))
                    .on_press(Message::ApplyCacheLimits),
                button(
                    row![
                        icon(icons::TRASH, 14.0, t.danger),
                        text("Prune Now").size(13),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([8, 14])
                .style(theme::danger_button_style(t))
                .on_press(Message::PruneCache),
            ]
            .spacing(12)
            .align_y(Alignment::End),
        ]
        .spacing(12),
    )
    .padding(16)
    .width(Length::Fill)
    .style(theme::card_style(t));

    // Appearance Card
    let appearance_card = container(
        column![
            text("Appearance").size(15).font(Font {
                weight: iced::font::Weight::Semibold,
                ..Default::default()
            }),
            row![
                theme_option_btn(t, state.theme_mode, ThemeMode::Dark, icons::MOON, "Midnight Dark"),
                theme_option_btn(t, state.theme_mode, ThemeMode::Light, icons::SUN, "Clean Light"),
            ]
            .spacing(10),
        ]
        .spacing(10),
    )
    .padding(16)
    .width(Length::Fill)
    .style(theme::card_style(t));

    scrollable(
        column![header, accounts_card, cache_card, policy_card, appearance_card].spacing(14),
    )
    .height(Length::Fill)
    .into()
}

fn preset_btn<'a>(
    t: PaletteTokens,
    label: &'a str,
    high_mb: u64,
    low_mb: u64,
) -> Element<'a, Message> {
    button(text(label).size(12))
        .padding([4, 12])
        .style(theme::filter_chip_style(t, false))
        .on_press(Message::ApplyPresetLimits { high_mb, low_mb })
        .into()
}

fn theme_option_btn<'a>(
    t: PaletteTokens,
    current: ThemeMode,
    target: ThemeMode,
    svg_bytes: &'static [u8],
    label: &'a str,
) -> Element<'a, Message> {
    let active = current == target;
    let fg = if active { t.accent } else { t.text_secondary };
    button(
        row![icon(svg_bytes, 15.0, fg), text(label).size(13)]
            .spacing(8)
            .align_y(Alignment::Center),
    )
    .padding([8, 16])
    .style(theme::filter_chip_style(t, active))
    .on_press(Message::SetTheme(target))
    .into()
}

// --- Shared Helpers ---

fn kpi_card<'a>(
    t: PaletteTokens,
    label: &'a str,
    value: &str,
    sub: &str,
    accent: Color,
) -> Element<'a, Message> {
    container(
        column![
            text(label).size(11).color(t.text_muted),
            text(value.to_string()).size(20).color(accent).font(Font {
                weight: iced::font::Weight::Bold,
                ..Default::default()
            }),
            text(sub.to_string()).size(11).color(t.text_secondary),
        ]
        .spacing(4),
    )
    .padding(14)
    .width(Length::Fill)
    .style(theme::metric_card_style(t))
    .into()
}

fn empty_state<'a>(
    t: PaletteTokens,
    svg_bytes: &'static [u8],
    color: Color,
    title: &'a str,
    desc: &'a str,
) -> Element<'a, Message> {
    container(
        column![
            icon(svg_bytes, 36.0, color),
            text(title).size(16).color(t.text_primary).font(Font {
                weight: iced::font::Weight::Semibold,
                ..Default::default()
            }),
            text(desc).size(13).color(t.text_muted),
        ]
        .spacing(8)
        .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .into()
}

fn status_dot<'a>(color: Color) -> Element<'a, Message> {
    container(Space::with_width(8).height(8))
        .width(8)
        .height(8)
        .style(theme::pill_style(color, color))
        .into()
}
