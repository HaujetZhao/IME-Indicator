//! 鼠标光标形状检测模块
//!
//! 判定规则（阈值制）：系统规范光标的共享句柄都是 0x10003 一类的小规范值
//! （0x00010001~0x0001000F）；自绘光标程序（如 Photoshop）的句柄是运行时分配
//! 的大值且每次启动都不同。句柄大于阈值的一律视为自定义光标，显示指示器；
//! 系统光标则按配置的 target_cursors 决定。
//!
//! 实测补充（Firefox 视频全屏隐藏鼠标）：
//! Firefox 在 CSS `cursor: none` 时仍保持 `CURSOR_SHOWING`，但会切换为一个
//! 运行时创建的 48x48 单色全透明光标（AND 掩码全白、XOR 掩码全黑）。
//! 因此对自定义光标需检查位图像素是否全透明，全透明则视为隐藏不显示指示器。

use std::collections::{HashMap, HashSet};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetIconInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, HCURSOR, ICONINFO,
};

/// 系统共享光标句柄上限（规范值最大约 0x1000F），超过即视为程序自绘光标。
/// 注意用 usize 比较：自绘句柄常带满高位（如 0xffffffffae3916a1），按 isize 会成负数
const SYSTEM_HANDLE_MAX: usize = 0x20000;

/// 透明光标检测结果缓存上限，防止长时间运行积累失效句柄
const TRANSPARENT_CACHE_CAP: usize = 256;

/// 鼠标形状检测器
pub struct CursorDetector {
    /// 当前配置的光标 ID 列表，用于热更新比对
    target_cursor_ids: Vec<u32>,
    /// 配置指定的目标光标句柄（系统光标里哪几个要显示指示器）
    target_cursor_handles: HashSet<usize>,
    /// 自定义光标句柄 -> 是否全透明（避免每 100ms 重复读 GDI 位图）
    transparent_cache: HashMap<usize, bool>,
}

fn load_cursor_handles(ids: &[u32]) -> HashSet<usize> {
    let mut handles = HashSet::new();
    for &cid in ids {
        if cid == 0 || cid > u16::MAX as u32 {
            continue;
        }
        unsafe {
            if let Ok(h) = LoadCursorW(HINSTANCE::default(), PCWSTR(cid as usize as *const u16)) {
                if !h.0.is_null() {
                    handles.insert(h.0 as usize);
                }
            }
        }
    }
    handles
}

impl CursorDetector {
    /// 创建新的检测器
    pub fn new(target_cursor_ids: &[u32]) -> Self {
        Self {
            target_cursor_ids: target_cursor_ids.to_vec(),
            target_cursor_handles: load_cursor_handles(target_cursor_ids),
            transparent_cache: HashMap::new(),
        }
    }

    /// 运行期更新目标光标 ID 列表（仅当列表变更时重新加载系统光标句柄）
    pub fn update_targets(&mut self, ids: &[u32]) {
        if ids != self.target_cursor_ids.as_slice() {
            self.target_cursor_ids = ids.to_vec();
            self.target_cursor_handles = load_cursor_handles(ids);
        }
    }

    /// 当前光标是否应显示鼠标指示器：
    /// 必须处于可见态（CURSOR_SHOWING）；自定义光标（句柄大于阈值）且非全透明时显示；
    /// 系统光标按配置名单显示。
    pub fn should_show_indicator(&mut self) -> bool {
        unsafe {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                flags: CURSOR_SHOWING,
                hCursor: HCURSOR::default(),
                ptScreenPos: Default::default(),
            };
            if GetCursorInfo(&mut ci).is_err() || (ci.flags.0 & CURSOR_SHOWING.0) == 0 {
                return false;
            }
            let handle = ci.hCursor.0 as usize;
            if handle > SYSTEM_HANDLE_MAX {
                return !self.is_custom_cursor_transparent(ci.hCursor);
            }
            self.target_cursor_handles.contains(&handle)
        }
    }

    /// 检查自定义光标是否为全透明（带按句柄缓存）
    fn is_custom_cursor_transparent(&mut self, h_cursor: HCURSOR) -> bool {
        let key = h_cursor.0 as usize;
        if let Some(&cached) = self.transparent_cache.get(&key) {
            return cached;
        }
        let transparent = check_cursor_transparent(h_cursor);
        if self.transparent_cache.len() >= TRANSPARENT_CACHE_CAP {
            self.transparent_cache.clear();
        }
        self.transparent_cache.insert(key, transparent);
        transparent
    }
}

/// RAII 释放 `GetIconInfo` 返回的掩码/彩色位图，避免 GDI 对象泄漏
struct IconInfoGuard(ICONINFO);

impl Drop for IconInfoGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.0.hbmMask.is_invalid() {
                let _ = DeleteObject(self.0.hbmMask);
            }
            if !self.0.hbmColor.is_invalid() {
                let _ = DeleteObject(self.0.hbmColor);
            }
        }
    }
}

/// RAII 释放桌面 HDC
struct DesktopDcGuard(HDC);

impl Drop for DesktopDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseDC(HWND::default(), self.0);
            }
        }
    }
}

/// 读取位图在 32bpp top-down BGRA 下的全部像素
fn read_dib_pixels(hdc: HDC, hbm: HBITMAP, w: i32, h: i32) -> Option<Vec<u32>> {
    if w <= 0 || h <= 0 || w > 1024 || h > 1024 {
        return None;
    }
    let count = (w as usize).checked_mul(h as usize)?;
    let mut buf = vec![0u32; count];
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let rows = unsafe {
        GetDIBits(
            hdc,
            hbm,
            0,
            h as u32,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        )
    };
    (rows == h).then_some(buf)
}

/// 读取位图尺寸 `(width, abs_height)`
fn bitmap_size(hbm: HBITMAP) -> Option<(i32, i32)> {
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            hbm,
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        )
    };
    (got != 0).then_some((bm.bmWidth, bm.bmHeight.abs()))
}

/// 检查光标位图是否全透明；任一 GDI 调用失败时保守返回 false
fn check_cursor_transparent(h_cursor: HCURSOR) -> bool {
    let mut ii = ICONINFO::default();
    if unsafe { GetIconInfo(h_cursor, &mut ii) }.is_err() {
        return false;
    }
    let guard = IconInfoGuard(ii);
    let dc = DesktopDcGuard(unsafe { GetDC(HWND::default()) });
    if dc.0.is_invalid() {
        return false;
    }

    if !guard.0.hbmColor.is_invalid() {
        let Some((w, h)) = bitmap_size(guard.0.hbmColor) else {
            return false;
        };
        let Some(pixels) = read_dib_pixels(dc.0, guard.0.hbmColor, w, h) else {
            return false;
        };
        // 32bpp BGRA 存在非零 Alpha 或非零 RGB 时，直接判为非透明
        if pixels.iter().any(|&px| px != 0) {
            return false;
        }
        // Alpha 与 RGB 全 0 时，还需确认 AND 掩码全白（完全透出背景）
        if guard.0.hbmMask.is_invalid() {
            return true;
        }
        if bitmap_size(guard.0.hbmMask) != Some((w, h)) {
            return false;
        }
        let Some(mask) = read_dib_pixels(dc.0, guard.0.hbmMask, w, h) else {
            return false;
        };
        return mask.iter().all(|&px| (px & 0x00FF_FFFF) == 0x00FF_FFFF);
    }

    // 单色光标：仅 hbmMask，高度为 2*h（上半 AND 掩码全白 + 下半 XOR 掩码全黑 = 全透明）
    if !guard.0.hbmMask.is_invalid() {
        let Some((w, total_h)) = bitmap_size(guard.0.hbmMask) else {
            return false;
        };
        if total_h < 2 || total_h % 2 != 0 {
            return false;
        }
        let Some(mask) = read_dib_pixels(dc.0, guard.0.hbmMask, w, total_h) else {
            return false;
        };
        let half = (w as usize) * ((total_h / 2) as usize);
        let (and_mask, xor_mask) = mask.split_at(half);
        let and_all_white = and_mask.iter().all(|&px| (px & 0x00FF_FFFF) == 0x00FF_FFFF);
        let xor_all_black = xor_mask.iter().all(|&px| (px & 0x00FF_FFFF) == 0);
        return and_all_white && xor_all_black;
    }

    false
}
