//! 本地引擎的装配与常驻池（faster-whisper / Qwen3-ASR / SenseVoice）。
//!
//! 默认启用 `local-engines`。关闭后，推理入口返回 [`LOCAL_ENGINES_DISABLED`]，
//! 设置页仍可通过 [`catalog`] 和 [`download`] 查询、下载和删除模型。

pub mod catalog;
pub mod download;

/// 关闭本地引擎 feature 时所有入口的统一结论；开启 feature 时也用于跨 crate 测试断言。
pub const LOCAL_ENGINES_DISABLED: &str = "此构建不含本地引擎";
/// 当前 `att-core` 是否包含本地引擎，供下游 crate 在 feature 合并后断言实际构建形态。
pub const LOCAL_ENGINES_ENABLED: bool = cfg!(feature = "local-engines");

#[cfg(feature = "local-engines")]
mod imp;
#[cfg(feature = "local-engines")]
pub use imp::*;

#[cfg(not(feature = "local-engines"))]
mod stub;
#[cfg(not(feature = "local-engines"))]
pub use stub::*;
