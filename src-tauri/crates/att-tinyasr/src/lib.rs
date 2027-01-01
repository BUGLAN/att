//! 本地 TinyASR 引擎：进程内纯 Rust 推理，不需要额外的运行库，音频不离开本机。
//!
//! 上游的每次识别只认一种语言，所以这里一个模型固定对应一种语言，由调用方给出。
//! 模型目录内是 Hugging Face 原样下载的两个 gzip 文件：识别模型 `.tzf.gz` 与 Silero VAD，加载时在内存里解压。
//! 语音检测、断句、长音频分段都由上游完成。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const SAMPLE_RATE: usize = tinyasr::SAMPLE_RATE as usize;
/// 缺模型时错误文案的首行结论。
pub const MODEL_MISSING: &str = "本地 TinyASR 模型未安装";
/// 语音检测模型在模型目录内的相对路径。
pub const VAD_FILE: &str = "models/silero_vad.onnx.gz";
/// 解压后的体积上限：正常模型约 50 MB，防止损坏或伪造的压缩包耗尽内存。
const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;
/// 推理线程上限：上游基准用 4 线程，再多收益有限。
const MAX_THREADS: usize = 4;

#[derive(Debug, Clone)]
pub struct TinyAsrConfig {
    /// 模型目录名（相对 `models_dir`）
    pub model: String,
    /// 识别模型在模型目录内的相对路径，如 `models/zh.tzf.gz`
    pub model_file: String,
    /// 识别语言，必须是该模型支持的一种
    pub language: String,
    pub models_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Transcript {
    pub text: String,
    pub segments: Vec<Segment>,
    pub duration: f64,
    pub elapsed: f64,
}

/// 模型目录；缺文件时首行是结论，其后是安装位置。
pub fn resolve_model_dir(config: &TinyAsrConfig) -> Result<PathBuf, String> {
    let dir = config.models_dir.join(&config.model);
    let files = [config.model_file.as_str(), VAD_FILE];
    if !config.model.trim().is_empty() && files.iter().all(|file| dir.join(file).is_file()) {
        return Ok(dir);
    }
    Err(format!(
        "{MODEL_MISSING}\n\
         在「设置 → 识别引擎」的模型列表里下载；离线时放到：\n\
         \t{}\n\
         目录内需要 {}。",
        dir.display(),
        files.join("、"),
    ))
}

fn unpack(path: &Path) -> Result<Vec<u8>, String> {
    let fail = |error: std::io::Error| format!("TinyASR 模型文件无法读取（{}）：{error}", path.display());
    let file = std::fs::File::open(path).map_err(fail)?;
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(std::io::BufReader::new(file))
        .take(MAX_UNPACKED_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(fail)?;
    if bytes.len() as u64 > MAX_UNPACKED_BYTES {
        return Err(format!("TinyASR 模型文件过大，可能已损坏：{}", path.display()));
    }
    Ok(bytes)
}

/// 已加载的模型；只读，可被多个识别任务共用。
pub struct LocalTinyAsr {
    models: tinyasr::Models,
    language: String,
    model_dir: PathBuf,
}

impl std::fmt::Debug for LocalTinyAsr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalTinyAsr").field("language", &self.language).field("model_dir", &self.model_dir).finish()
    }
}

impl LocalTinyAsr {
    pub fn load(config: &TinyAsrConfig) -> Result<Self, String> {
        let model_dir = resolve_model_dir(config)?;
        let asr = unpack(&model_dir.join(&config.model_file))?;
        let vad = unpack(&model_dir.join(VAD_FILE))?;
        let mut models = tinyasr::Models::load(tinyasr::Files { asr: &asr, vad: &vad })
            .map_err(|error| format!("TinyASR 模型加载失败：{error}"))?;
        models.set_threads(std::thread::available_parallelism().map_or(1, |count| count.get()).min(MAX_THREADS));
        // 语言不对时尽早报错，不留到录音之后
        tinyasr::Transcription::new(&models, &config.language, tinyasr::DEFAULT_BEAM)
            .map_err(|_| format!("TinyASR 模型 {} 不支持语言「{}」", config.model, config.language))?;
        Ok(Self { models, language: config.language.clone(), model_dir })
    }

    pub fn model_dir(&self) -> &Path {
        &self.model_dir
    }

    /// 跑一次极短推理，把首次开销提前吃掉。
    pub fn warmup(&self) {
        if let Err(error) = self.transcribe(&[0; SAMPLE_RATE / 2]) {
            tracing::warn!("TinyASR 预热失败：{error}");
        }
    }

    pub fn transcribe(&self, samples: &[i16]) -> Result<Transcript, String> {
        self.transcribe_with_progress(samples, &mut |_, _| true)?.ok_or_else(|| "识别被中止".to_string())
    }

    /// 逐句识别。每句之前回调（已处理样本数, 总样本数）；回调返回 `false` 时停下并返回 `None`。
    pub fn transcribe_with_progress(
        &self,
        samples: &[i16],
        on_chunk: &mut dyn FnMut(usize, usize) -> bool,
    ) -> Result<Option<Transcript>, String> {
        let started = Instant::now();
        let total = samples.len();
        let mut recognition = tinyasr::Transcription::new(&self.models, &self.language, tinyasr::DEFAULT_BEAM)?;
        let audio: Vec<f32> = samples.iter().map(|&sample| f32::from(sample) / 32_768.0).collect();
        recognition.push(&audio);
        drop(audio);
        recognition.finish();
        let mut pieces = Vec::new();
        loop {
            let position = (f64::from(recognition.position()) * SAMPLE_RATE as f64) as usize;
            if !on_chunk(position.min(total), total) {
                return Ok(None);
            }
            match recognition.next() {
                Some(words) => pieces.push(words),
                None => break,
            }
        }
        on_chunk(total, total);
        let mut text = String::new();
        pieces.iter().for_each(|words| append_words(&mut text, words));
        Ok(Some(Transcript {
            text: text.trim().to_string(),
            segments: pieces.iter().filter_map(|words| segment(words)).collect(),
            duration: total as f64 / SAMPLE_RATE as f64,
            elapsed: started.elapsed().as_secs_f64(),
        }))
    }
}

/// 接上一批词：`join` 的词（中文单字等）与前文直接相连，其余补一个空格。
fn append_words(text: &mut String, words: &[tinyasr::Word]) {
    for word in words {
        if !word.join && !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&word.text);
    }
}

fn segment(words: &[tinyasr::Word]) -> Option<Segment> {
    let (first, last) = (words.first()?, words.last()?);
    let mut text = String::new();
    append_words(&mut text, words);
    let text = text.trim().to_string();
    (!text.is_empty()).then(|| Segment { start: first.start.into(), end: last.end.into(), text })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn config(models_dir: PathBuf) -> TinyAsrConfig {
        TinyAsrConfig {
            model: "tinyasr-zh".into(),
            model_file: "models/zh.tzf.gz".into(),
            language: "zh".into(),
            models_dir,
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("att-tinyasr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn word(text: &str, start: f32, end: f32, join: bool) -> tinyasr::Word {
        tinyasr::Word { text: text.into(), start, end, join }
    }

    #[test]
    fn 缺模型或缺语音检测文件_给出结论与安装位置() {
        let dir = temp_dir("missing");
        let config = config(dir.clone());
        let error = LocalTinyAsr::load(&config).unwrap_err();
        assert_eq!(error.lines().next(), Some(MODEL_MISSING));
        assert!(error.contains("设置 → 识别引擎") && error.contains("tinyasr-zh"), "{error}");
        std::fs::create_dir_all(dir.join("tinyasr-zh/models")).unwrap();
        std::fs::write(dir.join("tinyasr-zh/models/zh.tzf.gz"), b"x").unwrap();
        assert!(resolve_model_dir(&config).is_err(), "只有识别模型不算装好");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 模型损坏_报具体原因而不是崩溃() {
        let dir = temp_dir("broken");
        let config = config(dir.clone());
        let models = dir.join("tinyasr-zh/models");
        std::fs::create_dir_all(&models).unwrap();
        for file in ["zh.tzf.gz", "silero_vad.onnx.gz"] {
            std::fs::write(models.join(file), b"not gzip").unwrap();
        }
        let error = LocalTinyAsr::load(&config).unwrap_err();
        assert!(error.contains("无法读取") && error.contains("zh.tzf.gz"), "{error}");
        for file in ["zh.tzf.gz", "silero_vad.onnx.gz"] {
            let mut gz =
                flate2::write::GzEncoder::new(std::fs::File::create(models.join(file)).unwrap(), Default::default());
            gz.write_all(b"garbage").unwrap();
            gz.finish().unwrap();
        }
        let error = LocalTinyAsr::load(&config).unwrap_err();
        assert!(error.contains("模型加载失败"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 拼接词_中文相连_西文空格() {
        let mut text = String::new();
        append_words(&mut text, &[word("开", 0.0, 0.1, true), word("会。", 0.1, 0.2, true)]);
        append_words(&mut text, &[word("Use", 1.0, 1.1, false), word("Rust.", 1.1, 1.5, false)]);
        assert_eq!(text, "开会。 Use Rust.");
        assert_eq!(segment(&[]), None);
        let only = segment(&[word("开", 0.5, 0.6, true), word("会", 0.6, 1.0, true)]).unwrap();
        assert_eq!((only.text.as_str(), only.start, only.end), ("开会", 0.5, 1.0));
    }
}
