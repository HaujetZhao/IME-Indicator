//! 显示刷新帧节拍与高精度等待原语
//!
//! 跟随线程按显示器实际刷新率合并鼠标输入更新（一帧最多渲染一次），
//! 用高精度可等待定时器对齐帧边界，避免与显示刷新拍频产生视觉抖动。

use std::thread;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, VREFRESH};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};

/// DWM 刷新率不可用或不合理时的 60Hz 回退帧间隔（16.667ms）
const FALLBACK_FRAME: Duration = Duration::from_nanos(16_666_667);
/// 合理刷新率范围（10~1000Hz），超出视为 DWM 返回值异常
const MIN_FPS: f64 = 10.0;
const MAX_FPS: f64 = 1000.0;

/// 由 DWM `rateRefresh` 比率换算帧周期：`rateRefresh` 分子为刷新率、分母为时间基准，
/// 周期（秒）= 分母 / 分子；非法或超出合理范围时返回 `None`。
fn refresh_ratio_to_interval(numerator: u32, denominator: u32) -> Option<Duration> {
    if numerator == 0 || denominator == 0 {
        return None;
    }
    let fps = f64::from(numerator) / f64::from(denominator);
    if !(MIN_FPS..=MAX_FPS).contains(&fps) {
        return None;
    }
    Some(Duration::from_secs_f64(1.0 / fps))
}

/// 由刷新率比率换算帧周期；非法或超出合理范围时回退 60Hz。
pub fn frame_interval_from_ratio(numerator: u32, denominator: u32) -> Duration {
    refresh_ratio_to_interval(numerator, denominator).unwrap_or(FALLBACK_FRAME)
}

/// 由垂直刷新率（Hz）换算帧周期；非正数或超出合理范围时回退 60Hz。
pub fn frame_interval_from_hz(hz: i32) -> Duration {
    if hz <= 0 {
        return FALLBACK_FRAME;
    }
    frame_interval_from_ratio(hz as u32, 1)
}

/// 查询 DWM 合成时序得到当前显示帧间隔；DWM 不可用或比率无效时改读主屏 `VREFRESH`，
/// 仍不可用再回退 60Hz。
pub fn frame_interval() -> Duration {
    let mut info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    if unsafe { DwmGetCompositionTimingInfo(None, &mut info) }.is_ok()
        && let Some(interval) = refresh_ratio_to_interval(
            info.rateRefresh.uiNumerator,
            info.rateRefresh.uiDenominator,
        )
    {
        return interval;
    }
    // 实测本机会话 DWM 可能返回 DWM_E_COMPOSITIONDISABLED（rateRefresh 为 0/0），
    // 此时改用主屏 DC 的垂直刷新率
    unsafe {
        let hdc = GetDC(None);
        if !hdc.is_invalid() {
            let hz = GetDeviceCaps(hdc, VREFRESH);
            let _ = ReleaseDC(None, hdc);
            return frame_interval_from_hz(hz);
        }
    }
    FALLBACK_FRAME
}

/// 高精度可等待定时器（RAII）：相对等待用 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`，
/// 不受系统时钟 15.6ms 粒度影响；创建或设置失败时退化为 `thread::sleep`。
pub struct HighResolutionTimer {
    handle: HANDLE,
}

impl HighResolutionTimer {
    pub fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .unwrap_or_default();
        Self { handle }
    }

    /// 阻塞等待 `duration`
    pub fn wait(&self, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        if self.handle.is_invalid() {
            thread::sleep(duration);
            return;
        }
        // SetWaitableTimer 以负的 100ns 单位为相对时间
        let due = -(duration.as_nanos().div_ceil(100) as i64);
        if unsafe { SetWaitableTimer(self.handle, &due, 0, None, None, false) }.is_err() {
            thread::sleep(duration);
            return;
        }
        unsafe {
            WaitForSingleObject(self.handle, INFINITE);
        }
    }
}

impl Drop for HighResolutionTimer {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close_ms(actual: Duration, expected_ms: f64) {
        let diff = (actual.as_secs_f64() * 1000.0 - expected_ms).abs();
        assert!(diff < 0.01, "实际 {actual:?}，期望 {expected_ms}ms");
    }

    #[test]
    fn ratio_converts_refresh_rate_to_frame_interval() {
        assert_close_ms(frame_interval_from_ratio(60, 1), 16.6667);
        assert_close_ms(frame_interval_from_ratio(144, 1), 6.9444);
        assert_close_ms(frame_interval_from_ratio(60000, 1001), 16.6833);
    }

    #[test]
    fn hz_converts_to_frame_interval() {
        assert_close_ms(frame_interval_from_hz(120), 8.3333);
        assert_close_ms(frame_interval_from_hz(60), 16.6667);
    }

    #[test]
    fn invalid_hz_falls_back_to_60hz() {
        assert_eq!(frame_interval_from_hz(0), FALLBACK_FRAME);
        assert_eq!(frame_interval_from_hz(-1), FALLBACK_FRAME);
        assert_eq!(frame_interval_from_hz(1), FALLBACK_FRAME);
        assert_eq!(frame_interval_from_hz(5000), FALLBACK_FRAME);
    }

    #[test]
    fn invalid_ratios_fall_back_to_60hz() {
        assert_eq!(frame_interval_from_ratio(0, 1), FALLBACK_FRAME);
        assert_eq!(frame_interval_from_ratio(60, 0), FALLBACK_FRAME);
        assert_eq!(frame_interval_from_ratio(0, 0), FALLBACK_FRAME);
    }

    #[test]
    fn unreasonable_rates_fall_back_to_60hz() {
        assert_eq!(frame_interval_from_ratio(1, 1), FALLBACK_FRAME);
        assert_eq!(frame_interval_from_ratio(5000, 1), FALLBACK_FRAME);
    }
}
