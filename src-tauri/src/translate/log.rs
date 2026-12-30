//! 划词专用的有界本地日志。跨启动追加，鼠标回调、系统钩子和窗口线程均不做文件 I/O。
//! 仅使用内部固定文案、应用短名和运行指标，不能传入选区、剪贴板、窗口标题、按键或错误原文。
use chrono::{DateTime, Local, SecondsFormat};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{
    mpsc::{sync_channel, SyncSender},
    OnceLock,
};
use std::time::{Instant, SystemTime};

const LIMIT: u64 = 4 * 1024 * 1024;
pub(crate) const FILE: &str = "selection.log";
static WRITER: OnceLock<SyncSender<Event>> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);
static NEXT: AtomicU64 = AtomicU64::new(1);

struct Event {
    time: SystemTime,
    line: String,
}

#[derive(Clone, Copy)]
pub(super) struct Trace {
    id: u64,
    start: Instant,
}

impl Trace {
    pub fn begin() -> Self {
        Self { id: NEXT.fetch_add(1, Ordering::Relaxed), start: Instant::now() }
    }

    pub fn event(self, what: &'static str, details: std::fmt::Arguments<'_>) {
        let Some(writer) = WRITER.get() else { return };
        let event = Event {
            time: SystemTime::now(),
            line: format!("#{} +{}ms {what} {details}", self.id, self.start.elapsed().as_millis()),
        };
        if writer.try_send(event).is_err() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn note(self, what: &'static str) {
        self.event(what, format_args!(""));
    }
}

pub(crate) fn start(dir: &Path) {
    let (tx, rx) = sync_channel::<Event>(1024);
    let dir = dir.to_path_buf();
    let worker = std::thread::Builder::new().name("att-selection-log".into()).spawn(move || {
        let mut log = Log { dir, current: None };
        let mut failed = false;
        for event in rx {
            let dropped = DROPPED.swap(0, Ordering::Relaxed);
            let time = DateTime::<Local>::from(event.time).to_rfc3339_opts(SecondsFormat::Millis, false);
            let line =
                format!("{time} pid={} {}\n", std::process::id(), event.line.trim_end().replace(['\r', '\n'], " "));
            let result = log.append(&line, LIMIT);
            if let Err(ref error) = result {
                if !failed {
                    tracing::warn!(kind=?error.kind(),"划词日志写入失败");
                }
                log.current = None;
            }
            failed = result.is_err();
            if dropped > 0 {
                tracing::warn!(dropped, "划词日志队列已满");
            }
        }
    });
    if let Err(error) = worker {
        tracing::warn!(kind=?error.kind(),"划词日志线程启动失败");
        return;
    }
    if WRITER.set(tx).is_ok() {
        Trace::begin()
            .event("启动", format_args!("version={} platform={}", env!("CARGO_PKG_VERSION"), std::env::consts::OS));
    }
}

struct Log {
    dir: PathBuf,
    current: Option<(File, u64)>,
}

impl Log {
    fn append(&mut self, line: &str, limit: u64) -> io::Result<()> {
        let path = self.dir.join(FILE);
        if self.current.is_none() {
            std::fs::create_dir_all(&self.dir)?;
            let file = OpenOptions::new().create(true).append(true).open(&path)?;
            let len = file.metadata()?.len();
            self.current = Some((file, len));
        }
        if self.current.as_ref().is_some_and(|(_, n)| *n > 0 && n.saturating_add(line.len() as u64) > limit) {
            self.current.take();
            std::fs::rename(&path, self.dir.join("selection.prev.log"))?;
            self.current = Some((OpenOptions::new().create(true).append(true).open(&path)?, 0));
        }
        let (file, size) = self.current.as_mut().expect("已打开日志");
        file.write_all(line.as_bytes())?;
        *size += line.len() as u64;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn 系统探测只记录元数据_同一次划词共享编号() {
        use super::super::policy::{Policy, Report};
        use att_selection::{CopyRoute, Hint, Method, Probe, Reading};

        let (tx, rx) = sync_channel(16);
        assert!(WRITER.set(tx).is_ok());
        let trace = Trace::begin();
        let mut report = Report {
            trace,
            started: Instant::now(),
            app: "示例".into(),
            gesture: "拖选",
            native: "未探测",
            clipboard: "未确认关联",
            copy: "未尝试",
            chars: None,
        };
        let text = "不允许出现在日志里的选区正文";
        let policy = Policy { smart: true, detect: true, icons: true, translate_only: true };
        report.probed(
            &Probe {
                reading: Reading::Selected { text: text.into(), area: None, block: None },
                hint: Hint::Text,
                copy: CopyRoute::None,
                method: Method::Uia,
            },
            policy,
        );
        report.record("原生选区", "");
        let lines: Vec<_> = rx.try_iter().map(|event| event.line).collect();
        assert_eq!(lines.len(), 2);
        for line in lines {
            assert!(line.starts_with(&format!("#{} ", trace.id)));
            assert!(line.contains(&format!("字符数=Some({})", text.chars().count())));
            assert!(!line.contains(text));
        }
    }

    #[test]
    fn 重启后续写并按大小轮换() {
        let dir = std::env::temp_dir().join(format!("att-selection-log-{}", uuid::Uuid::new_v4()));
        let mut log = Log { dir: dir.clone(), current: None };
        log.append("one\n", 8).unwrap();
        log.current.take();
        log.append("two\n", 8).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "one\ntwo\n");
        log.append("three\n", 8).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("selection.prev.log")).unwrap(), "one\ntwo\n");
        log.append("four\n", 8).unwrap();
        drop(log);
        assert_eq!(std::fs::read_to_string(dir.join("selection.prev.log")).unwrap(), "three\n");
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "four\n");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
