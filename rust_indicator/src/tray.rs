use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::core::{w, PCWSTR};
use windows::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromFile, GdipCreateHICONFromBitmap, GdipDisposeImage,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW, MessageBoxW, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    SetWindowLongPtrW, TrackPopupMenu, TranslateMessage, CW_USEDEFAULT, GWLP_USERDATA, HICON,
    MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, SW_SHOW,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_CLOSE, WM_COMMAND, WM_COPYDATA, WM_DESTROY, WM_LBUTTONUP,
    WM_NULL, WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};

use crate::ipc::{
    close_settings_window, decode_copydata, IpcCommand, TRAY_WINDOW_CLASS, TRAY_WINDOW_TITLE,
};
use crate::win_ctx::{os_to_wide, shell_open, to_wide};

const WM_TRAYICON: u32 = WM_USER + 1;
const IDM_SETTINGS: u32 = 1000;
const IDM_RESTART: u32 = 1001;
const IDM_CONFIG: u32 = 1002;
const IDM_ABOUT: u32 = 1003;
const IDM_EXIT: u32 = 1004;
const IDM_TOGGLE_AUTO: u32 = 1007;
const IDM_TOGGLE_AUTOSTART: u32 = 1008;

/// 托盘外部依赖注入（切断托盘 UI 对业务/自启实现模块的直接静态依赖）
pub struct TrayActions {
    pub auto_switch: Arc<AtomicBool>,
    pub tray_enable: Arc<AtomicBool>,
    pub config_path: PathBuf,
    pub restart_arg: &'static str,
    pub autostart_enabled: fn() -> bool,
    pub autostart_elevated: fn() -> bool,
    pub toggle_autostart: fn() -> Result<(), String>,
    pub open_settings: fn(),
    pub on_ipc_command: Box<dyn Fn(IpcCommand) -> bool>,
}

struct TrayState {
    icon: HICON,
    icon_added: AtomicBool,
    taskbar_created_msg: u32,
    actions: TrayActions,
}

pub struct TrayManager {
    hwnd: HWND,
    state_ptr: *mut TrayState,
}

impl TrayManager {
    pub fn new(icon: HICON, actions: TrayActions) -> Self {
        unsafe {
            let h_instance = GetModuleHandleW(None).unwrap_or_default();

            let wnd_class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: h_instance.into(),
                lpszClassName: TRAY_WINDOW_CLASS,
                ..Default::default()
            };
            RegisterClassW(&wnd_class);

            let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
            let state_ptr = Box::into_raw(Box::new(TrayState {
                icon,
                icon_added: AtomicBool::new(false),
                taskbar_created_msg,
                actions,
            }));

            let hwnd = CreateWindowExW(
                Default::default(),
                TRAY_WINDOW_CLASS,
                TRAY_WINDOW_TITLE,
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                None,
                None,
                h_instance,
                None,
            )
            .unwrap_or_default();

            if !hwnd.0.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
                if let Some(state) = state_ptr.as_ref() {
                    sync_tray_icon(hwnd, state);
                }
            }

            Self { hwnd, state_ptr }
        }
    }

    pub fn load_icon_from_file(path: &Path) -> Option<HICON> {
        unsafe {
            let path_w = os_to_wide(path.as_os_str());
            let mut bitmap = std::ptr::null_mut();

            if GdipCreateBitmapFromFile(PCWSTR(path_w.as_ptr()), &mut bitmap).0 == 0 {
                let mut hicon = HICON::default();
                if GdipCreateHICONFromBitmap(bitmap, &mut hicon).0 == 0 {
                    let _ = GdipDisposeImage(bitmap as _);
                    return Some(hicon);
                }
                let _ = GdipDisposeImage(bitmap as _);
            }
            None
        }
    }

    pub fn run_message_loop(&self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    pub fn destroy(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                if let Some(state) = self.state_ptr.as_ref()
                    && state.icon_added.load(Ordering::SeqCst)
                {
                    remove_tray_icon(self.hwnd, state);
                }
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
        if !self.state_ptr.is_null() {
            unsafe {
                drop(Box::from_raw(self.state_ptr));
            }
            self.state_ptr = std::ptr::null_mut();
        }
    }
}

impl Drop for TrayManager {
    fn drop(&mut self) {
        self.destroy();
    }
}

fn build_tip_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_TIP,
        ..Default::default()
    };
    let tip = to_wide(crate::i18n::strings().tray_tip);
    let len = tip.len().saturating_sub(1).min(nid.szTip.len() - 1);
    nid.szTip[..len].copy_from_slice(&tip[..len]);
    nid
}

/// 更新托盘图标悬浮提示文案（语言热切换后调用）
fn update_tray_tip(hwnd: HWND) {
    let nid = build_tip_nid(hwnd);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

/// 按配置同步托盘图标显隐及悬浮提示（在宿主消息线程调用）
fn sync_tray_icon(hwnd: HWND, state: &TrayState) {
    let want = state.actions.tray_enable.load(Ordering::SeqCst);
    let has = state.icon_added.load(Ordering::SeqCst);
    match (want, has) {
        (true, false) => unsafe { add_tray_icon(hwnd, state) },
        (false, true) => unsafe { remove_tray_icon(hwnd, state) },
        (true, true) => update_tray_tip(hwnd),
        (false, false) => {}
    }
}

unsafe fn add_tray_icon(hwnd: HWND, state: &TrayState) {
    let mut nid = build_tip_nid(hwnd);
    nid.uFlags |= NIF_ICON | NIF_MESSAGE;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = state.icon;
    if unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool() {
        state.icon_added.store(true, Ordering::SeqCst);
    } else {
        log::warn!("[tray] 注册托盘图标失败");
    }
}

unsafe fn remove_tray_icon(hwnd: HWND, state: &TrayState) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
    state.icon_added.store(false, Ordering::SeqCst);
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const TrayState;
    let Some(state) = (unsafe { state_ptr.as_ref() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
        state.icon_added.store(false, Ordering::SeqCst);
        sync_tray_icon(hwnd, state);
        return LRESULT(0);
    }

    let actions = &state.actions;
    match msg {
        WM_TRAYICON => match lparam.0 as u32 {
            WM_LBUTTONUP => {
                (actions.open_settings)();
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                show_context_menu(hwnd, actions);
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        },
        WM_COPYDATA => {
            let handled = unsafe { decode_copydata(lparam) }.is_some_and(|cmd| match cmd {
                IpcCommand::RestartHost => {
                    let ok = restart_app(w!("open"), actions.restart_arg);
                    if ok {
                        unsafe { PostQuitMessage(0) };
                    }
                    ok
                }
                IpcCommand::RestartHostElevated => {
                    // runas 触发 UAC；用户取消授权时 ShellExecuteW 失败，宿主原地继续运行
                    let ok = restart_app(w!("runas"), actions.restart_arg);
                    if ok {
                        // 旧设置窗为原权限进程，与提权后的宿主 IPC 全断（预览/重载/重启全部静默失效），
                        // 随行关闭（同 IDM_EXIT 的模式）；托盘再开时由提权宿主拉起提权版设置窗
                        close_settings_window();
                        unsafe { PostQuitMessage(0) };
                    }
                    ok
                }
                other => {
                    let ok = (actions.on_ipc_command)(other);
                    if ok {
                        sync_tray_icon(hwnd, state);
                    }
                    ok
                }
            });
            LRESULT(if handled { 1 } else { 0 })
        }
        WM_COMMAND => {
            match wparam.0 as u32 {
                IDM_SETTINGS => (actions.open_settings)(),
                IDM_EXIT => {
                    close_settings_window();
                    unsafe { PostQuitMessage(0) }
                }
                IDM_RESTART => {
                    if restart_app(w!("open"), actions.restart_arg) {
                        unsafe { PostQuitMessage(0) };
                    }
                }
                IDM_CONFIG => shell_open(&actions.config_path),
                IDM_TOGGLE_AUTO => {
                    let prev = actions.auto_switch.load(Ordering::SeqCst);
                    actions.auto_switch.store(!prev, Ordering::SeqCst);
                }
                IDM_TOGGLE_AUTOSTART => {
                    if let Err(e) = (actions.toggle_autostart)() {
                        log::error!("切换开机自启失败：{e}");
                        show_error(hwnd, &e);
                    }
                }
                IDM_ABOUT => show_about(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // 仅通知消息循环退出，将窗口实际销毁统一交给 TrayManager::destroy
            close_settings_window();
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn show_context_menu(hwnd: HWND, actions: &TrayActions) {
    let s = crate::i18n::strings();
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };

    let append = |flags, id: u32, text: &str| {
        let wide = to_wide(text);
        unsafe {
            let _ = AppendMenuW(menu, flags, id as usize, PCWSTR(wide.as_ptr()));
        }
    };

    append(MF_STRING, IDM_SETTINGS, s.menu_settings);
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    }

    let auto_flags = if actions.auto_switch.load(Ordering::SeqCst) {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    append(auto_flags, IDM_TOGGLE_AUTO, s.menu_auto_switch);

    let autostart_flags = if (actions.autostart_enabled)() {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let autostart_label = if (actions.autostart_elevated)() {
        s.menu_autostart_admin
    } else {
        s.menu_autostart
    };
    append(autostart_flags, IDM_TOGGLE_AUTOSTART, autostart_label);

    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    }
    append(MF_STRING, IDM_CONFIG, s.menu_config);
    append(MF_STRING, IDM_RESTART, s.menu_restart);
    append(MF_STRING, IDM_ABOUT, s.menu_about);
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    }
    append(MF_STRING, IDM_EXIT, s.menu_exit);

    let mut pos = POINT::default();
    unsafe {
        if GetCursorPos(&mut pos).is_ok() {
            // 必须设置前台窗口，否则菜单点击外部不会消失
            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pos.x,
                pos.y,
                0,
                hwnd,
                None,
            );
            let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        }
        let _ = DestroyMenu(menu);
    }
}

fn show_error(hwnd: HWND, msg: &str) {
    unsafe {
        let msg_w = to_wide(msg);
        let title_w = to_wide(crate::i18n::strings().app_name);
        MessageBoxW(
            hwnd,
            PCWSTR(msg_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_ICONWARNING | MB_OK,
        );
    }
}

fn show_about(hwnd: HWND) {
    unsafe {
        let s = crate::i18n::strings();
        let about_content = format!(
            "{}{}v{}",
            s.about_body,
            s.about_version_label,
            env!("CARGO_PKG_VERSION")
        );
        let about_w = to_wide(&about_content);
        let title_w = to_wide(s.about_title);
        MessageBoxW(
            hwnd,
            PCWSTR(about_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_ICONINFORMATION | MB_OK,
        );
    }
}

fn restart_app(verb: PCWSTR, restart_arg: &str) -> bool {
    let Ok(exe_path) = std::env::current_exe() else {
        log::error!("[tray] 重启失败：无法获取当前程序路径");
        return false;
    };
    let path_w = os_to_wide(exe_path.as_os_str());
    let arg_w = to_wide(restart_arg);
    // 带重启参数：新实例的单实例检测会等本进程退出后再继续
    let ret = unsafe {
        ShellExecuteW(
            None,
            verb,
            PCWSTR(path_w.as_ptr()),
            PCWSTR(arg_w.as_ptr()),
            None,
            SW_SHOW,
        )
    };
    if ret.0 as usize <= 32 {
        log::error!("[tray] 重启拉起新实例失败（ShellExecuteW={}）", ret.0 as usize);
        false
    } else {
        true
    }
}
