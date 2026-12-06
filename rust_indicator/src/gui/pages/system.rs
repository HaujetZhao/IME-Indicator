//! 「系统」设置页：开机自启、托盘与语言、日志级别、采样间隔、底栏系统操作

use cpui::{IconName, Ui};

use crate::autostart;
use crate::config::{self, Config, LOG_LEVELS, POLL_INTERVAL_RANGE};
use crate::i18n::autostart_error_message;
use crate::win_ctx::{exe_dir, shell_open};

use super::super::components::clickable_button;
use super::super::locale::GuiStrings;
use super::PageOutcome;

/// 「系统」页状态
pub struct State {
    pub autostart_enabled: bool,
    pub autostart_elevated: bool,
}

impl State {
    pub fn detect() -> Self {
        Self {
            autostart_enabled: autostart::is_enabled(),
            autostart_elevated: autostart::is_elevated(),
        }
    }
}

/// 渲染「系统」页面
pub fn render(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    state: &mut State,
    strings: &GuiStrings,
) -> PageOutcome {
    let mut outcome = PageOutcome::default();

    // 卡片一：行为与界面
    ui.card().children(|ui| {
        ui.heading(strings.card_behavior_ui);
        // 各行统一压到最高控件（Medium select）的高度，行高一致则卡片 gap 均匀
        let control_h = ui.theme().control_height;

        // 开机自启
        ui.row().w_fill().h(control_h).items_center().gap(8).children(|ui| {
            ui.text(strings.field_autostart);
            if state.autostart_elevated {
                ui.badge(strings.badge_admin).primary();
            }
            ui.spacer();
            if ui
                .switch(&mut state.autostart_enabled, "")
                .aria_label(strings.field_autostart)
                .changed()
            {
                match autostart::toggle() {
                    Ok(enabled) => state.autostart_enabled = enabled,
                    Err(err) => {
                        state.autostart_enabled = autostart::is_enabled();
                        ui.toast(autostart_error_message(&err)).danger();
                    }
                }
            }
        });

        // 托盘图标
        ui.row().w_fill().h(control_h).items_center().gap(8).children(|ui| {
            ui.text(strings.field_tray_icon);
            ui.spacer();
            if ui
                .switch(&mut draft.tray.enable, "")
                .aria_label(strings.field_tray_icon)
                .changed()
            {
                outcome.change.discrete = true;
            }
        });

        // 界面语言
        ui.row().w_fill().h(control_h).items_center().gap(8).children(|ui| {
            ui.text(strings.field_language);
            ui.spacer();
            let lang_options = [
                ("auto".to_string(), strings.lang_auto),
                ("zh".to_string(), "简体中文"),
                ("en".to_string(), "English"),
                ("ja".to_string(), "日本語"),
                ("ko".to_string(), "한국어"),
            ];
            if ui
                .select(&mut draft.tray.language, &lang_options)
                .w(150)
                .changed()
            {
                outcome.change.discrete = true;
            }
        });

        // 日志级别 + 日志目录按钮
        ui.row().w_fill().h(control_h).items_center().gap(8).children(|ui| {
            ui.text(strings.field_log_level);
            ui.spacer();
            let level_options: Vec<(String, &str)> =
                LOG_LEVELS.iter().map(|&k| (k.to_string(), k)).collect();
            if ui
                .select(&mut draft.log.level, &level_options)
                .w(110)
                .changed()
            {
                outcome.change.discrete = true;
            }
            if clickable_button(ui, |ui| {
                ui.button(strings.action_open_log_dir)
                    .icon(IconName::Folder)
                    .outline()
                    .small()
                    .icon_only()
                    .tooltip(strings.action_open_log_dir)
            }) {
                shell_open(&exe_dir());
            }
        });
    });

    // 卡片二：采样间隔 (ms)
    ui.card().children(|ui| {
        ui.heading(strings.card_poll_intervals);
        ui.row().w_fill().gap(12).children(|ui| {
            if render_interval_field(ui, strings.poll_state, &mut draft.poll.state_interval_ms) {
                outcome.change.continuous = true;
            }
            if render_interval_field(
                ui,
                strings.poll_caret,
                &mut draft.poll.caret_track_interval_ms,
            ) {
                outcome.change.continuous = true;
            }
            if render_interval_field(
                ui,
                strings.poll_mouse,
                &mut draft.poll.mouse_track_interval_ms,
            ) {
                outcome.change.continuous = true;
            }
        });
    });

    // 底栏操作区
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        if clickable_button(ui, |ui| {
            ui.button(strings.action_open_config)
                .icon(IconName::FileText)
                .outline()
        }) {
            shell_open(&config::get_config_path());
        }
        if clickable_button(ui, |ui| {
            let btn = ui
                .button(if state.autostart_elevated {
                    strings.action_host_is_admin
                } else {
                    strings.action_restart_host_admin
                })
                .icon(IconName::ShieldCheck)
                .outline();
            if state.autostart_elevated {
                // 已提权时按钮禁用并改为状态文案；cpui 禁用态 clicked 恒为 false
                btn.disabled(true)
            } else {
                btn
            }
        }) {
            outcome.restart_host_admin = true;
        }
        if clickable_button(ui, |ui| {
            ui.button(strings.action_restart_host)
                .icon(IconName::Refresh)
                .outline()
        }) {
            outcome.restart_host = true;
        }
        ui.spacer();
        ui.text(concat!("v", env!("CARGO_PKG_VERSION")))
            .text_sm()
            .muted();
    });

    outcome
}

fn render_interval_field(ui: &mut Ui<'_>, label: &str, value: &mut u64) -> bool {
    ui.column().w_fill().gap(4).children(|ui| {
        ui.text(label).text_sm().muted();
        ui.number_input(value, POLL_INTERVAL_RANGE)
            .small()
            .w_fill()
            .changed()
    })
}
