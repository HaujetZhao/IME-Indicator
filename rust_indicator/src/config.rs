//! 输入指示器 - 零依赖 TOML 解析
//! 追求极致代码简洁度与二进制体积

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

// ============================================================================
// 数据结构 (扁平化，删除冗余嵌套)
// ============================================================================

pub struct Config {
    pub poll_state_interval_ms: u64,
    pub poll_mouse_track_interval_ms: u64,
    /// caret 位置追踪间隔；VS Code 等走 MSAA COM，是检测线程的开销大头，可放宽
    pub poll_caret_track_interval_ms: u64,

    pub tray_enable: bool,

    /// 语言码（小写 ISO 639-1）-> ARGB 颜色；未配置（或设为 off/全透明）即不显示
    pub colors: HashMap<String, u32>,

    /// 光标检测方法及尝试顺序：`"default"` 为全局默认，其余键为小写 exe 文件名覆盖
    pub caret_methods: HashMap<String, Vec<String>>,

    pub caret_enable: bool,
    pub caret_size: i32,
    pub caret_offset_x: i32,
    pub caret_offset_y: i32,

    pub mouse_enable: bool,
    pub mouse_size: i32,
    pub mouse_offset_x: i32,
    pub mouse_offset_y: i32,
    pub mouse_target_cursors: Vec<u32>,

    /// 自动切换：启动时开关（运行时由托盘菜单切换）
    pub autoswitch_enable: bool,
    /// 进入输入框时切换的目标："native" 输入法原生语言 / "en" 英文（离开时恒切英文）
    pub autoswitch_enter: String,
    /// 匹配列表（通配符），空 = 不匹配任何程序
    pub autoswitch_match: Vec<String>,
    /// 排除列表（通配符），命中则该程序不自动切换
    pub autoswitch_exclude: Vec<String>,

    /// ime_comp 注入通道：匹配列表（通配符），空 = 不注入任何程序
    pub ime_comp_match: Vec<String>,
    /// ime_comp 注入通道：排除列表（通配符），命中则不注入
    pub ime_comp_exclude: Vec<String>,

    /// 日志级别：off/error/warn/info/debug/trace，写 exe 同目录 latest.log（off 时不建文件）
    pub log_level: String,
}

impl Default for Config {
    fn default() -> Self {
        let mut colors = HashMap::new();
        colors.insert("caps".to_string(), parse_color("#a0a0a0dd"));
        colors.insert("en".to_string(), parse_color("#0077ffdd"));
        colors.insert("zh".to_string(), parse_color("#FF7800dd"));
        colors.insert("ja".to_string(), parse_color("#E91E63dd"));
        colors.insert("ko".to_string(), parse_color("#00C48Cdd"));
        let mut caret_methods = HashMap::new();
        // 实测（2026-09）：gui_info 覆盖记事本，msaa_caret 覆盖 VS Code/Edge；
        // ime_comp（2026-11）纳入 methods 调序，Zed 等自绘应用在 uia_empty_edit 之前注入；
        // uia_empty_edit 空文档兜底（2026-11）：微信空输入框全路死，补控件左上角
        caret_methods.insert(
            "default".to_string(),
            ["gui_info", "msaa_caret", "uia_selection", "ime_comp", "uia_empty_edit"]
                .iter().map(|s| s.to_string()).collect(),
        );
        // Word（_WwG）系统插入符懒更新/闪烁且新版 Win11 下会卡死旧坐标，直接走 UIA
        caret_methods.insert(
            "winword.exe".to_string(),
            ["uia_selection", "uia_empty_edit"]
                .iter().map(|s| s.to_string()).collect(),
        );
        Self {
            poll_state_interval_ms: 100,
            poll_mouse_track_interval_ms: 10,
            poll_caret_track_interval_ms: 50,
            tray_enable: true,
            colors,
            caret_methods,
            caret_enable: true,
            caret_size: 5,
            caret_offset_x: 0,
            caret_offset_y: 0,
            mouse_enable: true,
            mouse_size: 5,
            mouse_offset_x: 1,
            mouse_offset_y: 11,
            mouse_target_cursors: vec![32513, 32512],

            autoswitch_enable: true,
            autoswitch_enter: "native".to_string(),
            autoswitch_match: vec!["*".to_string()],
            autoswitch_exclude: Vec::new(),

            // 注入只对已知受益的程序开（GPUI/Zed 类自绘应用常规检测全灭）
            ime_comp_match: vec!["zed.exe".to_string()],
            ime_comp_exclude: Vec::new(),

            log_level: "off".to_string(),
        }
    }
}

// ============================================================================
// 颜色与解析辅助
// ============================================================================

pub trait ConfigParseExt {
    fn parse_color(&self) -> u32;
}

impl ConfigParseExt for str {
    fn parse_color(&self) -> u32 {
        let clean = self.trim().trim_matches('"').trim_start_matches('#');
        if clean.len() >= 6 {
            let r = u32::from_str_radix(&clean[0..2], 16).unwrap_or(0);
            let g = u32::from_str_radix(&clean[2..4], 16).unwrap_or(0);
            let b = u32::from_str_radix(&clean[4..6], 16).unwrap_or(0);
            let a = if clean.len() == 8 { u32::from_str_radix(&clean[6..8], 16).unwrap_or(0xA0) } else { 0xA0 };
            (a << 24) | (r << 16) | (g << 8) | b
        } else {
            0xA0FF7800
        }
    }
}

pub fn parse_color(s: &str) -> u32 { s.parse_color() }

/// 解析可选颜色：`"off"` / `"none"` / 空值 或 Alpha 通道为 00 时返回 `None`（隐藏指示器）
pub fn parse_color_opt(s: &str) -> Option<u32> {
    let clean = s.trim().trim_matches('"');
    if clean.is_empty() || clean.eq_ignore_ascii_case("off") || clean.eq_ignore_ascii_case("none") {
        return None;
    }
    let argb = clean.parse_color();
    if (argb >> 24) == 0 {
        None
    } else {
        Some(argb)
    }
}

// ============================================================================
// 微型 TOML 解析器
// ============================================================================

fn load_config() -> Config {
    let path = get_config_path();
    if !path.exists() {
        let _ = fs::write(&path, generate_toml_template());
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

/// 解析配置文本并校验各字段有效性；存在缺项或无效项时返回修复后的文件内容（无效项还原为默认）
fn parse_and_repair(content: &str) -> (Config, Option<String>) {
    let mut config = Config::default();
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    // 各段原始行（含注释与空行，不含段头）：merge_template 原样透传 [colors] 动态段用
    let mut raw_lines: HashMap<String, Vec<&str>> = HashMap::new();
    let mut cur_sec = String::new();

    for line in content.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            cur_sec = t[1..t.len() - 1].to_lowercase();
            continue;
        }
        raw_lines.entry(cur_sec.clone()).or_default().push(line);
        if t.is_empty() || t.starts_with('#') { continue; }
        if let Some((k, v)) = t.split_once('=') {
            let key = k.trim().trim_matches('"').to_lowercase();
            // 智能移除行内注释：寻找 " #" (带空格的井号)
            let val = v.split(" #").next().unwrap().trim().to_string();
            sections.entry(cur_sec.clone()).or_default().insert(key, val);
        }
    }

    // 动态字典段原文（去尾部空行；整段为空视同缺失，按模板补默认块）
    let mut raw_dyn: HashMap<&str, String> = HashMap::new();
    for sec in ["colors", "caret_methods"] {
        if let Some(raw) = raw_lines.remove(sec).map(|mut lines| {
            while lines.last().is_some_and(|l| l.trim().is_empty()) { lines.pop(); }
            lines.join("\n")
        }).filter(|s| !s.is_empty()) {
            raw_dyn.insert(sec, raw);
        }
    }

    if let Some(color_map) = sections.get("colors") {
        config.colors.clear();
        for (k, v) in color_map {
            if let Some(argb) = parse_color_opt(v) {
                config.colors.insert(k.clone(), argb);
            }
        }
    }

    if let Some(method_map) = sections.get("caret_methods") {
        const KNOWN: &[&str] = &["gui_info", "msaa_caret", "uia_selection", "ime_comp", "uia_empty_edit"];
        let default_fallback = config.caret_methods.remove("default").unwrap();
        config.caret_methods.clear();
        for (k, v) in method_map {
            let list: Vec<String> = parse_str_list(v)
                .into_iter()
                .filter(|m| KNOWN.contains(&m.as_str()))
                .collect();
            if !list.is_empty() || k != "default" {
                config.caret_methods.insert(k.clone(), list);
            }
        }
        config.caret_methods.entry("default".to_string()).or_insert(default_fallback);
    }

    // 校验并应用单个键值；若值无效则保留 Config::default()，并从 sections 移除以触发 merge_template 还原默认
    let mut apply = |sec: &str, key: &str, pred: &mut dyn FnMut(&str) -> bool| {
        let valid = sections.get(sec).and_then(|m| m.get(key)).map(|v| pred(v));
        if valid == Some(false) {
            if let Some(m) = sections.get_mut(sec) {
                m.remove(key);
            }
        }
    };

    let parse_bool = |v: &str, dest: &mut bool| -> bool {
        match v {
            "true" => { *dest = true; true }
            "false" => { *dest = false; true }
            _ => false,
        }
    };

    apply("poll", "state_interval_ms", &mut |v| v.parse::<u64>().is_ok_and(|n| { if n > 0 { config.poll_state_interval_ms = n; true } else { false } }));
    apply("mouse", "track_interval_ms", &mut |v| v.parse::<u64>().is_ok_and(|n| { if n > 0 { config.poll_mouse_track_interval_ms = n; true } else { false } }));
    apply("caret", "track_interval_ms", &mut |v| v.parse::<u64>().is_ok_and(|n| { if n > 0 { config.poll_caret_track_interval_ms = n; true } else { false } }));

    apply("tray", "enable", &mut |v| parse_bool(v, &mut config.tray_enable));
    apply("caret", "enable", &mut |v| parse_bool(v, &mut config.caret_enable));
    apply("caret", "size", &mut |v| v.parse::<i32>().is_ok_and(|n| { if n > 0 { config.caret_size = n; true } else { false } }));
    apply("caret", "offset_x", &mut |v| v.parse::<i32>().map(|n| config.caret_offset_x = n).is_ok());
    apply("caret", "offset_y", &mut |v| v.parse::<i32>().map(|n| config.caret_offset_y = n).is_ok());

    apply("mouse", "enable", &mut |v| parse_bool(v, &mut config.mouse_enable));
    apply("mouse", "size", &mut |v| v.parse::<i32>().is_ok_and(|n| { if n > 0 { config.mouse_size = n; true } else { false } }));
    apply("mouse", "offset_x", &mut |v| v.parse::<i32>().map(|n| config.mouse_offset_x = n).is_ok());
    apply("mouse", "offset_y", &mut |v| v.parse::<i32>().map(|n| config.mouse_offset_y = n).is_ok());
    apply("mouse", "target_cursors", &mut |v| {
        let items: Vec<&str> = v.trim_matches(|c| c == '[' || c == ']').split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        let parsed: Vec<u32> = items.iter().filter_map(|s| s.parse().ok()).collect();
        if parsed.len() == items.len() { config.mouse_target_cursors = parsed; true } else { false }
    });

    apply("autoswitch", "enable", &mut |v| parse_bool(v, &mut config.autoswitch_enable));
    apply("autoswitch", "enter", &mut |v| {
        let s = v.trim_matches('"').to_lowercase();
        if matches!(s.as_str(), "native" | "en") { config.autoswitch_enter = s; true } else { false }
    });
    apply("log", "level", &mut |v| {
        let s = v.trim_matches('"').to_lowercase();
        if matches!(s.as_str(), "off" | "error" | "warn" | "info" | "debug" | "trace") {
            config.log_level = s;
            true
        } else {
            false
        }
    });
    for (key, dest) in [("match", &mut config.autoswitch_match), ("exclude", &mut config.autoswitch_exclude)] {
        if let Some(v) = sections.get("autoswitch").and_then(|m| m.get(key)) {
            *dest = parse_str_list(v);
        }
    }
    for (key, dest) in [("match", &mut config.ime_comp_match), ("exclude", &mut config.ime_comp_exclude)] {
        if let Some(v) = sections.get("ime_comp").and_then(|m| m.get(key)) {
            *dest = parse_str_list(v);
        }
    }

    // 缺项或无效项自动补全/还原
    let (merged, missing) = merge_template(&sections, &raw_dyn);
    (config, (missing > 0).then_some(merged))
}

/// exe 同目录（config.toml、latest.log、注入 payload 都落在这里）
pub(crate) fn exe_dir() -> PathBuf {
    std::env::current_exe().unwrap().parent().unwrap().to_path_buf()
}

pub(crate) fn get_config_path() -> PathBuf {
    exe_dir().join("config.toml")
}

/// 解析 `["a", "b"]` 形式的字符串列表字段（各名单段通用）
fn parse_str_list(v: &str) -> Vec<String> {
    v.trim_matches(|c| c == '[' || c == ']')
        .split(',').map(|s| s.trim().trim_matches('"').to_lowercase())
        .filter(|s| !s.is_empty()).collect()
}

fn generate_toml_template() -> String {
    r##"# 输入指示器 (IME Indicator) 配置文件
[poll]
state_interval_ms = 100

[tray]
enable = true

[colors]
# 光标与鼠标共用的状态颜色（#RRGGBBAA）；未配置、注释掉或设为 "off" 的状态不显示
# caps 大写锁定（高优，开启时覆盖语言颜色）
# 常用语言码: en 英 | zh 中 | ja 日 | ko 韩 | fr 法 | de 德 | es 西 | ru 俄 | pt 葡 | it 意
caps = "#a0a0a0dd"
en = "#0077ffdd"
zh = "#FF7800dd"
ja = "#E91E63dd"
ko = "#00C48Cdd"
# fr = "#8B5CF6dd"
# de = "#E6A800dd"

[mouse]
# size 与 offset 为 96 DPI 逻辑像素，实际显示按所在屏幕的缩放比例自动放大
enable = true
size = 5
offset_x = 1
offset_y = 11
track_interval_ms = 10
target_cursors = [32513, 32512]

[caret]
# size 与 offset 为 96 DPI 逻辑像素，实际显示按所在屏幕的缩放比例自动放大
enable = true
size = 5
offset_x = 0
offset_y = 0
track_interval_ms = 50

[caret_methods]
# 光标检测方法及尝试顺序（可删减、可调序；不列入即不启用）
# 可选: gui_info       (记事本等原生)
#       msaa_caret     (caret 对象, VS Code/Edge)
#       uia_selection  (选区矩形右缘, Listary 等自绘控件)
#       ime_comp       (注入读 IME 组合窗, Zed 等自绘应用; 需同时命中 [ime_comp] match)
#       uia_empty_edit (可编辑控件空文档时报控件左上角, 微信空输入框)
# default 为全局默认；其余键按 exe 文件名（大小写不敏感）覆盖默认顺序
default = ["gui_info", "msaa_caret", "uia_selection", "ime_comp", "uia_empty_edit"]
"winword.exe" = ["uia_selection", "uia_empty_edit"]

[autoswitch]
enable = true          # 自动切换初始开关（运行时可用托盘菜单切换）
enter = "native"       # 进入输入框时切 "native" 原生语言（中/日/韩） / "en" 英文（离开时恒切英文）
match = ["*"]          # 匹配列表，支持通配符（* 任意段，? 单字符）
exclude = []           # 排除列表，同样支持通配符；命中则该程序不做自动切换

[ime_comp]
# 注入通道：向名单内程序注入 imecomp_payload.dll，在目标进程内读 IME
# 组合窗位置。只对 GPUI/Zed 这类自绘应用有意义——它们不建系统插入符、不暴露
# UIA 选区，常规检测拿不到位置。
# 需在 [caret] methods 里列入 ime_comp 才启用；轮到它尝试且前台程序命中
# match 才注入，名单不命中只跳过本路，不影响其余路。
# 注入可能被杀软拦截，失败静默跳过，不影响其余功能。
match = ["zed.exe"]    # 匹配列表，支持通配符；空列表 = 不注入任何程序
exclude = []           # 排除列表，命中则不注入

[log]
# 日志级别: off/error/warn/info/debug/trace。非 off 时写入 exe 同目录 latest.log
# 单文件追加，启动时超过 1MB 删掉重写
level = "off"
"##.to_string()
}

/// 以模板为骨架合并用户配置：模板里每个键，用户文件有值就用用户的，没有就保留模板默认行。
/// `[colors]` 与 `[caret_methods]` 为动态字典段：只要用户文件已存在非空段，就原样保留该段内容
/// （含注释与自定义键），不自动补全被用户注释掉的键；仅完全缺失时写入模板默认块。
/// 返回（合并后的文件内容，缺失键数）。其余段模板之外的旧键会被丢弃。
fn merge_template(
    sections: &HashMap<String, HashMap<String, String>>,
    raw_dyn: &HashMap<&str, String>,
) -> (String, usize) {
    let mut out = String::new();
    let mut missing = 0usize;
    let mut cur_sec = String::new();

    for line in generate_toml_template().lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            cur_sec = t[1..t.len() - 1].to_lowercase();
            out.push_str(line);
            out.push('\n');
            // 用户已有动态字典段：原文透传后整段跳过模板默认体
            if let Some(raw) = raw_dyn.get(cur_sec.as_str()) {
                out.push_str(raw);
                out.push_str("\n\n");
            }
            continue;
        }
        if raw_dyn.contains_key(cur_sec.as_str()) {
            continue;
        }
        if !t.starts_with('#') {
            if let Some((k, _)) = t.split_once('=') {
                let key = k.trim().to_lowercase();
                match sections.get(&cur_sec).and_then(|m| m.get(&key)) {
                    Some(user_val) => {
                        out.push_str(&format!("{} = {}\n", k.trim(), user_val));
                        continue;
                    }
                    None => missing += 1,
                }
            }
        }
        // 注释、空行、缺失键统一落底原样写
        out.push_str(line);
        out.push('\n');
    }
    (out, missing)
}

// ============================================================================
// 全局接口
// ============================================================================

static CONFIG: OnceLock<Config> = OnceLock::new();
pub fn get() -> &'static Config { CONFIG.get_or_init(load_config) }

pub fn state_poll_interval_ms() -> u64 { get().poll_state_interval_ms }
pub fn mouse_track_poll_interval_ms() -> u64 { get().poll_mouse_track_interval_ms }
pub fn caret_track_interval_ms() -> u64 { get().poll_caret_track_interval_ms }
pub fn tray_enable() -> bool { get().tray_enable }
pub fn color_for_lang(lang: &str) -> Option<u32> { get().colors.get(lang).copied() }
pub fn caret_enable() -> bool { get().caret_enable }
pub fn caret_size() -> i32 { get().caret_size }
pub fn caret_offset_x() -> i32 { get().caret_offset_x }
pub fn caret_offset_y() -> i32 { get().caret_offset_y }
/// 按程序名（exe 文件名，大小写不敏感）返回光标检测方法列表；未命中则回退 `"default"`
pub fn caret_methods_for(exe: &str) -> &'static [String] {
    let map = &get().caret_methods;
    map.get(&exe.to_lowercase())
        .or_else(|| map.get("default"))
        .map_or(&[], Vec::as_slice)
}
pub fn mouse_enable() -> bool { get().mouse_enable }
pub fn mouse_size() -> i32 { get().mouse_size }
pub fn mouse_offset_x() -> i32 { get().mouse_offset_x }
pub fn mouse_offset_y() -> i32 { get().mouse_offset_y }
pub fn mouse_target_cursors() -> &'static [u32] { &get().mouse_target_cursors }
pub fn autoswitch_enable() -> bool { get().autoswitch_enable }
pub fn autoswitch_match() -> &'static [String] { &get().autoswitch_match }
pub fn autoswitch_enter_native() -> bool { get().autoswitch_enter == "native" }
pub fn autoswitch_exclude() -> &'static [String] { &get().autoswitch_exclude }
pub fn ime_comp_match() -> &'static [String] { &get().ime_comp_match }
pub fn ime_comp_exclude() -> &'static [String] { &get().ime_comp_exclude }

/// 通配符匹配：* 任意段，? 单字符，大小写不敏感
pub fn glob_match(pattern: &str, text: &str) -> bool {
    fn rec(p: &[u8], t: &[u8]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some(b'*') => (0..=t.len()).any(|i| rec(&p[1..], &t[i..])),
            Some(b'?') => !t.is_empty() && rec(&p[1..], &t[1..]),
            Some(&c) => t.first() == Some(&c) && rec(&p[1..], &t[1..]),
        }
    }
    rec(pattern.to_lowercase().as_bytes(), text.to_lowercase().as_bytes())
}

/// 自动切换的按程序过滤（纯逻辑）：进程名需命中 match（空列表 = 不匹配任何程序）且不命中 exclude
pub fn list_allows(exe: &str, match_list: &[String], exclude_list: &[String]) -> bool {
    !exclude_list.iter().any(|p| glob_match(p, exe))
        && match_list.iter().any(|p| glob_match(p, exe))
}

/// 按当前配置过滤前台程序
pub fn autoswitch_allows(exe: &str) -> bool {
    list_allows(exe, autoswitch_match(), autoswitch_exclude())
}

/// ime_comp 注入通道的按程序过滤
pub fn ime_comp_allows(exe: &str) -> bool {
    list_allows(exe, ime_comp_match(), ime_comp_exclude())
}

pub fn log_level() -> &'static str { &get().log_level }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_merge_template() {
        // 老配置无动态段：仅配了 state_interval_ms，其余键应全部补全
        let mut user = HashMap::new();
        let mut poll = HashMap::new();
        poll.insert("state_interval_ms".to_string(), "200".to_string());
        user.insert("poll".to_string(), poll);
        let (merged, missing) = merge_template(&user, &HashMap::new());
        assert_eq!(missing, 26);
        assert!(merged.contains("state_interval_ms = 200"));
        assert!(merged.contains("caps = \"#a0a0a0dd\""));
        assert!(merged.contains("en = \"#0077ffdd\""));
        assert!(merged.contains("zh = \"#FF7800dd\""));
        assert!(merged.contains("ja = \"#E91E63dd\""));
        assert!(merged.contains("ko = \"#00C48Cdd\""));
        assert!(merged.contains("track_interval_ms = 10"));
        assert!(merged.contains("target_cursors = [32513, 32512]"));
        assert!(merged.contains("match = [\"zed.exe\"]"));
        let default_line = merged.lines().find(|l| l.starts_with("default =")).unwrap();
        assert!(default_line.contains("ime_comp"));
        assert!(default_line.find("ime_comp").unwrap() < default_line.find("uia_empty_edit").unwrap());
        assert!(merged.contains("\"winword.exe\" = [\"uia_selection\", \"uia_empty_edit\"]"));
        // 段序：[mouse] 在 [caret] 前，[caret] 在 [caret_methods] 前
        let p_mouse = merged.find("[mouse]").unwrap();
        let p_caret = merged.find("[caret]").unwrap();
        let p_methods = merged.find("[caret_methods]").unwrap();
        assert!(p_mouse < p_caret && p_caret < p_methods);
    }

    #[test]
    fn test_colors_section_preserve_comments_and_custom() {
        // 用户已有 [colors] 段：注释掉 en、新增 fr，合并时不得补回 en，也不得丢掉 fr
        let mut raw_dyn = HashMap::new();
        raw_dyn.insert("colors", "zh = \"#FF7800dd\"\n# en = \"#0077ffdd\"\nfr = \"#336699dd\"".to_string());
        let user = HashMap::new();
        let (merged, missing) = merge_template(&user, &raw_dyn);
        // [colors] 的 5 个键不计入 missing
        assert_eq!(missing, 22);
        assert!(merged.contains("# en = \"#0077ffdd\""));
        assert!(merged.contains("fr = \"#336699dd\""));
        assert!(!merged.contains("\nen = \"#0077ffdd\""));
    }

    #[test]
    fn test_caret_methods_section_and_fallback() {
        let toml = "[caret_methods]\ndefault = [\"unknown\"]\n\"WINWORD.EXE\" = [\"uia_selection\"]\n\"foo.exe\" = []\n";
        let (cfg, _) = parse_and_repair(toml);
        // default 全无效时回退内置默认
        assert_eq!(cfg.caret_methods.get("default"), Config::default().caret_methods.get("default"));
        // 大小写不敏感匹配并保留自定义列表（含空列表）
        assert_eq!(cfg.caret_methods.get("winword.exe").unwrap(), &vec!["uia_selection".to_string()]);
        assert!(cfg.caret_methods.get("foo.exe").unwrap().is_empty());
    }

    #[test]
    fn test_invalid_values_reverted_to_default() {
        let bad = "[autoswitch]\nenter = \"cn\"\n[caret]\nsize = 0\n[log]\nlevel = \"verbose\"\n";
        let (cfg, repaired) = parse_and_repair(bad);
        assert_eq!(cfg.autoswitch_enter, "native");
        assert_eq!(cfg.caret_size, 5);
        assert_eq!(cfg.caret_methods, Config::default().caret_methods);
        assert_eq!(cfg.log_level, "off");
        let fixed = repaired.expect("无效项应触发修复回写");
        assert!(fixed.contains("enter = \"native\""));
        assert!(fixed.contains("size = 5"));
        assert!(fixed.contains("level = \"off\""));
    }

    #[test]
    fn test_parse_color_opt() {
        assert_eq!(parse_color_opt("\"#FF7800dd\""), Some(0xDDFF7800));
        assert_eq!(parse_color_opt("\"off\""), None);
        assert_eq!(parse_color_opt("OFF"), None);
        assert_eq!(parse_color_opt("\"#00000000\""), None);
    }

    #[test]
    fn test_glob_and_list_allows() {
        assert!(glob_match("*.exe", "photoshop.exe"));
        assert!(glob_match("windows*.exe", "WindowsTerminal.exe"));
        assert!(!glob_match("*.exe", "photoshop"));
        assert!(glob_match("notepad.ex?", "notepad.exe"));

        let m = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // 空 match = 不匹配任何程序（要通配就显式写 "*"）
        assert!(!list_allows("anything.exe", &[], &[]));
        assert!(list_allows("anything.exe", &m(&["*"]), &[]));
        // 白名单
        assert!(list_allows("notepad.exe", &m(&["*.exe"]), &[]));
        assert!(!list_allows("chrome.exe", &m(&["notepad.exe"]), &[]));
        // 拒绝优先于匹配
        assert!(!list_allows("photoshop.exe", &m(&["*.exe"]), &m(&["photo*"])));
    }
}
