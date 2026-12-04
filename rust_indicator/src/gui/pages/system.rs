//! 「系统」设置页：开机自启、托盘与语言、日志级别、采样间隔、底栏系统操作

use cpui::{IconName, Ui};

use crate::autostart;
use crate::config::{self, Config};
use crate::i18n::{self, autostart_error_message};
use crate::win_ctx::{exe_dir, shell_open};

use super::super::locale::GuiStrings;
use super::PageChange;

const POLL_RANGE: std::ops::RangeInclusive<u64> = 1..=60_000;
const LOG_LEVELS: &[(&str, &str)] = &[
    ("off", "off"),
    ("error", "error"),
    ("warn", "warn"),
    ("info", "info"),
    ("debug", "debug"),
    ("trace", "trace"),
];

/// 「系统」页渲染结果（含页面配置修改语义与宿主机重启请求）
#[derive(Default)]
pub struct SystemOutcome {
    pub change: PageChange,
    pub restart_host: bool,
}

/// 渲染「系统」页面
pub fn render(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    autostart_enabled: &mut bool,
    autostart_elevated: bool,
    strings: &GuiStrings,
) -> SystemOutcome {
    let mut outcome = SystemOutcome::default();

    // 卡片一：行为与界面
    ui.card().children(|ui| {
        ui.heading(strings.card_behavior_ui);

        // 开机自启
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(strings.field_autostart);
            if autostart_elevated {
                ui.badge(strings.badge_admin).primary();
            }
            ui.spacer();
            if ui
                .switch(autostart_enabled, "")
                .aria_label(strings.field_autostart)
                .changed()
            {
                match autostart::toggle() {
                    Ok(enabled) => *autostart_enabled = enabled,
                    Err(err) => {
                        *autostart_enabled = autostart::is_enabled();
                        ui.toast(autostart_error_message(&err)).danger();
                    }
                }
            }
        });

        // 托盘图标
        ui.row().w_fill().items_center().gap(8).children(|ui| {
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
        ui.row().w_fill().items_center().gap(8).children(|ui| {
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
                i18n::set_lang(&draft.tray.language);
                outcome.change.discrete = true;
            }
        });

        // 日志级别 + 日志目录按钮
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(strings.field_log_level);
            ui.spacer();
            let level_options: Vec<(String, &str)> = LOG_LEVELS
                .iter()
                .map(|&(k, v)| (k.to_string(), v))
                .collect();
            if ui
                .select(&mut draft.log.level, &level_options)
                .w(110)
                .changed()
            {
                outcome.change.discrete = true;
            }
            if ui
                .button(strings.action_open_log_dir)
                .icon(IconName::Folder)
                .outline()
                .small()
                .icon_only()
                .tooltip(strings.action_open_log_dir)
                .clicked()
            {
                shell_open(&exe_dir());
            }
        });
    });

    // 卡片二：采样间隔 (ms)
    ui.card().children(|ui| {
        ui.heading(strings.card_poll_intervals);
        ui.row().w_fill().gap(12).children(|ui| {
            if render_interval_field(
                ui,
                strings.poll_state,
                &mut draft.poll.state_interval_ms,
            ) {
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
        if ui
            .button(strings.action_open_config)
            .icon(IconName::FileText)
            .outline()
            .clicked()
        {
            shell_open(&config::get_config_path());
        }
        if ui
            .button(strings.action_restart_host)
            .icon(IconName::Refresh)
            .outline()
            .clicked()
        {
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
        ui.number_input(value, POLL_RANGE).small().w_fill().changed()
    })
}
