//! 指示器与 payload 共享的内存布局与常量。
//! 双方各自 `#[path]` 引入本文件，保证结构体布局严格一致——改这里两侧同步重编。

// 状态码表是双侧协议，指示器只读 ST_OK 也得保持全表
#![allow(dead_code)]

use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64};

/// 按目标进程 PID 拼出命名共享段名（`Local\ime_indicator_comp_{pid}`，含结尾 `\0`），
/// 保证多个目标进程（如多开 Zed）各自独占共享段，互不踩踏。
/// 返回栈上定长缓冲区，避免在 payload_ime cdylib 中引入 core::fmt 与堆分配。
pub fn section_name_wide(pid: u32) -> [u16; 36] {
    const PREFIX: &[u8] = b"Local\\ime_indicator_comp_"; // 25 字节，u32 最多 10 位 + '\0' = 36
    let mut buf = [0u16; 36];
    let mut i = 0;
    while i < PREFIX.len() {
        buf[i] = PREFIX[i] as u16;
        i += 1;
    }
    let mut digits = [0u16; 10];
    let mut d = 0;
    let mut n = pid;
    loop {
        digits[d] = b'0' as u16 + (n % 10) as u16;
        d += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    while d > 0 {
        d -= 1;
        buf[i] = digits[d];
        i += 1;
    }
    buf
}

/// 采样状态码
pub const ST_IDLE: u32 = 0; // 本轮没采（hwnd 不属于本进程）
pub const ST_OK: u32 = 1; // 成功
pub const ST_NO_HIMC: u32 = 2; // ImmGetContext 为空（该窗口无输入上下文，如纯 ENG 布局）
pub const ST_FAIL: u32 = 3; // ImmGetCompositionWindow 调用失败

/// 共享内存布局。指示器写 hwnd，payload 填其余。标准奇偶 seqlock 协议：
/// payload 写前先将 seq +1（奇数=写入中），写完 status/pt/err 后再将 seq +1
/// （偶数=数据稳定），以 Release 序发布；指示器以 Acquire 序双读，仅当 seq 为偶数
/// 且前后一致时才采信，防止编译器合并读取或跨进程指令重排。
#[repr(C)]
pub struct CompShm {
    /// 指示器写入的焦点 hwnd（只由指示器写；payload 启动清零可能抹掉，
    /// 指示器在切换焦点时补写）
    pub hwnd: AtomicU64,
    /// 奇偶 seqlock 计数：奇数=写入中，偶数=可读，0=尚未产出采样
    pub seq: AtomicU32,
    pub status: AtomicU32,
    /// CFS_POINT 组合窗位置，焦点窗口客户区坐标（GPUI/Zed 实测 y 含半行高，
    /// 即光标行垂直中心；换算与回退由指示器侧做）
    pub pt_x: AtomicI32,
    pub pt_y: AtomicI32,
    /// COMPOSITIONFORM.dwStyle，实测 0x2=CFS_POINT
    pub style: AtomicU32,
    /// ST_FAIL 时的 GetLastError（调试日志用）
    pub err: AtomicU32,
    /// ImmGetCandidateWindow(himc, 0) 是否成功（1=成功，0=失败）
    pub cand_ok: AtomicU32,
    /// CANDIDATEFORM.dwStyle
    pub cand_style: AtomicU32,
    /// CANDIDATEFORM.ptCurrentPos（焦点窗口客户区坐标）
    pub cand_x: AtomicI32,
    pub cand_y: AtomicI32,
}

/// imecomp_init 远线程参数（VirtualAllocEx 写入目标进程的启动块）
#[repr(C)]
pub struct InitBlock {
    pub indicator_pid: u32,
}
