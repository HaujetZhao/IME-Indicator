//! 指示器与 payload 共享的内存布局与常量。
//! 双方各自 `#[path]` 引入本文件，保证结构体布局严格一致——改这里两侧同步重编。

// 状态码表是双侧协议，指示器只读 ST_OK 也得保持全表
#![allow(dead_code)]

use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64};

/// 按目标进程 PID 与指示器 PID 拼出命名共享段名（`Local\ime_indicator_comp_{pid}_{ind_pid}`），
/// 保证多目标进程互不踩踏，且托盘重启窗口内旧 worker 不会与新指示器共享同一段。
/// 返回栈上定长缓冲区；全程用无 panic 访问，防止 LLVM 留存越界分支拉入 core::fmt 膨胀 DLL。
pub fn section_name_wide(pid: u32, indicator_pid: u32) -> [u16; 48] {
    const PREFIX: &[u8] = b"Local\\ime_indicator_comp_"; // 25 字节 + 10位 + '_' + 10位 + '\0' = 47 <= 48
    let mut buf = [0u16; 48];
    let mut pos = 0usize;
    let mut i = 0usize;
    while i < PREFIX.len() {
        if let (Some(dst), Some(&b)) = (buf.get_mut(pos), PREFIX.get(i)) {
            *dst = b as u16;
        }
        pos += 1;
        i += 1;
    }
    pos = write_u32(&mut buf, pos, pid);
    if let Some(dst) = buf.get_mut(pos) {
        *dst = b'_' as u16;
    }
    pos += 1;
    let _ = write_u32(&mut buf, pos, indicator_pid);
    buf
}

#[inline(always)]
fn write_u32(buf: &mut [u16; 48], mut pos: usize, mut n: u32) -> usize {
    let mut digits = [0u16; 10];
    let mut d = 0usize;
    while d < digits.len() {
        if let Some(slot) = digits.get_mut(d) {
            *slot = b'0' as u16 + (n % 10) as u16;
        }
        d += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    while d > 0 {
        d -= 1;
        if let (Some(dst), Some(&ch)) = (buf.get_mut(pos), digits.get(d)) {
            *dst = ch;
        }
        pos += 1;
    }
    pos
}

/// 采样状态码
pub const ST_IDLE: u32 = 0; // 本轮没采（hwnd 不属于本进程）
pub const ST_OK: u32 = 1; // 成功
pub const ST_NO_HIMC: u32 = 2; // ImmGetContext 为空（该窗口无输入上下文，如纯 ENG 布局）
pub const ST_FAIL: u32 = 3; // ImmGetCompositionWindow 调用失败

/// 共享内存布局。指示器写 hwnd，payload 填其余。标准奇偶 seqlock 协议：
/// payload 写前先将 seq +1（奇数=写入中）并建全屏障，写完 status/pt/err 后再将 seq +1
/// （偶数=数据稳定）以 Release 序发布；指示器以 Acquire 序双读，仅当 seq 为偶数
/// 且前后一致时才采信，防止编译器合并读取或跨进程指令重排。
#[repr(C)]
pub struct CompShm {
    /// 指示器写入的焦点 hwnd（只由指示器写）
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
    /// 组合窗成功时与 pt_y 差值估行高；组合窗失败时指示器可回退此坐标（WezTerm Builtin）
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
