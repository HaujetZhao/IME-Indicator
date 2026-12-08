//! 设置窗口各标签页与变更语义

pub mod about;
pub mod autoswitch;
pub mod detection;
pub mod indicator;
pub mod system;

/// 页面交互对草稿配置产生的修改类型
#[derive(Debug, Clone, Copy, Default)]
pub struct PageChange {
    /// 离散修改（开关、增删项、选项切换）：立即写盘并通知主进程重载
    pub discrete: bool,
    /// 连续修改（滑块、数字框、调色盘、舞台拖拽）：30ms 节流预览 + 350ms 防抖落盘
    pub continuous: bool,
}

impl PageChange {
    pub fn merge(&mut self, other: Self) {
        self.discrete |= other.discrete;
        self.continuous |= other.continuous;
    }
}

/// 页面渲染结果：配置变更语义 + 操作请求（宿主重启由「系统」页产生，IME 复位由「自动切换」页产生）
#[derive(Debug, Clone, Copy, Default)]
pub struct PageOutcome {
    pub change: PageChange,
    /// 切换方式变更后，用 IME 消息把设置窗当前焦点的输入法压回原生：
    /// `ime` 方式切英文只把 `open` 置 0，部分输入法（如豆包）Shift 救不回，需要 open+conv 一起压回。
    pub reset_ime_native: bool,
    pub restart_host: bool,
    pub restart_host_admin: bool,
}
