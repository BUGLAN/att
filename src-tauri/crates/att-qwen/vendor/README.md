# sherpa-onnx 运行库

[`c-api.h`](https://github.com/k2-fsa/sherpa-onnx/blob/v2.0.1/sherpa-onnx/c-api/c-api.h) 原样取自 k2-fsa / sherpa-onnx v2.0.1，版权归原项目所有，许可为 Apache-2.0。

`src/shim.c` 直接使用该头文件的结构体，必须与运行时加载的动态库版本一致。升级时从同一发布版本更新头文件、来源链接、`sherpa-onnx-libs.json` 中的包名、大小和 SHA-256，以及 `src/lib.rs` 中的下载地址和 `library_package_name()`。

在 `src-tauri/` 下运行 `cargo test -p att-qwen` 和真实模型测试。
