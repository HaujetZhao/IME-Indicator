use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::sync::Mutex;

use log::{LevelFilter, Log, Metadata, Record};
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::config;

/// 初始化日志（级别取 [log] level，默认 off）：off 时不建文件直接返回；
/// 否则在 exe 旁边写单文件 latest.log，追加写，启动时超过 1MB 删掉重写
/// （运行中超限只多涨一点，下次启动回收）。
/// 日志来源统一靠消息里的「[ime_comp]」「[caret]」前缀定位
pub fn init() {
    let level: LevelFilter = config::log_level().parse().unwrap_or(LevelFilter::Off);
    if level == LevelFilter::Off {
        return;
    }
    let path = config::exe_dir().join("latest.log");
    if fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 1 << 20 {
        let _ = fs::remove_file(&path);
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap_or_else(|e| panic!("日志文件打开失败（{}）：{e}", path.display()));
    let logger = Box::leak(Box::new(FileLogger {
        file: Mutex::new(file),
        level,
    }));
    let _ = log::set_logger(logger);
    log::set_max_level(level);
}

struct FileLogger {
    file: Mutex<File>,
    level: LevelFilter,
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        // 本地时间只到秒（日志不要日期和毫秒），走 Win32 不引新依赖
        let st = unsafe { GetLocalTime() };
        if let Ok(mut f) = self.file.lock() {
            let _ = writeln!(
                f,
                "{:02}:{:02}:{:02} {:<5} {}",
                st.wHour, st.wMinute, st.wSecond, record.level(), record.args()
            );
        }
    }

    fn flush(&self) {
        if let Ok(mut f) = self.file.lock() {
            let _ = f.flush();
        }
    }
}
