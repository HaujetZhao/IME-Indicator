//! 注入光标通道：向目标进程注入 payload_ime.dll，读进程内 IME 组合窗位置。
//! GPUI/Zed 类自绘应用不建系统插入符、不暴露 UIA 选区，常规检测拿不到，
//! 只能进它家门里问 IME（直连可行性已实测验证：远线程直连与挂钩子读到的坐标一致）。
//!
//! 常驻模型：payload 注入一次即常驻目标进程（50ms 采样），指示器侧只缓存
//! 注入句柄与共享段映射；目标死亡时内核自动回收一切，进程句柄同步置
//! 有信号，既是验活依据也是 pid 复用的保险（句柄未关 pid 不会被复用）。

#[path = "../payload_ime/src/shm.rs"]
mod shm;

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{fence, Ordering};
use std::time::{Duration, Instant};
use log::{debug, info, warn};
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, BOOL, HANDLE, HWND, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW, DONT_RESOLVE_DLL_REFERENCES,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, VirtualAllocEx, VirtualFreeEx,
    FILE_MAP_ALL_ACCESS, MEM_COMMIT, MEMORY_MAPPED_VIEW_ADDRESS, MEM_RELEASE, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    CreateRemoteThread, GetExitCodeThread, GetCurrentProcessId, IsWow64Process, OpenProcess,
    WaitForSingleObject, LPTHREAD_START_ROUTINE, PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

use shm::{section_name_wide, CompShm, InitBlock, ST_OK};

/// 每个目标进程一条注入记录。句柄/视图只由持锁线程触碰，跨锁存取安全。
struct Injected {
    pid: u32,
    process: HANDLE,
    mapping: HANDLE,
    view: *mut CompShm,
    /// 上次请求的 hwnd（0 = 尚未请求）。不变时 payload 持续采样该窗口，
    /// 数据至多 50ms 旧，走快路径直读
    last_hwnd: u64,
}

unsafe impl Send for Injected {}

/// 按目标进程分别缓存注入状态（各用独立 `Local\ime_indicator_comp_{pid}` 共享段），
/// 多开 Zed 或在多个自绘应用间切换时互不踩踏、切回免重注
static INJECTED: std::sync::Mutex<Vec<Injected>> = std::sync::Mutex::new(Vec::new());

/// 变化节流的 debug 日志：100ms 轮询下同一内容只打一条，debug 级别开着也不刷盘。
/// 本模块的采样状态行与 caret_detector 的「命中」行都走它
pub(crate) fn dlog(msg: String) {
    static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    let mut prev = LAST.lock().unwrap();
    if *prev != msg {
        debug!("{msg}");
        *prev = msg;
    }
}

/// 注入失败负缓存：失败后 60s 内对同 pid 不重试。否则杀软拦截场景下每拍
/// 重注入（LoadLibraryW 远线程等满 5s 才返回），检测线程会被冻死
static INJECT_FAILED: std::sync::Mutex<Option<(u32, Instant)>> = std::sync::Mutex::new(None);
const INJECT_RETRY_AFTER: Duration = Duration::from_secs(60);

/// 注入路：目标进程内 IME 组合窗位置。仅当 methods 里列入 ime_comp、轮到
/// 本路尝试、且进程命中 [ime_comp] 名单才调（注入有杀软拦截风险，且不能
/// 见窗就注）。返回 `(x, y, line_h)`（焦点窗口客户区坐标）：当应用同时通过
/// CANDIDATEFORM 给出比组合窗更靠下的行底时，`line_h = Some(cand_y - y)`
/// （此时 `y` 即行顶）；否则 `line_h = None`（由调用方按行中心语义减半行高）。
/// 换算屏幕坐标由调用方过 dpi.rs。全程失败静默返回 None。
pub fn comp_pos(hwnd: HWND, pid: u32) -> Option<(i32, i32, Option<i32>)> {
    // 稳态快路径：已注入且目标活着，直接采样。pid 活着 exe 名不会变，
    // 名单门控在注入那一刻已定，稳态不再每拍重复查名
    {
        let mut guard = INJECTED.lock().unwrap();
        guard.retain(|inj| unsafe { WaitForSingleObject(inj.process, 0) == WAIT_TIMEOUT });
        if let Some(inj) = guard.iter_mut().find(|inj| inj.pid == pid) {
            return sample(inj, hwnd.0 as u64);
        }
    }

    // 注入决策路：名单门控（查不到进程名 = 不注入）
    let exe = crate::ime_switcher::process_exe(pid)?;
    if !crate::config::ime_comp_allows(&exe) {
        dlog(format!("[ime_comp] 名单不匹配，跳过 exe={exe} pid={pid}"));
        return None;
    }

    {
        let failed = INJECT_FAILED.lock().unwrap();
        if let Some((fpid, until)) = *failed {
            if fpid == pid && Instant::now() < until {
                return None;
            }
        }
    }

    let mut guard = INJECTED.lock().unwrap();
    guard.retain(|inj| unsafe { WaitForSingleObject(inj.process, 0) == WAIT_TIMEOUT });
    if !guard.iter().any(|inj| inj.pid == pid) {
        info!("[ime_comp] 开始注入 pid={pid} exe={exe}");
        match inject(pid) {
            Some(inj) => {
                info!("[ime_comp] 注入成功 pid={pid}");
                *INJECT_FAILED.lock().unwrap() = None;
                guard.push(inj);
            }
            None => {
                *INJECT_FAILED.lock().unwrap() = Some((pid, Instant::now() + INJECT_RETRY_AFTER));
                return None;
            }
        }
    }
    let inj = guard.iter_mut().find(|inj| inj.pid == pid).unwrap();
    sample(inj, hwnd.0 as u64)
}

/// 注入三步：写 DLL → 建按 PID 隔离的共享段 → LoadLibraryW + imecomp_init 两个远线程。
/// 任一步失败返回 None，无残留（失败时句柄随提前返回全部关闭）。
fn inject(pid: u32) -> Option<Injected> {
    let dll_path = ensure_dll_file()?;

    let hprocess = match unsafe {
        OpenProcess(
            PROCESS_CREATE_THREAD
                | PROCESS_QUERY_INFORMATION
                | PROCESS_SYNCHRONIZE // 验活 WaitForSingleObject 要 SYNCHRONIZE 权限
                | PROCESS_VM_OPERATION
                | PROCESS_VM_WRITE
                | PROCESS_VM_READ,
            false,
            pid,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            warn!("[ime_comp] 注入失败 OpenProcess：{e}");
            return None;
        }
    };
    // 32 位进程无法执行 x64 代码，注入必崩（docs/HOOK注入取位方案.md 实测）
    let mut wow64 = BOOL::default();
    if unsafe { IsWow64Process(hprocess, &mut wow64) }.is_err() || wow64.as_bool() {
        // 设计内的正常跳过（32 位无法执行 x64 代码，或架构查询失败保守跳过）
        debug!("[ime_comp] 注入跳过：目标是 32 位进程或架构未知 pid={pid}");
        unsafe { let _ = CloseHandle(hprocess); }
        return None;
    }

    let sec_name = section_name_wide(pid);
    let mapping = match unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            None,
            PAGE_READWRITE,
            0,
            size_of::<CompShm>() as u32,
            PCWSTR(sec_name.as_ptr()),
        )
    } {
        Ok(h) => h,
        Err(e) => {
            warn!("[ime_comp] 注入失败 CreateFileMappingW：{e}");
            unsafe { let _ = CloseHandle(hprocess); }
            return None;
        }
    };
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<CompShm>()) }
        .Value as *mut CompShm;
    if view.is_null() {
        warn!("[ime_comp] 注入失败 MapViewOfFile");
        unsafe {
            let _ = CloseHandle(mapping);
            let _ = CloseHandle(hprocess);
        }
        return None;
    }
    // 清零：命名段可能被上一轮指示器（重启）复用，旧 seq/hwnd 会污染本轮
    unsafe { std::ptr::write_bytes(view as *mut u8, 0, size_of::<CompShm>()) };

    // 两个远线程的失败分支各自带 warn 说明具体环节
    let ok = load_library_remote(hprocess, &dll_path) && start_worker_remote(hprocess, pid, &dll_path);
    if !ok {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ });
            let _ = CloseHandle(mapping);
            let _ = CloseHandle(hprocess);
        }
        return None;
    }
    Some(Injected {
        pid,
        process: hprocess,
        mapping,
        view,
        last_hwnd: 0,
    })
}

/// 远线程 1：LoadLibraryW 加载 payload。等 5s 且退出码非 0 才算成功
/// （0 = 加载失败，如被杀软拦、依赖缺失）。
fn load_library_remote(hprocess: HANDLE, dll_path: &std::path::Path) -> bool {
    let wide: Vec<u16> = dll_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // 各进程 kernel32 基址一致（系统启动即加载，不参与逐进程 ASLR），
    // 本进程 GetProcAddress 拿到的地址在目标进程同样有效
    let loadlib = unsafe {
        GetProcAddress(GetModuleHandleW(w!("kernel32.dll")).unwrap(), s!("LoadLibraryW"))
    }
    .unwrap();
    let remote = unsafe {
        VirtualAllocEx(hprocess, None, wide.len() * 2, MEM_COMMIT, PAGE_READWRITE)
    };
    if remote.is_null() {
        warn!("[ime_comp] 注入失败 VirtualAllocEx（LoadLibraryW 路）");
        return false;
    }
    if unsafe {
        WriteProcessMemory(
            hprocess,
            remote,
            wide.as_ptr() as *const c_void,
            wide.len() * 2,
            None,
        )
    }
    .is_err()
    {
        warn!("[ime_comp] 注入失败 WriteProcessMemory（LoadLibraryW 路）");
        unsafe { let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE); }
        return false;
    }
    let hthread = match unsafe {
        CreateRemoteThread(
            hprocess,
            None,
            0,
            std::mem::transmute::<_, LPTHREAD_START_ROUTINE>(loadlib),
            Some(remote as *const c_void as _),
            0,
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            warn!("[ime_comp] 注入失败 CreateRemoteThread（LoadLibraryW 路）：{e}");
            unsafe { let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE); }
            return false;
        }
    };
    let mut exit_code = 0u32;
    unsafe {
        WaitForSingleObject(hthread, 5000);
        let _ = GetExitCodeThread(hthread, &mut exit_code);
        let _ = CloseHandle(hthread);
        let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE);
    }
    if exit_code == 0 {
        // LoadLibraryW 返回 0：被杀软拦、DLL 落盘失败或依赖缺失
        warn!("[ime_comp] LoadLibraryW 远线程失败（杀软拦截或落盘失败）");
    }
    exit_code != 0
}

/// 远线程 2：调 payload 的 imecomp_init 起 worker。入口地址按「本地函数地址
/// − 本地基址 + 目标内基址」算（Toolhelp 枚举目标模块拿基址）。
fn start_worker_remote(hprocess: HANDLE, pid: u32, dll_path: &std::path::Path) -> bool {
    // 目标内的模块名 = 落盘文件名（LoadLibraryW 按文件名登记模块）
    let dll_name = dll_path.file_name().unwrap().to_string_lossy();
    let Some(target_base) = module_base(pid, &dll_name) else {
        warn!("[ime_comp] 注入失败：目标模块列表里找不到 {dll_name}");
        return false;
    };
    // 本进程里以「不解析依赖」方式映射一份，只为拿 imecomp_init 的本地地址
    let wide: Vec<u16> = dll_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let Ok(local) = (unsafe {
        LoadLibraryExW(PCWSTR(wide.as_ptr()), None, DONT_RESOLVE_DLL_REFERENCES)
    }) else {
        warn!("[ime_comp] 注入失败：本地 LoadLibraryExW 映射 payload 失败");
        return false;
    };
    let entry = unsafe { GetProcAddress(local, s!("imecomp_init")) }
        .map(|p| p as usize - local.0 as usize + target_base as usize);
    unsafe { let _ = FreeLibrary(local); }
    let Some(entry) = entry else {
        warn!("[ime_comp] 注入失败：payload 里没有导出 imecomp_init");
        return false;
    };

    let init = InitBlock {
        indicator_pid: unsafe { GetCurrentProcessId() },
    };
    let remote = unsafe {
        VirtualAllocEx(hprocess, None, size_of::<InitBlock>(), MEM_COMMIT, PAGE_READWRITE)
    };
    if remote.is_null() {
        warn!("[ime_comp] 注入失败 VirtualAllocEx（init 路）");
        return false;
    }
    if unsafe {
        WriteProcessMemory(
            hprocess,
            remote,
            &init as *const InitBlock as *const c_void,
            size_of::<InitBlock>(),
            None,
        )
    }
    .is_err()
    {
        warn!("[ime_comp] 注入失败 WriteProcessMemory（init 路）");
        unsafe { let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE); }
        return false;
    }
    let hthread = match unsafe {
        CreateRemoteThread(
            hprocess,
            None,
            0,
            std::mem::transmute::<_, LPTHREAD_START_ROUTINE>(entry),
            Some(remote as *const c_void as _),
            0,
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            warn!("[ime_comp] 注入失败 CreateRemoteThread（init 路）：{e}");
            unsafe { let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE); }
            return false;
        }
    };
    // imecomp_init 起 worker 即返回，这一等只是确认远线程没被拦
    let mut exit_code = 1u32;
    unsafe {
        WaitForSingleObject(hthread, 2000);
        let _ = GetExitCodeThread(hthread, &mut exit_code);
        let _ = CloseHandle(hthread);
        let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE);
    }
    if exit_code != 0 {
        // 非 0：被拦，或 2s 没退出（259=STILL_ACTIVE，目标 UI 忙）
        warn!("[ime_comp] imecomp_init 远线程退出码异常：{exit_code}");
    }
    exit_code == 0
}

/// 把内嵌 payload 落到 exe 同目录。内容一致就不重写；不一致又写不进去
/// （目标进程还驻留着旧版 DLL 锁着文件）则本轮放弃——先退出旧指示器，
/// 等目标里的 worker 自卸载（≤50ms）再跑。
fn ensure_dll_file() -> Option<std::path::PathBuf> {
    const DLL_NAME: &str = "imecomp_payload.dll";
    let embedded: &[u8] = include_bytes!(env!("IMECOMP_DLL"));
    let path = crate::config::exe_dir().join(DLL_NAME);
    if std::fs::read(&path).ok().as_deref() != Some(embedded) {
        if std::fs::write(&path, embedded).is_err() {
            warn!("[ime_comp] payload 落盘失败（旧版被目标锁着？先退出旧指示器）：{}", path.display());
            return None;
        }
    }
    Some(path)
}

/// Toolhelp 枚举目标进程模块拿基址（docs/HOOK注入取位方案.md §7 同款）
fn module_base(pid: u32, want: &str) -> Option<*mut u8> {
    let snap = unsafe {
        CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid)
    }
    .ok()?;
    let mut me = MODULEENTRY32W {
        dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;
    if unsafe { Module32FirstW(snap, &mut me) }.is_ok() {
        loop {
            let len = me.szModule.iter().position(|&c| c == 0).unwrap_or(0);
            if String::from_utf16_lossy(&me.szModule[..len]).eq_ignore_ascii_case(want) {
                found = Some(me.modBaseAddr);
                break;
            }
            if unsafe { Module32NextW(snap, &mut me) }.is_err() {
                break;
            }
        }
    }
    unsafe { let _ = CloseHandle(snap); }
    found
}

impl Drop for Injected {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view as *mut _ });
            let _ = CloseHandle(self.mapping);
            let _ = CloseHandle(self.process);
        }
    }
}

/// 读数。返回焦点窗口客户区坐标与可选行高（ST_OK 才有）。
fn sample(inj: &mut Injected, hwnd_value: u64) -> Option<(i32, i32, Option<i32>)> {
    let shm = unsafe { &*inj.view };
    if inj.last_hwnd != hwnd_value || shm.hwnd.load(Ordering::Acquire) != hwnd_value {
        // 焦点变了（或 payload 启动清零抹掉了 hwnd）：写入后等 payload 跑过
        // 两轮（奇偶 seqlock 每轮 +2，即 >= 4）——写入瞬间可能有一轮已在途
        // （读的还是旧焦点），两轮后数据必然对准新焦点。
        shm.hwnd.store(hwnd_value, Ordering::Release);
        let seq0 = shm.seq.load(Ordering::Acquire);
        let deadline = Instant::now() + Duration::from_millis(150);
        loop {
            if shm.hwnd.load(Ordering::Relaxed) != hwnd_value {
                shm.hwnd.store(hwnd_value, Ordering::Release);
            }
            if shm.seq.load(Ordering::Acquire).wrapping_sub(seq0) >= 4
                && shm.hwnd.load(Ordering::Relaxed) == hwnd_value
            {
                break;
            }
            if Instant::now() >= deadline {
                warn!("[ime_comp] 等新焦点采样超时（payload 没在跑？）");
                return None;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        inj.last_hwnd = hwnd_value;
    }

    // 快路径：持续采样中，数据至多 50ms 旧。标准奇偶 seqlock 双读：
    // 奇数表示 payload 正在写，偶数且前后相等才采信
    for _ in 0..4 {
        let seq1 = shm.seq.load(Ordering::Acquire);
        if seq1 & 1 != 0 {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let status = shm.status.load(Ordering::Relaxed);
        let x = shm.pt_x.load(Ordering::Relaxed);
        let y = shm.pt_y.load(Ordering::Relaxed);
        let err = shm.err.load(Ordering::Relaxed);
        let cand_ok = shm.cand_ok.load(Ordering::Relaxed);
        let cand_x = shm.cand_x.load(Ordering::Relaxed);
        let cand_y = shm.cand_y.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        let seq2 = shm.seq.load(Ordering::Relaxed);
        if seq1 == seq2 {
            dlog(format!(
                "[ime_comp] hwnd=0x{hwnd_value:x} status={status}（0未采 1成功 2无HIMC 3失败） pt=({x},{y}) cand_ok={cand_ok} cand=({cand_x},{cand_y}) err={err}"
            ));
            let line_h = (cand_ok == 1 && cand_y > y).then_some(cand_y - y);
            return (status == ST_OK).then_some((x, y, line_h));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    warn!("[ime_comp] seqlock 连续 4 次撞写，本轮放弃");
    None
}
