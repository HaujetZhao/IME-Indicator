//! IME 组合窗取位 payload：注入目标进程后常驻，每 50ms 按指示器写入的 hwnd
//! 采样 ImmGetContext/ImmGetCompositionWindow，结果写入命名共享段。
//!
//! 实测结论（2026-11，临时探针已清理）：远线程直连 ImmGetContext 与挂
//! WH_CALLWNDPROC 钩子读到完全一致的坐标——产品用直连，不装钩子、不发消息。
//! WM_IME_CONTROL 通道不携带位置，不可用。

#[path = "shm.rs"]
mod shm;

use std::ffi::c_void;
use std::sync::atomic::{fence, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, HANDLE, HMODULE, HWND, WAIT_OBJECT_0,
};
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
    ImmGetCandidateWindow, ImmGetCompositionWindow, ImmGetContext, ImmReleaseContext,
    CANDIDATEFORM, COMPOSITIONFORM,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

use shm::{section_name_wide, CompShm, InitBlock, ST_FAIL, ST_IDLE, ST_NO_HIMC, ST_OK};

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// 注入流程：LoadLibraryW 远线程（DllMain 只做登记）→ CreateRemoteThread 调
/// imecomp_init（这才起 worker 线程）。不在 DllMain 里起线程是 Loader Lock 纪律。
#[unsafe(no_mangle)]
unsafe extern "system" fn DllMain(hmodule: HMODULE, reason: u32, _reserved: *mut u8) -> BOOL {
    match reason {
        DLL_PROCESS_ATTACH => unsafe {
            let _ = DisableThreadLibraryCalls(hmodule);
        },
        DLL_PROCESS_DETACH => {
            // 无论进程退出（reserved != NULL）还是 FreeLibrary，都不等 worker：
            // 进程退出时内核连线程带映射一并回收，等了才真的卡死退出
        }
        _ => {}
    }
    BOOL(1)
}

/// 指示器远线程入口。起 worker 后立刻返回（指示器只等这一个远线程结束）。
#[unsafe(no_mangle)]
unsafe extern "system" fn imecomp_init(param: *mut InitBlock) -> u32 {
    if param.is_null() {
        return 1;
    }
    let indicator_pid = unsafe { (*param).indicator_pid };
    let start: LPTHREAD_START_ROUTINE = Some(worker_thread_proc);
    match unsafe {
        CreateThread(
            None,
            0,
            start,
            Some(indicator_pid as usize as *mut c_void),
            THREAD_CREATION_FLAGS(0),
            None,
        )
    } {
        Ok(hthread) => {
            unsafe {
                let _ = CloseHandle(hthread);
            }
            0
        }
        Err(_) => 1,
    }
}

unsafe extern "system" fn worker_thread_proc(param: *mut c_void) -> u32 {
    // 自身模块句柄按函数地址反查（不增引用计数），FreeLibraryAndExitThread 要用
    let mut hmodule = HMODULE::default();
    let f: unsafe extern "system" fn(*mut c_void) -> u32 = worker_thread_proc;
    if unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(f as *const u16),
            &mut hmodule,
        )
    }
    .is_err()
    {
        return 0; // 反查失败没法自卸载；常驻无害，进程退出时内核回收
    }
    worker(param as usize as u32);
    unsafe { FreeLibraryAndExitThread(hmodule, 0) } // 不返回
}

/// 常驻采样循环。任一步失败直接返回（调用方统一自卸载），不做补救：
/// 指示器侧验活发现超时失效后会移除记录并视情况重新注入。
fn worker(indicator_pid: u32) {
    // 退出哨兵兼节拍器：每轮 WaitForSingleObject(指示器进程, 50)，
    // 指示器退出/被杀 → WAIT_OBJECT_0 → 自卸载
    let Ok(indicator) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, indicator_pid) }) else {
        return;
    };
    let indicator = OwnedHandle(indicator);

    let self_pid = unsafe { GetCurrentProcessId() };
    let sec_name = section_name_wide(self_pid, indicator_pid);
    let Ok(mapping) = (unsafe {
        OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(sec_name.as_ptr()))
    }) else {
        return;
    };
    let _mapping = OwnedHandle(mapping);

    let view = unsafe {
        MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<CompShm>())
    }
    .Value;
    if view.is_null() {
        return;
    }
    // 共享段清零已由指示器在启动远线程之前独占完成，此处直接只读建立原子引用避免竞态
    let shm = unsafe { &*(view as *const CompShm) };

    loop {
        let hwnd = HWND(shm.hwnd.load(Ordering::Acquire) as *mut c_void);
        let mut hwnd_pid = 0u32;
        let tid = if hwnd.0.is_null() {
            0
        } else {
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut hwnd_pid)) }
        };

        // 奇偶 seqlock：写前 seq +1（奇数）+ 全屏障防止后续写重排到奇数之前，写后 seq +1（偶数）
        let s = shm.seq.load(Ordering::Relaxed);
        shm.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::SeqCst);

        if tid == 0 || hwnd_pid != self_pid {
            // hwnd 是指示器写来的外部值，可能已失效或属于别的进程，不采
            shm.status.store(ST_IDLE, Ordering::Relaxed);
        } else {
            let himc = unsafe { ImmGetContext(hwnd) };
            if himc.0.is_null() {
                shm.status.store(ST_NO_HIMC, Ordering::Relaxed);
            } else {
                let mut form = COMPOSITIONFORM::default();
                if unsafe { ImmGetCompositionWindow(himc, &mut form) }.as_bool() {
                    shm.status.store(ST_OK, Ordering::Relaxed);
                    shm.style.store(form.dwStyle, Ordering::Relaxed);
                    shm.pt_x.store(form.ptCurrentPos.x, Ordering::Relaxed);
                    shm.pt_y.store(form.ptCurrentPos.y, Ordering::Relaxed);
                    shm.err.store(0, Ordering::Relaxed);
                } else {
                    shm.status.store(ST_FAIL, Ordering::Relaxed);
                    shm.err.store(unsafe { GetLastError().0 }, Ordering::Relaxed);
                }
                let mut cand = CANDIDATEFORM::default();
                if unsafe { ImmGetCandidateWindow(himc, 0, &mut cand) }.as_bool() {
                    shm.cand_ok.store(1, Ordering::Relaxed);
                    shm.cand_style.store(cand.dwStyle, Ordering::Relaxed);
                    shm.cand_x.store(cand.ptCurrentPos.x, Ordering::Relaxed);
                    shm.cand_y.store(cand.ptCurrentPos.y, Ordering::Relaxed);
                } else {
                    shm.cand_ok.store(0, Ordering::Relaxed);
                }
                unsafe {
                    let _ = ImmReleaseContext(hwnd, himc);
                }
            }
        }
        shm.seq.store(s.wrapping_add(2), Ordering::Release);

        if unsafe { WaitForSingleObject(indicator.0, 50) } == WAIT_OBJECT_0 {
            break;
        }
    }

    unsafe {
        let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view });
    }
}
