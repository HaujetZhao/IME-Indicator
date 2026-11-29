//! IME 组合窗取位 payload：注入目标进程后常驻，每 50ms 按指示器写入的 hwnd
//! 采样 ImmGetContext/ImmGetCompositionWindow，结果写入命名共享段。
//!
//! 实测结论（2026-11，临时探针已清理）：远线程直连 ImmGetContext 与挂
//! WH_CALLWNDPROC 钩子读到完全一致的坐标——产品用直连，不装钩子、不发消息。
//! WM_IME_CONTROL 通道不携带位置，不可用。

#[path = "shm.rs"]
mod shm;

use std::ffi::c_void;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, HMODULE, HWND, WAIT_OBJECT_0};
use windows::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, FreeLibraryAndExitThread, GetModuleHandleExW,
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS,
};
use windows::Win32::System::SystemServices::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH};
use windows::Win32::System::Threading::{
    CreateThread, GetCurrentProcessId, OpenProcess, WaitForSingleObject, LPTHREAD_START_ROUTINE,
    PROCESS_SYNCHRONIZE, THREAD_CREATION_FLAGS,
};
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionWindow, ImmGetContext, ImmReleaseContext, COMPOSITIONFORM,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

use shm::{CompShm, InitBlock, ST_FAIL, ST_IDLE, ST_NO_HIMC, ST_OK, SECTION_NAME};

/// 注入流程：LoadLibraryW 远线程（DllMain 只做登记）→ CreateRemoteThread 调
/// imecomp_init（这才起 worker 线程）。不在 DllMain 里起线程是 Loader Lock 纪律。
#[no_mangle]
unsafe extern "system" fn DllMain(hmodule: HMODULE, reason: u32, _reserved: *mut u8) -> bool {
    match reason {
        DLL_PROCESS_ATTACH => {
            let _ = DisableThreadLibraryCalls(hmodule);
        }
        DLL_PROCESS_DETACH => {
            // 无论进程退出（reserved != NULL）还是 FreeLibrary（不会出现——
            // worker 只经 FreeLibraryAndExitThread 自卸）都不等 worker：
            // 进程退出时内核连线程带映射一并回收，等了才真的卡死退出
        }
        _ => {}
    }
    true
}

/// 指示器远线程入口。起 worker 后立刻返回（指示器只等这一个远线程结束）。
#[no_mangle]
unsafe extern "system" fn imecomp_init(param: *mut InitBlock) -> u32 {
    let indicator_pid = (*param).indicator_pid;
    let start: LPTHREAD_START_ROUTINE = Some(worker_thread_proc);
    let _ = CreateThread(
        None,
        0,
        start,
        Some(indicator_pid as usize as *mut c_void),
        THREAD_CREATION_FLAGS(0),
        None,
    );
    0
}

unsafe extern "system" fn worker_thread_proc(param: *mut c_void) -> u32 {
    // 自身模块句柄按函数地址反查（不增引用计数），FreeLibraryAndExitThread 要用
    let mut hmodule = HMODULE::default();
    if GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        PCWSTR({
            let f: unsafe extern "system" fn(*mut c_void) -> u32 = worker_thread_proc;
            f as *const u16
        }),
        &mut hmodule,
    )
    .is_err()
    {
        return 0; // 反查失败没法自卸载；常驻无害，进程退出时内核回收
    }
    worker(param as usize as u32);
    FreeLibraryAndExitThread(hmodule, 0) // 不返回
}

/// 常驻采样循环。任一步失败直接返回（调用方统一自卸载），不做补救：
/// 指示器侧每拍验活，发现目标里没有活着的 payload 会重新注入。
unsafe fn worker(indicator_pid: u32) {
    // 退出哨兵兼节拍器：每轮 WaitForSingleObject(指示器进程, 50)，
    // 指示器退出/被杀 → WAIT_OBJECT_0 → 自卸载
    let Ok(indicator) = OpenProcess(PROCESS_SYNCHRONIZE, false, indicator_pid) else {
        return;
    };
    let Ok(mapping) = OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, SECTION_NAME) else {
        return;
    };
    let shm = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<CompShm>()).Value
        as *mut CompShm;
    // 命名段可能带着上一轮指示器的残留，先清零再用（探针教训）
    std::ptr::write_bytes(shm as *mut u8, 0, size_of::<CompShm>());

    loop {
        let hwnd = HWND((*shm).hwnd as *mut c_void);
        let mut hwnd_pid = 0u32;
        let tid = GetWindowThreadProcessId(hwnd, Some(&mut hwnd_pid));
        if tid == 0 || hwnd_pid != GetCurrentProcessId() {
            // hwnd 是指示器写来的外部值，可能已失效或属于别的进程，不采
            (*shm).status = ST_IDLE;
        } else {
            let himc = ImmGetContext(hwnd);
            if himc.0.is_null() {
                (*shm).status = ST_NO_HIMC;
            } else {
                let mut form = COMPOSITIONFORM::default();
                if ImmGetCompositionWindow(himc, &mut form).as_bool() {
                    (*shm).status = ST_OK;
                    (*shm).style = form.dwStyle;
                    (*shm).pt_x = form.ptCurrentPos.x;
                    (*shm).pt_y = form.ptCurrentPos.y;
                    (*shm).err = 0;
                } else {
                    (*shm).status = ST_FAIL;
                    (*shm).err = GetLastError().0;
                }
                let _ = ImmReleaseContext(hwnd, himc);
            }
        }
        // seq 最后写：指示器双读 seq 一致才算数据完整
        (*shm).seq = (*shm).seq.wrapping_add(1);

        if WaitForSingleObject(indicator, 50) == WAIT_OBJECT_0 {
            break;
        }
    }

    let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: shm as *mut _ });
    let _ = windows::Win32::Foundation::CloseHandle(mapping);
    let _ = windows::Win32::Foundation::CloseHandle(indicator);
}
