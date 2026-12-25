use std::time::Duration;

use iced::widget::{
    button, column, container, horizontal_rule, progress_bar, row, scrollable, text, text_input,
    Space,
};
use iced::{time, Alignment, Element, Length, Subscription, Task, Theme};

use drivevfs_core::model::ConflictResolution;
use drivevfs_ipc::IpcClient;

use crate::state::{GuiState, Message, Tab};

pub fn theme(_state: &GuiState) -> Theme {
    Theme::Dark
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
        async move { IpcClient::new(s1).status(None).await.map_err(|e| e.to_string()) },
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
                Task::none()
            }
        },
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
        Message::ActionDone(Ok(_)) | Message::Pruned(Ok(_)) => refresh_all_tasks(state),
        _ => Task::none(),
    }
}

pub fn view(state: &GuiState) -> Element<'_, Message> {
    let header = row![
        text("drivevfs").size(22),
        Space::with_width(16),
        tab_button(state, Tab::Files, "Files"),
        tab_button(state, Tab::Activity, "Activity"),
        tab_button(
            state,
            Tab::Conflicts,
            &format!("Conflicts ({})", state.conflicts.len())
        ),
        tab_button(state, Tab::Settings, "Settings"),
        Space::with_width(Length::Fill),
        button("Refresh").on_press(Message::RefreshAll),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let body: Element<'_, Message> = match state.tab {
        Tab::Files => view_files_tab(state),
        Tab::Activity => view_activity_tab(state),
        Tab::Conflicts => view_conflicts_tab(state),
        Tab::Settings => view_settings_tab(state),
    };

    let footer = container(text(&state.status_banner).size(13)).padding(6);

    container(
        column![
            header,
            horizontal_rule(1),
            container(body).height(Length::Fill).width(Length::Fill),
            horizontal_rule(1),
            footer,
        ]
        .spacing(10),
    )
    .padding(14)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn tab_button<'a>(state: &GuiState, tab: Tab, label: &str) -> Element<'a, Message> {
    let btn = button(text(label.to_string()).size(14));
    if state.tab == tab {
        btn.style(button::primary)
    } else {
        btn.style(button::secondary)
    }
    .on_press(Message::SwitchTab(tab))
    .into()
}

fn view_files_tab(state: &GuiState) -> Element<'_, Message> {
    let nav = row![
        button("Up").on_press(Message::NavigateUp),
        text(format!("Path: {}", state.current_path)).size(14),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let mut list = column![].spacing(6);
    if state.entries.is_empty() {
        list = list.push(text("No files in this folder.").size(14));
    } else {
        for entry in &state.entries {
            let is_dir = entry.kind.is_dir();
            let badge = if entry.pinned {
                "PINNED"
            } else {
                entry.local_state.as_str()
            };
            let name_el: Element<'_, Message> = if is_dir {
                button(text(format!("[DIR] {}", entry.name)).size(14))
                    .style(button::text)
                    .on_press(Message::NavigateDir(entry.path.clone()))
                    .into()
            } else {
                text(&entry.name).size(14).into()
            };

            let pin_label = if entry.pinned { "Unpin" } else { "Pin Offline" };
            let pin_btn = button(text(pin_label).size(12)).on_press(Message::PinToggle {
                path: entry.path.clone(),
                pin: !entry.pinned,
                recursive: is_dir,
            });

            list = list.push(
                row![
                    name_el,
                    Space::with_width(Length::Fill),
                    text(format!("{badge}  {} B", entry.size)).size(12),
                    pin_btn,
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }
    }

    column![nav, scrollable(list).height(Length::Fill)]
        .spacing(10)
        .into()
}

fn view_activity_tab(state: &GuiState) -> Element<'_, Message> {
    let paused = state
        .active_account_status()
        .map(|a| a.paused)
        .unwrap_or(false);
    let controls = row![
        button("Sync Now").on_press(Message::SyncNow),
        button(if paused { "Resume Sync" } else { "Pause Sync" })
            .on_press(Message::TogglePause),
    ]
    .spacing(10);

    let mut list = column![].spacing(8);
    if state.transfers.is_empty() {
        list = list.push(text("No active transfers.").size(14));
    } else {
        for tr in &state.transfers {
            let pct = if tr.bytes_total > 0 {
                (tr.bytes_done as f32 / tr.bytes_total as f32) * 100.0
            } else {
                0.0
            };
            list = list.push(
                column![
                    text(format!(
                        "{:?} {:?} — {} ({}/{})",
                        tr.direction, tr.state, tr.path, tr.bytes_done, tr.bytes_total
                    ))
                    .size(13),
                    progress_bar(0.0..=100.0, pct),
                ]
                .spacing(4),
            );
        }
    }

    column![controls, scrollable(list).height(Length::Fill)]
        .spacing(12)
        .into()
}

fn view_conflicts_tab(state: &GuiState) -> Element<'_, Message> {
    let mut list = column![].spacing(10);
    if state.conflicts.is_empty() {
        list = list.push(text("No open conflicts.").size(14));
    } else {
        for c in &state.conflicts {
            list = list.push(
                column![
                    text(format!("#{} {}", c.id, c.local_path)).size(15),
                    text(format!(
                        "local_md5={:?}  remote_md5={:?}",
                        c.local_md5, c.remote_md5
                    ))
                    .size(12),
                    row![
                        button("Keep Local").on_press(Message::ResolveConflict {
                            conflict_id: c.id,
                            resolution: ConflictResolution::KeepLocal,
                        }),
                        button("Keep Remote").on_press(Message::ResolveConflict {
                            conflict_id: c.id,
                            resolution: ConflictResolution::KeepRemote,
                        }),
                        button("Keep Both").on_press(Message::ResolveConflict {
                            conflict_id: c.id,
                            resolution: ConflictResolution::KeepBoth,
                        }),
                    ]
                    .spacing(8),
                ]
                .spacing(4),
            );
        }
    }
    scrollable(list).height(Length::Fill).into()
}

fn view_settings_tab(state: &GuiState) -> Element<'_, Message> {
    let mut col = column![].spacing(12);

    let mut acc_row = row![text("Accounts:").size(14)].spacing(8);
    for a in &state.accounts {
        let is_sel = state.selected_account.as_deref() == Some(a.account_id.as_str());
        let btn = button(text(format!("{} ({})", a.account_id, a.email)).size(13));
        acc_row = acc_row.push(
            if is_sel {
                btn.style(button::primary)
            } else {
                btn.style(button::secondary)
            }
            .on_press(Message::SelectAccount(a.account_id.clone())),
        );
    }
    col = col.push(acc_row);

    if let Some(acc) = state.active_account_status() {
        let quota_pct = acc
            .quota_limit
            .filter(|l| *l > 0)
            .map(|l| (acc.quota_usage as f32 / l as f32) * 100.0)
            .unwrap_or(0.0);
        col = col.push(text(format!(
            "Mount: {}  |  Quota: {} / {:?} bytes",
            acc.mount_point, acc.quota_usage, acc.quota_limit
        )));
        col = col.push(progress_bar(0.0..=100.0, quota_pct));
    }

    if let Some(cs) = state.cache_stats.first() {
        col = col.push(text(format!(
            "Cache total: {} B | Pinned: {} B | Dirty: {} B | Evictable: {} B | Chunks: {}",
            cs.total_bytes, cs.pinned_bytes, cs.dirty_bytes, cs.evictable_bytes, cs.chunk_count
        )));
    }

    col = col.push(
        row![
            text("High watermark (MiB):"),
            text_input("5120", &state.high_mb_input)
                .on_input(Message::HighMbChanged)
                .width(100),
            text("Low watermark (MiB):"),
            text_input("4096", &state.low_mb_input)
                .on_input(Message::LowMbChanged)
                .width(100),
            button("Save Limits").on_press(Message::ApplyCacheLimits),
            button("Prune Now").on_press(Message::PruneCache),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    );

    col.into()
}
