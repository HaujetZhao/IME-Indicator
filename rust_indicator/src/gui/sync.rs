//! 预览/写盘同步协调器：连续修改 30ms 节流预览 + 350ms 防抖落盘，离散修改直写落盘

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpui::Waker;

use crate::config::{self, Config};
use crate::ipc;

const PREVIEW_THROTTLE: Duration = Duration::from_millis(30);
const DISK_DEBOUNCE: Duration = Duration::from_millis(350);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStatus {
    Saved,
    Previewing,
}

#[derive(Default)]
struct WakeSchedule {
    preview_at: Option<Instant>,
    flush_at: Option<Instant>,
    waker: Option<Waker>,
    stopped: bool,
}

pub struct SyncCoordinator {
    dirty: bool,
    preview_pending: bool,
    last_preview: Option<Instant>,
    last_edit: Option<Instant>,
    schedule: Arc<(Mutex<WakeSchedule>, Condvar)>,
    wake_thread: Option<JoinHandle<()>>,
}

impl SyncCoordinator {
    pub fn new() -> Self {
        let schedule = Arc::new((Mutex::new(WakeSchedule::default()), Condvar::new()));
        let worker_schedule = schedule.clone();
        let wake_thread = thread::spawn(move || run_wake_loop(worker_schedule));
        Self {
            dirty: false,
            preview_pending: false,
            last_preview: None,
            last_edit: None,
            schedule,
            wake_thread: Some(wake_thread),
        }
    }

    pub fn status(&self) -> SyncStatus {
        if self.dirty {
            SyncStatus::Previewing
        } else {
            SyncStatus::Saved
        }
    }

    pub fn on_continuous_change(&mut self, cfg: &Config, waker: &Waker) {
        let now = Instant::now();
        self.dirty = true;
        self.last_edit = Some(now);

        let can_preview_now = self
            .last_preview
            .is_none_or(|last| now.duration_since(last) >= PREVIEW_THROTTLE);
        let preview_at = if can_preview_now {
            self.send_preview(cfg, now);
            None
        } else {
            self.preview_pending = true;
            self.last_preview.map(|last| last + PREVIEW_THROTTLE)
        };

        self.update_schedule(preview_at, Some(now + DISK_DEBOUNCE), Some(waker));
    }

    pub fn commit_discrete(&mut self, cfg: &Config) {
        self.dirty = false;
        self.preview_pending = false;
        self.last_edit = None;
        self.update_schedule(None, None, None);
        flush_now(cfg);
    }

    pub fn poll(&mut self, cfg: &Config) {
        if !self.dirty {
            return;
        }
        let now = Instant::now();
        if self
            .last_edit
            .is_some_and(|edit| now.duration_since(edit) >= DISK_DEBOUNCE)
        {
            self.commit_discrete(cfg);
            return;
        }
        if self.preview_pending
            && self
                .last_preview
                .is_none_or(|last| now.duration_since(last) >= PREVIEW_THROTTLE)
        {
            self.send_preview(cfg, now);
        }
    }

    pub fn flush_if_dirty(&mut self, cfg: &Config) {
        if self.dirty {
            self.commit_discrete(cfg);
        }
    }

    fn send_preview(&mut self, cfg: &Config, now: Instant) {
        let toml = config::serialize_config(cfg);
        ipc::send_preview_toml(&toml);
        self.last_preview = Some(now);
        self.preview_pending = false;
    }

    fn update_schedule(
        &self,
        preview_at: Option<Instant>,
        flush_at: Option<Instant>,
        waker: Option<&Waker>,
    ) {
        let (lock, cvar) = &*self.schedule;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.preview_at = preview_at;
        guard.flush_at = flush_at;
        if let Some(w) = waker {
            guard.waker = Some(w.clone());
        }
        cvar.notify_one();
    }
}

impl Drop for SyncCoordinator {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.schedule;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.stopped = true;
            cvar.notify_one();
        }
        if let Some(handle) = self.wake_thread.take() {
            let _ = handle.join();
        }
    }
}

fn flush_now(cfg: &Config) {
    let _ = config::save_config(cfg);
    ipc::send_reload_disk();
}

fn run_wake_loop(schedule: Arc<(Mutex<WakeSchedule>, Condvar)>) {
    let (lock, cvar) = &*schedule;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if guard.stopped {
            return;
        }
        let next = match (guard.preview_at, guard.flush_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let Some(deadline) = next else {
            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
            continue;
        };

        let now = Instant::now();
        if now >= deadline {
            if guard.preview_at.is_some_and(|t| t <= now) {
                guard.preview_at = None;
            }
            if guard.flush_at.is_some_and(|t| t <= now) {
                guard.flush_at = None;
            }
            let waker = guard.waker.clone();
            drop(guard);
            if let Some(w) = waker {
                w.wake();
            }
            guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            continue;
        }

        let (next_guard, _) = cvar
            .wait_timeout(guard, deadline.saturating_duration_since(now))
            .unwrap_or_else(|e| e.into_inner());
        guard = next_guard;
    }
}
