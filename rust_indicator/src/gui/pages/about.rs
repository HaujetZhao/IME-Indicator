//! 「关于」页：应用信息、简洁使用说明、项目链接与自动更新

use std::path::Path;
use std::sync::{Arc, Mutex};

use cpui::{IconName, Ui};

use crate::ipc;
use crate::updater::{self, UpdateStatus};
use crate::win_ctx::shell_open;

use super::super::components::clickable_button;
use super::super::locale::GuiStrings;
use super::super::BRAND_ICON;
use super::PageOutcome;

/// 「关于」页状态
#[derive(Clone)]
pub struct State {
    pub status: Arc<Mutex<UpdateStatus>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            status: Arc::new(Mutex::new(UpdateStatus::Idle)),
        }
    }
}

/// 渲染「关于」页面
pub fn render(ui: &mut Ui<'_>, state: &State, strings: &GuiStrings) -> PageOutcome {
    let version = concat!("v", env!("CARGO_PKG_VERSION"));

    // 卡片一：身份信息
    ui.card().children(|ui| {
        ui.row().w_fill().items_center().gap(16).children(|ui| {
            ui.image(&BRAND_ICON).size(48, 48);
            ui.column().gap(6).children(|ui| {
                ui.row().items_center().gap(8).children(|ui| {
                    ui.heading("IME Indicator");
                    ui.badge(version).primary();
                });
                ui.text(strings.about_desc).muted();
            });
        });
    });

    // 卡片二：使用说明
    ui.card().children(|ui| {
        ui.heading(strings.card_guide);
        ui.column().gap(6).children(|ui| {
            ui.text(strings.guide_indicator).text_sm().muted();
            ui.text(strings.guide_autoswitch).text_sm().muted();
            ui.text(strings.guide_detection).text_sm().muted();
            ui.text(strings.guide_config).text_sm().muted();
        });
    });

    // 卡片三：项目与更新
    let current_status = state.status.lock().unwrap().clone();
    ui.card().children(|ui| {
        ui.heading(strings.card_links_update);

        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(strings.about_version);
            ui.text(version).muted();
            ui.spacer();
            match &current_status {
                UpdateStatus::Idle => {}
                UpdateStatus::Checking => {
                    ui.text(strings.update_checking).text_sm().muted();
                }
                UpdateStatus::UpToDate => {
                    ui.badge(strings.update_up_to_date).success();
                }
                UpdateStatus::Available { version: remote, .. } => {
                    ui.badge(format!("{}{}", strings.update_available, remote))
                        .primary();
                }
                UpdateStatus::Downloading => {
                    ui.text(strings.update_downloading).text_sm().muted();
                }
                UpdateStatus::ReadyToRestart => {
                    ui.badge(strings.update_ready).success();
                }
                UpdateStatus::Error(_) => {
                    ui.badge(strings.update_failed).danger();
                }
            }
        });

        ui.row().w_fill().gap(8).children(|ui| {
            if clickable_button(ui, |ui| {
                ui.button(strings.action_open_repo)
                    .icon(IconName::ExternalLink)
                    .outline()
            }) {
                shell_open(Path::new(updater::REPO_URL));
            }
            if clickable_button(ui, |ui| {
                ui.button(strings.action_open_releases)
                    .icon(IconName::Tag)
                    .outline()
            }) {
                shell_open(Path::new(updater::RELEASES_URL));
            }
            ui.spacer();

            match &current_status {
                UpdateStatus::Available { download_url, .. } => {
                    if clickable_button(ui, |ui| {
                        ui.button(strings.action_download_update)
                            .icon(IconName::Download)
                            .primary()
                    }) {
                        let waker = ui.waker();
                        updater::download_and_install(
                            download_url.clone(),
                            Arc::clone(&state.status),
                            Box::new(move || waker.wake()),
                        );
                    }
                }
                UpdateStatus::ReadyToRestart => {
                    if clickable_button(ui, |ui| {
                        ui.button(strings.action_restart_now)
                            .icon(IconName::Refresh)
                            .primary()
                    }) {
                        restart_after_update();
                    }
                }
                UpdateStatus::Checking | UpdateStatus::Downloading => {}
                UpdateStatus::Idle | UpdateStatus::UpToDate | UpdateStatus::Error(_) => {
                    if clickable_button(ui, |ui| {
                        ui.button(strings.action_check_update)
                            .icon(IconName::Refresh)
                            .outline()
                    }) {
                        let waker = ui.waker();
                        updater::check_for_updates(
                            Arc::clone(&state.status),
                            Box::new(move || waker.wake()),
                        );
                    }
                }
            }
        });
    });

    PageOutcome::default()
}

fn restart_after_update() {
    if ipc::send_restart_host() != ipc::IpcSend::Sent {
        if let Ok(exe) = std::env::current_exe() {
            shell_open(&exe);
        }
    }
    std::process::exit(0);
}
