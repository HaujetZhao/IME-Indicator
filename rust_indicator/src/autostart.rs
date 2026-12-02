//! Windows 开机自启管理（按当前进程权限分流）
//!
//! - 普通权限：读写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`。
//! - 管理员权限：读写任务计划程序（`TASK_RUNLEVEL_HIGHEST` + 登录触发），
//!   使开机后静默获得管理员权限而不弹 UAC。
//! - 管理员开启自启时顺手清理 `HKCU\...\Run` 旧项，防止开机双开抢锁；
//!   关闭时两侧一并清理。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::{w, BSTR, Interface, HRESULT, VARIANT};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError, HANDLE, VARIANT_FALSE,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ITaskService, TaskScheduler, TASK_ACTION_EXEC, TASK_CREATE_OR_UPDATE,
    TASK_INSTANCES_IGNORE_NEW, TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_HIGHEST,
    TASK_TRIGGER_LOGON,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const RUN_SUBKEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const ENTRY_NAME: windows::core::PCWSTR = w!("IME-Indicator");
const TASK_NAME: &str = "IME-Indicator";
const HRESULT_FILE_NOT_FOUND: HRESULT = HRESULT(0x80070002_u32 as i32);

/// 判断当前进程是否以管理员权限（提权令牌）运行
pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// 查询当前是否已开启开机自启（注册表或计划任务任一存在即视为开启）
pub fn is_enabled() -> bool {
    reg_exists() || task_exists()
}

/// 切换开机自启状态，返回切换后的状态；失败返回可读错误说明
pub fn toggle() -> Result<bool, String> {
    if is_enabled() {
        disable()?;
        Ok(false)
    } else {
        enable()?;
        Ok(true)
    }
}

fn enable() -> Result<(), String> {
    let exe_path = std::env::current_exe()
        .map_err(|e| format!("获取程序路径失败：{e}"))?;
    let exe_str = exe_path
        .to_str()
        .ok_or_else(|| "程序路径包含无效字符".to_string())?;

    if is_elevated() {
        task_enable(exe_str, exe_path.parent().and_then(|p| p.to_str()))?;
        // 清理可能存在的普通权限注册表项，避免开机双开抢单实例锁
        let _ = reg_disable();
        log::info!("已通过计划任务开启管理员权限开机自启：{exe_str}");
    } else {
        reg_enable(exe_str)?;
        log::info!("已通过注册表开启开机自启：{exe_str}");
    }
    Ok(())
}

fn disable() -> Result<(), String> {
    let had_reg = reg_exists();
    let had_task = task_exists();

    if had_reg {
        reg_disable()?;
    }
    if had_task {
        if let Err(e) = task_disable() {
            if !is_elevated() {
                return Err("当前开机自启项由管理员权限创建，请以管理员身份运行本程序后再关闭。".to_string());
            }
            return Err(e);
        }
    }
    log::info!("已关闭开机自启");
    Ok(())
}

// ============================================================================
// 注册表通道（HKCU\...\Run）
// ============================================================================

fn reg_exists() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return false;
        }
        let exists = RegQueryValueExW(hkey, ENTRY_NAME, None, None, None, None) == ERROR_SUCCESS;
        let _ = RegCloseKey(hkey);
        exists
    }
}

fn reg_enable(exe_path: &str) -> Result<(), String> {
    let quoted = format!("\"{exe_path}\"");
    let wide: Vec<u16> = OsStr::new(&quoted).encode_wide().chain(Some(0)).collect();
    let bytes = unsafe {
        std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2)
    };

    unsafe {
        let mut hkey = HKEY::default();
        let err = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if err != ERROR_SUCCESS {
            return Err(format!("打开注册表启动项失败（错误码 {}）", err.0));
        }
        let set_err = RegSetValueExW(hkey, ENTRY_NAME, 0, REG_SZ, Some(bytes));
        let _ = RegCloseKey(hkey);
        if set_err != ERROR_SUCCESS {
            return Err(format!("写入注册表启动项失败（错误码 {}）", set_err.0));
        }
    }
    Ok(())
}

fn reg_disable() -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        let err = RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_WRITE, &mut hkey);
        if err == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if err != ERROR_SUCCESS {
            return Err(format!("打开注册表启动项失败（错误码 {}）", err.0));
        }
        let del_err = RegDeleteValueW(hkey, ENTRY_NAME);
        let _ = RegCloseKey(hkey);
        if del_err != ERROR_SUCCESS && del_err != ERROR_FILE_NOT_FOUND {
            return Err(format!("删除注册表启动项失败（错误码 {}）", del_err.0));
        }
    }
    Ok(())
}

// ============================================================================
// 任务计划程序通道（COM ITaskService）
// ============================================================================

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn new() -> Result<Self, String> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if hr.is_ok() {
                Ok(Self { should_uninit: true })
            } else if hr == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
                // 线程已用其他模式初始化 COM，可直接复用且无需配对 Uninitialize
                Ok(Self { should_uninit: false })
            } else {
                Err(format!("初始化 COM 失败：{hr:?}"))
            }
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

fn connect_root_folder() -> Result<(ComGuard, ITaskService, windows::Win32::System::TaskScheduler::ITaskFolder), String> {
    let guard = ComGuard::new()?;
    unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("创建 TaskScheduler 服务失败：{e}"))?;
        let empty = VARIANT::default();
        service
            .Connect(&empty, &empty, &empty, &empty)
            .map_err(|e| format!("连接任务计划程序失败：{e}"))?;
        let folder = service
            .GetFolder(&BSTR::from("\\"))
            .map_err(|e| format!("获取任务计划根文件夹失败：{e}"))?;
        Ok((guard, service, folder))
    }
}

fn task_exists() -> bool {
    let Ok((_guard, _service, folder)) = connect_root_folder() else {
        return false;
    };
    unsafe { folder.GetTask(&BSTR::from(TASK_NAME)).is_ok() }
}

fn task_enable(exe_path: &str, work_dir: Option<&str>) -> Result<(), String> {
    let (_guard, service, folder) = connect_root_folder()?;
    unsafe {
        let task = service
            .NewTask(0)
            .map_err(|e| format!("新建计划任务定义失败：{e}"))?;

        // 最高权限 + 当前交互式登录会话
        let principal = task
            .Principal()
            .map_err(|e| format!("获取计划任务 Principal 失败：{e}"))?;
        principal
            .SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)
            .map_err(|e| format!("设置登录类型失败：{e}"))?;
        principal
            .SetRunLevel(TASK_RUNLEVEL_HIGHEST)
            .map_err(|e| format!("设置最高运行权限失败：{e}"))?;

        // 允许电池供电下启动、不因切电池或运行超时（默认 72h）被强杀
        let settings = task
            .Settings()
            .map_err(|e| format!("获取计划任务 Settings 失败：{e}"))?;
        settings
            .SetDisallowStartIfOnBatteries(VARIANT_FALSE)
            .map_err(|e| format!("设置电池启动策略失败：{e}"))?;
        settings
            .SetStopIfGoingOnBatteries(VARIANT_FALSE)
            .map_err(|e| format!("设置电池停止策略失败：{e}"))?;
        settings
            .SetExecutionTimeLimit(&BSTR::from("PT0S"))
            .map_err(|e| format!("设置无超时限制失败：{e}"))?;
        settings
            .SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW)
            .map_err(|e| format!("设置单实例策略失败：{e}"))?;

        // 登录触发器
        let triggers = task
            .Triggers()
            .map_err(|e| format!("获取计划任务 Triggers 失败：{e}"))?;
        triggers
            .Create(TASK_TRIGGER_LOGON)
            .map_err(|e| format!("创建登录触发器失败：{e}"))?;

        // 执行动作
        let actions = task
            .Actions()
            .map_err(|e| format!("获取计划任务 Actions 失败：{e}"))?;
        let action = actions
            .Create(TASK_ACTION_EXEC)
            .map_err(|e| format!("创建执行动作失败：{e}"))?;
        let exec_action: IExecAction = action
            .cast()
            .map_err(|e| format!("转换 IExecAction 失败：{e}"))?;
        exec_action
            .SetPath(&BSTR::from(exe_path))
            .map_err(|e| format!("设置任务执行路径失败：{e}"))?;
        if let Some(dir) = work_dir {
            let _ = exec_action.SetWorkingDirectory(&BSTR::from(dir));
        }

        let empty = VARIANT::default();
        folder
            .RegisterTaskDefinition(
                &BSTR::from(TASK_NAME),
                &task,
                TASK_CREATE_OR_UPDATE.0,
                &empty,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )
            .map_err(|e| format!("注册计划任务失败：{e}"))?;
    }
    let _ = unsafe { GetLastError() };
    Ok(())
}

fn task_disable() -> Result<(), String> {
    let (_guard, _service, folder) = connect_root_folder()?;
    unsafe {
        if let Err(e) = folder.DeleteTask(&BSTR::from(TASK_NAME), 0) {
            if e.code() != HRESULT_FILE_NOT_FOUND {
                return Err(format!("删除计划任务失败：{e}"));
            }
        }
    }
    Ok(())
}
