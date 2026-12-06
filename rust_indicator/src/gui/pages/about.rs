//! 「关于」页：应用信息与更新、使用说明、友链

use std::path::Path;
use std::sync::{Arc, Mutex};

use cpui::{FontWeight, IconName, Ui};

use crate::ipc;
use crate::updater::{self, UpdateStatus};
use crate::win_ctx::shell_open;

use super::super::components::clickable_button;
use super::super::locale::GuiStrings;
use super::super::BRAND_ICON;
use super::PageOutcome;

const CAPSWRITER_URL: &str = "https://github.com/HaujetZhao/CapsWriter-Offline";
const SUBTAP_URL: &str = "https://haujetzhao.github.io/SubTap/";

const GUIDE_ICONS: [IconName; 4] = [
    IconName::Palette,
    IconName::Keyboard,
    IconName::Search,
    IconName::Settings,
];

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
    let current_status = state.status.lock().unwrap().clone();

    // 卡片一：项目身份、仓库链接与检查更新
    ui.card().gap(14).children(|ui| {
        ui.row().w_fill().items_center().gap(16).children(|ui| {
            ui.image(&BRAND_ICON).size(56, 56);
            ui.column().w_fill().gap(6).children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("IME Indicator").text_size(20).font_bold();
                    ui.badge(version).primary();
                    ui.spacer();
                    render_update_badge(ui, &current_status, strings);
                });
                ui.text(strings.about_desc).muted().line_height(20);
            });
        });

        ui.separator();

        ui.row().w_fill().items_center().gap(8).children(|ui| {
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

            // 动作按钮常驻同一位置：进行中状态原地转为加载态，布局不跳动
            let (label, icon, primary, loading) = match &current_status {
                UpdateStatus::Checking => {
                    (strings.update_checking, IconName::Refresh, false, true)
                }
                UpdateStatus::Downloading => {
                    (strings.update_downloading, IconName::Download, true, true)
                }
                UpdateStatus::Available { .. } => {
                    (strings.action_download_update, IconName::Download, true, false)
                }
                UpdateStatus::ReadyToRestart => {
                    (strings.action_restart_now, IconName::Refresh, true, false)
                }
                UpdateStatus::Idle | UpdateStatus::UpToDate | UpdateStatus::Error(_) => {
                    (strings.action_check_update, IconName::Refresh, false, false)
                }
            };
            if clickable_button(ui, |ui| {
                let btn = ui.button(label).icon(icon);
                (if primary { btn.primary() } else { btn.outline() }).loading(loading)
            }) {
                match &current_status {
                    UpdateStatus::Available { download_url, .. } => {
                        let waker = ui.waker();
                        updater::download_and_install(
                            download_url.clone(),
                            Arc::clone(&state.status),
                            Box::new(move || waker.wake()),
                        );
                    }
                    UpdateStatus::ReadyToRestart => restart_after_update(),
                    _ => {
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

    // 卡片二：使用说明
    let muted = ui.theme().muted_foreground;
    ui.card().children(|ui| {
        ui.heading(strings.card_guide);
        ui.column().w_fill().gap(8).children(|ui| {
            for (icon, (title, desc)) in GUIDE_ICONS.into_iter().zip(strings.guide_items) {
                ui.row().w_fill().items_start().gap(10).children(|ui| {
                    ui.row().h(20).items_center().children(|ui| {
                        ui.icon(icon).size(14).text_color(muted);
                    });
                    ui.rich_text::<()>(|rt| {
                        rt.text(title).font_weight(FontWeight::SEMIBOLD);
                        rt.text("  ");
                        rt.text(desc).muted();
                    })
                    .text_sm()
                    .line_height(20)
                    .w_fill();
                });
            }
        });
    });

    // 卡片三：友链
    ui.card().children(|ui| {
        ui.heading(strings.card_friends);
        ui.row().w_fill().gap(8).children(|ui| {
            if clickable_button(ui, |ui| {
                ui.button("CapsWriter")
                    .icon(IconName::ExternalLink)
                    .tooltip(strings.tip_capswriter)
                    .outline()
            }) {
                shell_open(Path::new(CAPSWRITER_URL));
            }
            if clickable_button(ui, |ui| {
                ui.button("SubTap")
                    .icon(IconName::ExternalLink)
                    .tooltip(strings.tip_subtap)
                    .outline()
            }) {
                shell_open(Path::new(SUBTAP_URL));
            }
        });
    });

    PageOutcome::default()
}

fn render_update_badge(ui: &mut Ui<'_>, status: &UpdateStatus, strings: &GuiStrings) {
    match status {
        UpdateStatus::Idle | UpdateStatus::Checking | UpdateStatus::Downloading => {}
        UpdateStatus::UpToDate => {
            ui.badge(strings.update_up_to_date).success();
        }
        UpdateStatus::Available { version: remote, .. } => {
            ui.badge(format!("{}{}", strings.update_available, remote))
                .primary();
        }
        UpdateStatus::ReadyToRestart => {
            ui.badge(strings.update_ready).success();
        }
        UpdateStatus::Error(_) => {
            ui.badge(strings.update_failed).danger();
        }
    }
}

fn restart_after_update() {
    if ipc::send_restart_host() != ipc::IpcSend::Sent {
        if let Ok(exe) = std::env::current_exe() {
            shell_open(&exe);
        }
    }
    std::process::exit(0);
}
