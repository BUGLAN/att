# tinyasr 源码

`tinyasr/src/` 与 `LICENSE` 原样取自 [dkaraush/tinyasr](https://github.com/dkaraush/tinyasr) 提交 `388ffb2eb7d3ba39d9c6b39272f2d6a47b1dc454`，版权归原作者，许可为 Apache-2.0。纯 Rust，没有第三方依赖。

- 不用 crates.io 的 `tinyasr 0.1.0`：它发布于上游改用 Apache-2.0 之前，许可是 GPL-3.0，也不含之后的修复。
- 不用 git 依赖：上游仓库带全部模型，克隆约 2 GB。
- 删去了 C 接口和无 std 运行时（`src/ffi.rs`、`src/lid/ffi.rs`、`src/no_std_runtime.rs`），这些文件只在 `c-api` 特性或无 std 时编译。`Cargo.toml` 是本仓库写的精简版，`rustfmt.toml` 用来保持上游排版。仓库内的路径依赖会自动成为工作区成员，所以它的测试会随 `cargo test --workspace` 运行，Clippy 在它的 `Cargo.toml` 里关闭。

升级时从同一提交整体替换 `src/` 与 `LICENSE`，更新上面的提交号，并核对 `att-core` 模型清单里的 Hugging Face 修订与 SHA-256 是否仍与该版本兼容。然后在 `src-tauri/` 下运行 `cargo test -p att-tinyasr` 和真实模型测试。
