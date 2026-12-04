//! 设置窗口四语（中 / 英 / 日 / 韩）短词文案表（遵循零冗余说明约束）

use crate::i18n::{current, Lang};

pub struct GuiStrings {
    pub window_title: &'static str,

    // 侧边栏导航（兼作占位页标题）
    pub nav_indicator: &'static str,
    pub nav_autoswitch: &'static str,
    pub nav_detection: &'static str,
    pub nav_system: &'static str,

    // 同步状态与操作
    pub status_saved: &'static str,
    pub status_previewing: &'static str,
    pub action_revert: &'static str,
    pub action_add: &'static str,
    pub action_remove: &'static str,

    // 双路预览与指示器参数卡片
    pub card_caret: &'static str,
    pub card_mouse: &'static str,
    pub field_size: &'static str,
    pub field_offset_x: &'static str,
    pub field_offset_y: &'static str,

    // 触发光标胶囊与预设短名
    pub field_target_cursors: &'static str,
    pub cursor_ibeam: &'static str,
    pub cursor_arrow: &'static str,
    pub cursor_hand: &'static str,
    pub cursor_cross: &'static str,
    pub add_cursor_placeholder: &'static str,

    // 状态颜色卡片与预设短名
    pub card_colors: &'static str,
    pub add_lang_placeholder: &'static str,
    pub lang_caps: &'static str,
    pub lang_en: &'static str,
    pub lang_zh: &'static str,
    pub lang_ja: &'static str,
    pub lang_ko: &'static str,
}

/// 获取当前全局语言对应的 GUI 文案表
pub fn strings() -> &'static GuiStrings {
    strings_for(current())
}

/// 按指定语言获取 GUI 文案表
pub fn strings_for(lang: Lang) -> &'static GuiStrings {
    match lang {
        Lang::Zh => &ZH,
        Lang::En => &EN,
        Lang::Ja => &JA,
        Lang::Ko => &KO,
    }
}

/// 返回内置语言码对应的本地化短名（用于提示或标签）
pub fn preset_lang_name(s: &GuiStrings, code: &str) -> Option<&'static str> {
    match code {
        "caps" => Some(s.lang_caps),
        "en" => Some(s.lang_en),
        "zh" => Some(s.lang_zh),
        "ja" => Some(s.lang_ja),
        "ko" => Some(s.lang_ko),
        _ => None,
    }
}

static ZH: GuiStrings = GuiStrings {
    window_title: "输入指示器 — 设置",
    nav_indicator: "指示器",
    nav_autoswitch: "自动切换",
    nav_detection: "光标探测",
    nav_system: "系统",
    status_saved: "已保存",
    status_previewing: "预览中",
    action_revert: "还原",
    action_add: "添加",
    action_remove: "移除",
    card_caret: "文本光标",
    card_mouse: "鼠标指针",
    field_size: "大小",
    field_offset_x: "X 偏移",
    field_offset_y: "Y 偏移",
    field_target_cursors: "触发光标",
    cursor_ibeam: "工字",
    cursor_arrow: "箭头",
    cursor_hand: "手型",
    cursor_cross: "十字",
    add_cursor_placeholder: "光标 ID",
    card_colors: "状态颜色",
    add_lang_placeholder: "语言码",
    lang_caps: "大写锁定",
    lang_en: "英文",
    lang_zh: "中文",
    lang_ja: "日文",
    lang_ko: "韩文",
};

static EN: GuiStrings = GuiStrings {
    window_title: "IME Indicator — Settings",
    nav_indicator: "Indicator",
    nav_autoswitch: "Auto Switch",
    nav_detection: "Detection",
    nav_system: "System",
    status_saved: "Saved",
    status_previewing: "Previewing",
    action_revert: "Revert",
    action_add: "Add",
    action_remove: "Remove",
    card_caret: "Caret",
    card_mouse: "Mouse",
    field_size: "Size",
    field_offset_x: "Offset X",
    field_offset_y: "Offset Y",
    field_target_cursors: "Cursors",
    cursor_ibeam: "I-Beam",
    cursor_arrow: "Arrow",
    cursor_hand: "Hand",
    cursor_cross: "Cross",
    add_cursor_placeholder: "Cursor ID",
    card_colors: "Colors",
    add_lang_placeholder: "Lang code",
    lang_caps: "Caps Lock",
    lang_en: "English",
    lang_zh: "Chinese",
    lang_ja: "Japanese",
    lang_ko: "Korean",
};

static JA: GuiStrings = GuiStrings {
    window_title: "IME インジケーター — 設定",
    nav_indicator: "インジケーター",
    nav_autoswitch: "自動切替",
    nav_detection: "カーソル検出",
    nav_system: "システム",
    status_saved: "保存済み",
    status_previewing: "プレビュー中",
    action_revert: "元に戻す",
    action_add: "追加",
    action_remove: "削除",
    card_caret: "テキストカーソル",
    card_mouse: "マウスポインター",
    field_size: "サイズ",
    field_offset_x: "X オフセット",
    field_offset_y: "Y オフセット",
    field_target_cursors: "対象カーソル",
    cursor_ibeam: "I ビーム",
    cursor_arrow: "矢印",
    cursor_hand: "指先",
    cursor_cross: "十字",
    add_cursor_placeholder: "カーソル ID",
    card_colors: "状態カラー",
    add_lang_placeholder: "言語コード",
    lang_caps: "Caps Lock",
    lang_en: "英語",
    lang_zh: "中国語",
    lang_ja: "日本語",
    lang_ko: "韓国語",
};

static KO: GuiStrings = GuiStrings {
    window_title: "IME 표시기 — 설정",
    nav_indicator: "표시기",
    nav_autoswitch: "자동 전환",
    nav_detection: "커서 감지",
    nav_system: "시스템",
    status_saved: "저장됨",
    status_previewing: "미리보기",
    action_revert: "되돌리기",
    action_add: "추가",
    action_remove: "제거",
    card_caret: "텍스트 커서",
    card_mouse: "마우스 포인터",
    field_size: "크기",
    field_offset_x: "X 오프셋",
    field_offset_y: "Y 오프셋",
    field_target_cursors: "대상 커서",
    cursor_ibeam: "I-빔",
    cursor_arrow: "화살표",
    cursor_hand: "손",
    cursor_cross: "십자",
    add_cursor_placeholder: "커서 ID",
    card_colors: "상태 색상",
    add_lang_placeholder: "언어 코드",
    lang_caps: "Caps Lock",
    lang_en: "영어",
    lang_zh: "중국어",
    lang_ja: "일본어",
    lang_ko: "한국어",
};
