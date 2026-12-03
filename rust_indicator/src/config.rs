//! 输入指示器 - 零依赖 TOML 解析与配置管理

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

// ============================================================================
// 数据结构（按功能域分组，避免零散单字段透传函数）
// ============================================================================

pub struct PollConfig {
    pub state_interval_ms: u64,
    pub mouse_track_interval_ms: u64,
    /// caret 位置追踪间隔；VS Code 等走 MSAA COM，是检测线程的开销大头，可放宽
    pub caret_track_interval_ms: u64,
}

pub struct TrayConfig {
    pub enable: bool,
    pub language: String,
}

pub struct CaretConfig {
    pub enable: bool,
    pub size: i32,
    pub offset_x: i32,
    pub offset_y: i32,
}

pub struct MouseConfig {
    pub enable: bool,
    pub size: i32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub target_cursors: Vec<u32>,
}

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

pub struct AutoswitchConfig {
    /// 启动时开关（运行时由托盘菜单切换）
    pub enable: bool,
    /// 进入输入框时切换的目标："native" 输入法原生语言 / "en" 英文（离开时恒切英文）
    pub enter: String,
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

pub struct LogConfig {
    /// 日志级别：off/error/warn/info/debug/trace，写 exe 同目录 latest.log（off 时不建文件）
    pub level: String,
}

pub struct Config {
    pub poll: PollConfig,
    pub tray: TrayConfig,
    /// 语言码（小写 ISO 639-1）-> ARGB 颜色；未配置（或设为 off/全透明）即不显示
    pub colors: HashMap<String, u32>,
    /// 光标检测方法及尝试顺序：`"default"` 为全局默认，其余键为小写 exe 文件名覆盖
    pub caret_methods: HashMap<String, Vec<String>>,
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
    pub fn caret_methods_for(&self, exe: &str) -> &[String] {
        self.caret_methods
            .get(&exe.to_lowercase())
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
            ["gui_info", "msaa_caret", "uia_selection", "ime_comp", "uia_empty_edit"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        );
        // Word（_WwG）系统插入符懒更新/闪烁且新版 Win11 下会卡死旧坐标，直接走 UIA
        caret_methods.insert(
            "winword.exe".to_string(),
            ["uia_selection", "uia_empty_edit"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        );
        Self {
            poll: PollConfig {
                state_interval_ms: 100,
                mouse_track_interval_ms: 10,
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
                size: 5,
                offset_x: 0,
                offset_y: 0,
            },
            mouse: MouseConfig {
                enable: true,
                size: 5,
                offset_x: 1,
                offset_y: 11,
                target_cursors: vec![32513, 32512],
            },
            autoswitch: AutoswitchConfig {
                enable: true,
                enter: "native".to_string(),
                filter: ProcessFilter {
                    r#match: vec!["*".to_string()],
                    exclude: Vec::new(),
                },
            },
            ime_comp: ProcessFilter {
                // 注入只对已知受益的程序开（GPUI/Zed 类自绘应用常规检测全灭）
                r#match: vec!["zed.exe".to_string()],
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

// ============================================================================
// 微型 TOML 解析器
// ============================================================================

fn load_config() -> Config {
    let path = get_config_path();
    if !path.exists() {
        let lang = crate::i18n::resolve_lang("auto");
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

/// 解析配置文本并校验各字段有效性；存在缺项或无效项时返回修复后的文件内容（无效项还原为默认）
fn parse_and_repair(content: &str) -> (Config, Option<String>) {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut config = Config::default();
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    // 各段原始行（含注释与空行，不含段头）：merge_template 原样透传动态段用
    let mut raw_lines: HashMap<String, Vec<&str>> = HashMap::new();
    let mut cur_sec = String::new();

    for line in content.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            cur_sec = t[1..t.len() - 1].trim().to_lowercase();
            continue;
        }
        raw_lines.entry(cur_sec.clone()).or_default().push(line);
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

    // 动态字典段原文（去尾部空行；整段为空视同缺失，按模板补默认块）
    let mut raw_dyn: HashMap<&str, String> = HashMap::new();
    for sec in ["colors", "caret_methods"] {
        if let Some(raw) = raw_lines
            .remove(sec)
            .map(|mut lines| {
                while lines.last().is_some_and(|l| l.trim().is_empty()) {
                    lines.pop();
                }
                lines.join("\n")
            })
            .filter(|s| !s.is_empty())
        {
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
        const KNOWN: &[&str] = &[
            "gui_info",
            "msaa_caret",
            "uia_selection",
            "ime_comp",
            "uia_empty_edit",
        ];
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
        config
            .caret_methods
            .entry("default".to_string())
            .or_insert(default_fallback);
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

    apply("poll", "state_interval_ms", &mut |v| {
        v.parse::<u64>().is_ok_and(|n| {
            if (1..=60_000).contains(&n) {
                config.poll.state_interval_ms = n;
                true
            } else {
                false
            }
        })
    });
    apply("mouse", "track_interval_ms", &mut |v| {
        v.parse::<u64>().is_ok_and(|n| {
            if (1..=60_000).contains(&n) {
                config.poll.mouse_track_interval_ms = n;
                true
            } else {
                false
            }
        })
    });
    apply("caret", "track_interval_ms", &mut |v| {
        v.parse::<u64>().is_ok_and(|n| {
            if (1..=60_000).contains(&n) {
                config.poll.caret_track_interval_ms = n;
                true
            } else {
                false
            }
        })
    });

    apply("tray", "enable", &mut |v| {
        parse_bool(v, &mut config.tray.enable)
    });
    apply("tray", "language", &mut |v| {
        let s = v.trim_matches('"').to_lowercase();
        if matches!(s.as_str(), "auto" | "zh" | "en" | "ja" | "ko") {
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
        v.parse::<i32>().is_ok_and(|n| {
            if (1..=512).contains(&n) {
                config.caret.size = n;
                true
            } else {
                false
            }
        })
    });
    apply("caret", "offset_x", &mut |v| {
        v.parse::<i32>().is_ok_and(|n| {
            if (-4096..=4096).contains(&n) {
                config.caret.offset_x = n;
                true
            } else {
                false
            }
        })
    });
    apply("caret", "offset_y", &mut |v| {
        v.parse::<i32>().is_ok_and(|n| {
            if (-4096..=4096).contains(&n) {
                config.caret.offset_y = n;
                true
            } else {
                false
            }
        })
    });

    apply("mouse", "enable", &mut |v| {
        parse_bool(v, &mut config.mouse.enable)
    });
    apply("mouse", "size", &mut |v| {
        v.parse::<i32>().is_ok_and(|n| {
            if (1..=512).contains(&n) {
                config.mouse.size = n;
                true
            } else {
                false
            }
        })
    });
    apply("mouse", "offset_x", &mut |v| {
        v.parse::<i32>().is_ok_and(|n| {
            if (-4096..=4096).contains(&n) {
                config.mouse.offset_x = n;
                true
            } else {
                false
            }
        })
    });
    apply("mouse", "offset_y", &mut |v| {
        v.parse::<i32>().is_ok_and(|n| {
            if (-4096..=4096).contains(&n) {
                config.mouse.offset_y = n;
                true
            } else {
                false
            }
        })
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
            .filter_map(|s| s.parse::<u32>().ok().filter(|&id| (1..=0xFFFF).contains(&id)))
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
    apply("log", "level", &mut |v| {
        let s = v.trim_matches('"').to_lowercase();
        if matches!(s.as_str(), "off" | "error" | "warn" | "info" | "debug" | "trace") {
            config.log.level = s;
            true
        } else {
            false
        }
    });

    for (key, dest) in [
        ("match", &mut config.autoswitch.filter.r#match),
        ("exclude", &mut config.autoswitch.filter.exclude),
    ] {
        if let Some(v) = sections.get("autoswitch").and_then(|m| m.get(key)) {
            *dest = parse_str_list(v);
        }
    }
    for (key, dest) in [
        ("match", &mut config.ime_comp.r#match),
        ("exclude", &mut config.ime_comp.exclude),
    ] {
        if let Some(v) = sections.get("ime_comp").and_then(|m| m.get(key)) {
            *dest = parse_str_list(v);
        }
    }

    // 缺项或无效项自动补全/还原
    let lang = crate::i18n::resolve_lang(&config.tray.language);
    let (merged, missing) = merge_template(&sections, &raw_dyn, lang);
    (config, (missing > 0).then_some(merged))
}

/// exe 同目录（config.toml、latest.log、注入 payload 都落在这里）
pub(crate) fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn get_config_path() -> PathBuf {
    exe_dir().join("config.toml")
}

/// 解析 `["a", "b"]` 形式的字符串列表字段（各名单段通用）
fn parse_str_list(v: &str) -> Vec<String> {
    v.trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn generate_toml_template(lang: crate::i18n::Lang) -> &'static str {
    match lang {
        crate::i18n::Lang::Zh => include_str!("../assets/config.zh.toml"),
        crate::i18n::Lang::En => include_str!("../assets/config.en.toml"),
        crate::i18n::Lang::Ja => include_str!("../assets/config.ja.toml"),
        crate::i18n::Lang::Ko => include_str!("../assets/config.ko.toml"),
    }
}

/// 以模板为骨架合并用户配置：模板里每个键，用户文件有值就用用户的，没有就保留模板默认行。
/// `[colors]` 与 `[caret_methods]` 为动态字典段：只要用户文件已存在非空段，就原样保留该段内容
/// （含注释与自定义键），不自动补全被用户注释掉的键；仅完全缺失时写入模板默认块。
/// 返回（合并后的文件内容，缺失键数）。其余段模板之外的旧键会被丢弃。
fn merge_template(
    sections: &HashMap<String, HashMap<String, String>>,
    raw_dyn: &HashMap<&str, String>,
    lang: crate::i18n::Lang,
) -> (String, usize) {
    let mut out = String::new();
    let mut missing = 0usize;
    let mut cur_sec = String::new();

    for line in generate_toml_template(lang).lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            cur_sec = t[1..t.len() - 1].to_lowercase();
            out.push_str(line);
            out.push('\n');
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
        out.push_str(line);
        out.push('\n');
    }
    (out, missing)
}

// ============================================================================
// 全局只读配置入口
// ============================================================================

static CONFIG: OnceLock<Config> = OnceLock::new();
pub fn get() -> &'static Config {
    CONFIG.get_or_init(load_config)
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

/// 按程序名过滤：需命中 match（空列表 = 不匹配任何程序）且不命中 exclude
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
        let (merged, missing) = merge_template(&user, &HashMap::new(), crate::i18n::Lang::Zh);
        assert_eq!(missing, 27);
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
        let (merged, missing) = merge_template(&user, &raw_dyn, crate::i18n::Lang::Zh);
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
            &vec!["uia_selection".to_string()]
        );
        assert!(cfg.caret_methods.get("foo.exe").unwrap().is_empty());
    }

    #[test]
    fn test_invalid_values_reverted_to_default() {
        let bad = "[tray]\nlanguage = \"fr\"\n[autoswitch]\nenter = \"cn\"\n[caret]\nsize = 0\n[log]\nlevel = \"verbose\"\n";
        let (cfg, repaired) = parse_and_repair(bad);
        assert_eq!(cfg.tray.language, "auto");
        assert_eq!(cfg.autoswitch.enter, "native");
        assert_eq!(cfg.caret.size, 5);
        assert_eq!(cfg.caret_methods, Config::default().caret_methods);
        assert_eq!(cfg.log.level, "off");
        let fixed = repaired.expect("无效项应触发修复回写");
        assert!(fixed.contains("language = \"auto\""));
        assert!(fixed.contains("enter = \"native\""));
        assert!(fixed.contains("size = 5"));
        assert!(fixed.contains("level = \"off\""));
    }

    #[test]
    fn test_all_language_templates_parse_cleanly() {
        for lang in [
            crate::i18n::Lang::Zh,
            crate::i18n::Lang::En,
            crate::i18n::Lang::Ja,
            crate::i18n::Lang::Ko,
        ] {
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
    }
}
