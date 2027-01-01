//! 真实模型测试：需要已下载的 TinyASR 模型与 16k 单声道 WAV，默认忽略。
//!
//! `ATT_TEST_WAV` 为音频绝对路径，`ATT_MODELS_DIR` 为模型根目录，`ATT_TINYASR_MODEL` 为「目录:文件:语言」，
//! 默认 `tinyasr-zh:zh:zh`。
//!
//! `cargo test -p att-tinyasr --test real_model -- --ignored --nocapture`

use att_tinyasr::{LocalTinyAsr, TinyAsrConfig, SAMPLE_RATE};

#[test]
#[ignore = "需要 TinyASR 模型与测试音频"]
fn 真实音频_离线识别_长音频可分段与取消() {
    let wav = std::env::var("ATT_TEST_WAV").expect("缺少 ATT_TEST_WAV");
    let models_dir = std::env::var("ATT_MODELS_DIR").expect("缺少 ATT_MODELS_DIR");
    let spec = std::env::var("ATT_TINYASR_MODEL").unwrap_or_else(|_| "tinyasr-zh:zh:zh".into());
    let [model, file, language] = spec.split(':').collect::<Vec<_>>()[..] else {
        panic!("ATT_TINYASR_MODEL 格式不对")
    };
    let engine = LocalTinyAsr::load(&TinyAsrConfig {
        model: model.into(),
        model_file: format!("models/{file}.tzf.gz"),
        language: language.into(),
        models_dir: models_dir.into(),
    })
    .unwrap();
    let samples: Vec<i16> = hound::WavReader::open(wav).unwrap().samples::<i16>().map(Result::unwrap).collect();
    let once = engine.transcribe(&samples).unwrap();
    println!("[{language}] {:.1}s 音频，{:.2}s：{}", once.duration, once.elapsed, once.text);
    assert!(!once.text.is_empty());

    // 重复拼到一分钟以上：逐句推进，时间戳递增，且能中途取消
    let gap = vec![0i16; SAMPLE_RATE];
    let long: Vec<i16> =
        std::iter::repeat_n([&samples[..], &gap].concat(), 60 * SAMPLE_RATE / samples.len() + 1).flatten().collect();
    let mut steps = Vec::new();
    let full = engine.transcribe_with_progress(&long, &mut |done, _| {
        steps.push(done);
        true
    });
    let full = full.unwrap().unwrap();
    println!("[{language}] 长音频 {:.1}s，{:.2}s，{} 段", full.duration, full.elapsed, full.segments.len());
    assert!(steps.len() > 3 && steps.is_sorted(), "{steps:?}");
    assert!(full.segments.windows(2).all(|pair| pair[0].start <= pair[1].start));
    let mut calls = 0;
    let cancelled = engine.transcribe_with_progress(&long, &mut |_, _| {
        calls += 1;
        calls < 3
    });
    assert!(cancelled.unwrap().is_none());
    assert!(engine.transcribe(&vec![0; SAMPLE_RATE * 2]).unwrap().text.is_empty(), "静音不应编出文字");
}
