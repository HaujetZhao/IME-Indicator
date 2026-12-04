//! 注入光标通道：向目标进程注入 payload_ime.dll，读进程内 IME 组合/候选窗位置。
//! GPUI/Zed、WezTerm 等自绘应用不建系统插入符、不暴露 UIA 选区，常规检测拿不到，
//! 只能进它家门里问 IME（直连可行性已实测验证：远线程直连与挂钩子读到的坐标一致）。
//!
//! 坐标语义（由 `resolve_sample` 收口）：
//! - Composition `CFS_POINT` 等：GPUI/Zed 与 WezTerm `ime_preedit_rendering=System`；
//!   y 为行垂直中心（无行高时指示器侧减半行）。
//! - Candidate `CFS_EXCLUDE` 等：WezTerm 默认 Builtin 持续把终端光标写入候选窗；
//!   y 为单元格顶边，不再做中心回退。
//!
//! 常驻模型：payload 注入一次即常驻目标进程（50ms 采样），`ImeCompClient` 由检测线程
//! 独占持有并管理句柄与共享段映射；目标死亡时内核自动回收并置进程句柄有信号，
//! 检测线程退出时随 `Drop` 主动释放全部映射与句柄。

#[path = "../payload_ime/src/shm.rs"]
mod shm;

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{fence, Ordering};
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, HANDLE, HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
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
use windows::Win32::System::SystemInformation::IMAGE_FILE_MACHINE;
use windows::Win32::System::Threading::{
    CreateRemoteThread, GetCurrentProcess, GetCurrentProcessId, GetExitCodeThread,
    IsWow64Process2, OpenProcess, WaitForSingleObject, LPTHREAD_START_ROUTINE,
    PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_OPERATION,
    PROCESS_VM_READ, PROCESS_VM_WRITE,
};

use shm::{section_name_wide, CompShm, InitBlock, ST_OK};
use crate::logger::dlog;
use crate::win_ctx::os_to_wide;

/// 注入失败负缓存冷却期：否则杀软拦截场景下每拍重注入（等满 5s）会冻住检测线程
const INJECT_RETRY_AFTER: Duration = Duration::from_secs(60);

/// COMPOSITIONFORM / CANDIDATEFORM 定位风格（Win32 IMM）
const CFS_RECT: u32 = 0x0001;
const CFS_POINT: u32 = 0x0002;
const CFS_FORCE_POSITION: u32 = 0x0020;
const CFS_CANDIDATEPOS: u32 = 0x0040;
const CFS_EXCLUDE: u32 = 0x0080;

const CFS_POSITIONED: u32 = CFS_RECT | CFS_POINT | CFS_FORCE_POSITION;
const CFS_CAND_POSITIONED: u32 = CFS_POSITIONED | CFS_CANDIDATEPOS | CFS_EXCLUDE;

/// 注入路采样结果（焦点窗口客户区坐标）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImeCompPos {
    pub x: i32,
    pub y: i32,
    /// 可选行高；与 composition+candidate 差值同源时供 DPI 换算
    pub line_h: Option<i32>,
    /// `true`：y 为行垂直中心（Zed composition）；`false`：y 为单元格顶边（WezTerm candidate）
    pub y_is_center: bool,
}

/// 每个目标进程一条注入记录（检测线程独占持有，无锁无 Send 需求）
struct Injected {
    pid: u32,
    process: HANDLE,
    mapping: HANDLE,
    view: *mut CompShm,
    /// 上次请求的 hwnd（0 = 尚未请求）。不变时 payload 持续采样该窗口，至多 50ms 旧
    last_hwnd: u64,
    /// 连续采样超时次数，用于感知目标内 payload 线程异常自卸
    timeouts: u8,
}

impl Drop for Injected {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.view as *mut _,
            });
            let _ = CloseHandle(self.mapping);
            let _ = CloseHandle(self.process);
        }
    }
}

/// 由 `CaretDetector` 独占持有的注入通道客户端
pub struct ImeCompClient {
    dll_dir: PathBuf,
    injected: Vec<Injected>,
    failed: HashMap<u32, Instant>,
}

impl ImeCompClient {
    pub fn new(dll_dir: PathBuf) -> Self {
        Self {
            dll_dir,
            injected: Vec::new(),
            failed: HashMap::new(),
        }
    }

    /// 注入路：目标进程内 IME 组合/候选窗位置。
    /// `allowed` 由调用方按 `[ime_comp]` 名单判定传入；`exe` 仅用于调试日志。
    /// 全程失败静默返回 `None`。
    pub fn comp_pos(
        &mut self,
        hwnd: HWND,
        pid: u32,
        exe: Option<&str>,
        allowed: bool,
    ) -> Option<ImeCompPos> {
        if hwnd.0.is_null() || pid == 0 {
            return None;
        }
        self.injected
            .retain(|inj| unsafe { WaitForSingleObject(inj.process, 0) == WAIT_TIMEOUT });

        if let Some(pos) = self.injected.iter().position(|inj| inj.pid == pid) {
            let res = sample(&mut self.injected[pos], hwnd.0 as u64);
            if self.injected[pos].timeouts >= 3 {
                warn!("[ime_comp] payload 连续超时，移除失效记录 pid={pid}");
                self.injected.swap_remove(pos);
                self.failed.insert(pid, Instant::now() + INJECT_RETRY_AFTER);
            }
            return res;
        }

        // 名单门控（查不到进程名或未命中名单 = 不注入）
        let exe = exe?;
        if !allowed {
            dlog(format!("[ime_comp] 名单不匹配，跳过 exe={exe} pid={pid}"));
            return None;
        }

        let now = Instant::now();
        self.failed.retain(|_, until| *until > now);
        if self.failed.contains_key(&pid) {
            return None;
        }

        info!("[ime_comp] 开始注入 pid={pid} exe={exe}");
        match inject(pid, &self.dll_dir) {
            Some(mut inj) => {
                info!("[ime_comp] 注入成功 pid={pid}");
                let res = sample(&mut inj, hwnd.0 as u64);
                self.injected.push(inj);
                res
            }
            None => {
                self.failed.insert(pid, now + INJECT_RETRY_AFTER);
                None
            }
        }
    }
}

/// 注入三步：写 DLL → 建按 PID 隔离的共享段 → LoadLibraryW + imecomp_init 两个远线程。
fn inject(pid: u32, dll_dir: &Path) -> Option<Injected> {
    let dll_path = ensure_dll_file(dll_dir)?;

    let hprocess = match unsafe {
        OpenProcess(
            PROCESS_CREATE_THREAD
                | PROCESS_QUERY_INFORMATION
                | PROCESS_SYNCHRONIZE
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

    if !is_same_arch(hprocess) {
        debug!("[ime_comp] 注入跳过：目标与当前进程架构不同 pid={pid}");
        unsafe {
            let _ = CloseHandle(hprocess);
        }
        return None;
    }

    let indicator_pid = unsafe { GetCurrentProcessId() };
    let sec_name = section_name_wide(pid, indicator_pid);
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
            unsafe {
                let _ = CloseHandle(hprocess);
            }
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
    // 在启动远线程之前独占清零，payload 侧不再 memset 以避免并发踩踏
    unsafe { std::ptr::write_bytes(view as *mut u8, 0, size_of::<CompShm>()) };

    let loaded_base = load_library_remote(hprocess, pid, &dll_path);
    let started = loaded_base.is_some() && start_worker_remote(hprocess, indicator_pid, loaded_base.unwrap(), &dll_path);
    if !started {
        if let Some(base) = loaded_base {
            unload_library_remote(hprocess, base);
        }
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: view as *mut _,
            });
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
        timeouts: 0,
    })
}

/// 比较当前进程与目标进程的机器架构（覆盖 x64 / x86 / ARM64），一致才允许注入
fn is_same_arch(target: HANDLE) -> bool {
    unsafe {
        let mut self_machine = IMAGE_FILE_MACHINE::default();
        let mut target_machine = IMAGE_FILE_MACHINE::default();
        if IsWow64Process2(GetCurrentProcess(), &mut self_machine, None).is_err() {
            return false;
        }
        if IsWow64Process2(target, &mut target_machine, None).is_err() {
            return false;
        }
        self_machine == target_machine
    }
}

/// 远线程 1：LoadLibraryW 加载 payload，成功时通过 Toolhelp 返回模块基址
fn load_library_remote(hprocess: HANDLE, pid: u32, dll_path: &std::path::Path) -> Option<*mut u8> {
    let wide = os_to_wide(dll_path.as_os_str());
    let kernel32 = unsafe { GetModuleHandleW(w!("kernel32.dll")) }.ok()?;
    let loadlib = unsafe { GetProcAddress(kernel32, s!("LoadLibraryW")) }?;

    let remote = unsafe { VirtualAllocEx(hprocess, None, wide.len() * 2, MEM_COMMIT, PAGE_READWRITE) };
    if remote.is_null() {
        warn!("[ime_comp] 注入失败 VirtualAllocEx（LoadLibraryW 路）");
        return None;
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
        unsafe {
            let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE);
        }
        return None;
    }
    let hthread = match unsafe {
        CreateRemoteThread(
            hprocess,
            None,
            0,
            std::mem::transmute::<_, LPTHREAD_START_ROUTINE>(loadlib),
            Some(remote),
            0,
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            warn!("[ime_comp] 注入失败 CreateRemoteThread（LoadLibraryW 路）：{e}");
            unsafe {
                let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE);
            }
            return None;
        }
    };

    let mut exit_code = 0u32;
    let wait = unsafe { WaitForSingleObject(hthread, 5000) };
    if wait == WAIT_OBJECT_0 {
        unsafe {
            let _ = GetExitCodeThread(hthread, &mut exit_code);
            let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE);
        }
    } else {
        // 超时不释放远端入参页面，防止目标线程延迟苏醒踩中已释放页崩溃
        warn!("[ime_comp] LoadLibraryW 远线程等待超时，保留远端参数页防踩踏");
    }
    unsafe {
        let _ = CloseHandle(hthread);
    }

    if wait != WAIT_OBJECT_0 || exit_code == 0 {
        warn!("[ime_comp] LoadLibraryW 远线程失败（杀软拦截或落盘失败）");
        return None;
    }

    let dll_name = dll_path.file_name()?.to_string_lossy();
    let base = module_base(pid, &dll_name);
    if base.is_none() {
        warn!("[ime_comp] 注入失败：目标模块列表里找不到 {dll_name}");
    }
    base
}

/// 远线程 2：调 payload 的 imecomp_init 起 worker
fn start_worker_remote(
    hprocess: HANDLE,
    indicator_pid: u32,
    target_base: *mut u8,
    dll_path: &std::path::Path,
) -> bool {
    let wide = os_to_wide(dll_path.as_os_str());
    let Ok(local) = (unsafe {
        LoadLibraryExW(PCWSTR(wide.as_ptr()), None, DONT_RESOLVE_DLL_REFERENCES)
    }) else {
        warn!("[ime_comp] 注入失败：本地 LoadLibraryExW 映射 payload 失败");
        return false;
    };
    let entry = unsafe { GetProcAddress(local, s!("imecomp_init")) }
        .map(|p| p as usize - local.0 as usize + target_base as usize);
    unsafe {
        let _ = FreeLibrary(local);
    }
    let Some(entry) = entry else {
        warn!("[ime_comp] 注入失败：payload 里没有导出 imecomp_init");
        return false;
    };

    let init = InitBlock { indicator_pid };
    let remote =
        unsafe { VirtualAllocEx(hprocess, None, size_of::<InitBlock>(), MEM_COMMIT, PAGE_READWRITE) };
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
        unsafe {
            let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE);
        }
        return false;
    }
    let hthread = match unsafe {
        CreateRemoteThread(
            hprocess,
            None,
            0,
            std::mem::transmute::<_, LPTHREAD_START_ROUTINE>(entry),
            Some(remote),
            0,
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            warn!("[ime_comp] 注入失败 CreateRemoteThread（init 路）：{e}");
            unsafe {
                let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE);
            }
            return false;
        }
    };

    let mut exit_code = 1u32;
    let wait = unsafe { WaitForSingleObject(hthread, 2000) };
    if wait == WAIT_OBJECT_0 {
        unsafe {
            let _ = GetExitCodeThread(hthread, &mut exit_code);
            let _ = VirtualFreeEx(hprocess, remote, 0, MEM_RELEASE);
        }
    } else {
        warn!("[ime_comp] imecomp_init 远线程等待超时，保留远端参数页防踩踏");
    }
    unsafe {
        let _ = CloseHandle(hthread);
    }
    if wait != WAIT_OBJECT_0 || exit_code != 0 {
        warn!("[ime_comp] imecomp_init 远线程退出码异常：{exit_code}");
        return false;
    }
    true
}

/// 当 start_worker_remote 失败时回滚卸载已加载的 payload DLL，避免锁住磁盘文件
fn unload_library_remote(hprocess: HANDLE, target_base: *mut u8) {
    unsafe {
        let Ok(kernel32) = GetModuleHandleW(w!("kernel32.dll")) else {
            return;
        };
        let Some(freelib) = GetProcAddress(kernel32, s!("FreeLibrary")) else {
            return;
        };
        if let Ok(hthread) = CreateRemoteThread(
            hprocess,
            None,
            0,
            std::mem::transmute::<_, LPTHREAD_START_ROUTINE>(freelib),
            Some(target_base as *mut c_void),
            0,
            None,
        ) {
            let _ = WaitForSingleObject(hthread, 2000);
            let _ = CloseHandle(hthread);
        }
    }
}

/// 把内嵌 payload 落到 `dll_dir`。内容一致就不重写；不一致又写不进去则本轮放弃
fn ensure_dll_file(dll_dir: &Path) -> Option<PathBuf> {
    const DLL_NAME: &str = "imecomp_payload.dll";
    let embedded: &[u8] = include_bytes!(env!("IMECOMP_DLL"));
    let path = dll_dir.join(DLL_NAME);
    if std::fs::read(&path).ok().as_deref() != Some(embedded)
        && std::fs::write(&path, embedded).is_err()
    {
        warn!(
            "[ime_comp] payload 落盘失败（旧版被目标锁着？先退出旧指示器）：{}",
            path.display()
        );
        return None;
    }
    Some(path)
}

/// Toolhelp 枚举目标进程模块拿基址
fn module_base(pid: u32, want: &str) -> Option<*mut u8> {
    let snap =
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) }.ok()?;
    let mut me = MODULEENTRY32W {
        dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;
    if unsafe { Module32FirstW(snap, &mut me) }.is_ok() {
        loop {
            let len = me.szModule.iter().position(|&c| c == 0).unwrap_or(me.szModule.len());
            if String::from_utf16_lossy(&me.szModule[..len]).eq_ignore_ascii_case(want) {
                found = Some(me.modBaseAddr);
                break;
            }
            if unsafe { Module32NextW(snap, &mut me) }.is_err() {
                break;
            }
        }
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    found
}

/// 读数：优先显式定位的 composition，否则回退显式定位的 candidate（WezTerm Builtin）。
fn sample(inj: &mut Injected, hwnd_value: u64) -> Option<ImeCompPos> {
    let shm = unsafe { &*inj.view };
    if inj.last_hwnd != hwnd_value || shm.hwnd.load(Ordering::Acquire) != hwnd_value {
        // 焦点变了：写入后等 payload 跑过两轮（奇偶 seqlock 每轮 +2，即 >= 4）确保数据对准新焦点
        shm.hwnd.store(hwnd_value, Ordering::Release);
        let seq0 = shm.seq.load(Ordering::Acquire);
        let deadline = Instant::now() + Duration::from_millis(150);
        loop {
            if shm.seq.load(Ordering::Acquire).wrapping_sub(seq0) >= 4
                && shm.hwnd.load(Ordering::Relaxed) == hwnd_value
            {
                break;
            }
            if Instant::now() >= deadline {
                inj.timeouts = inj.timeouts.saturating_add(1);
                warn!("[ime_comp] 等新焦点采样超时（payload 没在跑？）");
                return None;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        inj.last_hwnd = hwnd_value;
    }

    // 快路径：标准奇偶 seqlock 双读
    for _ in 0..4 {
        let seq1 = shm.seq.load(Ordering::Acquire);
        if seq1 & 1 != 0 {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let status = shm.status.load(Ordering::Relaxed);
        let x = shm.pt_x.load(Ordering::Relaxed);
        let y = shm.pt_y.load(Ordering::Relaxed);
        let style = shm.style.load(Ordering::Relaxed);
        let err = shm.err.load(Ordering::Relaxed);
        let cand_ok = shm.cand_ok.load(Ordering::Relaxed);
        let cand_style = shm.cand_style.load(Ordering::Relaxed);
        let cand_x = shm.cand_x.load(Ordering::Relaxed);
        let cand_y = shm.cand_y.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        let seq2 = shm.seq.load(Ordering::Relaxed);
        if seq1 == seq2 {
            inj.timeouts = 0;
            let pos = resolve_sample(status, style, x, y, cand_ok, cand_style, cand_x, cand_y);
            dlog(format!(
                "[ime_comp] hwnd=0x{hwnd_value:x} status={status}（0未采 1成功 2无HIMC 3失败） style=0x{style:x} pt=({x},{y}) cand_ok={cand_ok} cand_style=0x{cand_style:x} cand=({cand_x},{cand_y}) err={err} -> {pos:?}"
            ));
            return pos;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    inj.timeouts = inj.timeouts.saturating_add(1);
    warn!("[ime_comp] seqlock 连续 4 次撞写，本轮放弃");
    None
}

/// 纯逻辑：从 composition / candidate 采样字段解析指示器用的光标点。
fn resolve_sample(
    status: u32,
    style: u32,
    x: i32,
    y: i32,
    cand_ok: u32,
    cand_style: u32,
    cand_x: i32,
    cand_y: i32,
) -> Option<ImeCompPos> {
    let line_h = (cand_ok == 1 && cand_y > y).then_some(cand_y - y);
    let comp_positioned = status == ST_OK && (style & CFS_POSITIONED) != 0;
    if comp_positioned {
        return Some(ImeCompPos {
            x,
            y,
            line_h,
            y_is_center: true,
        });
    }

    let cand_positioned = cand_ok == 1 && (cand_style & CFS_CAND_POSITIONED) != 0;
    if cand_positioned {
        return Some(ImeCompPos {
            x: cand_x,
            y: cand_y,
            line_h: None,
            y_is_center: false,
        });
    }

    // 兼容旧行为：composition 成功但 style 未带定位位时仍采信（避免误伤未知 IME）
    (status == ST_OK).then_some(ImeCompPos {
        x,
        y,
        line_h,
        y_is_center: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_prefers_composition_point_for_zed() {
        let pos = resolve_sample(ST_OK, CFS_POINT, 10, 20, 1, CFS_EXCLUDE, 10, 36).unwrap();
        assert_eq!(
            pos,
            ImeCompPos {
                x: 10,
                y: 20,
                line_h: Some(16),
                y_is_center: true,
            }
        );
    }

    #[test]
    fn resolve_falls_back_to_candidate_exclude_for_wezterm() {
        // Builtin：composition 无定位（或失败），candidate 持续写 CFS_EXCLUDE 光标点
        let pos = resolve_sample(ST_OK, 0, 0, 0, 1, CFS_EXCLUDE, 40, 80).unwrap();
        assert_eq!(
            pos,
            ImeCompPos {
                x: 40,
                y: 80,
                line_h: None,
                y_is_center: false,
            }
        );
        let pos_fail = resolve_sample(3, 0, 0, 0, 1, CFS_EXCLUDE, 40, 80).unwrap();
        assert_eq!(pos_fail.x, 40);
        assert!(!pos_fail.y_is_center);
    }

    #[test]
    fn resolve_none_without_usable_forms() {
        assert!(resolve_sample(0, 0, 0, 0, 0, 0, 0, 0).is_none());
        assert!(resolve_sample(2, 0, 0, 0, 0, 0, 0, 0).is_none());
    }
}
