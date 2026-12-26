//! 存储层：JSON 原子写 / 宽容读 / 按资源路径的进程内锁 / 一条一文件目录的内存索引 / 条目与附件成对删除 / Fernet 兼容加密 /
//! 数据占用统计。

pub mod crypto;
pub mod dir_index;
pub mod fernet;
pub mod paired_delete;
pub use att_storage::json_store;
pub mod usage;
