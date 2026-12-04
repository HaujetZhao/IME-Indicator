//! 极简多语言支持（中 / 英 / 日 / 韩），零外部依赖
//!
//! 语言选择优先级：config.toml 中 `[tray] language` 显式指定 > 系统 UI 语言（GetUserDefaultUILanguage）> 英文回退。

use std::sync::atomic::{AtomicU8, Ordering};
use windows::Win32::Globalization::GetUserDefaultUILanguage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Lang {
    Zh = 0,
    En = 1,
    Ja = 2,
    Ko = 3,
}

pub struct Strings {
    pub app_name: &'static str,
    pub tray_tip: &'static str,
    pub menu_settings: &'static str,
    pub menu_auto_switch: &'static str,
    pub menu_autostart: &'static str,
    pub menu_autostart_admin: &'static str,
    pub menu_config: &'static str,
    pub menu_restart: &'static str,
    pub menu_about: &'static str,
    pub menu_exit: &'static str,
    pub about_title: &'static str,
    pub about_body: &'static str,
    pub about_version_label: &'static str,
    pub err_autostart_admin_required: &'static str,
    pub err_get_exe_path: &'static str,
    pub err_reg_open: &'static str,
    pub err_reg_write: &'static str,
    pub err_reg_delete: &'static str,
    pub err_task_scheduler: &'static str,
}

const UNINIT_LANG: u8 = u8::MAX;
static CURRENT_LANG: AtomicU8 = AtomicU8::new(UNINIT_LANG);

/// 校验 `[tray] language` 配置值是否受支持
pub fn is_supported_config_lang(cfg: &str) -> bool {
    matches!(cfg, "auto" | "zh" | "en" | "ja" | "ko")
}

/// 设置（初始化或运行期热切换）当前语言
pub fn set_lang(cfg: &str) {
    CURRENT_LANG.store(resolve_lang(cfg) as u8, Ordering::Relaxed);
}

/// 按配置字符串解析语言；`"auto"` 或未识别值走系统 UI 语言（非中日韩统一回退英文）
pub fn resolve_lang(cfg: &str) -> Lang {
    match cfg {
        "zh" => Lang::Zh,
        "en" => Lang::En,
        "ja" => Lang::Ja,
        "ko" => Lang::Ko,
        _ => detect_system_lang(),
    }
}

/// 获取当前生效语言（若尚未显式 `init`，则按系统 UI 语言兜底）
pub fn current() -> Lang {
    match CURRENT_LANG.load(Ordering::Relaxed) {
        0 => Lang::Zh,
        1 => Lang::En,
        2 => Lang::Ja,
        3 => Lang::Ko,
        _ => {
            let lang = detect_system_lang();
            let _ = CURRENT_LANG.compare_exchange(
                UNINIT_LANG,
                lang as u8,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            lang
        }
    }
}

/// 获取当前语言对应的文案表
pub fn strings() -> &'static Strings {
    strings_for(current())
}

/// 将开机自启底层错误映射为当前语言的提示文案
pub fn autostart_error_message(err: &crate::autostart::AutostartError) -> String {
    use crate::autostart::AutostartError;
    let s = strings();
    match err {
        AutostartError::AdminRequired => s.err_autostart_admin_required.to_string(),
        AutostartError::ExePath(Some(detail)) => format!("{}: {detail}", s.err_get_exe_path),
        AutostartError::ExePath(None) => s.err_get_exe_path.to_string(),
        AutostartError::RegistryOpen(code) => format!("{} ({code})", s.err_reg_open),
        AutostartError::RegistryWrite(code) => format!("{} ({code})", s.err_reg_write),
        AutostartError::RegistryDelete(code) => format!("{} ({code})", s.err_reg_delete),
        AutostartError::TaskScheduler(detail) => format!("{}: {detail}", s.err_task_scheduler),
    }
}

fn strings_for(lang: Lang) -> &'static Strings {
    match lang {
        Lang::Zh => &ZH,
        Lang::En => &EN,
        Lang::Ja => &JA,
        Lang::Ko => &KO,
    }
}

fn detect_system_lang() -> Lang {
    // Win32 LANGID 低 10 位为主语言 ID：0x04 中文，0x11 日语，0x12 韩语，其余回退英文
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    match lang_id & 0x3FF {
        0x04 => Lang::Zh,
        0x11 => Lang::Ja,
        0x12 => Lang::Ko,
        _ => Lang::En,
    }
}

static ZH: Strings = Strings {
    app_name: "输入指示器",
    tray_tip: "输入指示器 (IME Indicator)",
    menu_settings: "设置",
    menu_auto_switch: "自动切换",
    menu_autostart: "开机自启",
    menu_autostart_admin: "开机自启（管理员）",
    menu_config: "编辑配置",
    menu_restart: "重启程序",
    menu_about: "关于",
    menu_exit: "退出",
    about_title: "关于 输入指示器",
    about_body: "输入指示器 (IME Indicator)\n\n轻量级输入法与大写锁定状态实时提示工具。\n\nGitHub: https://github.com/HaujetZhao/IME-Indicator\n作者：Antigravity & Haujet\n",
    about_version_label: "版本：",
    err_autostart_admin_required: "当前开机自启项由管理员权限创建，请以管理员身份运行本程序后再关闭。",
    err_get_exe_path: "获取程序路径失败",
    err_reg_open: "打开注册表启动项失败",
    err_reg_write: "写入注册表启动项失败",
    err_reg_delete: "删除注册表启动项失败",
    err_task_scheduler: "任务计划程序操作失败",
};

static EN: Strings = Strings {
    app_name: "IME Indicator",
    tray_tip: "IME Indicator",
    menu_settings: "Settings",
    menu_auto_switch: "Auto Switch",
    menu_autostart: "Run at Startup",
    menu_autostart_admin: "Run at Startup (Admin)",
    menu_config: "Edit Config",
    menu_restart: "Restart",
    menu_about: "About",
    menu_exit: "Exit",
    about_title: "About IME Indicator",
    about_body: "IME Indicator\n\nLightweight real-time input language and Caps Lock indicator.\n\nGitHub: https://github.com/HaujetZhao/IME-Indicator\nAuthors: Antigravity & Haujet\n",
    about_version_label: "Version: ",
    err_autostart_admin_required: "The startup task was created with administrator privileges. Please run this app as administrator to disable it.",
    err_get_exe_path: "Failed to get executable path",
    err_reg_open: "Failed to open registry startup key",
    err_reg_write: "Failed to write registry startup value",
    err_reg_delete: "Failed to delete registry startup value",
    err_task_scheduler: "Task Scheduler operation failed",
};

static JA: Strings = Strings {
    app_name: "IME インジケーター",
    tray_tip: "IME インジケーター (IME Indicator)",
    menu_settings: "設定",
    menu_auto_switch: "自動切替",
    menu_autostart: "スタートアップ登録",
    menu_autostart_admin: "スタートアップ登録（管理者）",
    menu_config: "設定を編集",
    menu_restart: "再起動",
    menu_about: "バージョン情報",
    menu_exit: "終了",
    about_title: "IME インジケーターについて",
    about_body: "IME インジケーター (IME Indicator)\n\n軽量な入力言語・CapsLock 状態リアルタイム表示ツール。\n\nGitHub: https://github.com/HaujetZhao/IME-Indicator\n作成者: Antigravity & Haujet\n",
    about_version_label: "バージョン: ",
    err_autostart_admin_required: "スタートアップ登録は管理者権限で作成されています。無効にするには管理者として実行してください。",
    err_get_exe_path: "実行ファイルパスの取得に失敗しました",
    err_reg_open: "レジストリのスタートアップキーを開けませんでした",
    err_reg_write: "レジストリのスタートアップ値の書き込みに失敗しました",
    err_reg_delete: "レジストリのスタートアップ値の削除に失敗しました",
    err_task_scheduler: "タスクスケジューラ操作に失敗しました",
};

static KO: Strings = Strings {
    app_name: "IME 표시기",
    tray_tip: "IME 표시기 (IME Indicator)",
    menu_settings: "설정",
    menu_auto_switch: "자동 전환",
    menu_autostart: "시작 프로그램 등록",
    menu_autostart_admin: "시작 프로그램 등록 (관리자)",
    menu_config: "설정 편집",
    menu_restart: "다시 시작",
    menu_about: "정보",
    menu_exit: "종료",
    about_title: "IME 표시기 정보",
    about_body: "IME 표시기 (IME Indicator)\n\n가벼운 실시간 입력 언어 및 Caps Lock 상태 표시 도구.\n\nGitHub: https://github.com/HaujetZhao/IME-Indicator\n제작자: Antigravity & Haujet\n",
    about_version_label: "버전: ",
    err_autostart_admin_required: "현재 시작 프로그램 항목은 관리자 권한으로 생성되었습니다. 비활성화하려면 관리자 권한으로 실행해 주세요.",
    err_get_exe_path: "실행 파일 경로를 가져오지 못했습니다",
    err_reg_open: "레지스트리 시작 키를 열지 못했습니다",
    err_reg_write: "레지스트리 시작 값을 쓰지 못했습니다",
    err_reg_delete: "레지스트리 시작 값을 삭제하지 못했습니다",
    err_task_scheduler: "작업 스케줄러 작업에 실패했습니다",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_supported_and_resolve_lang() {
        for code in ["auto", "zh", "en", "ja", "ko"] {
            assert!(is_supported_config_lang(code));
        }
        assert!(!is_supported_config_lang("fr"));
        assert_eq!(resolve_lang("zh"), Lang::Zh);
        assert_eq!(resolve_lang("en"), Lang::En);
        assert_eq!(resolve_lang("ja"), Lang::Ja);
        assert_eq!(resolve_lang("ko"), Lang::Ko);
    }
}
