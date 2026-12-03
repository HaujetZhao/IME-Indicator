//! GDI+ 全局守护与透明分层悬浮窗渲染模块

use std::ptr::null_mut;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::Graphics::GdiPlus::{
    GdipCreateFromHDC, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics,
    GdipFillEllipse, GdipSetSmoothingMode, GdiplusShutdown, GdiplusStartup,
    GdiplusStartupInput, GpBrush, GpGraphics, GpSolidFill, SmoothingModeAntiAlias,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
    RegisterClassExW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow,
    HWND_TOPMOST, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOW,
    ULW_ALPHA, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::dpi::monitor_dpi;
use crate::win_ctx::to_wide;

/// 进程级 GDI+ 生命周期守护：全进程仅初始化与释放一次，避免每个窗口反复计数开关
pub struct GdiplusGuard {
    token: usize,
}

impl GdiplusGuard {
    pub fn init() -> Self {
        unsafe {
            let input = GdiplusStartupInput {
                GdiplusVersion: 1,
                DebugEventCallback: 0,
                SuppressBackgroundThread: false.into(),
                SuppressExternalCodecs: false.into(),
            };
            let mut token: usize = 0;
            if GdiplusStartup(&mut token, &input, null_mut()).0 != 0 {
                token = 0;
            }
            Self { token }
        }
    }
}

impl Drop for GdiplusGuard {
    fn drop(&mut self) {
        if self.token != 0 {
            unsafe { GdiplusShutdown(self.token) };
            self.token = 0;
        }
    }
}

/// BLENDFUNCTION 结构体
#[repr(C)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

const AC_SRC_OVER: u8 = 0x00;
const AC_SRC_ALPHA: u8 = 0x01;

/// 指示器悬浮窗（由所属工作线程独占持有，负责自身窗口显隐、渲染与消息泵）
pub struct IndicatorOverlay {
    hwnd: HWND,
    size: i32,
    offset_x: i32,
    offset_y: i32,
    shown: bool,
    last_state: Option<(i32, i32, u32, i32)>,
}

impl IndicatorOverlay {
    /// 创建新的悬浮窗（调用前须由 `GdiplusGuard` 初始化 GDI+）
    pub fn new(name: &str, size: i32, offset_x: i32, offset_y: i32) -> Self {
        let hwnd = Self::create_window(name, size);
        Self {
            hwnd,
            size: size.clamp(1, 512),
            offset_x,
            offset_y,
            shown: false,
            last_state: None,
        }
    }

    fn create_window(name: &str, size: i32) -> HWND {
        unsafe {
            let h_instance: HMODULE = GetModuleHandleW(None).unwrap_or_default();
            let class_name = to_wide(&format!("IMEIndicator_{name}"));
            let window_name = to_wide(&format!("Indicator_{name}"));

            extern "system" fn wnd_proc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> LRESULT {
                unsafe {
                    if msg == 0x0002 {
                        return LRESULT(0);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }

            let wnd_class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wnd_proc),
                hInstance: h_instance.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };

            RegisterClassExW(&wnd_class);

            let win_size = size.clamp(1, 512).saturating_mul(2);
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(window_name.as_ptr()),
                WS_POPUP,
                0,
                0,
                win_size,
                win_size,
                None,
                None,
                h_instance,
                None,
            )
            .unwrap_or_default()
        }
    }

    pub fn is_visible(&self) -> bool {
        self.shown
    }

    /// 切换可见状态（状态不变时零开销跳过）
    pub fn set_visible(&mut self, visible: bool) {
        if self.hwnd.0.is_null() || self.shown == visible {
            return;
        }
        self.shown = visible;
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    /// 更新渲染内容和屏幕位置
    pub fn update(&mut self, x: i32, y: i32, color: u32, caret_h: i32) {
        if self.hwnd.0.is_null() {
            return;
        }
        // 位置、颜色和光标高都没变时提前跳过，避免 10ms 轮询静止时重复查显示器 DPI
        if self.last_state == Some((x, y, color, caret_h)) {
            return;
        }
        let dpi = monitor_dpi(x, y);

        // 配置值按 96 DPI 逻辑像素定义，按所在屏 DPI 换算为物理像素
        let scale = dpi as f32 / 96.0;
        let px = ((self.size as f32 * scale).round() as i32).clamp(1, 512);
        let off_x = (self.offset_x as f32 * scale).round() as i32;
        let off_y = (self.offset_y as f32 * scale).round() as i32;

        let dest = POINT {
            x: x.saturating_add(off_x).saturating_sub(px / 2),
            y: y.saturating_add(caret_h)
                .saturating_add(off_y)
                .saturating_sub(px / 2),
        };
        let ok = unsafe { self.render_layered(dest, px, color) };
        if ok {
            self.last_state = Some((x, y, color, caret_h));
        } else {
            // 锁屏/桌面切换期间提交失败时清缓存，回到正常桌面后自动触发重绘
            self.last_state = None;
        }
    }

    unsafe fn render_layered(&self, dest_point: POINT, px: i32, color: u32) -> bool {
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return false;
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                let _ = ReleaseDC(None, screen_dc);
                return false;
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: px,
                    biHeight: px,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut ppv_bits: *mut std::ffi::c_void = null_mut();
            let Ok(h_bitmap) =
                CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut ppv_bits, None, 0)
            else {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return false;
            };
            if h_bitmap.is_invalid() {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return false;
            }

            let old_bitmap = SelectObject(mem_dc, h_bitmap);

            let mut graphics: *mut GpGraphics = null_mut();
            let mut drawn = GdipCreateFromHDC(mem_dc, &mut graphics).0 == 0 && !graphics.is_null();
            if drawn {
                GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
                let mut brush: *mut GpSolidFill = null_mut();
                if GdipCreateSolidFill(color, &mut brush).0 == 0 && !brush.is_null() {
                    let st = GdipFillEllipse(
                        graphics,
                        brush as *mut GpBrush,
                        0.0,
                        0.0,
                        px as f32,
                        px as f32,
                    );
                    drawn = st.0 == 0;
                    GdipDeleteBrush(brush as *mut GpBrush);
                } else {
                    drawn = false;
                }
            }
            if !graphics.is_null() {
                GdipDeleteGraphics(graphics);
            }

            let updated = if drawn {
                let src_point = POINT { x: 0, y: 0 };
                let size = SIZE { cx: px, cy: px };
                let blend = BlendFunction {
                    blend_op: AC_SRC_OVER,
                    blend_flags: 0,
                    source_constant_alpha: 255,
                    alpha_format: AC_SRC_ALPHA,
                };
                UpdateLayeredWindow(
                    self.hwnd,
                    screen_dc,
                    Some(&dest_point),
                    Some(&size),
                    mem_dc,
                    Some(&src_point),
                    COLORREF(0),
                    Some(&blend as *const BlendFunction as *const _),
                    ULW_ALPHA,
                )
                .is_ok()
            } else {
                false
            };

            SelectObject(mem_dc, old_bitmap);
            let _ = DeleteObject(h_bitmap);
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);

            if updated {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            updated
        }
    }

    /// 排空本悬浮窗所属线程的消息队列（无论显示还是隐藏都应定期调用，防止阻塞系统广播）
    pub fn pump_messages(&self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, self.hwnd, 0, 0, PM_REMOVE).into() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for IndicatorOverlay {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}
