//! 「一条 JSON + 一个附件」的删除：录音记录与它的音频、剪贴板条目与它的图片。
//!
//! 要么都删掉，要么都留着：任一文件删不掉（Windows 上被其他程序占用）时恢复到删除前，解除占用后可以重试。

use super::json_store;
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

/// 一次成对删除；`*_label` 是写进错误文案的名字（例如「录音文件」）。
pub struct PairedDelete<'a> {
    pub entry: &'a Path,
    pub entry_label: &'a str,
    /// 没有附件时为 None；附件文件本来就不在也算正常
    pub attachment: Option<&'a Path>,
    pub attachment_label: &'a str,
}

impl PairedDelete<'_> {
    /// 条目文件不在时返回 [`ErrorKind::NotFound`]，其余错误写明是哪个文件、什么原因。
    /// 出错时条目可能被重新写过，调用方要让目录索引作废。
    pub fn run(&self) -> Result<()> {
        self.run_with(|from, to| std::fs::rename(from, to), |path| std::fs::remove_file(path))
    }

    /// [`run`](Self::run) 的实现；改名、删除两个文件操作由参数传入，测试借此让其中一步失败。
    ///
    /// 附件先改名：被占用的文件改不了名，在动条目之前就能发现；之后任何一步失败都能把名字改回来。
    pub fn run_with(
        &self,
        rename: impl Fn(&Path, &Path) -> Result<()>,
        remove: impl Fn(&Path) -> Result<()>,
    ) -> Result<()> {
        let entry_error = |error| undeletable(self.entry_label, error);
        let attachment_error = |error| undeletable(self.attachment_label, error);
        let original = std::fs::read(self.entry).map_err(entry_error)?;

        // （附件, 待删名）
        let mut staged = None;
        if let Some(attachment) = self.attachment {
            let pending = pending_path(attachment);
            if is_existing_file(attachment).map_err(attachment_error)? {
                rename(attachment, &pending).map_err(attachment_error)?;
                staged = Some((attachment, pending));
            } else if is_existing_file(&pending).map_err(attachment_error)? {
                // 上次删除失败、名字也没能改回来：这次接着删
                staged = Some((attachment, pending));
            }
        }
        let unstage = || {
            if let Some((attachment, pending)) = &staged {
                if let Err(error) = rename(pending, attachment) {
                    tracing::error!(
                        "删除失败后{}没能改回原名，重试删除时一并处理 {}: {error}",
                        self.attachment_label,
                        pending.display()
                    );
                }
            }
        };

        if let Err(error) = remove(self.entry) {
            unstage();
            return Err(entry_error(error));
        }
        if let Some((_, pending)) = &staged {
            if let Err(error) = remove(pending) {
                // 改名之后才被占用：附件还在，把条目原样写回去
                unstage();
                return Err(match json_store::write_bytes_atomic(self.entry, &original) {
                    Ok(()) => attachment_error(error),
                    Err(restore) => Error::new(
                        restore.kind(),
                        format!("{}无法删除：{error}；{}写回失败：{restore}", self.attachment_label, self.entry_label),
                    ),
                });
            }
        }
        Ok(())
    }
}

/// 删除过程中附件的临时名：同目录 `<文件名>.deleting`。
fn pending_path(attachment: &Path) -> PathBuf {
    let mut name = attachment.as_os_str().to_os_string();
    name.push(".deleting");
    PathBuf::from(name)
}

/// 文件是否存在；读不到状态（权限等）时返回错误，不当成不存在。
pub fn is_existing_file(path: &Path) -> Result<bool> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// 给文件删除错误补上是哪个文件；错误种类不变。
pub fn undeletable(label: &str, error: Error) -> Error {
    Error::new(error.kind(), format!("{label}无法删除：{error}"))
}

#[cfg(test)]
pub(crate) mod testing {
    use std::path::Path;

    /// 占用一个文件，让它删不掉、也改不了名；丢弃时解除。
    /// Windows 用不允许共享删除的只读句柄；其他平台没有这种语义，把所在目录设为只读得到同样的失败。
    pub(crate) struct Occupied {
        #[cfg(windows)]
        _handle: std::fs::File,
        #[cfg(unix)]
        dir: std::path::PathBuf,
    }

    impl Occupied {
        #[cfg(windows)]
        pub(crate) fn new(path: &Path) -> Self {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            Self { _handle: std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).unwrap() }
        }

        #[cfg(unix)]
        pub(crate) fn new(path: &Path) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = path.parent().unwrap().to_path_buf();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            Self { dir }
        }
    }

    #[cfg(unix)]
    impl Drop for Occupied {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}
