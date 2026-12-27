//! 显示刷新帧节拍与高精度等待原语
//!
//! 跟随线程按显示器实际刷新率合并鼠标输入更新（一帧最多渲染一次），
//! 用高精度可等待定时器对齐帧边界，避免与显示刷新拍频产生视觉抖动。
//! 另提供基于 DWM 垂直消隐时序的相位对齐时钟（实验）：把采样与提交安排到
//! vblank 前约 1.5ms，尽量缩小悬浮窗相对系统光标的整帧延迟；DWM 时序不可用时
//! 调用方回退到固定帧节拍 `FrameSchedule`。

use std::thread;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, VREFRESH};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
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

/// 绝对节拍调度器：按固定帧间隔推进下一帧的 deadline。
///
/// 必须以 deadline（即上一帧的采样时刻）为锚点推进，而不是以渲染完成时刻为锚点：
/// 渲染 + 消息泵有耗时，若每帧从「渲染完成」重新计时，实际周期 = 帧间隔 + 渲染耗时，
/// 有效帧率略低于显示器刷新率，与 DWM 合成拍频后会出现有的刷新周期渲染两次、有的零次，
/// 肉眼表现为指示球「闪变」。以 deadline 为锚点推进，渲染耗时落在帧间隔内部被吸收，
/// 长期平均节拍与显示器刷新严格同频。
pub struct FrameSchedule {
    frame: Duration,
    next: Option<Instant>,
}

impl FrameSchedule {
    pub fn new(frame: Duration) -> Self {
        Self { frame, next: None }
    }

    /// 下一帧应在何时渲染；`None` 表示当前应立即渲染（刚启动、唤醒或重置后）
    pub fn deadline(&self) -> Option<Instant> {
        self.next
    }

    /// 记录本帧已在 `sampled_at` 时刻采样（而非渲染完成时刻）。
    /// - 尚未排程：下一帧 = `sampled_at + frame`。
    /// - 上一 deadline 仍在追赶范围内（`prev + frame > sampled_at`）：沿用上一节拍网格推进，
    ///   不把渲染耗时累积进周期。
    /// - 停顿过久或单帧严重超时（`sampled_at` 已越过下一节拍）：以 `sampled_at` 重新对齐，
    ///   避免连续多帧排队补渲染。
    pub fn rendered(&mut self, sampled_at: Instant) {
        self.next = Some(match self.next {
            None => sampled_at + self.frame,
            Some(prev) => {
                let anchored = prev + self.frame;
                if anchored > sampled_at {
                    anchored
                } else {
                    sampled_at + self.frame
                }
            }
        });
    }

    /// 重置为「立即渲染」状态（非活跃/隐藏时调用）
    pub fn reset(&mut self) {
        self.next = None;
    }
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

/// 提交提前量默认值（微秒）：120Hz 实测 1.5ms 最贴近光标，再小会错过 DWM 本帧锁存
const DEFAULT_MARGIN_US: u64 = 1500;
/// 提前量静态上限（微秒）；运行期还会按实际帧周期限制在周期的一半以内
const MAX_MARGIN_US: u64 = 5000;

/// 解析 `IME_VSYNC_MARGIN_US` 环境变量值：非法或缺失用默认值，超上限截断
fn parse_margin_us(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MARGIN_US)
        .min(MAX_MARGIN_US)
}

/// QPC ticks 换算为 `Duration`
fn ticks_to_duration(ticks: u64, qpc_freq: u64) -> Duration {
    Duration::from_secs_f64(ticks as f64 / qpc_freq as f64)
}

/// 计算严格大于 `after_ticks` 的最小 `vblank_base + k * period_ticks - margin_ticks`（k 为整数）。
/// 用 i128 有符号欧几里得除法处理 `vblank_base` 落在过去或未来、`after_ticks` 恰好等于目标边界等情况，
/// 保证返回值既不落在过去，也不与上一目标重复。调用方保证 `period_ticks > 0`。
pub fn next_target(vblank_base: u64, period_ticks: u64, margin_ticks: u64, after_ticks: u64) -> u64 {
    let base = i128::from(vblank_base);
    let period = i128::from(period_ticks);
    let margin = i128::from(margin_ticks);
    let after = i128::from(after_ticks);
    // 目标 base + k*period - margin > after 等价于 k*period > after + margin - base
    let k = (after + margin - base).div_euclid(period) + 1;
    (base + k * period - margin) as u64
}

/// DWM vblank 相位时钟（实验性）：把跟随线程的采样与提交对齐到 DWM 垂直消隐前的提前量。
///
/// `DwmGetCompositionTimingInfo` 返回的 `qpcVBlank` 是 DWM 记录的垂直消隐时间戳（QPC ticks），
/// 可能落后当前时刻若干帧，也可能略微超前，不能直接当作下一帧目标；改以它为网格基准按
/// `qpcRefreshPeriod` 外推：取严格大于当前时刻的最小 `qpcVBlank + k * 周期 - margin` 作为提交目标。
/// `qpcRefreshPeriod` 缺失或超出 10~1000Hz 合理范围时退回 `rateRefresh` 比率换算周期；
/// 仍不可用则整体禁用，由调用方回退到 `FrameSchedule` 固定帧节拍。
///
/// 两个环境变量仅作实验标定用：
/// - `IME_VSYNC_ALIGN`：设为 `"0"` 时禁用对齐实验，其它值或未设置均视为启用。
/// - `IME_VSYNC_MARGIN_US`：提交提前量（微秒），默认 `1500`；解析失败用默认，
///   静态限制在 `0..=5000`，运行期再按实际帧周期取 `min(周期 / 2)`。
pub struct VBlankClock {
    qpc_freq: u64,
    margin_us: u64,
    enabled: bool,
}

impl VBlankClock {
    pub fn new() -> Self {
        let mut freq_raw = 0i64;
        let qpc_freq = if unsafe { QueryPerformanceFrequency(&mut freq_raw) }.is_ok() {
            freq_raw.max(0) as u64
        } else {
            0
        };
        let align_enabled = std::env::var("IME_VSYNC_ALIGN").map_or(true, |v| v != "0");
        let margin_us = parse_margin_us(std::env::var("IME_VSYNC_MARGIN_US").ok().as_deref());
        let mut clock = Self {
            qpc_freq,
            margin_us,
            enabled: align_enabled && qpc_freq > 0,
        };
        // 初始化即探测一次 DWM 时序：不可用（如 DWM_E_COMPOSITIONDISABLED）则整体退回固定帧节拍，
        // 运行期不再每帧重试
        if clock.enabled && clock.timing().is_none() {
            clock.enabled = false;
        }
        clock
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn margin_us(&self) -> u64 {
        self.margin_us
    }

    /// 当前 QPC ticks（`QueryPerformanceCounter` 在 Windows 上不会失败，异常时返回 0）
    pub fn qpc_now(&self) -> u64 {
        let mut counter = 0i64;
        let _ = unsafe { QueryPerformanceCounter(&mut counter) };
        counter.max(0) as u64
    }

    /// 计算严格大于 `after_ticks` 的下一个 vblank 对齐提交目标；
    /// DWM 时序不再可用时禁用自身并返回 `None`（调用方据此无缝切回固定帧节拍）。
    pub fn next_target(&mut self, after_ticks: u64) -> Option<u64> {
        if !self.enabled {
            return None;
        }
        let Some((base, period)) = self.timing() else {
            self.enabled = false;
            return None;
        };
        let margin_ticks = (u128::from(self.margin_us) * u128::from(self.qpc_freq) / 1_000_000) as u64;
        let margin_ticks = margin_ticks.min(period / 2);
        Some(next_target(base, period, margin_ticks, after_ticks))
    }

    /// 等待到 `target_ticks`：未到则按剩余时长分段高精度等待，到点或已过立即返回
    pub fn wait_until(&self, timer: &HighResolutionTimer, target_ticks: u64) {
        loop {
            let now = self.qpc_now();
            if now >= target_ticks {
                return;
            }
            timer.wait(ticks_to_duration(target_ticks - now, self.qpc_freq));
        }
    }

    /// 读取 DWM 合成时序，返回网格基准 `qpcVBlank` 与帧周期 ticks；不可用返回 `None`
    fn timing(&self) -> Option<(u64, u64)> {
        let mut info = DWM_TIMING_INFO {
            cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        if unsafe { DwmGetCompositionTimingInfo(None, &mut info) }.is_err() {
            return None;
        }
        if info.qpcVBlank == 0 {
            return None;
        }
        let period_ticks = if self.valid_period(info.qpcRefreshPeriod) {
            info.qpcRefreshPeriod
        } else {
            let interval = refresh_ratio_to_interval(
                info.rateRefresh.uiNumerator,
                info.rateRefresh.uiDenominator,
            )?;
            (interval.as_secs_f64() * self.qpc_freq as f64).round() as u64
        };
        Some((info.qpcVBlank, period_ticks))
    }

    /// 周期 ticks 是否落在 10~1000Hz 的合理刷新率范围内
    fn valid_period(&self, period_ticks: u64) -> bool {
        period_ticks > 0 && {
            let fps = self.qpc_freq as f64 / period_ticks as f64;
            (MIN_FPS..=MAX_FPS).contains(&fps)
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

    #[test]
    fn schedule_is_immediate_before_first_frame_and_after_reset() {
        let frame = Duration::from_millis(8);
        let mut schedule = FrameSchedule::new(frame);
        assert_eq!(schedule.deadline(), None);

        let t0 = Instant::now();
        schedule.rendered(t0);
        assert_eq!(schedule.deadline(), Some(t0 + frame));

        schedule.reset();
        assert_eq!(schedule.deadline(), None);
        schedule.rendered(t0 + Duration::from_millis(100));
        assert_eq!(
            schedule.deadline(),
            Some(t0 + Duration::from_millis(100) + frame)
        );
    }

    #[test]
    fn schedule_keeps_strict_frame_grid_despite_render_cost() {
        // 120Hz 屏跑成 115Hz 的根因：渲染耗时被计入周期。此处模拟每帧采样后渲染耗时
        // 0.5ms / 1ms，deadline 仍应严格按 frame 等间隔推进，不累积渲染耗时
        let frame = Duration::from_nanos(8_333_333);
        let costs = [Duration::from_micros(500), Duration::from_millis(1)];
        let t0 = Instant::now();
        let mut schedule = FrameSchedule::new(frame);
        assert_eq!(schedule.deadline(), None, "首帧应立即渲染");

        let mut deadlines = Vec::new();
        let mut sampled_at = t0;
        for round in 0..12 {
            // 本帧在 sampled_at 采样，渲染耗时 cost 后才完成；下一帧等到 deadline 再采样
            schedule.rendered(sampled_at);
            let deadline = schedule.deadline().unwrap();
            deadlines.push(deadline);
            let render_finish = sampled_at + costs[round % costs.len()];
            assert!(
                render_finish < deadline,
                "渲染耗时应被吸收在帧间隔内，不把 deadline 往后推"
            );
            sampled_at = deadline;
        }

        assert_eq!(deadlines[0], t0 + frame);
        for pair in deadlines.windows(2) {
            assert_eq!(pair[1] - pair[0], frame);
        }
        assert_eq!(
            *deadlines.last().unwrap(),
            t0 + frame * (deadlines.len() as u32),
            "所有 deadline 都应落在 t0 + k*frame 的节拍网格上"
        );
    }

    #[test]
    fn schedule_realigns_after_long_pause() {
        let frame = Duration::from_millis(10);
        let t0 = Instant::now();
        let mut schedule = FrameSchedule::new(frame);
        schedule.rendered(t0);
        assert_eq!(schedule.deadline(), Some(t0 + frame));

        // 停顿 500ms 后恢复：不能继续追赶旧节拍网格，应重新对齐到采样时刻
        let resumed = t0 + Duration::from_millis(500);
        schedule.rendered(resumed);
        assert_eq!(schedule.deadline(), Some(resumed + frame));
    }

    #[test]
    fn schedule_resets_when_next_frame_already_missed() {
        let frame = Duration::from_millis(10);
        let t0 = Instant::now();
        let mut schedule = FrameSchedule::new(frame);
        schedule.rendered(t0);
        let first_deadline = t0 + frame;

        // 轻微迟醒（仅晚 1ms）仍沿节拍网格推进，不重新对齐
        let slightly_late = first_deadline + Duration::from_millis(1);
        schedule.rendered(slightly_late);
        assert_eq!(schedule.deadline(), Some(first_deadline + frame));

        // 掉帧超过一帧（已越过 prev + frame）：以本帧采样时刻重新对齐
        let mut schedule = FrameSchedule::new(frame);
        schedule.rendered(t0);
        let dropped = first_deadline + frame + Duration::from_millis(1);
        schedule.rendered(dropped);
        assert_eq!(schedule.deadline(), Some(dropped + frame));

        // 恰好卡在节拍边界：结果与重新对齐一致
        let mut schedule = FrameSchedule::new(frame);
        schedule.rendered(t0);
        let on_grid = t0 + frame * 2;
        schedule.rendered(on_grid);
        assert_eq!(schedule.deadline(), Some(on_grid + frame));
    }

    #[test]
    fn next_target_strictly_after_after_and_advances_one_period() {
        // 10MHz QPC、120Hz 周期 83333 ticks、margin 1ms = 10000 ticks
        let period = 83_333u64;
        let margin = 10_000u64;
        let base = 1_000_000u64;
        let first_target = base + period - margin;

        // after 在目标之前：取同一网格点
        let after = first_target - 5_000;
        let t1 = next_target(base, period, margin, after);
        assert_eq!(t1, first_target);
        assert!(t1 > after);

        // after 恰好等于目标：必须前进一个周期
        let t2 = next_target(base, period, margin, t1);
        assert_eq!(t2, t1 + period);
        assert!(t2 > t1);

        // after 刚过目标 1 tick：同样前进一个周期
        assert_eq!(next_target(base, period, margin, t1 + 1), t2);

        // 相邻调用在 after=上一目标时恰好前进一个 period
        let t3 = next_target(base, period, margin, t2);
        assert_eq!(t3 - t2, period);
        assert!(t3 > t2);

        // margin 为 0 时目标直接落在 vblank 网格点上
        let m0 = next_target(base, period, 0, base + period);
        assert_eq!(m0, base + 2 * period);
    }

    #[test]
    fn next_target_handles_base_in_past_and_future() {
        // 60Hz 周期 166667 ticks（@10MHz）、margin 1ms = 10000 ticks
        let period = 166_667u64;
        let margin = 10_000u64;

        // base 在过去很多帧：结果应回到当前时刻之后的网格点，且为严格大于 after 的最小网格点
        let past_base = 10_000u64;
        let after = 1_000_000u64;
        let t = next_target(past_base, period, margin, after);
        assert!(t > after);
        assert_eq!((t + margin - past_base) % period, 0);
        assert!(t - period <= after, "应为严格大于 after 的最小目标");

        // base 在未来：仍按周期网格向前外推，最小 k 可为负
        let future_base = 5_000_000u64;
        let tf = next_target(future_base, period, margin, after);
        assert!(tf > after);
        assert_eq!(tf % period, (future_base - margin) % period);
        assert!(tf - period <= after);

        // after 恰好落在目标边界
        let edge = past_base + 3 * period - margin;
        assert_eq!(
            next_target(past_base, period, margin, edge),
            past_base + 4 * period - margin
        );

        // after 为 0、base 在未来：不能返回负数或已过时刻
        let t0 = next_target(5_000_000, 83_333, 10_000, 0);
        assert!(t0 > 0);
        assert!(t0 <= 5_000_000 - 10_000);
    }

    #[test]
    fn margin_env_parsing_uses_default_clamps_and_rejects_invalid() {
        assert_eq!(parse_margin_us(None), DEFAULT_MARGIN_US);
        assert_eq!(parse_margin_us(Some("2500")), 2500);
        assert_eq!(parse_margin_us(Some("0")), 0);
        assert_eq!(parse_margin_us(Some(" 300 ")), 300);
        assert_eq!(parse_margin_us(Some("99999")), MAX_MARGIN_US);
        assert_eq!(parse_margin_us(Some("abc")), DEFAULT_MARGIN_US);
        assert_eq!(parse_margin_us(Some("-5")), DEFAULT_MARGIN_US);
    }

    #[test]
    fn ticks_convert_to_duration_with_qpc_frequency() {
        let d = ticks_to_duration(83_333, 10_000_000);
        assert!((d.as_secs_f64() * 1000.0 - 8.3333).abs() < 0.001);
        assert_eq!(ticks_to_duration(0, 10_000_000), Duration::ZERO);
    }
}
