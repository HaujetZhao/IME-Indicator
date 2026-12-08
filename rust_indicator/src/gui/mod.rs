//! 设置窗口入口与主框架骨架

mod components;
mod locale;
mod pages;
mod picker;
mod preview_stage;
mod sync;
mod theme;
mod win_frame;

use std::sync::LazyLock;
use std::time::Duration;

use cpui::{
    accesskit::Role, App, Bitmap, Color, CursorIcon, Font, FontWeight, IconName, Key,
    Locale, Options, Painter, Rect, Sizing, Ui, Window,
};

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
    About,
}

/// 拾取结果写回的输入框：由发起拾取的加号决定，随结论带回 `apply_pick`
#[derive(Clone, Copy)]
pub enum Destination {
    NewExe,
    ImeCompMatch,
    ImeCompExclude,
    AutoswitchMatch,
    AutoswitchExclude,
}

struct SettingsApp {
    draft: Config,
    initial: Config,
    page: Page,
    indicator: pages::indicator::State,
    autoswitch_inputs: FilterInputs,
    detection: pages::detection::State,
    picker: picker::Picker,
    system: pages::system::State,
    about: pages::about::State,
    last_lang: Lang,
    sync: SyncCoordinator,
    hwnd_published: bool,
    hwnd: isize,
    last_dark: Option<bool>,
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
            picker: picker::Picker::default(),
            system: pages::system::State::detect(),
            about: pages::about::State::default(),
            last_lang,
            sync: SyncCoordinator::new(),
            hwnd_published: false,
            hwnd: 0,
            last_dark: None,
        }
    }
}

impl App for SettingsApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        // 叠加窗只渲染描边与信息条，不跑主窗口的初始化、同步与标题逻辑
        if ui.window() == picker::overlay_window() {
            let lang = resolve_lang(&self.draft.tray.language);
            picker::render_overlay(ui, &self.picker, locale::strings_for(lang));
            return;
        }

        self.ensure_window_ready(ui);
        // 临时实验：IME_SUBPIXEL=1 时用子像素抗锯齿，0 或未设置则灰度。
        if std::env::var("IME_SUBPIXEL").is_ok_and(|v| v != "0") {
            ui.set_text_antialias(cpui::TextAntialias::Subpixel(cpui::SubpixelOrder::Rgb));
        }
        self.sync.poll(&self.draft);

        let lang = resolve_lang(&self.draft.tray.language);
        let strings = locale::strings_for(lang);
        let t = ui.theme();
        let mut page_out = pages::PageOutcome::default();

        ui.row().fill().bg(t.background).children(|ui| {
            self.render_sidebar(ui, strings);
            ui.column().w(1).h_fill().bg(t.border);
            ui.column().fill().children(|ui| {
                self.render_title_bar(ui, strings);
                ui.column().w_fill().h(1).bg(t.border.alpha(0.6));
                ui.scroll().fill().p(20).gap(16).children(|ui| {
                    page_out = self.render_active_page(ui, strings);
                });
            });
        });

        // 结算当帧直接拿到结论，不经过任何中间状态
        if let Some(outcome) = self.picker.tick() {
            self.apply_pick(ui, strings, outcome);
        }
        if self.picker.is_active() {
            ui.set_cursor(CursorIcon::Crosshair);
            ui.request_repaint_after(Duration::from_millis(16));
        }

        self.finish_frame(ui, page_out);
    }

    fn close_requested(&mut self, window: Window) -> bool {
        self.picker.cancel();
        // 只有设置主窗有落盘与隐藏逻辑；叠加窗等辅助窗的关闭请求直接放行
        if window != Window::MAIN {
            return true;
        }
        self.sync.flush_if_dirty(&self.draft);
        // 宿主要求退出，或宿主已不在（没有托盘菜单可以再唤回窗口）：真正退出；否则仅隐藏常驻
        if ipc::shutdown_requested() || !ipc::host_running() {
            return true;
        }
        win_frame::hide(self.hwnd);
        false
    }
}

impl SettingsApp {
    /// 拾取结果写回发起拾取的那个输入框；落空时提示原因
    fn apply_pick(
        &mut self,
        ui: &mut Ui<'_>,
        strings: &locale::GuiStrings,
        outcome: picker::Outcome,
    ) {
        match outcome {
            picker::Outcome::Picked { exe, destination } => match destination {
                Destination::NewExe => self.detection.new_exe_input = exe,
                Destination::ImeCompMatch => {
                    self.detection.ime_comp_inputs.match_input = exe;
                }
                Destination::ImeCompExclude => {
                    self.detection.ime_comp_inputs.exclude_input = exe;
                }
                Destination::AutoswitchMatch => {
                    self.autoswitch_inputs.match_input = exe;
                }
                Destination::AutoswitchExclude => {
                    self.autoswitch_inputs.exclude_input = exe;
                }
            },
            picker::Outcome::NoTarget => {
                ui.toast(strings.picker_no_target).warning();
            }
            picker::Outcome::Unreadable(pid) => {
                ui.toast(picker::unreadable_text(pid, strings)).warning();
            }
        }
    }

    fn ensure_window_ready(&mut self, ui: &mut Ui<'_>) {
        let dark = ui.theme().is_dark();
        if self.hwnd == 0 {
            let hwnd = win_frame::find_current_thread_window();
            if hwnd != 0 {
                self.hwnd = hwnd;
                win_frame::install_custom_frame(hwnd);
            }
        }
        // 按 WS_CAPTION 锁定真实主窗口后再发布；不能用「线程内首个可见窗口」，
        // 否则会命中 winit 的 "Winit Thread Event Target" 内部消息窗
        if !self.hwnd_published && self.hwnd != 0 {
            ipc::publish_settings_hwnd(self.hwnd);
            self.hwnd_published = true;
        }
        if self.hwnd != 0 && self.last_dark != Some(dark) {
            self.last_dark = Some(dark);
            win_frame::update_dwm_dark_mode(self.hwnd, dark);
        }
    }

    fn render_active_page(
        &mut self,
        ui: &mut Ui<'_>,
        strings: &locale::GuiStrings,
    ) -> pages::PageOutcome {
        match self.page {
            Page::Indicator => pages::PageOutcome {
                change: pages::indicator::render(ui, &mut self.draft, &mut self.indicator, strings),
                ..Default::default()
            },
            Page::Autoswitch => pages::autoswitch::render(
                ui,
                &mut self.draft,
                &mut self.autoswitch_inputs,
                &mut self.picker,
                strings,
            ),
            Page::Detection => pages::PageOutcome {
                change: pages::detection::render(
                    ui,
                    &mut self.draft,
                    &mut self.detection,
                    &mut self.picker,
                    strings,
                ),
                ..Default::default()
            },
            Page::System => pages::system::render(ui, &mut self.draft, &mut self.system, strings),
            Page::About => pages::about::render(ui, &self.about, strings),
        }
    }

    fn finish_frame(&mut self, ui: &mut Ui<'_>, page_out: pages::PageOutcome) {
        if page_out.change.discrete {
            self.sync.commit_discrete(&self.draft);
        } else if page_out.change.continuous {
            let waker = ui.waker();
            self.sync.on_continuous_change(&self.draft, &waker);
        }

        // 换切换方式时顺带把设置窗的输入法压回原生，复用宿主同一条 IME 消息路径；
        // 当帧的前台窗口就是刚被点击的设置窗，快照目标不会跑偏。
        if page_out.reset_ime_native {
            crate::ime_switcher::reset_native_foreground();
        }

        let new_lang = resolve_lang(&self.draft.tray.language);
        if new_lang != self.last_lang {
            self.last_lang = new_lang;
            crate::i18n::set_lang(&self.draft.tray.language);
            ui.set_locale(cpui_locale(new_lang));
            ui.set_title(locale::strings_for(new_lang).window_title);
        }

        if page_out.restart_host || page_out.restart_host_admin {
            self.sync.flush_if_dirty(&self.draft);
            let latest_strings = locale::strings_for(self.last_lang);
            let sent = if page_out.restart_host_admin {
                ipc::send_restart_host_elevated()
            } else {
                ipc::send_restart_host()
            };
            if sent == ipc::IpcSend::Sent {
                ui.toast(if page_out.restart_host_admin {
                    latest_strings.toast_admin_restart_requested
                } else {
                    latest_strings.toast_restarted
                })
                .success();
            } else {
                // 窗口在但消息被拒＝UIPI 权限隔离（宿主已提权），与宿主未运行区分开
                ui.toast(if sent == ipc::IpcSend::SendRejected {
                    latest_strings.toast_host_unreachable
                } else {
                    latest_strings.toast_host_not_running
                })
                .warning();
            }
        }

        // 拾取中 Esc 优先取消拾取；否则无弹窗或输入框消费 Esc 时隐藏设置窗（进程常驻，托盘菜单可再唤出）
        if ui.key_pressed(Key::Escape) {
            if self.picker.is_active() {
                self.picker.cancel();
            } else {
                self.sync.flush_if_dirty(&self.draft);
                win_frame::hide(self.hwnd);
            }
        }
    }

    fn render_sidebar(&mut self, ui: &mut Ui<'_>, strings: &locale::GuiStrings) {
        let t = ui.theme();
        let sidebar_bg = t.background.mix(t.muted, 0.35);
        let nav_items = [
            (Page::Indicator, IconName::Palette, strings.nav_indicator),
            (Page::Autoswitch, IconName::Keyboard, strings.nav_autoswitch),
            (Page::Detection, IconName::Search, strings.nav_detection),
            (Page::System, IconName::Settings, strings.nav_system),
            (Page::About, IconName::Info, strings.nav_about),
        ];

        ui.column().w(176).h_fill().bg(sidebar_bg).children(|ui| {
            render_sidebar_brand(ui);
            ui.column().w_fill().px(10).pt(4).gap(4).children(|ui| {
                for (target, icon, label) in nav_items {
                    render_nav_item(ui, &mut self.page, target, icon, label);
                }
            });
            ui.spacer();
            self.render_sidebar_footer(ui, strings);
        });
    }

    fn render_sidebar_footer(&mut self, ui: &mut Ui<'_>, strings: &locale::GuiStrings) {
        let t = ui.theme();
        let (status_text, status_color) = match self.sync.status() {
            SyncStatus::Saved => (strings.status_saved, t.success),
            SyncStatus::Previewing => (strings.status_previewing, t.warning),
        };

        ui.column().w_fill().px(10).pb(12).gap(8).children(|ui| {
            ui.separator();
            ui.row().w_fill().px(4).pt(2).gap(6).items_center().children(|ui| {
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

    fn render_title_bar(&mut self, ui: &mut Ui<'_>, strings: &locale::GuiStrings) {
        let page_title = match self.page {
            Page::Indicator => strings.nav_indicator,
            Page::Autoswitch => strings.nav_autoswitch,
            Page::Detection => strings.nav_detection,
            Page::System => strings.nav_system,
            Page::About => strings.nav_about,
        };

        ui.row().w_fill().h(38).items_center().children(|ui| {
            ui.row()
                .fill()
                .h_fill()
                .pl(16)
                .items_center()
                .drag_window()
                .children(|ui| {
                    ui.text(page_title).text_sm().font_semibold();
                    ui.spacer();
                });

            if render_caption_button(ui, CaptionKind::Minimize) {
                win_frame::minimize(self.hwnd);
            }
            let max_kind = if win_frame::is_maximized(self.hwnd) {
                CaptionKind::Restore
            } else {
                CaptionKind::Maximize
            };
            if render_caption_button(ui, max_kind) {
                win_frame::toggle_maximize(self.hwnd);
            }
            if render_caption_button(ui, CaptionKind::Close) {
                // 与 Alt+F4 走同一条 close_requested：宿主还在就隐藏常驻，宿主不在就退出
                win_frame::post_close(self.hwnd);
            }
        });
    }
}

/// 品牌区图标：托盘图标的 64×64 PNG 源（解码一次，全进程共用）
pub(super) static BRAND_ICON: LazyLock<Bitmap> = LazyLock::new(|| {
    Bitmap::from_png(include_bytes!("../../assets/icon64.png")).expect("内嵌 PNG 必为有效图标")
});

fn render_sidebar_brand(ui: &mut Ui<'_>) {
    // 顶部品牌区：与左侧栏无缝融为一体，支持拖动窗口
    ui.row()
        .w_fill()
        .pt(14)
        .pb(10)
        .px(14)
        .gap(8)
        .items_center()
        .drag_window()
        .children(|ui| {
            ui.image(&BRAND_ICON).size(16, 16);
            ui.text("IME Indicator").text_sm().font_semibold();
        });
}

#[derive(Clone, Copy)]
enum CaptionKind {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn render_nav_item(
    ui: &mut Ui<'_>,
    current: &mut Page,
    target: Page,
    icon: IconName,
    label: &str,
) {
    let t = ui.theme();
    let selected = *current == target;
    let font = if selected {
        Font::ui(t.font_size_sm).weight(FontWeight::SEMIBOLD)
    } else {
        Font::ui(t.font_size_sm)
    };
    let m = ui.font_system().metrics(font);
    let text_y = (34.0 - (m.ascent + m.descent).ceil()) * 0.5;

    let resp = ui
        .canvas(Sizing::FILL, 34)
        .rounded(8)
        .keys(&[Key::Enter, Key::Space])
        .aria_role(Role::Link)
        .aria_label(label)
        .paint(|p| {
            let (w, h) = p.size();
            let r = p.response();
            let bg = if selected {
                Some(t.accent.alpha(0.12))
            } else if r.hovered() {
                Some(t.muted.alpha(0.7))
            } else {
                None
            };
            if let Some(bg) = bg {
                p.rounded(Rect::new(0.0, 0.0, w, h), 8.0, bg);
            }
            if selected {
                p.rounded(Rect::new(4.0, (h - 16.0) * 0.5, 3.0, 16.0), 1.5, t.accent);
            }
            let icon_color = if selected { t.accent } else { t.muted_foreground };
            p.icon(icon, Rect::new(15.0, (h - 16.0) * 0.5, 16.0, 16.0), icon_color);
            let text_color = if selected { t.accent } else { t.foreground };
            p.text(font, (39.0, text_y), label, text_color);
        });

    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    if resp.clicked() || ui.key_pressed_on(&resp, Key::Enter) || ui.key_pressed_on(&resp, Key::Space) {
        *current = target;
    }
}

fn render_caption_button(ui: &mut Ui<'_>, kind: CaptionKind) -> bool {
    let is_close = matches!(kind, CaptionKind::Close);
    let resp = ui.canvas(42, 38).paint(|p| {
        let (w, h) = p.size();
        let r = p.response();
        let t = *p.theme();

        let bg = if is_close {
            if r.pressed() {
                Some(Color::hex(0xC42B1C))
            } else if r.hovered() {
                Some(Color::hex(0xE81123))
            } else {
                None
            }
        } else if r.pressed() {
            Some(t.foreground.alpha(0.12))
        } else if r.hovered() {
            Some(t.foreground.alpha(0.07))
        } else {
            None
        };
        if let Some(bg) = bg {
            p.rect(Rect::new(0.0, 0.0, w, h), bg);
        }

        let fg = if is_close && (r.hovered() || r.pressed()) {
            Color::hex(0xFFFFFF)
        } else {
            t.foreground
        };
        paint_caption_glyph(p, kind, fg);
    });

    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp.clicked()
}

fn paint_caption_glyph(p: &mut Painter<'_>, kind: CaptionKind, fg: Color) {
    let (w, h) = p.size();
    let (cx, cy) = (w * 0.5, h * 0.5);
    match kind {
        CaptionKind::Minimize => p.line((cx - 4.5, cy), (cx + 4.5, cy), 1.0, fg),
        CaptionKind::Maximize => paint_box_outline(p, cx - 4.5, cy - 4.5, cx + 4.5, cy + 4.5, fg),
        CaptionKind::Restore => {
            let (fx0, fy0, fx1, fy1) = (cx - 4.5, cy - 2.5, cx + 2.5, cy + 4.5);
            paint_box_outline(p, fx0, fy0, fx1, fy1, fg);
            let (bx0, by0, bx1, by1) = (cx - 2.5, cy - 4.5, cx + 4.5, cy + 2.5);
            p.line((bx0, fy0), (bx0, by0), 1.0, fg);
            p.line((bx0, by0), (bx1, by0), 1.0, fg);
            p.line((bx1, by0), (bx1, by1), 1.0, fg);
            p.line((bx1, by1), (fx1, by1), 1.0, fg);
        }
        CaptionKind::Close => {
            p.line((cx - 4.5, cy - 4.5), (cx + 4.5, cy + 4.5), 1.1, fg);
            p.line((cx + 4.5, cy - 4.5), (cx - 4.5, cy + 4.5), 1.1, fg);
        }
    }
}

fn paint_box_outline(p: &mut Painter<'_>, x0: f32, y0: f32, x1: f32, y1: f32, fg: Color) {
    p.line((x0, y0), (x1, y0), 1.0, fg);
    p.line((x1, y0), (x1, y1), 1.0, fg);
    p.line((x1, y1), (x0, y1), 1.0, fg);
    p.line((x0, y1), (x0, y0), 1.0, fg);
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
        .centered()
        .themes(light, dark)
        .locale(cpui_locale(lang));
    let _ = cpui::run(options, SettingsApp::new(cfg));
}
