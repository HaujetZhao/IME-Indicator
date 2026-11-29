//! 指示器与 payload 共享的内存布局与常量。
//! 双方各自 `#[path]` 引入本文件，保证结构体布局严格一致——改这里两侧同步重编。

// 状态码表是双侧协议，指示器只读 ST_OK 也得保持全表
#![allow(dead_code)]

use windows::core::w;

/// 共享内存段名（Local\ 限本会话可见）
pub const SECTION_NAME: windows::core::PCWSTR = w!("Local\\ime_indicator_comp");

/// 采样状态码
pub const ST_IDLE: u32 = 0; // 本轮没采（hwnd 不属于本进程）
pub const ST_OK: u32 = 1; // 成功
pub const ST_NO_HIMC: u32 = 2; // ImmGetContext 为空（该窗口无输入上下文，如纯 ENG 布局）
pub const ST_FAIL: u32 = 3; // ImmGetCompositionWindow 调用失败

/// 共享内存布局。指示器写 hwnd，payload 填其余。seqlock 协议：
/// payload 每轮先写 status/pt/style、最后写 seq，指示器双读 seq 一致才采信。
#[repr(C)]
pub struct CompShm {
    /// 指示器每拍写入的焦点 hwnd（只由指示器写；payload 启动清零可能抹掉，
    /// 指示器补写机制见 ime_comp.rs）
    pub hwnd: u64,
    /// payload 每采样一轮 +1；0 = 尚未产出任何采样（刚清零的段）
    pub seq: u32,
    pub status: u32,
    /// CFS_POINT 组合窗位置，焦点窗口客户区坐标（GPUI/Zed 实测 y 含半行高，
    /// 即光标行垂直中心；换算与回退由指示器侧做）
    pub pt_x: i32,
    pub pt_y: i32,
    /// COMPOSITIONFORM.dwStyle，实测 0x2=CFS_POINT
    pub style: u32,
    /// ST_FAIL 时的 GetLastError（调试日志用）
    pub err: u32,
}

/// imecomp_init 远线程参数（VirtualAllocEx 写入目标进程的启动块）
#[repr(C)]
pub struct InitBlock {
    pub indicator_pid: u32,
}
