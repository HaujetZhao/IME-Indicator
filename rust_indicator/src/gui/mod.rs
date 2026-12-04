//! 设置窗口入口与主框架骨架

mod components;
mod locale;
mod pages;
mod preview_stage;
mod sync;
mod theme;

use cpui::{App, IconName, Key, Locale, Options, Rect, Ui, Window};

use crate::config::{self, Config};
use crate::i18n::{resolve_lang, Lang};
use crate::ipc;

use components::{clickable_button, FilterInputs};
use sync::{SyncCoordinator, SyncStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Indicator,
    Autoswitch,
    Detection,
    System,
}

struct SettingsApp {
    draft: Config,
    initial: Config,
    page: Page,
    indicator: pages::indicator::State,
    autoswitch_inputs: FilterInputs,
    detection: pages::detection::State,
    system: pages::system::State,
    last_lang: Lang,
    sync: SyncCoordinator,
    hwnd_published: bool,
}

impl SettingsApp {
    fn new(cfg: Config) -> Self {
        let last_lang = resolve_lang(&cfg.tray.language);
        let indicator = pages::indicator::State::from_config(&cfg);
        Self {
            initial: cfg.clone(),
            draft: cfg,
            page: Page::Indicator,
            indicator,
            autoswitch_inputs: FilterInputs::default(),
            detection: pages::detection::State::default(),
            system: pages::system::State::detect(),
            last_lang,
            sync: SyncCoordinator::new(),
            hwnd_published: false,
        }
    }
}

impl App for SettingsApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.hwnd_published && ipc::publish_current_thread_window() {
            self.hwnd_published = true;
        }

        self.sync.poll(&self.draft);

        let lang = resolve_lang(&self.draft.tray.language);
        let strings = locale::strings_for(lang);
        let t = ui.theme();
        let mut restart_host = false;

        let change = ui
            .row()
            .fill()
            .bg(t.background)
            .children(|ui| {
                self.render_sidebar(ui, strings);
                ui.column().w(1).h_fill().bg(t.border);
                ui.scroll().fill().p(20).gap(16).children(|ui| match self.page {
                    Page::Indicator => pages::indicator::render(
                        ui,
                        &mut self.draft,
                        &mut self.indicator,
                        strings,
                    ),
                    Page::Autoswitch => pages::autoswitch::render(
                        ui,
                        &mut self.draft,
                        &mut self.autoswitch_inputs,
                        strings,
                    ),
                    Page::Detection => pages::detection::render(
                        ui,
                        &mut self.draft,
                        &mut self.detection,
                        strings,
                    ),
                    Page::System => {
                        let out =
                            pages::system::render(ui, &mut self.draft, &mut self.system, strings);
                        restart_host = out.restart_host;
                        out.change
                    }
                })
            });

        if change.discrete {
            self.sync.commit_discrete(&self.draft);
        } else if change.continuous {
            let waker = ui.waker();
            self.sync.on_continuous_change(&self.draft, &waker);
        }

        let new_lang = resolve_lang(&self.draft.tray.language);
        if new_lang != self.last_lang {
            self.last_lang = new_lang;
            crate::i18n::set_lang(&self.draft.tray.language);
            ui.set_locale(cpui_locale(new_lang));
            ui.set_title(locale::strings_for(new_lang).window_title);
        }

        if restart_host {
            self.sync.flush_if_dirty(&self.draft);
            let latest_strings = locale::strings_for(self.last_lang);
            if ipc::send_restart_host() {
                ui.toast(latest_strings.toast_restarted).success();
            } else {
                ui.toast(latest_strings.toast_host_not_running).warning();
            }
        }

        // 无弹窗或输入框消费 Esc 时关闭设置窗；ui.quit() 不触发 close_requested，需先落盘
        if ui.key_pressed(Key::Escape) {
            self.sync.flush_if_dirty(&self.draft);
            ui.quit();
        }
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        self.sync.flush_if_dirty(&self.draft);
        true
    }
}

impl SettingsApp {
    fn render_sidebar(&mut self, ui: &mut Ui<'_>, strings: &locale::GuiStrings) {
        let t = ui.theme();
        ui.column().w(188).h_fill().p(12).gap(4).bg(t.muted).children(|ui| {
            ui.sidebar_item(&mut self.page, Page::Indicator, strings.nav_indicator)
                .icon(IconName::Palette);
            ui.sidebar_item(&mut self.page, Page::Autoswitch, strings.nav_autoswitch)
                .icon(IconName::Keyboard);
            ui.sidebar_item(&mut self.page, Page::Detection, strings.nav_detection)
                .icon(IconName::Search);
            ui.sidebar_item(&mut self.page, Page::System, strings.nav_system)
                .icon(IconName::Settings);

            ui.spacer();
            ui.separator();

            let (status_text, status_color) = match self.sync.status() {
                SyncStatus::Saved => (strings.status_saved, t.success),
                SyncStatus::Previewing => (strings.status_previewing, t.warning),
            };
            ui.row().w_fill().px(6).pt(6).gap(6).children(|ui| {
                ui.canvas(8, 8).paint(|p| {
                    p.rounded(Rect::new(0.0, 0.0, 8.0, 8.0), 4.0, status_color);
                });
                ui.text(status_text).text_sm().muted();
                ui.spacer();
                if self.draft != self.initial
                    && clickable_button(ui, |ui| {
                        ui.button(strings.action_revert)
                            .icon(IconName::RotateCcw)
                            .ghost()
                            .small()
                            .icon_only()
                            .tooltip(strings.action_revert)
                    })
                {
                    self.draft = self.initial.clone();
                    self.indicator.clear_cache();
                    self.autoswitch_inputs = FilterInputs::default();
                    self.detection.clear_inputs();
                    self.sync.commit_discrete(&self.draft);
                }
            });
        });
    }
}

fn cpui_locale(lang: Lang) -> Locale {
    match lang {
        Lang::Zh => Locale::zh_cn(),
        Lang::En => Locale::en(),
        Lang::Ja => Locale::ja(),
        Lang::Ko => Locale::ko(),
    }
}

/// `--settings` 独立设置窗口入口
pub fn run_settings_window() {
    let cfg = (*config::get()).clone();
    crate::i18n::set_lang(&cfg.tray.language);
    let lang = resolve_lang(&cfg.tray.language);
    let strings = locale::strings_for(lang);
    let (light, dark) = theme::themes();
    let options = Options::new(strings.window_title)
        .size(860, 580)
        .min_size(760, 500)
        .themes(light, dark)
        .locale(cpui_locale(lang));
    let _ = cpui::run(options, SettingsApp::new(cfg));
}
