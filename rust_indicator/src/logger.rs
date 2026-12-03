use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use log::{debug, LevelFilter, Log, Metadata, Record};
use windows::Win32::System::SystemInformation::GetLocalTime;

/// 初始化日志（级别来自配置 `level`，默认 off）：off 时不建文件直接返回；
/// 否则在 `log_dir` 下写单文件 latest.log，追加写，启动时超过 1MB 删掉重写
/// （运行中超限只多涨一点，下次启动回收）。
/// 文件打开失败时静默退化为无日志运行（如只读安装目录），不阻断主程序。
pub fn init(level: &str, log_dir: &Path) {
    let level: LevelFilter = level.parse().unwrap_or(LevelFilter::Off);
    if level == LevelFilter::Off {
        return;
    }
    let path = log_dir.join("latest.log");
    if fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 1 << 20 {
        let _ = fs::remove_file(&path);
    }
    let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let logger = Box::leak(Box::new(FileLogger {
        file: Mutex::new(file),
        level,
    }));
    let _ = log::set_logger(logger);
    log::set_max_level(level);
}

/// 变化节流的 debug 日志：轮询期间内容未变化时不重复刷盘
pub fn dlog(msg: String) {
    static LAST: Mutex<String> = Mutex::new(String::new());
    let mut prev = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *prev != msg {
        debug!("{msg}");
        *prev = msg;
    }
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
