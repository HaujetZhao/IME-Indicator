//! 设置窗口入口、状态同步协调器与主框架骨架

mod components;
mod locale;
mod pages;
mod preview_stage;
mod theme;

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpui::{App, IconName, Locale, Options, Rect, Ui, Waker, Window};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, IsWindowVisible};

use crate::config::{self, Config};
use crate::i18n::{resolve_lang, Lang};
use crate::ipc;

const PREVIEW_THROTTLE: Duration = Duration::from_millis(30);
const DISK_DEBOUNCE: Duration = Duration::from_millis(350);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Indicator,
    Autoswitch,
    Detection,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncStatus {
    Saved,
    Previewing,
}

#[derive(Default)]
struct WakeSchedule {
    preview_at: Option<Instant>,
    flush_at: Option<Instant>,
    waker: Option<Waker>,
    stopped: bool,
}

/// 预览/写盘同步协调器：连续修改 30ms 节流预览 + 350ms 防抖落盘，离散修改直写落盘
struct SyncCoordinator {
    dirty: bool,
    preview_pending: bool,
    last_preview: Option<Instant>,
    last_edit: Option<Instant>,
    schedule: Arc<(Mutex<WakeSchedule>, Condvar)>,
    wake_thread: Option<JoinHandle<()>>,
}

impl SyncCoordinator {
    fn new() -> Self {
        let schedule = Arc::new((Mutex::new(WakeSchedule::default()), Condvar::new()));
        let worker_schedule = schedule.clone();
        let wake_thread = thread::spawn(move || run_wake_loop(worker_schedule));
        Self {
            dirty: false,
            preview_pending: false,
            last_preview: None,
            last_edit: None,
            schedule,
            wake_thread: Some(wake_thread),
        }
    }

    fn status(&self) -> SyncStatus {
        if self.dirty {
            SyncStatus::Previewing
        } else {
            SyncStatus::Saved
        }
    }

    fn on_continuous_change(&mut self, cfg: &Config, waker: &Waker) {
        let now = Instant::now();
        self.dirty = true;
        self.last_edit = Some(now);

        let can_preview_now = self
            .last_preview
            .is_none_or(|last| now.duration_since(last) >= PREVIEW_THROTTLE);
        if can_preview_now {
            self.send_preview(cfg, now);
        } else {
            self.preview_pending = true;
        }

        let preview_at = self
            .preview_pending
            .then(|| self.last_preview.unwrap_or(now) + PREVIEW_THROTTLE);
        let flush_at = Some(now + DISK_DEBOUNCE);
        self.update_schedule(preview_at, flush_at, Some(waker));
    }

    fn commit_discrete(&mut self, cfg: &Config) {
        self.dirty = false;
        self.preview_pending = false;
        self.last_edit = None;
        self.update_schedule(None, None, None);
        flush_now(cfg);
    }

    fn poll(&mut self, cfg: &Config) {
        if !self.dirty {
            return;
        }
        let now = Instant::now();
        if self
            .last_edit
            .is_some_and(|edit| now.duration_since(edit) >= DISK_DEBOUNCE)
        {
            self.commit_discrete(cfg);
            return;
        }
        if self.preview_pending
            && self
                .last_preview
                .is_none_or(|last| now.duration_since(last) >= PREVIEW_THROTTLE)
        {
            self.send_preview(cfg, now);
        }
    }

    fn flush_if_dirty(&mut self, cfg: &Config) {
        if self.dirty {
            self.commit_discrete(cfg);
        }
    }

    fn send_preview(&mut self, cfg: &Config, now: Instant) {
        let toml = config::serialize_config(cfg);
        ipc::send_preview_toml(&toml);
        self.last_preview = Some(now);
        self.preview_pending = false;
    }

    fn update_schedule(
        &self,
        preview_at: Option<Instant>,
        flush_at: Option<Instant>,
        waker: Option<&Waker>,
    ) {
        let (lock, cvar) = &*self.schedule;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.preview_at = preview_at;
        guard.flush_at = flush_at;
        if let Some(w) = waker {
            guard.waker = Some(w.clone());
        }
        cvar.notify_one();
    }
}

impl Drop for SyncCoordinator {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.schedule;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.stopped = true;
            cvar.notify_one();
        }
        if let Some(handle) = self.wake_thread.take() {
            let _ = handle.join();
        }
    }
}

fn flush_now(cfg: &Config) {
    let _ = config::save_config(cfg);
    ipc::send_reload_disk();
}

fn run_wake_loop(schedule: Arc<(Mutex<WakeSchedule>, Condvar)>) {
    let (lock, cvar) = &*schedule;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if guard.stopped {
            return;
        }
        let next = match (guard.preview_at, guard.flush_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let Some(deadline) = next else {
            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
            continue;
        };

        let now = Instant::now();
        if now >= deadline {
            if guard.preview_at.is_some_and(|t| t <= now) {
                guard.preview_at = None;
            }
            if guard.flush_at.is_some_and(|t| t <= now) {
                guard.flush_at = None;
            }
            let waker = guard.waker.clone();
            drop(guard);
            if let Some(w) = waker {
                w.wake();
            }
            guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            continue;
        }

        let (next_guard, _) = cvar
            .wait_timeout(guard, deadline.saturating_duration_since(now))
            .unwrap_or_else(|e| e.into_inner());
        guard = next_guard;
    }
}

#[derive(Default)]
struct RuleInputs {
    autoswitch: components::FilterInputs,
    ime_comp: components::FilterInputs,
}

struct SettingsApp {
    draft: Config,
    initial: Config,
    page: Page,
    preview_lang: String,
    color_cache: HashMap<String, u32>,
    rule_inputs: RuleInputs,
    selected_exe: String,
    new_exe_input: String,
    autostart_enabled: bool,
    autostart_elevated: bool,
    last_lang: Lang,
    sync: SyncCoordinator,
    hwnd_published: bool,
}

impl SettingsApp {
    fn new(cfg: Config) -> Self {
        let preview_lang = if cfg.colors.contains_key("zh") {
            "zh".to_string()
        } else if cfg.colors.contains_key("en") {
            "en".to_string()
        } else {
            cfg.colors
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| "zh".to_string())
        };
        let last_lang = resolve_lang(&cfg.tray.language);
        Self {
            initial: cfg.clone(),
            draft: cfg,
            page: Page::Indicator,
            preview_lang,
            color_cache: HashMap::new(),
            rule_inputs: RuleInputs::default(),
            selected_exe: "default".to_string(),
            new_exe_input: String::new(),
            autostart_enabled: crate::autostart::is_enabled(),
            autostart_elevated: crate::autostart::is_elevated(),
            last_lang,
            sync: SyncCoordinator::new(),
            hwnd_published: false,
        }
    }
}

impl App for SettingsApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.hwnd_published
            && let Some(hwnd) = find_visible_thread_window()
        {
            ipc::publish_settings_hwnd(hwnd);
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
                        &mut self.color_cache,
                        &mut self.preview_lang,
                        strings,
                    ),
                    Page::Autoswitch => pages::autoswitch::render(
                        ui,
                        &mut self.draft,
                        &mut self.rule_inputs.autoswitch,
                        strings,
                    ),
                    Page::Detection => pages::detection::render(
                        ui,
                        &mut self.draft,
                        &mut self.selected_exe,
                        &mut self.new_exe_input,
                        &mut self.rule_inputs.ime_comp,
                        strings,
                    ),
                    Page::System => {
                        let out = pages::system::render(
                            ui,
                            &mut self.draft,
                            &mut self.autostart_enabled,
                            self.autostart_elevated,
                            strings,
                        );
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
                    && ui
                        .button(strings.action_revert)
                        .icon(IconName::RotateCcw)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip(strings.action_revert)
                        .clicked()
                {
                    self.draft = self.initial.clone();
                    self.color_cache.clear();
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

fn find_visible_thread_window() -> Option<isize> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                *(lparam.0 as *mut isize) = hwnd.0 as isize;
                return BOOL(0);
            }
            BOOL(1)
        }
    }

    let mut found: isize = 0;
    unsafe {
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(enum_proc),
            LPARAM(&mut found as *mut isize as isize),
        );
    }
    (found != 0).then_some(found)
}

/// `--settings` 独立设置窗口入口
pub fn run_settings_window() {
    let cfg = (*config::get()).clone();
    crate::i18n::set_lang(&cfg.tray.language);
    let lang = resolve_lang(&cfg.tray.language);
    let strings = locale::strings();
    let (light, dark) = theme::themes();
    let options = Options::new(strings.window_title)
        .size(880, 640)
        .min_size(720, 500)
        .themes(light, dark)
        .locale(cpui_locale(lang));
    let _ = cpui::run(options, SettingsApp::new(cfg));
}
