//! Local CPU-only streaming voice listener using Sherpa-ONNX (Streaming Zipformer / Paraformer + Silero VAD).
//! Zero VRAM usage, zero extra API cost, supports both Skydive-style always-on mode and configurable wake-word mode.
use crate::audio::{RATE, Resampler};
use crate::config::LocalVoice;
mod front_end;
mod speaker;
mod setup;
mod intent;
pub(crate) use intent::CHAT;
mod panel;
pub use panel::serve_panel;
use crate::voice_prefs::{Mode, Preferences, Tuning};
pub use setup::voice_setup;
use front_end::VoiceInput;
use crate::listener::ListenEv;
use crate::log::Log;
use crate::phrases;
use anyhow::{Context, Result, bail};
use serde_json::json;

use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::core::{PCSTR, PCWSTR};

const ASR_RATE: u32 = 16_000;
const VAD_WINDOW: usize = 512; // 32 ms at 16 kHz (Silero VAD native window)
const PREBUF_SAMPLES: usize = 8_192; // 512 ms before Silero opens, including soft consonants
const TAIL_PAD_SAMPLES: usize = 10_240; // 640 ms zero padding to flush final streaming tokens

// ---- Sherpa-ONNX v2.0.4 C API ABI definitions (exact match with sherpa-onnx/c-api/c-api.h) ----

#[repr(C)]
#[derive(Copy, Clone)]
struct OnlineTransducerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    joiner: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct OnlineParaformerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct OnlineZipformer2CtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct OnlineNemoCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct OnlineToneCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct KaldiModelConfig {
    model_dir: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct OnlineModelConfig {
    transducer: OnlineTransducerModelConfig,
    paraformer: OnlineParaformerModelConfig,
    zipformer2_ctc: OnlineZipformer2CtcModelConfig,
    tokens: *const c_char,
    num_threads: i32,
    provider: *const c_char,
    debug: i32,
    model_type: *const c_char,
    modeling_unit: *const c_char,
    bpe_vocab: *const c_char,
    tokens_buf: *const c_char,
    tokens_buf_size: i32,
    nemo_ctc: OnlineNemoCtcModelConfig,
    t_one_ctc: OnlineToneCtcModelConfig,
    kaldi: KaldiModelConfig,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct FeatureConfig {
    sample_rate: i32,
    feature_dim: i32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct OnlineCtcFstDecoderConfig {
    graph: *const c_char,
    max_active: i32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct HomophoneReplacerConfig {
    dict_dir: *const c_char,
    lexicon: *const c_char,
    rule_fsts: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct OnlineRecognizerConfig {
    feat_config: FeatureConfig,
    model_config: OnlineModelConfig,
    decoding_method: *const c_char,
    max_active_paths: i32,
    enable_endpoint: i32,
    rule1_min_trailing_silence: f32,
    rule2_min_trailing_silence: f32,
    rule3_min_utterance_length: f32,
    hotwords_file: *const c_char,
    hotwords_score: f32,
    ctc_fst_decoder_config: OnlineCtcFstDecoderConfig,
    rule_fsts: *const c_char,
    rule_fars: *const c_char,
    blank_penalty: f32,
    hotwords_buf: *const c_char,
    hotwords_buf_size: i32,
    hr: HomophoneReplacerConfig,
}

#[repr(C)]
struct OnlineRecognizerResult {
    text: *const c_char,
    tokens: *const c_char,
    tokens_arr: *const *const c_char,
    timestamps: *mut f32,
    count: i32,
    json: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SileroVadModelConfig {
    model: *const c_char,
    threshold: f32,
    min_silence_duration: f32,
    min_speech_duration: f32,
    window_size: i32,
    max_speech_duration: f32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct TenVadModelConfig {
    model: *const c_char,
    threshold: f32,
    min_silence_duration: f32,
    min_speech_duration: f32,
    window_size: i32,
    max_speech_duration: f32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct VadModelConfig {
    silero_vad: SileroVadModelConfig,
    sample_rate: i32,
    num_threads: i32,
    provider: *const c_char,
    debug: i32,
    ten_vad: TenVadModelConfig,
}

enum OnlineRecognizer {}
enum OnlineStream {}
enum VoiceActivityDetector {}

type FnGetVersion = unsafe extern "C" fn() -> *const c_char;
type FnCreateRecognizer = unsafe extern "C" fn(*const OnlineRecognizerConfig) -> *const OnlineRecognizer;
type FnDestroyRecognizer = unsafe extern "C" fn(*const OnlineRecognizer);
type FnCreateStream = unsafe extern "C" fn(*const OnlineRecognizer) -> *const OnlineStream;
type FnDestroyStream = unsafe extern "C" fn(*const OnlineStream);
type FnAcceptWaveform = unsafe extern "C" fn(*const OnlineStream, i32, *const f32, i32);
type FnIsStreamReady = unsafe extern "C" fn(*const OnlineRecognizer, *const OnlineStream) -> i32;
type FnDecodeStream = unsafe extern "C" fn(*const OnlineRecognizer, *const OnlineStream);
type FnGetResult = unsafe extern "C" fn(*const OnlineRecognizer, *const OnlineStream) -> *const OnlineRecognizerResult;
type FnDestroyResult = unsafe extern "C" fn(*const OnlineRecognizerResult);
type FnIsEndpoint = unsafe extern "C" fn(*const OnlineRecognizer, *const OnlineStream) -> i32;
type FnInputFinished = unsafe extern "C" fn(*const OnlineStream);
type FnCreateVad = unsafe extern "C" fn(*const VadModelConfig, f32) -> *const VoiceActivityDetector;
type FnDestroyVad = unsafe extern "C" fn(*const VoiceActivityDetector);
type FnVadAccept = unsafe extern "C" fn(*const VoiceActivityDetector, *const f32, i32);
type FnVadDetected = unsafe extern "C" fn(*const VoiceActivityDetector) -> i32;
type FnVadEmpty = unsafe extern "C" fn(*const VoiceActivityDetector) -> i32;
type FnVadPop = unsafe extern "C" fn(*const VoiceActivityDetector);
type FnVadClear = unsafe extern "C" fn(*const VoiceActivityDetector);
type FnVadReset = unsafe extern "C" fn(*const VoiceActivityDetector);

struct SherpaLib {
    deps: Vec<HMODULE>,
    main: HMODULE,
    get_version: FnGetVersion,
    create_recognizer: FnCreateRecognizer,
    destroy_recognizer: FnDestroyRecognizer,
    create_stream: FnCreateStream,
    destroy_stream: FnDestroyStream,
    accept_waveform: FnAcceptWaveform,
    is_stream_ready: FnIsStreamReady,
    decode_stream: FnDecodeStream,
    get_result: FnGetResult,
    destroy_result: FnDestroyResult,
    is_endpoint: FnIsEndpoint,
    input_finished: FnInputFinished,
    create_vad: FnCreateVad,
    destroy_vad: FnDestroyVad,
    vad_accept: FnVadAccept,
    vad_detected: FnVadDetected,
    vad_empty: FnVadEmpty,
    vad_pop: FnVadPop,
    vad_clear: FnVadClear,
    vad_reset: FnVadReset,
}

impl Drop for SherpaLib {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.main);
            for h in self.deps.drain(..).rev() {
                let _ = FreeLibrary(h);
            }
        }
    }
}

fn wide(p: &OsStr) -> Vec<u16> {
    p.encode_wide().chain(std::iter::once(0)).collect()
}

fn load_dll(path: &Path) -> Result<HMODULE> {
    let w = wide(path.as_os_str());
    unsafe { LoadLibraryW(PCWSTR(w.as_ptr())) }.with_context(|| format!("无法加载动态库 {}", path.display()))
}

unsafe fn sym<T: Copy>(h: HMODULE, name: &'static [u8]) -> Result<T> {
    let Some(p) = (unsafe { GetProcAddress(h, PCSTR(name.as_ptr())) }) else {
        bail!("动态库缺少导出符号 {}", String::from_utf8_lossy(&name[..name.len().saturating_sub(1)]));
    };
    Ok(unsafe { std::mem::transmute_copy::<*const c_void, T>(&(p as *const c_void)) })
}

impl SherpaLib {
    fn load(dll_dir: &Path) -> Result<Self> {
        let c_api = dll_dir.join("sherpa-onnx-c-api.dll");
        if !c_api.exists() {
            bail!("未找到 {}，请将 sherpa-onnx Windows CPU 动态库放入该目录", c_api.display());
        }
        // Pre-load dependent DLLs from dll_dir so Windows resolves them without modifying PATH.
        let mut deps = vec![];
        for dep in ["onnxruntime_providers_shared.dll", "onnxruntime.dll"] {
            let p = dll_dir.join(dep);
            if p.exists() {
                deps.push(load_dll(&p)?);
            }
        }
        let main = load_dll(&c_api)?;
        unsafe {
            Ok(Self {
                deps,
                main,
                get_version: sym(main, b"SherpaOnnxGetVersionStr\0")?,
                create_recognizer: sym(main, b"SherpaOnnxCreateOnlineRecognizer\0")?,
                destroy_recognizer: sym(main, b"SherpaOnnxDestroyOnlineRecognizer\0")?,
                create_stream: sym(main, b"SherpaOnnxCreateOnlineStream\0")?,
                destroy_stream: sym(main, b"SherpaOnnxDestroyOnlineStream\0")?,
                accept_waveform: sym(main, b"SherpaOnnxOnlineStreamAcceptWaveform\0")?,
                is_stream_ready: sym(main, b"SherpaOnnxIsOnlineStreamReady\0")?,
                decode_stream: sym(main, b"SherpaOnnxDecodeOnlineStream\0")?,
                get_result: sym(main, b"SherpaOnnxGetOnlineStreamResult\0")?,
                destroy_result: sym(main, b"SherpaOnnxDestroyOnlineRecognizerResult\0")?,
                is_endpoint: sym(main, b"SherpaOnnxOnlineStreamIsEndpoint\0")?,
                input_finished: sym(main, b"SherpaOnnxOnlineStreamInputFinished\0")?,
                create_vad: sym(main, b"SherpaOnnxCreateVoiceActivityDetector\0")?,
                destroy_vad: sym(main, b"SherpaOnnxDestroyVoiceActivityDetector\0")?,
                vad_accept: sym(main, b"SherpaOnnxVoiceActivityDetectorAcceptWaveform\0")?,
                vad_detected: sym(main, b"SherpaOnnxVoiceActivityDetectorDetected\0")?,
                vad_empty: sym(main, b"SherpaOnnxVoiceActivityDetectorEmpty\0")?,
                vad_pop: sym(main, b"SherpaOnnxVoiceActivityDetectorPop\0")?,
                vad_clear: sym(main, b"SherpaOnnxVoiceActivityDetectorClear\0")?,
                vad_reset: sym(main, b"SherpaOnnxVoiceActivityDetectorReset\0")?,
            })
        }
    }

    fn version(&self) -> String {
        unsafe {
            let p = (self.get_version)();
            if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
        }
    }
}

// ---- Model file auto-discovery ----

#[derive(Debug, Clone)]
enum ModelFiles {
    Transducer { encoder: PathBuf, decoder: PathBuf, joiner: PathBuf, tokens: PathBuf, bpe_vocab: Option<PathBuf> },
    Paraformer { encoder: PathBuf, decoder: PathBuf, tokens: PathBuf },
    Zipformer2Ctc { model: PathBuf, tokens: PathBuf },
}

fn pick_onnx(files: &[PathBuf], prefix: &str, prefer_int8: bool) -> Option<PathBuf> {
    let mut matches: Vec<&PathBuf> = files
        .iter()
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
            name.ends_with(".onnx") && (prefix.is_empty() || name.starts_with(prefix))
        })
        .collect();
    matches.sort();
    let is_int8 = |p: &&PathBuf| p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase().contains(".int8.");
    matches.iter().find(|p| is_int8(p) == prefer_int8).or_else(|| matches.first()).map(|p| (*p).clone())
}

fn discover_model(dir: &Path) -> Result<ModelFiles> {
    if !dir.is_dir() {
        bail!("本地语音模型目录不存在：{}", dir.display());
    }
    let tokens = dir.join("tokens.txt");
    if !tokens.exists() {
        bail!("模型目录缺少 tokens.txt：{}", dir.display());
    }
    let files: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("无法读取模型目录 {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    let encoder = pick_onnx(&files, "encoder", true);
    let decoder = pick_onnx(&files, "decoder", false);
    let joiner = pick_onnx(&files, "joiner", true);
    let bpe_vocab = ["bpe.vocab", "bpe.model"].into_iter().map(|n| dir.join(n)).find(|p| p.exists());
    if let (Some(encoder), Some(decoder), Some(joiner)) = (encoder.clone(), decoder.clone(), joiner) {
        return Ok(ModelFiles::Transducer { encoder, decoder, joiner, tokens, bpe_vocab });
    }
    if let (Some(encoder), Some(decoder)) = (encoder, decoder) {
        return Ok(ModelFiles::Paraformer { encoder, decoder, tokens });
    }
    if let Some(model) = pick_onnx(&files, "model", true).or_else(|| pick_onnx(&files, "", true)) {
        return Ok(ModelFiles::Zipformer2Ctc { model, tokens });
    }
    bail!("模型目录 {} 中未找到可用的流式 ONNX 模型文件", dir.display())
}

/// Parse non-comment hotword lines from a UTF-8 file.
fn read_hotword_lines(path: &str) -> Vec<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return vec![];
    }
    let Ok(raw) = std::fs::read_to_string(trimmed) else {
        return vec![];
    };
    raw.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#') && !s.starts_with("//"))
        .map(String::from)
        .collect()
}

/// Tokenize human-readable hotwords (e.g. `剪映 :2.0`, `DeepSeek :2.0`) directly against the model's
/// `tokens.txt` so SentencePiece (`▁`) models like 2026 X-ASR 160ms and plain CJK+BPE models both
/// boost every Chinese and English hotword with zero missing-token warnings.
fn encode_hotwords_for_model(lines: &[String], tokens_path: &Path) -> (Option<String>, usize) {
    if lines.is_empty() {
        return (None, 0);
    }
    let Ok(raw_tokens) = std::fs::read_to_string(tokens_path) else {
        return (None, 0);
    };
    let mut exact = std::collections::HashSet::<String>::new();
    let mut lower = std::collections::HashMap::<String, String>::new();
    let mut max_len = 1usize;
    for line in raw_tokens.lines() {
        let Some(tok) = line.split_whitespace().next() else { continue };
        if tok.starts_with('<') && tok.ends_with('>') {
            continue;
        }
        let stripped = tok.strip_prefix('▁').unwrap_or(tok);
        max_len = max_len.max(stripped.chars().count());
        exact.insert(tok.to_string());
        lower.entry(tok.to_lowercase()).or_insert_with(|| tok.to_string());
    }
    let lookup = |cand: &str| -> Option<String> {
        if exact.contains(cand) {
            Some(cand.to_string())
        } else {
            lower.get(&cand.to_lowercase()).cloned()
        }
    };

    let mut encoded = vec![];
    for line in lines {
        // Preserve optional trailing Sherpa weight (e.g. `:2.0`).
        let mut parts: Vec<&str> = line.split_whitespace().collect();
        let weight = if parts.len() >= 2 && parts.last().is_some_and(|p| p.starts_with(':')) {
            parts.pop()
        } else {
            None
        };
        let phrase = parts.join(" ");
        let chars: Vec<char> = phrase.chars().collect();
        let mut toks = vec![];
        let mut i = 0usize;
        let mut word_start = true;
        let mut ok = !chars.is_empty();
        while i < chars.len() {
            if chars[i].is_whitespace() {
                word_start = true;
                i += 1;
                continue;
            }
            let is_ascii_word = chars[i].is_ascii_alphanumeric();
            let mut matched = None;
            let limit = (chars.len() - i).min(max_len);
            for len in (1..=limit).rev() {
                let slice: String = chars[i..i + len].iter().collect();
                if slice.chars().any(char::is_whitespace) {
                    continue;
                }
                let with_sp = format!("▁{slice}");
                let hit = if word_start || !is_ascii_word {
                    lookup(&with_sp).or_else(|| lookup(&slice))
                } else {
                    lookup(&slice).or_else(|| lookup(&with_sp))
                };
                if let Some(t) = hit {
                    matched = Some((len, t));
                    break;
                }
            }
            if let Some((len, t)) = matched {
                toks.push(t);
                i += len;
                word_start = !is_ascii_word;
            } else {
                ok = false;
                break;
            }
        }
        if ok && !toks.is_empty() {
            let mut out = toks.join(" ");
            if let Some(w) = weight {
                out.push(' ');
                out.push_str(w);
            }
            encoded.push(out);
        }
    }
    if encoded.is_empty() {
        (None, 0)
    } else {
        let count = encoded.len();
        let mut buf = encoded.join("\n");
        buf.push('\n');
        (Some(buf), count)
    }
}

/// Diagnostic summary for `sayhand check`.
pub fn check_files(cfg: &LocalVoice) -> Vec<String> {
    let dll = Path::new(&cfg.dll_dir).join("sherpa-onnx-c-api.dll");
    let ort = Path::new(&cfg.dll_dir).join("onnxruntime.dll");
    let mut lines = vec![format!(
        "动态库：{}（sherpa-onnx-c-api.dll {}，onnxruntime.dll {}）",
        cfg.dll_dir,
        if dll.exists() { "就绪" } else { "缺失" },
        if ort.exists() { "就绪" } else { "缺失" }
    )];
    match discover_model(Path::new(&cfg.model_dir)) {
        Ok(ModelFiles::Transducer { encoder, .. }) => lines.push(format!("流式模型：Zipformer/Transducer 就绪（{}）", encoder.file_name().unwrap_or_default().to_string_lossy())),
        Ok(ModelFiles::Paraformer { encoder, .. }) => lines.push(format!("流式模型：Paraformer 就绪（{}）", encoder.file_name().unwrap_or_default().to_string_lossy())),
        Ok(ModelFiles::Zipformer2Ctc { model, .. }) => lines.push(format!("流式模型：Zipformer2 CTC 就绪（{}）", model.file_name().unwrap_or_default().to_string_lossy())),
        Err(e) => lines.push(format!("流式模型：未就绪（{e:#}）")),
    }
    if cfg.hotwords_file.trim().is_empty() {
        lines.push("热词增强：未配置".into());
    } else {
        let raw_lines = read_hotword_lines(&cfg.hotwords_file);
        let tokens_path = Path::new(&cfg.model_dir).join("tokens.txt");
        let (_, encoded_n) = encode_hotwords_for_model(&raw_lines, &tokens_path);
        if encoded_n > 0 {
            lines.push(format!("热词增强：就绪（{encoded_n}/{} 条生效，权重 {:.1}，{}）", raw_lines.len(), cfg.hotwords_score, cfg.hotwords_file));
        } else if Path::new(&cfg.hotwords_file).exists() {
            lines.push(format!("热词增强：无可用词条（{}）", cfg.hotwords_file));
        } else {
            lines.push(format!("热词增强：文件不存在（{}）", cfg.hotwords_file));
        }
    }
    if cfg.vad_model.trim().is_empty() {
        lines.push("语音检测：能量门限 VAD（未配置 Silero VAD）".into());
    } else {
        let ok = Path::new(&cfg.vad_model).exists();
        lines.push(format!("语音检测：Silero VAD {}（{}）", if ok { "就绪" } else { "缺失，将回退能量检测" }, cfg.vad_model));
    }
    let denoise = if Path::new(&cfg.denoise_model).is_file() { "GTCRN 就绪" } else { "未启用" };
    lines.push(format!("本地降噪：{denoise}"));
    let status = match speaker::Profile::load(Path::new(&cfg.speaker_profile)) {
        Ok(Some(_)) if !Path::new(&cfg.speaker_model).is_file() => "模型缺失，无法开始核对".into(),
        Ok(Some(profile)) => format!("已启用（{} 个麦克风样本）", profile.microphones().len()),
        Ok(None) => "未录入，运行 sayhand voice 设置".into(),
        Err(e) => format!("加载失败：{e:#}"),
    };
    lines.push(format!("声纹过滤：{status}"));
    lines
}

/// Convert a path to CString for sherpa-onnx C API.
/// Prefers a relative path under current_dir when it is pure ASCII, avoiding ANSI codepage quirks on Chinese Windows paths.
fn path_cstr(p: &Path) -> Result<CString> {
    let candidate = std::env::current_dir()
        .ok()
        .and_then(|cwd| p.strip_prefix(&cwd).ok().map(Path::to_path_buf))
        .filter(|rel| rel.to_str().is_some_and(|s| s.is_ascii()))
        .unwrap_or_else(|| p.to_path_buf());
    let s = candidate.to_str().with_context(|| format!("路径不是有效 UTF-8：{}", p.display()))?;
    CString::new(s).context("路径包含非法空字符")
}

// ---- Owned RAII Engine ----

struct Engine {
    lib: SherpaLib,
    recognizer: *const OnlineRecognizer,
    stream: std::cell::Cell<*const OnlineStream>,
    version: String,
    hotwords_active: bool,
    hotwords_count: usize,
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe {
            if !self.stream.get().is_null() {
                (self.lib.destroy_stream)(self.stream.get());
            }
            if !self.recognizer.is_null() {
                (self.lib.destroy_recognizer)(self.recognizer);
            }
        }
    }
}

impl Engine {
    fn new(cfg: &LocalVoice) -> Result<Self> {
        let lib = SherpaLib::load(Path::new(&cfg.dll_dir))?;
        let version = lib.version();
        let files = discover_model(Path::new(&cfg.model_dir))?;
        let provider = CString::new("cpu")?;
        let greedy = CString::new("greedy_search")?;
        let beam = CString::new("modified_beam_search")?;
        let empty = CString::new("")?;
        let tokens_path = match &files {
            ModelFiles::Transducer { tokens, .. } | ModelFiles::Paraformer { tokens, .. } | ModelFiles::Zipformer2Ctc { tokens, .. } => tokens,
        };
        let raw_hw_lines = read_hotword_lines(&cfg.hotwords_file);
        let (hw_buf_str, hw_count) = encode_hotwords_for_model(&raw_hw_lines, tokens_path);
        let hw_cstr = hw_buf_str.as_deref().and_then(|s| CString::new(s).ok());

        let mut c_strings: Vec<CString> = vec![];
        let mut hold = |p: &Path| -> Result<*const c_char> {
            let cs = path_cstr(p)?;
            let ptr = cs.as_ptr();
            c_strings.push(cs);
            Ok(ptr)
        };

        let mut rec_cfg: OnlineRecognizerConfig = unsafe { std::mem::zeroed() };
        rec_cfg.feat_config = FeatureConfig { sample_rate: ASR_RATE as i32, feature_dim: 80 };
        rec_cfg.model_config.num_threads = cfg.threads as i32;
        rec_cfg.model_config.provider = provider.as_ptr();
        rec_cfg.model_config.debug = 0;
        rec_cfg.decoding_method = greedy.as_ptr();
        rec_cfg.max_active_paths = 4;
        rec_cfg.enable_endpoint = 1;
        rec_cfg.rule1_min_trailing_silence = 2.4;
        rec_cfg.rule2_min_trailing_silence = cfg.endpoint_pause_s;
        rec_cfg.rule3_min_utterance_length = 20.0;
        rec_cfg.hotwords_file = empty.as_ptr();
        rec_cfg.hotwords_score = cfg.hotwords_score;

        let mut is_transducer = false;
        match &files {
            ModelFiles::Transducer { encoder, decoder, joiner, tokens, bpe_vocab } => {
                is_transducer = true;
                rec_cfg.model_config.transducer.encoder = hold(encoder)?;
                rec_cfg.model_config.transducer.decoder = hold(decoder)?;
                rec_cfg.model_config.transducer.joiner = hold(joiner)?;
                rec_cfg.model_config.tokens = hold(tokens)?;
                if let Some(bpe) = bpe_vocab
                    && bpe.extension().is_some_and(|e| e == "vocab")
                {
                    rec_cfg.model_config.bpe_vocab = hold(bpe)?;
                }
            }
            ModelFiles::Paraformer { encoder, decoder, tokens } => {
                rec_cfg.model_config.paraformer.encoder = hold(encoder)?;
                rec_cfg.model_config.paraformer.decoder = hold(decoder)?;
                rec_cfg.model_config.tokens = hold(tokens)?;
            }
            ModelFiles::Zipformer2Ctc { model, tokens } => {
                rec_cfg.model_config.zipformer2_ctc.model = hold(model)?;
                rec_cfg.model_config.tokens = hold(tokens)?;
            }
        }

        let mut recognizer = ptr::null();
        let mut hotwords_active = false;
        if is_transducer && let Some(hw) = &hw_cstr {
            let mut hw_cfg = rec_cfg;
            hw_cfg.decoding_method = beam.as_ptr();
            // Pre-tokenized directly against `tokens.txt`, so empty modeling_unit maps 1:1 with zero missing tokens.
            hw_cfg.model_config.modeling_unit = empty.as_ptr();
            hw_cfg.hotwords_buf = hw.as_ptr();
            hw_cfg.hotwords_buf_size = hw.as_bytes().len() as i32;
            let r = unsafe { (lib.create_recognizer)(&hw_cfg) };
            if !r.is_null() {
                recognizer = r;
                hotwords_active = true;
            }
        }
        if recognizer.is_null() {
            recognizer = unsafe { (lib.create_recognizer)(&rec_cfg) };
        }
        if recognizer.is_null() {
            bail!("初始化 Sherpa-ONNX 流式识别器失败，请检查模型目录 {}", cfg.model_dir);
        }
        let stream = unsafe { (lib.create_stream)(recognizer) };
        if stream.is_null() {
            unsafe { (lib.destroy_recognizer)(recognizer) };
            bail!("创建 Sherpa-ONNX 流式解码上下文失败");
        }

        drop(c_strings);
        Ok(Self { lib, recognizer, stream: std::cell::Cell::new(stream), version, hotwords_active, hotwords_count: if hotwords_active { hw_count } else { 0 } })
    }

    fn decode_local(&self, samples: &[f32]) {
        let stream = self.stream.get();
        unsafe {
            (self.lib.accept_waveform)(stream, ASR_RATE as i32, samples.as_ptr(), samples.len() as i32);
            while (self.lib.is_stream_ready)(self.recognizer, stream) != 0 {
                (self.lib.decode_stream)(self.recognizer, stream);
            }
        }
    }

    fn text(&self) -> String {
        unsafe {
            let res = (self.lib.get_result)(self.recognizer, self.stream.get());
            if res.is_null() { return String::new(); }
            let text = if (*res).text.is_null() { String::new() } else { CStr::from_ptr((*res).text).to_string_lossy().into_owned() };
            (self.lib.destroy_result)(res);
            text
        }
    }

    fn accept_and_decode(&self, samples: &[f32]) -> String {
        self.decode_local(samples);
        self.text()
    }

    fn finish(&self, pad: &[f32]) -> String {
        let stream = self.stream.get();
        unsafe {
            (self.lib.accept_waveform)(stream, ASR_RATE as i32, pad.as_ptr(), pad.len() as i32);
            (self.lib.input_finished)(stream);
            while (self.lib.is_stream_ready)(self.recognizer, stream) != 0 {
                (self.lib.decode_stream)(self.recognizer, stream);
            }
        }
        self.text()
    }

    /// Some streaming models emit nothing for a very quiet, short command.
    /// Retry once on the already verified audio. A retry can only interrupt
    /// or refuse an action, never start or approve one.
    fn finish_guarded(&self, pad: &[f32], verified: Option<&[f32]>) -> Result<String> {
        let text = self.finish(pad);
        self.reset_stream()?;
        if text.trim().is_empty()
            && let Some(samples) = verified.and_then(quiet_control_audio)
        {
            self.decode_local(&samples);
            let retry = self.finish(pad);
            self.reset_stream()?;
            if retry_is_control(&retry) {
                return Ok(retry);
            }
        }
        Ok(text)
    }

    fn is_endpoint(&self) -> bool {
        unsafe { (self.lib.is_endpoint)(self.recognizer, self.stream.get()) != 0 }
    }

    /// An endpoint reset can keep undecoded audio frames. Never carry them
    /// across utterances, especially after rejected speech or a mic change.
    fn reset_stream(&self) -> Result<()> {
        let fresh = unsafe { (self.lib.create_stream)(self.recognizer) };
        if fresh.is_null() { bail!("无法创建新的本地语音流"); }
        unsafe { (self.lib.destroy_stream)(self.stream.replace(fresh)) };
        Ok(())
    }
}

// ---- Pure-Rust streaming transcript gate, wake-word filter & Skydive-style actionable scorer ----

#[derive(Debug, PartialEq)]
enum GateOut {
    Note(String),
    Emit { delta: String, addressed: f64, actionable: f64 },
}

struct TextGate {
    wake_words: Vec<String>,
    wake_window: Duration,
    awake_until: Option<Instant>,
    /// Characters of the current raw recognizer text that have been skipped (e.g. wake word prefix).
    command_offset: usize,
    /// Text already emitted for the current utterance.
    emitted: String,
    /// Whether this utterance already crossed wake-word gating.
    utterance_awake: bool,
}

fn normalize_for_match(s: &str) -> (String, Vec<usize>) {
    let mut norm = String::new();
    let mut end_bytes = vec![];
    for (idx, ch) in s.char_indices() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                norm.push(lc);
                end_bytes.push(idx + ch.len_utf8());
            }
        }
    }
    (norm, end_bytes)
}

/// Find the byte offset right after a wake word (plus any trailing punctuation/space) in `raw`.
fn strip_wake_word(raw: &str, wake_words: &[String]) -> Option<usize> {
    let (norm, end_bytes) = normalize_for_match(raw);
    for w in wake_words {
        let (wn, _) = normalize_for_match(w);
        if wn.is_empty() {
            continue;
        }
        if let Some(pos) = norm.find(&wn) {
            if !matches!(&norm[..pos], "" | "嘿" | "嗨" | "你好" | "嗯" | "hey" | "hi") { continue; }
            let char_idx = norm[..pos + wn.len()].chars().count();
            if let Some(&byte_end) = end_bytes.get(char_idx.saturating_sub(1)) {
                for (rel, ch) in raw[byte_end..].char_indices() {
                    if ch.is_alphanumeric() {
                        return Some(byte_end + rel);
                    }
                }
                return Some(raw.len());
            }
        }
    }
    None
}

/// Compute newly appended suffix between previous emitted string and current command string.
fn incremental_delta(prev: &str, curr: &str) -> String {
    if let Some(rest) = curr.strip_prefix(prev) {
        return rest.to_string();
    }
    // Rare case where a token/punctuation shifted slightly: advance from longest shared char prefix.
    let shared_bytes = prev
        .char_indices()
        .zip(curr.char_indices())
        .take_while(|((_, a), (_, b))| a == b)
        .last()
        .map(|((_, _), (idx, ch))| idx + ch.len_utf8())
        .unwrap_or(0);
    if curr.len() > prev.len() && shared_bytes < curr.len() {
        curr[shared_bytes..].to_string()
    } else {
        String::new()
    }
}

fn is_control_phrase(s: &str) -> bool {
    phrases::is_stop(s)
        || phrases::is_confirm(s)
        || intent::is_refusal(&normalize_for_match(s).0)
        || phrases::is_finished(s)
        || crate::fast_cmd::match_command(s).is_some()
}

fn is_filler_only(s: &str) -> bool {
    let chars: Vec<char> = s.chars().filter(|c| c.is_alphanumeric()).collect();
    chars.is_empty() || chars.iter().all(|c| "嗯啊哦呃额哈呵诶哎哟喂".contains(*c))
}

fn score_actionable(command: &str, is_final: bool) -> (f64, f64) {
    if is_filler_only(command) {
        return (0.2, 0.0);
    }
    // Let agent.rs's 450ms phrase check handle pure stop/confirm/refusal/finished locally with 0 API calls.
    if is_control_phrase(command) {
        return (0.95, 0.1);
    }
    let meaningful = command.chars().filter(|c| c.is_alphanumeric()).count();
    if is_final {
        if meaningful >= 2 { (0.95, 0.95) } else { (0.4, 0.0) }
    } else {
        let has_clause = command.chars().any(|c| matches!(c, '，' | '。' | '？' | '！' | ',' | '.' | '?' | '!'));
        // Skydive-style mid-sentence early acting once enough intent has accumulated.
        if meaningful >= 6 || (meaningful >= 4 && has_clause) {
            (0.95, 0.85)
        } else if meaningful >= 2 {
            (0.95, 0.15)
        } else {
            (0.4, 0.0)
        }
    }
}

impl TextGate {
    fn new(wake_words: Vec<String>, wake_window_s: u64) -> Self {
        let wake_words = wake_words.into_iter().map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).collect();
        Self {
            wake_words,
            wake_window: Duration::from_secs(wake_window_s),
            awake_until: None,
            command_offset: 0,
            emitted: String::new(),
            utterance_awake: false,
        }
    }

    fn reset_utterance(&mut self) {
        self.command_offset = 0;
        self.emitted.clear();
        self.utterance_awake = false;
    }

    fn set_wake_words(&mut self, wake_words: Vec<String>) {
        self.wake_words = wake_words.into_iter().map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).collect();
        self.awake_until = None;
        self.reset_utterance();
    }

    fn update(&mut self, raw: &str, is_final: bool, busy: bool, now: Instant) -> Vec<GateOut> {
        let mut out = vec![];
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return out;
        }
        if !self.wake_words.is_empty() {
            if !self.utterance_awake {
                if self.awake_until.is_some_and(|t| now < t) {
                    self.utterance_awake = true;
                    self.command_offset = 0;
                } else if let Some(offset) = strip_wake_word(trimmed, &self.wake_words) {
                    self.utterance_awake = true;
                    self.command_offset = offset;
                    self.awake_until = Some(now + self.wake_window);
                    if self.wake_window.as_secs() > 0 {
                        out.push(GateOut::Note(format!("已唤醒（{} 秒内可直接说话）", self.wake_window.as_secs())));
                    } else {
                        out.push(GateOut::Note("已唤醒".into()));
                    }
                } else if busy && (phrases::is_stop(trimmed) || phrases::is_confirm(trimmed) || intent::is_refusal(&normalize_for_match(trimmed).0)) {
                    // Always allow instant voice stop/confirm while a task or confirmation is active.
                    self.utterance_awake = true;
                    self.command_offset = 0;
                } else {
                    return out;
                }
            } else if self.wake_window.as_secs() > 0 {
                self.awake_until = Some(now + self.wake_window);
            }
        }

        let start = self.command_offset.min(trimmed.len());
        let cmd = trimmed[trimmed.floor_char_boundary(start)..].trim_start();
        // Hold stray tokens locally. A low score alone still puts them into
        // the agent's transcript, where they can prefix the next request.
        if is_filler_only(cmd) || (!is_control_phrase(cmd) && cmd.chars().filter(|c| c.is_alphanumeric()).count() < 2) {
            return out;
        }
        let delta = incremental_delta(&self.emitted, cmd);
        if !delta.is_empty() {
            self.emitted = cmd.to_string();
        }
        if delta.is_empty() && !is_final {
            return out;
        }
        let (addressed, actionable) = score_actionable(cmd, is_final);
        if delta.is_empty() && addressed < 0.6 {
            return out;
        }
        out.push(GateOut::Emit { delta, addressed, actionable });
        out
    }
}

// ---- Public listener runner matching `listener::Listener` contract ----

/// Audio, boundaries, and device selection share one ordered channel.
pub enum Input {
    Pcm(Vec<i16>),
    Device(String),
    Reset,
}

impl From<Vec<i16>> for Input {
    fn from(chunk: Vec<i16>) -> Self {
        if chunk.is_empty() { Self::Reset } else { Self::Pcm(chunk) }
    }
}

pub fn session_settings(cfg: &LocalVoice) -> Result<Preferences> {
    let prefs = Preferences::load(Path::new(&cfg.preferences_file))?;
    let profile = speaker::Profile::load(Path::new(&cfg.speaker_profile))?;
    if prefs.mode == Mode::Noisy && profile.is_none() {
        bail!("嘈杂模式需要先录入声纹，请打开托盘中的语音设置。");
    }
    if profile.is_some() && !Path::new(&cfg.speaker_model).is_file() {
        bail!("缺少声纹模型，请检查本地模型文件。");
    }
    Ok(prefs)
}

/// Default wake words used when the user toggles wake-word mode on from the tray
/// while `[local_voice] wake_words` is empty in settings.toml.
pub fn effective_wake_words(cfg: &LocalVoice, wake_enabled: bool) -> Vec<String> {
    if !wake_enabled {
        return vec![];
    }
    if cfg.wake_words.is_empty() {
        vec![intent::WAKE.into(), "助手".into()]
    } else {
        cfg.wake_words.clone()
    }
}

pub struct LocalListener {
    pub cfg: LocalVoice,
    pub prefs: Preferences,
    pub log: Log,
    pub muted: Arc<AtomicBool>,
    pub busy: Arc<AtomicBool>,
    pub wake_enabled: Arc<AtomicBool>,
    pub shortcut_file: String,
}

impl LocalListener {
    pub async fn run(self, mut audio: mpsc::UnboundedReceiver<Input>, mut stop: oneshot::Receiver<()>, on: impl Fn(ListenEv) + Send + 'static) {
        let (tx_chunk, rx_chunk) = std::sync::mpsc::channel::<Input>();
        let (tx_stop, rx_stop) = std::sync::mpsc::channel::<()>();
        let muted = self.muted.clone();
        let worker = std::thread::Builder::new()
            .name("local-asr".into())
            .spawn(move || run_worker(self, rx_chunk, rx_stop, on));

        let Ok(handle) = worker else {
            return;
        };

        loop {
            tokio::select! {
                _ = &mut stop => {
                    let _ = tx_stop.send(());
                    break;
                }
                chunk = audio.recv() => match chunk {
                    Some(c) => {
                        // The recognizer may be loading or decoding an earlier
                        // phrase. Never queue muted samples to be heard later.
                        if matches!(c, Input::Pcm(_)) && muted.load(Ordering::Relaxed) {
                            continue;
                        }
                        if tx_chunk.send(c).is_err() {
                            break;
                        }
                    }
                    None => {
                        let _ = tx_stop.send(());
                        break;
                    }
                }
            }
        }
        let _ = tokio::task::spawn_blocking(move || handle.join()).await;
    }
}

fn quiet_control_audio(samples: &[f32]) -> Option<Vec<f32>> {
    let voice = speaker::voiced(samples);
    if !(ASR_RATE as usize / 5..=ASR_RATE as usize * 3 / 2).contains(&voice.len()) {
        return None;
    }
    let peak = voice.iter().fold(0.0f32, |p, v| p.max(v.abs()));
    if !(0.005..0.20).contains(&peak) {
        return None;
    }
    let gain = (0.8 / peak).min(16.);
    Some(voice.iter().map(|v| v * gain).collect())
}

fn retry_is_control(text: &str) -> bool {
    phrases::is_stop(text) || intent::is_refusal(&normalize_for_match(text).0)
}

fn run_worker(
    listener: LocalListener,
    rx_chunk: std::sync::mpsc::Receiver<Input>,
    rx_stop: std::sync::mpsc::Receiver<()>,
    on: impl Fn(ListenEv),
) {
    let LocalListener { cfg, prefs, log, muted, busy, wake_enabled, shortcut_file } = listener;
    let mut shortcuts = crate::shortcuts::Shortcuts::load(&shortcut_file);
    if cfg.low_priority {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
    let t0 = Instant::now();
    let engine = match Engine::new(&cfg) {
        Ok(e) => e,
        Err(e) => {
            on(ListenEv::Down { error: Some(format!("{e:#}")) });
            return;
        }
    };
    let mut input = match VoiceInput::new(&engine, &cfg, prefs.tuning(&cfg, "")) {
        Ok(input) => input,
        Err(e) => {
            on(ListenEv::Down { error: Some(format!("{e:#}")) });
            return;
        }
    };
    let mut verifier = match speaker::Verifier::load(&engine.lib, &cfg) {
        Ok(None) if prefs.mode == Mode::Noisy => {
            on(ListenEv::Down { error: Some("嘈杂模式需要先录入声纹".into()) });
            return;
        }
        Ok(v) => v,
        Err(e) => {
            on(ListenEv::Down { error: Some(format!("声纹核对不可用：{e:#}")) });
            return;
        }
    };
    let load_ms = t0.elapsed().as_millis() as u64;
    let mut cur_wake = wake_enabled.load(Ordering::Relaxed);
    let mut active_wake_words = effective_wake_words(&cfg, cur_wake || prefs.mode == Mode::Noisy);
    log.ev(
        "local_asr_ready",
        json!({
            "ms": load_ms,
            "sherpa_version": engine.version,
            "silero_vad": input.silero(),
            "denoising": input.denoising(),
            "speaker_filter": verifier.is_some(),
            "hotwords": engine.hotwords_active,
            "hotwords_count": engine.hotwords_count,
            "mode": prefs.mode,
            "threads": cfg.threads,
            "wake_words": active_wake_words.len(),
        }),
    );
    on(ListenEv::SpeakerFilter(verifier.is_some()));
    on(ListenEv::Up { ms: load_ms, sees: false });

    let tail_pad = vec![0.0f32; TAIL_PAD_SAMPLES];
    let mut total_samples = 0u64;
    let mut was_muted = false;
    let mut logged_audio = false;
    let mut last_cmd_at: Option<Instant> = None;
    let mut gate = TextGate::new(if prefs.mode == Mode::Noisy { vec![] } else { active_wake_words.clone() }, cfg.wake_window_s);

    let emit_all = |outs: Vec<GateOut>, end_ms: u64| {
        for o in outs {
            match o {
                GateOut::Note(t) => on(ListenEv::Note(t)),
                GateOut::Emit { delta, addressed, actionable } => {
                    if !delta.is_empty() {
                        on(ListenEv::Heard { text: delta, end_ms });
                    }
                    on(ListenEv::Decision { addressed, actionable, think: false });
                }
            }
        }
    };

    loop {
        if rx_stop.try_recv().is_ok() {
            break;
        }
        let chunk = match rx_chunk.recv_timeout(Duration::from_millis(50)) {
            Ok(c) => c,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let want_wake = wake_enabled.load(Ordering::Relaxed);
        if want_wake != cur_wake {
            last_cmd_at = None;
            cur_wake = want_wake;
            active_wake_words = effective_wake_words(&cfg, cur_wake || prefs.mode == Mode::Noisy);
            gate.set_wake_words(if prefs.mode == Mode::Noisy { vec![] } else { active_wake_words.clone() });
        }
        let chunk = match chunk {
            Input::Pcm(samples) if !muted.load(Ordering::Relaxed) => samples,
            other => {
                last_cmd_at = None;
                if !was_muted {
                    if let Err(e) = engine.reset_stream() {
                        on(ListenEv::Down { error: Some(format!("{e:#}")) });
                        return;
                    }
                    input.reset();
                    gate = TextGate::new(if prefs.mode == Mode::Noisy { vec![] } else { active_wake_words.clone() }, cfg.wake_window_s);
                    on(ListenEv::VoiceLevel(0.0));
                }
                if let Input::Device(name) = other {
                    let tuning = prefs.tuning(&cfg, &name);
                    if let Err(e) = input.change_device(&cfg, tuning) {
                        on(ListenEv::Down { error: Some(format!("{e:#}")) });
                        return;
                    }
                    if let Some(v) = &mut verifier { v.select_device(&name); }
                    log.ev("voice_tuning", json!({"vad": tuning.vad, "wet": tuning.wet, "silence": tuning.silence}));
                }
                was_muted = true;
                continue;
            }
        };
        if !logged_audio {
            logged_audio = true;
            log.audio_started();
        }
        was_muted = false;
        total_samples += chunk.len() as u64;
        let end_ms = total_samples * 1000 / RATE as u64;
        let mut stream = Ok(());
        let result = input.feed(&chunk, |part| {
            if stream.is_err() { return; }
            let busy = busy.load(Ordering::Relaxed);
            let now = Instant::now();
            let level = part.delta.iter().fold(0.0f32, |peak, v| peak.max(v.abs()));
            on(ListenEv::VoiceLevel(if part.end { 0.0 } else { level }));
            // A complete, checked utterance is required before passing any
            // words to the agent in guarded modes, including quick requests.
            if verifier.is_some() || prefs.mode != Mode::Quiet {
                // Consume 32 ms at a time instead of decoding the full backlog
                // after speech stops. No partial text leaves the local decoder.
                engine.decode_local(part.delta);
                if !part.end { return; }
                let checked = Instant::now();
                if let Some(verifier) = &verifier {
                    let checked_v = verifier.check(part.all);
                    let (accepted, score, threshold, ms, reason, mic_matched) = match &checked_v {
                        Ok(r) => (r.accepted, (r.score * 1000.0).round() / 1000.0, r.threshold, r.ms, r.reason, r.mic_matched),
                        Err(_) => (false, 0.0, cfg.speaker_threshold, 0, "error", false),
                    };
                    log.ev("voice_check", json!({"accepted": accepted, "score": score, "threshold": threshold, "ms": ms, "reason": reason, "mic_matched": mic_matched, "error": checked_v.is_err()}));
                    if !accepted || muted.load(Ordering::Relaxed) {
                        last_cmd_at = None;
                        stream = engine.reset_stream();
                        if !muted.load(Ordering::Relaxed) { on(ListenEv::VoiceRejected { error: checked_v.is_err() }); }
                        return;
                    }
                }
                let text = match engine.finish_guarded(&tail_pad, verifier.as_ref().map(|_| part.all)) {
                    Ok(text) => text,
                    Err(e) => {
                        stream = Err(e);
                        return;
                    }
                };
                if !muted.load(Ordering::Relaxed) {
                    log.ev("local_final", json!({"compute_ms": checked.elapsed().as_millis()}));
                    let in_followup = prefs.mode == Mode::Office && verifier.is_some()
                        && last_cmd_at.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(25));
                    match intent::with_shortcuts(&text, prefs.mode, &active_wake_words, busy, &mut shortcuts) {
                        intent::Intent::Command(cmd) => {
                            let events = gate.update(cmd, true, busy, now);
                            let acted = events.iter().any(|v| matches!(v, GateOut::Emit { .. }));
                            last_cmd_at = (acted && !phrases::is_confirm(cmd) && !phrases::is_finished(cmd)).then_some(now);
                            emit_all(events, end_ms);
                        }
                        intent::Intent::Stop | intent::Intent::Refuse => {
                            last_cmd_at = None;
                            on(ListenEv::LocalControl { phrase: text, end_ms });
                        }
                        intent::Intent::Ignore(reason) if in_followup && reason == intent::CHAT && intent::office_reply(&text) => {
                            // One response to the last real command. Replies
                            // cannot keep the 25-second window alive.
                            last_cmd_at = None;
                            emit_all(gate.update(&text, true, busy, now), end_ms);
                        }
                        intent::Intent::Ignore(reason) => {
                            last_cmd_at = None;
                            log.ev("local_ignored", json!({"reason": reason}));
                            on(ListenEv::VoiceIgnored(reason));
                        }
                    }
                }
                gate.reset_utterance();
                return;
            }
            let raw = engine.accept_and_decode(part.delta);
            if part.end || engine.is_endpoint() {
                let text = engine.finish(&tail_pad);
                emit_all(gate.update(&text, true, busy, now), end_ms);
                stream = engine.reset_stream();
                gate.reset_utterance();
            } else {
                emit_all(gate.update(&raw, false, busy, now), end_ms);
            }
        });
        if let Err(e) = result.and(stream) {
            on(ListenEv::Down { error: Some(format!("{e:#}")) });
            return;
        }
    }

    on(ListenEv::Down { error: None });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_retry_is_limited_to_short_audio_and_negative_controls() {
        let short = vec![0.05; ASR_RATE as usize / 2];
        let amplified = quiet_control_audio(&short).unwrap();
        assert!(amplified.iter().all(|&v| (v - 0.8).abs() < 0.001));
        assert!(quiet_control_audio(&[0.; 8000]).is_none());
        assert!(quiet_control_audio(&[0.0002; 8000]).is_none());
        assert!(quiet_control_audio(&[0.3; 8000]).is_none());
        assert!(quiet_control_audio(&[0.04; 32000]).is_none());
        for text in ["停止", "取消。", "不要发送"] {
            assert!(retry_is_control(text));
        }
        for text in ["确认", "小手，确认", "打开文件", "停止播放音乐", ""] {
            assert!(!retry_is_control(text));
        }
    }

    #[test]
    fn filler_and_stray_tokens_never_reach_the_agent() {
        let mut gate = TextGate::new(vec![], 15);
        let now = Instant::now();
        for word in ["嗯", "啊啊啊", "哈哈", "。", "的", "开"] {
            assert!(gate.update(word, false, false, now).is_empty());
            assert!(gate.update(word, true, false, now).is_empty());
        }
        assert!(matches!(gate.update("开始", true, false, now).as_slice(),
            [GateOut::Emit { delta, .. }] if delta == "开始"));
        gate.reset_utterance();
        assert!(matches!(gate.update("停", true, true, now).as_slice(),
            [GateOut::Emit { delta, .. }] if delta == "停"));
    }

    #[test]
    fn incremental_delta_handles_growth_and_revisions() {
        assert_eq!(incremental_delta("", "打开"), "打开");
        assert_eq!(incremental_delta("打开", "打开记事本"), "记事本");
        assert_eq!(incremental_delta("打开记事本", "打开记事本"), "");
        assert_eq!(incremental_delta("打开记事", "打开计算器"), "计算器");
    }

    #[test]
    fn wake_word_stripping_handles_punctuation_and_case() {
        let words = vec!["小手".into(), "Hey Sayhand".into()];
        let r = "小手，打开计算器";
        let off = strip_wake_word(r, &words).unwrap();
        assert_eq!(&r[off..], "打开计算器");

        let r2 = "嘿，hey sayhand, open notepad";
        let off2 = strip_wake_word(r2, &words).unwrap();
        assert_eq!(&r2[off2..], "open notepad");

        assert!(strip_wake_word("这把打野来帮一下", &words).is_none());
        assert!(strip_wake_word("刚刚他说小手，打开浏览器", &words).is_none());
    }

    #[test]
    fn always_on_gate_supports_early_acting_and_local_stop() {
        let mut g = TextGate::new(vec![], 15);
        let t0 = Instant::now();
        // Short 2-char prefix: addressed, low actionable (allows quick/wait for next word)
        let o1 = g.update("打开", false, false, t0);
        assert_eq!(o1, vec![GateOut::Emit { delta: "打开".into(), addressed: 0.95, actionable: 0.15 }]);
        // Mid-sentence with clause punctuation -> immediate Skydive-style speculative acting
        let o2 = g.update("打开浏览器，", false, false, t0);
        assert_eq!(o2, vec![GateOut::Emit { delta: "浏览器，".into(), addressed: 0.95, actionable: 0.85 }]);
        // Pure stop word stays low actionable so agent.rs stops locally without burning an API call
        g.reset_utterance();
        let o3 = g.update("停下", true, true, t0);
        assert_eq!(o3, vec![GateOut::Emit { delta: "停下".into(), addressed: 0.95, actionable: 0.1 }]);
    }

    #[test]
    fn wake_word_mode_ignores_chatter_and_keeps_window_open() {
        let mut g = TextGate::new(vec!["小手".into()], 15);
        let t0 = Instant::now();
        // Unrelated game chat is completely ignored
        assert!(g.update("快推中路塔别撤", true, false, t0).is_empty());
        g.reset_utterance();
        // Wake word + command works in one breath
        let o1 = g.update("小手打开记事本", true, false, t0);
        assert_eq!(
            o1,
            vec![
                GateOut::Note("已唤醒（15 秒内可直接说话）".into()),
                GateOut::Emit { delta: "打开记事本".into(), addressed: 0.95, actionable: 0.95 },
            ]
        );
        g.reset_utterance();
        // Follow-up within 15s needs no wake word
        let o2 = g.update("写上你好", true, false, t0 + Duration::from_secs(5));
        assert_eq!(o2, vec![GateOut::Emit { delta: "写上你好".into(), addressed: 0.95, actionable: 0.95 }]);
        g.reset_utterance();
        // After window expires, chatter is ignored again...
        assert!(g.update("今天天气不错", true, false, t0 + Duration::from_secs(30)).is_empty());
        g.reset_utterance();
        // ...but emergency "停" while agent is busy still passes through!
        let o3 = g.update("停", true, true, t0 + Duration::from_secs(31));
        assert_eq!(o3, vec![GateOut::Emit { delta: "停".into(), addressed: 0.95, actionable: 0.1 }]);
    }

    /// Real end-to-end test using runtime\sherpa + runtime\models (run with `cargo test local_listener::tests::real_wav_streaming -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn real_wav_streaming() {
        let runtime = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("runtime");
        let cfg = LocalVoice {
            dll_dir: runtime.join("sherpa").to_string_lossy().into_owned(),
            model_dir: runtime.join("models").join("zipformer").to_string_lossy().into_owned(),
            vad_model: runtime.join("models").join("silero_vad.onnx").to_string_lossy().into_owned(),
            threads: 2,
            ..LocalVoice::default()
        };
        let t0 = Instant::now();
        let engine = Engine::new(&cfg).expect("load real sherpa-onnx + zipformer + silero_vad");
        let load_ms = t0.elapsed().as_millis();
        let wav_path = runtime.join("models").join("zipformer").join("0.wav");
        let chunks = crate::audio::read_wav(&wav_path).expect("read test wav");
        let mut resampler = Resampler::new(RATE, ASR_RATE);
        let (mut pcm, mut out) = (vec![], vec![]);
        let t_dec = Instant::now();
        let mut first_word_ms = None;
        let mut latest = String::new();
        for c in &chunks {
            pcm.clear();
            pcm.extend(c.iter().map(|&s| s as f32 / 32768.0));
            out.clear();
            resampler.feed(&pcm, &mut out);
            let text = engine.accept_and_decode(&out);
            if !text.trim().is_empty() && first_word_ms.is_none() {
                first_word_ms = Some(t_dec.elapsed().as_millis());
            }
            if !text.is_empty() {
                latest = text;
            }
        }
        let tail = vec![0.0f32; TAIL_PAD_SAMPLES];
        let final_text = engine.accept_and_decode(&tail);
        if !final_text.is_empty() {
            latest = final_text;
        }
        let dec_ms = t_dec.elapsed().as_millis();
        println!("sherpa={} silero_vad={} load={}ms first_word={:?}ms decode_total={}ms audio_s={:.2} text={:?}", engine.version, VoiceInput::new(&engine, &cfg, Preferences::default().tuning(&cfg, "")).unwrap().silero(), load_ms, first_word_ms, dec_ms, chunks.len() as f64 * 0.04, latest);
        assert!(!latest.trim().is_empty(), "expected non-empty Chinese/English transcription from 0.wav");
    }

    /// Real end-to-end test against the 2026 160ms punctuated model + hotwords.txt.
    #[test]
    #[ignore]
    fn real_wav_160ms_hotwords() {
        let runtime = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("runtime");
        let model_dir = runtime.join("models").join("sherpa-onnx-x-asr-160ms-streaming-zipformer-transducer-zh-en-punct-int8-2026-06-05");
        let cfg = LocalVoice {
            dll_dir: runtime.join("sherpa").to_string_lossy().into_owned(),
            model_dir: model_dir.to_string_lossy().into_owned(),
            vad_model: runtime.join("models").join("silero_vad.onnx").to_string_lossy().into_owned(),
            hotwords_file: runtime.join("hotwords.txt").to_string_lossy().into_owned(),
            hotwords_score: 1.5,
            threads: 2,
            ..LocalVoice::default()
        };
        let t0 = Instant::now();
        let engine = Engine::new(&cfg).expect("load 2026 160ms punct model");
        let load_ms = t0.elapsed().as_millis();
        let wav_path = model_dir.join("test_wavs").join("0.wav");
        let chunks = crate::audio::read_wav(&wav_path).expect("read 160ms test wav");
        let mut resampler = Resampler::new(RATE, ASR_RATE);
        let (mut pcm, mut out) = (vec![], vec![]);
        let t_dec = Instant::now();
        let mut first_word_ms = None;
        let mut latest = String::new();
        for c in &chunks {
            pcm.clear();
            pcm.extend(c.iter().map(|&s| s as f32 / 32768.0));
            out.clear();
            resampler.feed(&pcm, &mut out);
            let text = engine.accept_and_decode(&out);
            if !text.trim().is_empty() && first_word_ms.is_none() {
                first_word_ms = Some(t_dec.elapsed().as_millis());
            }
            if !text.is_empty() {
                latest = text;
            }
        }
        let tail = vec![0.0f32; TAIL_PAD_SAMPLES];
        let final_text = engine.accept_and_decode(&tail);
        if !final_text.is_empty() {
            latest = final_text;
        }
        let dec_ms = t_dec.elapsed().as_millis();
        println!(
            "160ms_punct sherpa={} hotwords_active={} hotwords_count={} load={}ms first_word={:?}ms decode_total={}ms audio_s={:.2} text={:?}",
            engine.version, engine.hotwords_active, engine.hotwords_count, load_ms, first_word_ms, dec_ms, chunks.len() as f64 * 0.04, latest
        );
        assert!(!latest.trim().is_empty(), "expected non-empty transcription from 160ms model");
    }
}
#[cfg(test)]
mod voice_tests;
