//! 输入指示器 - 零依赖 TOML 解析与配置管理

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use crate::caret_detector::DetectionSource;
use crate::i18n::{is_supported_config_lang, resolve_lang, Lang};
use crate::win_ctx::exe_dir;

pub const POLL_INTERVAL_RANGE: std::ops::RangeInclusive<u64> = 1..=60_000;
pub const SIZE_RANGE: std::ops::RangeInclusive<f32> = 1.0..=512.0;
pub const OFFSET_RANGE: std::ops::RangeInclusive<f32> = -4096.0..=4096.0;
pub const CURSOR_ID_RANGE: std::ops::RangeInclusive<u32> = 1..=0xFFFF;
pub const LOG_LEVELS: &[&str] = &["off", "error", "warn", "info", "debug", "trace"];

// ============================================================================
// 数据结构（按功能域分组，避免零散单字段透传函数）
// ============================================================================

#[derive(Clone, Debug, PartialEq)]
pub struct PollConfig {
    pub state_interval_ms: u64,
    /// caret 位置追踪间隔；VS Code 等走 MSAA COM，是检测线程的开销大头，可放宽
    pub caret_track_interval_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrayConfig {
    pub enable: bool,
    pub language: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaretConfig {
    pub enable: bool,
    pub size: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MouseConfig {
    pub enable: bool,
    pub size: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub target_cursors: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProcessFilter {
    /// 匹配列表（通配符），空 = 不匹配任何程序
    pub r#match: Vec<String>,
    /// 排除列表（通配符），命中则跳过
    pub exclude: Vec<String>,
}

impl ProcessFilter {
    /// 进程名需命中 match 且不命中 exclude
    pub fn allows(&self, exe: &str) -> bool {
        list_allows(exe, &self.r#match, &self.exclude)
    }
}

/// 自动切换方式（`[autoswitch] method`）
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SwitchMethod {
    /// 发送 WM_IME_CONTROL 控制消息
    #[default]
    ImeMessage,
    /// 模拟一次 Shift 按键翻转
    SimulateShift,
    /// 模拟一次 Ctrl+空格 按键翻转
    CtrlSpace,
}

impl SwitchMethod {
    /// 全部变体（设置页展示顺序）；新增变体时必须同步，避免 UI 静默漏项
    pub const ALL: [Self; 3] = [Self::ImeMessage, Self::SimulateShift, Self::CtrlSpace];

    /// 配置值映射；未知值返回 `None`，由解析层回退默认并回写
    pub fn parse(method: &str) -> Option<Self> {
        match method {
            "ime" => Some(Self::ImeMessage),
            "shift" => Some(Self::SimulateShift),
            "ctrl_space" => Some(Self::CtrlSpace),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ImeMessage => "ime",
            Self::SimulateShift => "shift",
            Self::CtrlSpace => "ctrl_space",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AutoswitchConfig {
    /// 启动时开关（运行时由托盘菜单切换）
    pub enable: bool,
    /// 进入输入框时切换的目标："native" 输入法原生语言 / "en" 英文（离开时恒切英文）
    pub enter: String,
    pub method: SwitchMethod,
    pub filter: ProcessFilter,
}

impl AutoswitchConfig {
    pub fn enter_native(&self) -> bool {
        self.enter == "native"
    }

    pub fn allows(&self, exe: &str) -> bool {
        self.filter.allows(exe)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogConfig {
    /// 日志级别：off/error/warn/info/debug/trace，写 exe 同目录 latest.log（off 时不建文件）
    pub level: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub poll: PollConfig,
    pub tray: TrayConfig,
    /// 语言码（小写 ISO 639-1）-> ARGB 颜色；未配置（或设为 off/全透明）即不显示
    pub colors: HashMap<String, u32>,
    /// 光标检测方法及尝试顺序：`"default"` 为全局默认，其余键为小写 exe 文件名覆盖
    pub caret_methods: HashMap<String, Vec<DetectionSource>>,
    pub caret: CaretConfig,
    pub mouse: MouseConfig,
    pub autoswitch: AutoswitchConfig,
    pub ime_comp: ProcessFilter,
    pub log: LogConfig,
}

impl Config {
    pub fn color_for_lang(&self, lang: &str) -> Option<u32> {
        self.colors.get(lang).copied()
    }

    /// 按程序名（exe 文件名，大小写不敏感）返回光标检测方法列表；未命中则回退 `"default"`
    pub fn caret_methods_for(&self, exe: &str) -> &[DetectionSource] {
        self.caret_methods
            .get(exe)
            .or_else(|| self.caret_methods.get(&exe.to_lowercase()))
            .or_else(|| self.caret_methods.get("default"))
            .map_or(&[], Vec::as_slice)
    }
}

impl Default for Config {
    fn default() -> Self {
        let mut colors = HashMap::new();
        colors.insert("caps".to_string(), parse_color_opt("#a0a0a0dd").unwrap());
        colors.insert("en".to_string(), parse_color_opt("#0077ffdd").unwrap());
        colors.insert("zh".to_string(), parse_color_opt("#FF7800dd").unwrap());
        colors.insert("ja".to_string(), parse_color_opt("#E91E63dd").unwrap());
        colors.insert("ko".to_string(), parse_color_opt("#00C48Cdd").unwrap());
        let mut caret_methods = HashMap::new();
        // 实测（2026-09）：gui_info 覆盖记事本，msaa_caret 覆盖 VS Code/Edge；
        // ime_comp（2026-11）纳入 methods 调序，Zed 等自绘应用在 uia_empty_edit 之前注入；
        // uia_empty_edit 空文档兜底（2026-11）：微信空输入框全路死，补控件左上角
        caret_methods.insert(
            "default".to_string(),
            vec![
                DetectionSource::GuiInfo,
                DetectionSource::MsaaCaret,
                DetectionSource::UiaSelection,
                DetectionSource::ImeComp,
                DetectionSource::UiaEmptyEdit,
            ],
        );
        // Word（_WwG）系统插入符懒更新/闪烁且新版 Win11 下会卡死旧坐标，直接走 UIA
        caret_methods.insert(
            "winword.exe".to_string(),
            vec![DetectionSource::UiaSelection, DetectionSource::UiaEmptyEdit],
        );
        Self {
            poll: PollConfig {
                state_interval_ms: 100,
                caret_track_interval_ms: 50,
            },
            tray: TrayConfig {
                enable: true,
                language: "auto".to_string(),
            },
            colors,
            caret_methods,
            caret: CaretConfig {
                enable: true,
                size: 5.0,
                offset_x: 0.0,
                offset_y: 0.0,
            },
            mouse: MouseConfig {
                enable: true,
                size: 5.0,
                offset_x: 0.0,
                offset_y: 3.0,
                target_cursors: vec![32513, 32512],
            },
            autoswitch: AutoswitchConfig {
                enable: true,
                enter: "native".to_string(),
                method: SwitchMethod::ImeMessage,
                filter: ProcessFilter {
                    r#match: vec!["*".to_string()],
                    exclude: Vec::new(),
                },
            },
            ime_comp: ProcessFilter {
                // 注入只对已知受益的程序开（GPUI/Zed / WezTerm 等自绘应用常规检测全灭）
                r#match: vec!["zed.exe".to_string(), "wezterm-gui.exe".to_string()],
                exclude: Vec::new(),
            },
            log: LogConfig {
                level: "off".to_string(),
            },
        }
    }
}

// ============================================================================
// 颜色与解析辅助
// ============================================================================

/// 解析可选颜色：`"off"` / `"none"` / 空值、非有效 6/8 位十六进制或 Alpha 为 00 时返回 `None`
pub fn parse_color_opt(s: &str) -> Option<u32> {
    let clean = s.trim().trim_matches('"');
    if clean.is_empty() || clean.eq_ignore_ascii_case("off") || clean.eq_ignore_ascii_case("none") {
        return None;
    }
    let hex = clean.strip_prefix('#').unwrap_or(clean);
    if !hex.is_ascii()
        || (hex.len() != 6 && hex.len() != 8)
        || !hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let r = u32::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u32::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u32::from_str_radix(&hex[4..6], 16).ok()?;
    let a = if hex.len() == 8 {
        u32::from_str_radix(&hex[6..8], 16).ok()?
    } else {
        0xA0
    };
    if a == 0 {
        None
    } else {
        Some((a << 24) | (r << 16) | (g << 8) | b)
    }
}

/// 将内部 ARGB `(a<<24)|(r<<16)|(g<<8)|b` 转为 `#RRGGBBAA` 十六进制串（与 `parse_color_opt` 互逆）
pub fn format_color(argb: u32) -> String {
    let a = (argb >> 24) & 0xFF;
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
}

/// 格式化浮点配置值：四舍五入保留最多 2 位小数并去掉尾零与 `-0`，杜绝浮点精度尾噪
pub fn format_f32(v: f32) -> String {
    let rounded = (v as f64 * 100.0).round() / 100.0;
    let clean = if rounded == 0.0 { 0.0 } else { rounded };
    let s = format!("{clean:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

// ============================================================================
// 微型 TOML 解析器
// ============================================================================

fn parse_section_header(trimmed: &str) -> Option<String> {
    trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .map(|s| s.trim().to_lowercase())
}

fn is_known_section(sec: &str) -> bool {
    matches!(
        sec,
        "poll"
            | "tray"
            | "colors"
            | "mouse"
            | "caret"
            | "caret_methods"
            | "autoswitch"
            | "ime_comp"
            | "log"
    )
}

trait ConfigNum {
    fn is_valid(&self) -> bool {
        true
    }
}

impl ConfigNum for u64 {}

impl ConfigNum for f32 {
    fn is_valid(&self) -> bool {
        self.is_finite()
    }
}

fn parse_in_range<T>(v: &str, range: std::ops::RangeInclusive<T>, dest: &mut T) -> bool
where
    T: std::str::FromStr + PartialOrd + ConfigNum,
{
    v.parse::<T>().is_ok_and(|n| {
        if n.is_valid() && range.contains(&n) {
            *dest = n;
            true
        } else {
            false
        }
    })
}

fn load_config() -> Config {
    let path = get_config_path();
    if !path.exists() {
        let lang = resolve_lang("auto");
        let _ = fs::write(&path, generate_toml_template(lang));
        return Config::default();
    }
    match fs::read_to_string(&path) {
        Ok(content) => {
            let (config, repaired) = parse_and_repair(&content);
            if let Some(new_content) = repaired {
                let _ = fs::write(&path, new_content);
            }
            config
        }
        Err(_) => Config::default(),
    }
}

struct ParsedToml {
    config: Config,
    sections: HashMap<String, HashMap<String, String>>,
    raw_dyn: HashMap<&'static str, String>,
    has_valid_content: bool,
}

/// 纯解析与字段校验；`keep_raw_dyn` 仅在修复回写路径收集动态字典段原文
fn parse_config_core(content: &str, keep_raw_dyn: bool) -> ParsedToml {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut config = Config::default();
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut raw_lines: HashMap<&'static str, Vec<&str>> = HashMap::new();
    let mut cur_sec = String::new();
    let mut saw_known_section = false;

    for line in content.lines() {
        let t = line.trim();
        if let Some(sec) = parse_section_header(t) {
            if is_known_section(&sec) {
                saw_known_section = true;
            }
            cur_sec = sec;
            continue;
        }
        if keep_raw_dyn {
            if let Some(&dyn_sec) = ["colors", "caret_methods"]
                .iter()
                .find(|&&s| s == cur_sec)
            {
                raw_lines.entry(dyn_sec).or_default().push(line);
            }
        }
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let key = k.trim().trim_matches('"').to_lowercase();
            // 移除行内注释：寻找 " #" (带空格的井号)
            let val = v.split(" #").next().unwrap_or(v).trim().to_string();
            sections.entry(cur_sec.clone()).or_default().insert(key, val);
        }
    }

    let mut raw_dyn: HashMap<&'static str, String> = HashMap::new();
    if keep_raw_dyn {
        for (sec, mut lines) in raw_lines {
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            let joined = lines.join("\n");
            if !joined.is_empty() {
                raw_dyn.insert(sec, joined);
            }
        }
    }

    let mut valid_kv = 0usize;

    if let Some(color_map) = sections.get("colors") {
        config.colors.clear();
        for (k, v) in color_map {
            if let Some(argb) = parse_color_opt(v) {
                config.colors.insert(k.clone(), argb);
                valid_kv += 1;
            }
        }
    }

    if let Some(method_map) = sections.get("caret_methods") {
        let default_fallback = config.caret_methods.remove("default").unwrap();
        config.caret_methods.clear();
        for (k, v) in method_map {
            let list: Vec<DetectionSource> = parse_str_list(v)
                .into_iter()
                .filter_map(|m| DetectionSource::from_name(&m))
                .collect();
            if !list.is_empty() {
                valid_kv += 1;
            }
            // 运行时只按 basename 取覆写；完整路径键收成文件名，避免对不上
            let key = if k == "default" {
                k.clone()
            } else {
                pattern_leaf(k).trim().to_lowercase()
            };
            if key.is_empty() {
                continue;
            }
            if !list.is_empty() || key != "default" {
                config.caret_methods.insert(key, list);
            }
        }
        config
            .caret_methods
            .entry("default".to_string())
            .or_insert(default_fallback);
    }

    // 校验并应用单个键值；若值无效则保留 Config::default()，并从 sections 移除以触发 merge_template 还原默认
    let mut apply = |sec: &str, key: &str, pred: &mut dyn FnMut(&str) -> bool| {
        let Some(val) = sections.get(sec).and_then(|m| m.get(key)) else {
            return;
        };
        if pred(val) {
            valid_kv += 1;
        } else if let Some(m) = sections.get_mut(sec) {
            m.remove(key);
        }
    };

    let parse_bool = |v: &str, dest: &mut bool| -> bool {
        match v {
            "true" => {
                *dest = true;
                true
            }
            "false" => {
                *dest = false;
                true
            }
            _ => false,
        }
    };

    let parse_f32_range = |v: &str, range: std::ops::RangeInclusive<f32>, dest: &mut f32| -> bool {
        v.parse::<f32>().is_ok_and(|n| {
            if n.is_finite() && range.contains(&n) {
                *dest = n;
                true
            } else {
                false
            }
        })
    };

    apply("poll", "state_interval_ms", &mut |v| {
        parse_in_range(v, POLL_INTERVAL_RANGE, &mut config.poll.state_interval_ms)
    });
    apply("caret", "track_interval_ms", &mut |v| {
        parse_in_range(v, POLL_INTERVAL_RANGE, &mut config.poll.caret_track_interval_ms)
    });

    apply("tray", "enable", &mut |v| {
        parse_bool(v, &mut config.tray.enable)
    });
    apply("tray", "language", &mut |v| {
        let s = v.trim_matches('"').to_lowercase();
        if is_supported_config_lang(&s) {
            config.tray.language = s;
            true
        } else {
            false
        }
    });

    apply("caret", "enable", &mut |v| {
        parse_bool(v, &mut config.caret.enable)
    });
    apply("caret", "size", &mut |v| {
        parse_f32_range(v, SIZE_RANGE, &mut config.caret.size)
    });
    apply("caret", "offset_x", &mut |v| {
        parse_f32_range(v, OFFSET_RANGE, &mut config.caret.offset_x)
    });
    apply("caret", "offset_y", &mut |v| {
        parse_f32_range(v, OFFSET_RANGE, &mut config.caret.offset_y)
    });

    apply("mouse", "enable", &mut |v| {
        parse_bool(v, &mut config.mouse.enable)
    });
    apply("mouse", "size", &mut |v| {
        parse_f32_range(v, SIZE_RANGE, &mut config.mouse.size)
    });
    apply("mouse", "offset_x", &mut |v| {
        parse_f32_range(v, OFFSET_RANGE, &mut config.mouse.offset_x)
    });
    apply("mouse", "offset_y", &mut |v| {
        parse_f32_range(v, OFFSET_RANGE, &mut config.mouse.offset_y)
    });
    apply("mouse", "target_cursors", &mut |v| {
        let items: Vec<&str> = v
            .trim_matches(|c| c == '[' || c == ']')
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let parsed: Vec<u32> = items
            .iter()
            .filter_map(|s| s.parse::<u32>().ok().filter(|id| CURSOR_ID_RANGE.contains(id)))
            .collect();
        if parsed.len() == items.len() {
            config.mouse.target_cursors = parsed;
            true
        } else {
            false
        }
    });

    apply("autoswitch", "enable", &mut |v| {
        parse_bool(v, &mut config.autoswitch.enable)
    });
    apply("autoswitch", "enter", &mut |v| {
        let s = v.trim_matches('"').to_lowercase();
        if matches!(s.as_str(), "native" | "en") {
            config.autoswitch.enter = s;
            true
        } else {
            false
        }
    });
    apply("autoswitch", "method", &mut |v| {
        let s = v.trim_matches('"').to_lowercase();
        if let Some(method) = SwitchMethod::parse(&s) {
            config.autoswitch.method = method;
            true
        } else {
            false
        }
    });
    apply("log", "level", &mut |v| {
        let s = v.trim_matches('"').to_lowercase();
        if LOG_LEVELS.contains(&s.as_str()) {
            config.log.level = s;
            true
        } else {
            false
        }
    });

    for (sec, key, dest) in [
        ("autoswitch", "match", &mut config.autoswitch.filter.r#match),
        ("autoswitch", "exclude", &mut config.autoswitch.filter.exclude),
        ("ime_comp", "match", &mut config.ime_comp.r#match),
        ("ime_comp", "exclude", &mut config.ime_comp.exclude),
    ] {
        if let Some(v) = sections.get(sec).and_then(|m| m.get(key)) {
            *dest = parse_str_list(v);
            valid_kv += 1;
        }
    }

    ParsedToml {
        config,
        sections,
        raw_dyn,
        has_valid_content: saw_known_section || valid_kv > 0,
    }
}

/// 纯解析配置文本（跳过模板合并）；若无任何有效 `[section]` 且无合法键值则返回 `None`
fn parse_config(content: &str) -> Option<Config> {
    let parsed = parse_config_core(content, false);
    parsed.has_valid_content.then_some(parsed.config)
}

/// 解析配置文本并校验各字段有效性；存在缺项或无效项时返回修复后的文件内容（无效项还原为默认）
fn parse_and_repair(content: &str) -> (Config, Option<String>) {
    let parsed = parse_config_core(content, true);
    let lang = resolve_lang(&parsed.config.tray.language);
    let (merged, missing) = merge_template(&parsed.sections, &parsed.raw_dyn, lang);
    (parsed.config, (missing > 0).then_some(merged))
}

pub(crate) fn get_config_path() -> PathBuf {
    exe_dir().join("config.toml")
}

/// 解析 `["a", "b"]` 形式的字符串列表字段（各名单段通用）
fn parse_str_list(v: &str) -> Vec<String> {
    v.trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .filter_map(|s| {
            let s = s.trim().trim_matches('"').trim();
            let leaf = pattern_leaf(s).trim();
            (!leaf.is_empty()).then(|| leaf.to_lowercase())
        })
        .collect()
}

fn generate_toml_template(lang: Lang) -> &'static str {
    match lang {
        Lang::Zh => include_str!("../assets/config.zh.toml"),
        Lang::En => include_str!("../assets/config.en.toml"),
        Lang::Ja => include_str!("../assets/config.ja.toml"),
        Lang::Ko => include_str!("../assets/config.ko.toml"),
    }
}

enum DynSectionRender<'a> {
    /// 原样透传用户段文本（跳过模板内本段所有后续行）
    Verbatim(&'a str),
    /// 保留模板开头 `#` 注释行，并在首个键值处替换为生成文本
    WithTemplateComments(String),
}

/// 统一模板骨架渲染器：按语言模板逐行遍历，替换固定键值并保留行内注释，按策略处理动态段
fn render_template<'a>(
    lang: Lang,
    mut dyn_section: impl FnMut(&str) -> Option<DynSectionRender<'a>>,
    mut fixed_value: impl FnMut(&str, &str) -> Option<String>,
) -> (String, usize) {
    let mut out = String::new();
    let mut missing = 0usize;
    let mut cur_sec = String::new();
    let mut dyn_mode: Option<DynSectionRender<'a>> = None;
    let mut dyn_done = false;

    for line in generate_toml_template(lang).lines() {
        let t = line.trim();
        if let Some(sec) = parse_section_header(t) {
            cur_sec = sec;
            dyn_mode = dyn_section(&cur_sec);
            dyn_done = false;
            out.push_str(line);
            out.push('\n');
            if let Some(DynSectionRender::Verbatim(raw)) = dyn_mode {
                out.push_str(raw);
                out.push_str("\n\n");
                dyn_done = true;
            }
            continue;
        }

        if let Some(ref mode) = dyn_mode {
            if dyn_done {
                continue;
            }
            if let DynSectionRender::WithTemplateComments(body) = mode {
                if t.starts_with('#') {
                    out.push_str(line);
                    out.push('\n');
                } else {
                    out.push_str(body);
                    out.push('\n');
                    dyn_done = true;
                }
            }
            continue;
        }

        if !t.starts_with('#') {
            if let Some((k, orig_rhs)) = t.split_once('=') {
                let key = k.trim().to_lowercase();
                match fixed_value(&cur_sec, &key) {
                    Some(val) => {
                        if let Some((_, comment)) = orig_rhs.split_once(" #") {
                            out.push_str(&format!("{} = {}  #{}\n", k.trim(), val, comment));
                        } else {
                            out.push_str(&format!("{} = {}\n", k.trim(), val));
                        }
                        continue;
                    }
                    None => missing += 1,
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    (out, missing)
}

/// 以模板为骨架合并用户配置：模板里每个键，用户文件有值就用用户的，没有就保留模板默认行。
/// `[colors]` 与 `[caret_methods]` 为动态字典段：只要用户文件已存在非空段，就原样保留该段内容
/// （含注释与自定义键），不自动补全被用户注释掉的键；仅完全缺失时写入模板默认块。
/// 返回（合并后的文件内容，缺失键数）。其余段模板之外的旧键会被丢弃。
fn merge_template(
    sections: &HashMap<String, HashMap<String, String>>,
    raw_dyn: &HashMap<&'static str, String>,
    lang: Lang,
) -> (String, usize) {
    render_template(
        lang,
        |sec| raw_dyn.get(sec).map(|raw| DynSectionRender::Verbatim(raw.as_str())),
        |sec, key| sections.get(sec).and_then(|m| m.get(key)).cloned(),
    )
}

// ============================================================================
// TOML 序列化（与模板注释风格一致，供设置窗口写盘与预览）
// ============================================================================

fn quote_toml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn format_toml_list(items: impl IntoIterator<Item = String>) -> String {
    let inner = items.into_iter().collect::<Vec<_>>().join(", ");
    format!("[{inner}]")
}

fn serialize_fixed_value(sec: &str, key: &str, cfg: &Config) -> Option<String> {
    match (sec, key) {
        ("poll", "state_interval_ms") => Some(cfg.poll.state_interval_ms.to_string()),
        ("tray", "enable") => Some(cfg.tray.enable.to_string()),
        ("tray", "language") => Some(quote_toml_str(&cfg.tray.language)),
        ("mouse", "enable") => Some(cfg.mouse.enable.to_string()),
        ("mouse", "size") => Some(format_f32(cfg.mouse.size)),
        ("mouse", "offset_x") => Some(format_f32(cfg.mouse.offset_x)),
        ("mouse", "offset_y") => Some(format_f32(cfg.mouse.offset_y)),
        ("mouse", "target_cursors") => {
            Some(format_toml_list(cfg.mouse.target_cursors.iter().map(u32::to_string)))
        }
        ("caret", "enable") => Some(cfg.caret.enable.to_string()),
        ("caret", "size") => Some(format_f32(cfg.caret.size)),
        ("caret", "offset_x") => Some(format_f32(cfg.caret.offset_x)),
        ("caret", "offset_y") => Some(format_f32(cfg.caret.offset_y)),
        ("caret", "track_interval_ms") => Some(cfg.poll.caret_track_interval_ms.to_string()),
        ("autoswitch", "enable") => Some(cfg.autoswitch.enable.to_string()),
        ("autoswitch", "enter") => Some(quote_toml_str(&cfg.autoswitch.enter)),
        ("autoswitch", "method") => Some(quote_toml_str(cfg.autoswitch.method.as_str())),
        ("autoswitch", "match") => {
            Some(format_toml_list(cfg.autoswitch.filter.r#match.iter().map(|s| quote_toml_str(s))))
        }
        ("autoswitch", "exclude") => {
            Some(format_toml_list(cfg.autoswitch.filter.exclude.iter().map(|s| quote_toml_str(s))))
        }
        ("ime_comp", "match") => {
            Some(format_toml_list(cfg.ime_comp.r#match.iter().map(|s| quote_toml_str(s))))
        }
        ("ime_comp", "exclude") => {
            Some(format_toml_list(cfg.ime_comp.exclude.iter().map(|s| quote_toml_str(s))))
        }
        ("log", "level") => Some(quote_toml_str(&cfg.log.level)),
        _ => None,
    }
}

fn format_colors_section(cfg: &Config) -> String {
    const FIXED_ORDER: &[&str] = &["caps", "en", "zh", "ja", "ko"];
    let mut out = String::new();
    for &key in FIXED_ORDER {
        if let Some(&argb) = cfg.colors.get(key) {
            out.push_str(&format!("{key} = \"{}\"\n", format_color(argb)));
        }
    }
    let mut extras: Vec<(&String, &u32)> = cfg
        .colors
        .iter()
        .filter(|(k, _)| !FIXED_ORDER.contains(&k.as_str()))
        .collect();
    extras.sort_by(|a, b| a.0.cmp(b.0));
    for (key, &argb) in extras {
        out.push_str(&format!("{key} = \"{}\"\n", format_color(argb)));
    }
    out
}

fn format_caret_methods_section(cfg: &Config) -> String {
    let mut out = String::new();
    let format_methods = |methods: &[DetectionSource]| {
        format_toml_list(methods.iter().map(|m| quote_toml_str(m.as_str())))
    };
    if let Some(default_methods) = cfg.caret_methods.get("default") {
        out.push_str(&format!("default = {}\n", format_methods(default_methods)));
    }
    let mut extras: Vec<(&String, &Vec<DetectionSource>)> = cfg
        .caret_methods
        .iter()
        .filter(|(k, _)| k.as_str() != "default")
        .collect();
    extras.sort_by(|a, b| a.0.cmp(b.0));
    for (exe, methods) in extras {
        out.push_str(&format!("{} = {}\n", quote_toml_str(exe), format_methods(methods)));
    }
    out
}

/// 复用当前语言模板注释风格将 `Config` 序列化为完整 TOML 文本
pub fn serialize_config(cfg: &Config) -> String {
    let lang = resolve_lang(&cfg.tray.language);
    render_template(
        lang,
        |sec| match sec {
            "colors" => Some(DynSectionRender::WithTemplateComments(format_colors_section(cfg))),
            "caret_methods" => Some(DynSectionRender::WithTemplateComments(
                format_caret_methods_section(cfg),
            )),
            _ => None,
        },
        |sec, key| serialize_fixed_value(sec, key, cfg),
    )
    .0
}

// ============================================================================
// 全局读写与热更新配置入口
// ============================================================================

static CONFIG: OnceLock<RwLock<Arc<Config>>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// 配置内存提交结果（包含变更前后的快照及是否发生实质变化）
pub struct ConfigCommit {
    pub prev: Arc<Config>,
    pub current: Arc<Config>,
    pub changed: bool,
}

fn config_store() -> &'static RwLock<Arc<Config>> {
    CONFIG.get_or_init(|| RwLock::new(Arc::new(load_config())))
}

fn commit_memory(cfg: Config) -> ConfigCommit {
    let mut guard = config_store().write().unwrap_or_else(|e| e.into_inner());
    let prev = guard.clone();
    if *prev == cfg {
        return ConfigCommit {
            prev: prev.clone(),
            current: prev,
            changed: false,
        };
    }
    let current = Arc::new(cfg);
    *guard = current.clone();
    // 在写锁临界区内递增版本号，保证内存快照与变更代数顺序一致
    GENERATION.fetch_add(1, Ordering::Release);
    ConfigCommit {
        prev,
        current,
        changed: true,
    }
}

/// 获取当前内存配置快照
pub fn get() -> Arc<Config> {
    config_store().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 获取配置变更代数（每次实质热更新或落盘保存递增）
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// 序列化写入磁盘并同步刷新内存快照与版本号
pub fn save_config(cfg: &Config) -> std::io::Result<ConfigCommit> {
    let content = serialize_config(cfg);
    fs::write(get_config_path(), content)?;
    Ok(commit_memory(cfg.clone()))
}

/// 解析预览 TOML 文本并仅刷新内存快照与版本号，不写盘；无效输入返回 `None`
pub fn apply_preview_toml(content: &str) -> Option<ConfigCommit> {
    let cfg = parse_config(content)?;
    Some(commit_memory(cfg))
}

/// 从磁盘重新加载并修复配置，刷新内存快照与版本号
pub fn reload_from_disk() -> ConfigCommit {
    commit_memory(load_config())
}

/// 名单规则只比对进程文件名；若写成完整路径则取最后一段
pub fn pattern_leaf(pattern: &str) -> &str {
    pattern.rsplit(['\\', '/']).next().unwrap_or(pattern)
}

/// 通配符匹配：* 任意段，? 单字符，大小写不敏感（双指针线性回溯，支持 Unicode）
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut match_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            match_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// 按程序名过滤：需命中 match（空列表 = 不匹配任何程序）且不命中 exclude。
/// 列表元素恒为 basename：解析（`parse_str_list` / methods 键）与 GUI 录入
/// （`normalize_rule`）两处入口已做 `pattern_leaf` 归一，消费点不再重复。
pub fn list_allows(exe: &str, match_list: &[String], exclude_list: &[String]) -> bool {
    !exclude_list.iter().any(|p| glob_match(p, exe))
        && match_list.iter().any(|p| glob_match(p, exe))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_merge_template() {
        let mut user = HashMap::new();
        let mut poll = HashMap::new();
        poll.insert("state_interval_ms".to_string(), "200".to_string());
        user.insert("poll".to_string(), poll);
        let (merged, missing) = merge_template(&user, &HashMap::new(), Lang::Zh);
        assert_eq!(missing, 27);
        assert!(merged.contains("state_interval_ms = 200"));
        assert!(merged.contains("caps = \"#a0a0a0dd\""));
        assert!(merged.contains("en = \"#0077ffdd\""));
        assert!(merged.contains("zh = \"#FF7800dd\""));
        assert!(merged.contains("ja = \"#E91E63dd\""));
        assert!(merged.contains("ko = \"#00C48Cdd\""));
        assert!(merged.contains("track_interval_ms = 50"));
        assert!(!merged.contains("track_interval_ms = 10"));
        assert!(merged.contains("target_cursors = [32513, 32512]"));
        assert!(merged.contains("match = [\"zed.exe\", \"wezterm-gui.exe\"]"));
        let default_line = merged.lines().find(|l| l.starts_with("default =")).unwrap();
        assert!(default_line.contains("ime_comp"));
        assert!(default_line.find("ime_comp").unwrap() < default_line.find("uia_empty_edit").unwrap());
        assert!(merged.contains("\"winword.exe\" = [\"uia_selection\", \"uia_empty_edit\"]"));
        let p_mouse = merged.find("[mouse]").unwrap();
        let p_caret = merged.find("[caret]").unwrap();
        let p_methods = merged.find("[caret_methods]").unwrap();
        assert!(p_mouse < p_caret && p_caret < p_methods);
    }

    #[test]
    fn test_colors_section_preserve_comments_and_custom() {
        let mut raw_dyn = HashMap::new();
        raw_dyn.insert(
            "colors",
            "zh = \"#FF7800dd\"\n# en = \"#0077ffdd\"\nfr = \"#336699dd\"".to_string(),
        );
        let user = HashMap::new();
        let (merged, missing) = merge_template(&user, &raw_dyn, Lang::Zh);
        assert_eq!(missing, 23);
        assert!(merged.contains("# en = \"#0077ffdd\""));
        assert!(merged.contains("fr = \"#336699dd\""));
        assert!(!merged.contains("\nen = \"#0077ffdd\""));
    }

    #[test]
    fn test_caret_methods_section_and_fallback() {
        let toml = "[caret_methods]\ndefault = [\"unknown\"]\n\"WINWORD.EXE\" = [\"uia_selection\"]\n\"foo.exe\" = []\n";
        let (cfg, _) = parse_and_repair(toml);
        assert_eq!(
            cfg.caret_methods.get("default"),
            Config::default().caret_methods.get("default")
        );
        assert_eq!(
            cfg.caret_methods.get("winword.exe").unwrap(),
            &vec![DetectionSource::UiaSelection]
        );
        assert!(cfg.caret_methods.get("foo.exe").unwrap().is_empty());
    }

    #[test]
    fn test_invalid_values_reverted_to_default() {
        let bad = "[tray]\nlanguage = \"fr\"\n[autoswitch]\nenter = \"cn\"\nmethod = \"foo\"\n[caret]\nsize = 0\noffset_x = nan\noffset_y = inf\n[log]\nlevel = \"verbose\"\n";
        let (cfg, repaired) = parse_and_repair(bad);
        assert_eq!(cfg.tray.language, "auto");
        assert_eq!(cfg.autoswitch.enter, "native");
        assert_eq!(cfg.autoswitch.method, SwitchMethod::ImeMessage);
        assert_eq!(cfg.caret.size, 5.0);
        assert_eq!(cfg.caret.offset_x, 0.0);
        assert_eq!(cfg.caret.offset_y, 0.0);
        assert_eq!(cfg.caret_methods, Config::default().caret_methods);
        assert_eq!(cfg.log.level, "off");
        let fixed = repaired.expect("无效项应触发修复回写");
        assert!(fixed.contains("language = \"auto\""));
        assert!(fixed.contains("enter = \"native\""));
        assert!(fixed.contains("method = \"ime\""));
        assert!(fixed.contains("size = 5"));
        assert!(fixed.contains("level = \"off\""));
    }

    #[test]
    fn test_switch_method_parse_roundtrip() {
        for method in [
            SwitchMethod::ImeMessage,
            SwitchMethod::SimulateShift,
            SwitchMethod::CtrlSpace,
        ] {
            assert_eq!(SwitchMethod::parse(method.as_str()), Some(method));
        }
        assert_eq!(SwitchMethod::parse("shift "), None);
        assert_eq!(SwitchMethod::parse("foo"), None);
    }

    #[test]
    fn test_subpixel_size_and_offset() {
        let content = "[caret]\nsize = 6.5\noffset_x = -1.25\noffset_y = 0.75\n";
        let (cfg, _) = parse_and_repair(content);
        assert_eq!(cfg.caret.size, 6.5);
        assert_eq!(cfg.caret.offset_x, -1.25);
        assert_eq!(cfg.caret.offset_y, 0.75);
    }

    #[test]
    fn test_all_language_templates_parse_cleanly() {
        for lang in [Lang::Zh, Lang::En, Lang::Ja, Lang::Ko] {
            let tpl = generate_toml_template(lang);
            let (_cfg, repaired) = parse_and_repair(tpl);
            assert!(repaired.is_none(), "模板 {:?} 不应有缺失或无效键", lang);
        }
    }

    #[test]
    fn test_parse_color_opt() {
        assert_eq!(parse_color_opt("\"#FF7800dd\""), Some(0xDDFF7800));
        assert_eq!(parse_color_opt("\"off\""), None);
        assert_eq!(parse_color_opt("OFF"), None);
        assert_eq!(parse_color_opt("\"#00000000\""), None);
        assert_eq!(parse_color_opt("\"橙色\""), None);
        assert_eq!(parse_color_opt("\"red\""), None);
    }

    #[test]
    fn test_format_color_roundtrip() {
        for hex in ["#a0a0a0dd", "#0077ffdd", "#ff7800dd", "#12345601", "#abcdefFF"] {
            let argb = parse_color_opt(hex).unwrap();
            let formatted = format_color(argb);
            assert_eq!(parse_color_opt(&formatted), Some(argb));
            assert_eq!(formatted, hex.to_lowercase());
        }
    }

    #[test]
    fn test_serialize_config_roundtrip() {
        let mut cfg = Config::default();
        cfg.poll.state_interval_ms = 150;
        cfg.poll.caret_track_interval_ms = 80;
        cfg.tray.enable = false;
        cfg.tray.language = "ja".to_string();
        cfg.colors.insert("fr".to_string(), 0xCC8B5CF6);
        cfg.colors.remove("ko");
        cfg.caret.enable = false;
        cfg.caret.size = 8.5;
        cfg.caret.offset_x = -4.25;
        cfg.caret.offset_y = 6.0;
        cfg.mouse.enable = false;
        cfg.mouse.size = 10.5;
        cfg.mouse.offset_x = 3.2;
        cfg.mouse.offset_y = -2.5;
        cfg.mouse.target_cursors = vec![32513];
        cfg.caret_methods.insert(
            "code.exe".to_string(),
            vec![DetectionSource::MsaaCaret, DetectionSource::GuiInfo],
        );
        cfg.autoswitch.enable = false;
        cfg.autoswitch.enter = "en".to_string();
        cfg.autoswitch.method = SwitchMethod::SimulateShift;
        cfg.autoswitch.filter.r#match = vec!["notepad.exe".to_string(), "code.exe".to_string()];
        cfg.autoswitch.filter.exclude = vec!["zed.exe".to_string()];
        cfg.ime_comp.r#match = vec!["zed.exe".to_string(), "wezterm-gui.exe".to_string()];
        cfg.ime_comp.exclude = vec!["demo.exe".to_string()];
        cfg.log.level = "debug".to_string();

        let toml = serialize_config(&cfg);
        let (parsed, repaired) = parse_and_repair(&toml);
        assert!(repaired.is_none(), "序列化结果不应触发缺项修复：{repaired:?}");
        assert_eq!(parsed, cfg);

        // 校验 [colors] 与 [caret_methods] 排序约定
        let colors_block = toml.split("[colors]").nth(1).unwrap().split("[mouse]").next().unwrap();
        let color_keys: Vec<&str> = colors_block
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.trim().starts_with('#'))
            .map(|l| l.split('=').next().unwrap().trim())
            .collect();
        assert_eq!(color_keys, vec!["caps", "en", "zh", "ja", "fr"]);

        let methods_block = toml
            .split("[caret_methods]")
            .nth(1)
            .unwrap()
            .split("[autoswitch]")
            .next()
            .unwrap();
        let method_keys: Vec<&str> = methods_block
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.trim().starts_with('#'))
            .map(|l| l.split('=').next().unwrap().trim())
            .collect();
        assert_eq!(method_keys, vec!["default", "\"code.exe\"", "\"winword.exe\""]);

        for lang_code in ["zh", "en", "ja", "ko"] {
            let mut lcfg = Config::default();
            lcfg.tray.language = lang_code.to_string();
            let text = serialize_config(&lcfg);
            let (p, rep) = parse_and_repair(&text);
            assert!(rep.is_none(), "{lang_code} 模板序列化往返不应触发修复");
            assert_eq!(p, lcfg);
        }
    }

    #[test]
    fn test_legacy_mouse_track_interval_is_ignored_and_dropped() {
        // 旧配置残留 [mouse] track_interval_ms 应被安全忽略，修复回写后不再出现
        let legacy = "[mouse]\ntrack_interval_ms = 10\n";
        let (cfg, repaired) = parse_and_repair(legacy);
        assert_eq!(cfg, Config::default());
        let fixed = repaired.expect("缺失其他模板键应触发回写");
        assert!(!fixed.contains("track_interval_ms = 10"));
        assert!(fixed.contains("track_interval_ms = 50"));
    }

    #[test]
    fn test_glob_and_list_allows() {
        assert!(glob_match("*.exe", "photoshop.exe"));
        assert!(glob_match("windows*.exe", "WindowsTerminal.exe"));
        assert!(!glob_match("*.exe", "photoshop"));
        assert!(glob_match("notepad.ex?", "notepad.exe"));
        assert!(glob_match("测试?.exe", "测试A.exe"));

        let m = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(!list_allows("anything.exe", &[], &[]));
        assert!(list_allows("anything.exe", &m(&["*"]), &[]));
        assert!(list_allows("notepad.exe", &m(&["*.exe"]), &[]));
        assert!(!list_allows("chrome.exe", &m(&["notepad.exe"]), &[]));
        assert!(!list_allows("photoshop.exe", &m(&["*.exe"]), &m(&["photo*"])));
        // 完整路径在入口归一成 basename（解析与 GUI 录入两处负责），消费点只比 basename
        assert_eq!(pattern_leaf(r"D:\Program Files\WezTerm\wezterm-gui.exe"), "wezterm-gui.exe");
        assert_eq!(
            parse_str_list(r#"["zed.exe", "D:\\Apps\\WezTerm\\wezterm-gui.exe"]"#),
            vec!["zed.exe".to_string(), "wezterm-gui.exe".to_string()]
        );
    }

    #[test]
    fn test_parse_config_rejects_empty_and_garbage() {
        assert!(parse_config("").is_none());
        assert!(parse_config("   \n# only comment\n").is_none());
        assert!(parse_config("random garbage text").is_none());
        assert!(parse_config("[unknown_section]\nfoo = 1").is_none());
        assert!(parse_config("state_interval_ms = 200").is_none());

        let valid = parse_config("[poll]\nstate_interval_ms = 250\n").unwrap();
        assert_eq!(valid.poll.state_interval_ms, 250);
        assert!(parse_config("[colors]\n").is_some());
    }

    #[test]
    fn test_merge_template_preserves_inline_comments() {
        let mut user = HashMap::new();
        let mut tray = HashMap::new();
        tray.insert("language".to_string(), "\"en\"".to_string());
        user.insert("tray".to_string(), tray);

        let (merged, _) = merge_template(&user, &HashMap::new(), Lang::Zh);
        let lang_line = merged.lines().find(|l| l.starts_with("language =")).unwrap();
        assert!(lang_line.starts_with("language = \"en\""));
        assert!(lang_line.contains('#'));
    }

    #[test]
    fn test_format_f32() {
        assert_eq!(format_f32(5.0), "5");
        assert_eq!(format_f32(5.50), "5.5");
        assert_eq!(format_f32(1.25), "1.25");
        assert_eq!(format_f32(-0.0), "0");
        assert_eq!(format_f32(-0.004), "0");
        assert_eq!(format_f32(1.20000005), "1.2");
        assert_eq!(format_f32(-12.345), "-12.35");
    }

    #[test]
    fn test_float_parse_and_serialize() {
        let toml = "[caret]\nsize = 5.5\noffset_x = -1.25\noffset_y = 0.5\n[mouse]\nsize = 1.0\noffset_x = -4096.0\noffset_y = 4096.0\n";
        let (cfg, repaired) = parse_and_repair(toml);
        assert_eq!(cfg.caret.size, 5.5);
        assert_eq!(cfg.caret.offset_x, -1.25);
        assert_eq!(cfg.caret.offset_y, 0.5);
        assert_eq!(cfg.mouse.size, 1.0);
        assert_eq!(cfg.mouse.offset_x, -4096.0);
        assert_eq!(cfg.mouse.offset_y, 4096.0);
        assert!(repaired.is_some());

        let out = serialize_config(&cfg);
        assert!(out.contains("size = 5.5"));
        assert!(out.contains("offset_x = -1.25"));
        assert!(out.contains("offset_y = 0.5"));
        assert!(out.contains("offset_x = -4096"));
        assert!(out.contains("offset_y = 4096"));
        assert!(!out.contains("1.20000005"));

        // 超界与非有限值均应回退默认
        let invalid = "[caret]\nsize = 0.9\noffset_x = -4096.5\noffset_y = -inf\n[mouse]\nsize = 512.1\noffset_x = 4096.1\noffset_y = NaN\n";
        let (reverted, _) = parse_and_repair(invalid);
        assert_eq!(reverted.caret, Config::default().caret);
        assert_eq!(reverted.mouse, Config::default().mouse);
    }
}
