//! Owner verification. Voice samples stay in memory. Only normalized feature
//! vectors and microphone labels are stored, protected by Windows DPAPI.
use super::*;
use crate::wincrypt;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;

#[repr(C)]
struct ExtractorConfig {
    model: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
}

pub(super) struct Extractor<'a> {
    lib: &'a SherpaLib,
    model: *const c_void,
    dim: usize,
    create_stream: unsafe extern "C" fn(*const c_void) -> *const OnlineStream,
    finish: unsafe extern "C" fn(*const OnlineStream),
    ready: unsafe extern "C" fn(*const c_void, *const OnlineStream) -> i32,
    compute: unsafe extern "C" fn(*const c_void, *const OnlineStream) -> *const f32,
    free: unsafe extern "C" fn(*const f32),
    destroy: unsafe extern "C" fn(*const c_void),
}

impl Drop for Extractor<'_> {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.model) }
    }
}

impl<'a> Extractor<'a> {
    pub fn new(lib: &'a SherpaLib, cfg: &LocalVoice) -> Result<Self> {
        let path = Path::new(&cfg.speaker_model);
        if !path.is_file() {
            bail!("找不到声纹模型 {}", path.display());
        }
        let path = path_cstr(path)?;
        let config = ExtractorConfig { model: path.as_ptr(), num_threads: cfg.threads as i32, debug: 0, provider: c"cpu".as_ptr() };
        let h = lib.main;
        unsafe {
            let create: unsafe extern "C" fn(*const ExtractorConfig) -> *const c_void =
                sym(h, b"SherpaOnnxCreateSpeakerEmbeddingExtractor\0")?;
            let dimension: unsafe extern "C" fn(*const c_void) -> i32 = sym(h, b"SherpaOnnxSpeakerEmbeddingExtractorDim\0")?;
            let create_stream = sym(h, b"SherpaOnnxSpeakerEmbeddingExtractorCreateStream\0")?;
            let finish = sym(h, b"SherpaOnnxOnlineStreamInputFinished\0")?;
            let ready = sym(h, b"SherpaOnnxSpeakerEmbeddingExtractorIsReady\0")?;
            let compute = sym(h, b"SherpaOnnxSpeakerEmbeddingExtractorComputeEmbedding\0")?;
            let free = sym(h, b"SherpaOnnxSpeakerEmbeddingExtractorDestroyEmbedding\0")?;
            let destroy = sym(h, b"SherpaOnnxDestroySpeakerEmbeddingExtractor\0")?;
            let model = create(&config);
            if model.is_null() {
                bail!("声纹模型加载失败");
            }
            let dim = dimension(model) as usize;
            let extractor = Self { lib, model, dim, create_stream, finish, ready, compute, free, destroy };
            if !(1..=4096).contains(&dim) {
                bail!("声纹模型维度异常");
            }
            Ok(extractor)
        }
    }

    pub fn features(&self, samples: &[f32]) -> Result<Vec<f32>> {
        if samples.len() < ASR_RATE as usize / 5 {
            bail!("声音太短，请说完整的一句话");
        }
        unsafe {
            let stream = (self.create_stream)(self.model);
            if stream.is_null() {
                bail!("无法创建声纹分析流");
            }
            (self.lib.accept_waveform)(stream, ASR_RATE as i32, samples.as_ptr(), samples.len() as i32);
            (self.finish)(stream);
            let result = if (self.ready)(self.model, stream) != 0 { (self.compute)(self.model, stream) } else { ptr::null() };
            (self.lib.destroy_stream)(stream);
            if result.is_null() {
                bail!("未提取到有效声纹");
            }
            let v = std::slice::from_raw_parts(result, self.dim).to_vec();
            (self.free)(result);
            normalize(v)
        }
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn normalize(mut v: Vec<f32>) -> Result<Vec<f32>> {
    let norm = dot(&v, &v).sqrt();
    if !norm.is_finite() || norm < 1e-6 {
        bail!("无效的声纹特征");
    }
    v.iter_mut().for_each(|x| *x /= norm);
    Ok(v)
}

/// Remove excess pre-roll and trailing silence for verification only.
/// Short commands need extra context around their unvoiced consonants.
pub(super) fn voiced(samples: &[f32]) -> &[f32] {
    const FRAME: usize = ASR_RATE as usize / 100;
    let power = |f: &[f32]| dot(f, f);
    let peak = samples.chunks(FRAME).map(power).fold(0.0, f32::max);
    let audible = |f: &[f32]| power(f) > (peak * 0.003).max(1e-6);
    let Some(first) = samples.chunks(FRAME).position(audible) else { return &[] };
    let last = samples.chunks(FRAME).rposition(audible).unwrap_or(first);
    let pad = if last - first < 100 { 15 } else { 5 };
    &samples[first.saturating_sub(pad) * FRAME..((last + 1 + pad) * FRAME).min(samples.len())]
}

/// Silero intentionally holds a sentence open over short pauses. A second
/// speaker can join during that hold, even with a one-word confirmation.
/// Check both sides of a distinct pause, but keep the sentence intact for ASR.
#[allow(dead_code)]
fn at_pauses(voice: &[f32]) -> Vec<&[f32]> {
    const FRAME: usize = ASR_RATE as usize / 100;
    const GAP: usize = 14; // 140 ms below -30 dB relative to the strongest frame
    const MIN: usize = 38; // retain enough context for the speaker model
    let power = |frame: &[f32]| dot(frame, frame);
    let floor = (voice.chunks(FRAME).map(power).fold(0.0, f32::max) * 0.001).max(1e-6);
    let mut parts = Vec::new();
    let mut prev = None;
    let mut start = 0;
    for (i, frame) in voice.chunks(FRAME).enumerate() {
        if power(frame) <= floor {
            continue;
        }
        if let Some(last) = prev {
            let split = (last + i + 1) / 2;
            if i - last > GAP && split - start >= MIN && voice.len() >= (split + MIN) * FRAME {
                parts.push(&voice[start * FRAME..split * FRAME]);
                start = split;
            }
        }
        prev = Some(i);
    }
    parts.push(&voice[start * FRAME..]);
    parts
}

#[derive(Serialize, Deserialize)]
struct Reference {
    mic: String,
    vector: Vec<f32>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Profile {
    references: Vec<Reference>,
}

const MAGIC: &[u8] = b"SayHand-voice-v1\0";

impl Profile {
    pub fn clear(path: &Path) -> Result<()> {
        if !fs::read(path)?.starts_with(MAGIC) {
            bail!("文件不是 SayHand 声纹，已保留原文件");
        }
        fs::remove_file(path)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Option<Self>> {
        let bytes = match fs::read(path) {
            Ok(v) => v,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("无法读取声纹文件"),
        };
        let sealed = bytes.strip_prefix(MAGIC).context("无法识别声纹文件")?;
        let plain = wincrypt::unseal(sealed).context("请用录入时的 Windows 账户打开声纹")?;
        let mut profile: Self = serde_json::from_slice(&plain).context("声纹文件已损坏")?;
        let dim = profile.references.first().context("缺少声纹样本")?.vector.len();
        for r in &mut profile.references {
            if r.vector.len() != dim {
                bail!("声纹特征维度不一致");
            }
            r.vector = normalize(std::mem::take(&mut r.vector))?;
        }
        Ok(Some(profile))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        use std::io::Write;
        let sealed = wincrypt::seal(&serde_json::to_vec(self)?)?;
        let temp = path.with_extension(format!("dat.{}.tmp", std::process::id()));
        let mut f = fs::File::create_new(&temp)?;
        let result = (|| -> Result<()> {
            f.write_all(MAGIC)?;
            f.write_all(&sealed)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&temp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result.context("无法保存声纹文件")
    }

    pub fn microphones(&self) -> Vec<&str> {
        self.references.iter().map(|r| r.mic.as_str()).collect()
    }

    pub fn enroll(&mut self, mic: String, vectors: &[Vec<f32>]) -> Result<()> {
        if vectors.len() < 3 {
            bail!("需要三次独立采样");
        }
        let mut sum = vec![0.; vectors[0].len()];
        for (i, v) in vectors.iter().enumerate() {
            if v.len() != sum.len() || vectors[..i].iter().any(|prev| dot(prev, v) < 0.50) {
                bail!("三段声音不够一致，请在无人插话时重试");
            }
            for (s, x) in sum.iter_mut().zip(v) {
                *s += x;
            }
        }
        let vector = normalize(sum)?;
        if !self.references.is_empty() && self.score(&vector) < 0.48 {
            bail!("与已录入的声纹差异过大，原记录未改动。请在安静环境下重试");
        }
        self.references.retain(|r| r.mic != mic);
        self.references.push(Reference { mic, vector });
        Ok(())
    }

    fn score(&self, v: &[f32]) -> f32 {
        self.references.iter().filter(|r| r.vector.len() == v.len()).map(|r| dot(&r.vector, v)).fold(-1.0, f32::max)
    }
}

pub(super) struct Verifier<'a> {
    extractor: Extractor<'a>,
    profile: Profile,
    threshold: f32,
    selected: Option<usize>,
}

pub(super) struct VerifyResult {
    pub accepted: bool,
    pub score: f32,
    pub threshold: f32,
    pub ms: u64,
    pub reason: &'static str,
    pub mic_matched: bool,
}

impl<'a> Verifier<'a> {
    pub fn load(lib: &'a SherpaLib, cfg: &LocalVoice) -> Result<Option<Self>> {
        let Some(profile) = Profile::load(Path::new(&cfg.speaker_profile))? else { return Ok(None) };
        let extractor = Extractor::new(lib, cfg)?;
        if profile.references[0].vector.len() != extractor.dim {
            bail!("声纹和模型不匹配，请重新录入");
        }
        Ok(Some(Self { extractor, profile, threshold: cfg.speaker_threshold, selected: None }))
    }

    /// Prefer the exact microphone's profile. A new microphone can still
    /// match an existing owner until an additional profile has been enrolled.
    pub fn select_device(&mut self, name: &str) {
        self.selected = self.profile.references.iter().position(|r| r.mic == name);
    }

    fn similarity(&self, v: &[f32]) -> f32 {
        self.selected.map_or_else(|| self.profile.score(v), |i| dot(&self.profile.references[i].vector, v))
    }

    pub fn verify(&self, samples: &[f32]) -> Result<bool> {
        Ok(self.check(samples)?.accepted)
    }

    /// Verify speaker identity with full diagnostics. Avoids sub-second edge/pause
    /// slicing on 1-3 s commands (which caused high false-rejection on Bluetooth HFP mics).
    pub fn check(&self, samples: &[f32]) -> Result<VerifyResult> {
        let voice = voiced(samples);
        let ms = (voice.len() as u64) * 1000 / ASR_RATE as u64;
        let mic_matched = self.selected.is_some();
        let out = |accepted, score, reason| VerifyResult { accepted, score, threshold: self.threshold, ms, reason, mic_matched };
        if voice.len() < ASR_RATE as usize / 5 {
            return Ok(out(false, 0.0, "short"));
        }
        const RATE: usize = ASR_RATE as usize;
        let score = |x: &[f32]| self.extractor.features(x).map(|v| self.similarity(&v));
        let whole = score(voice)?;
        if whole < self.threshold {
            return Ok(out(false, whole, "whole"));
        }
        // On long utterances (>= 3.5 s), background noise or pauses can stretch VAD
        // around the owner's speech. Verify that at least one 2 s segment clearly
        // matches the owner (pure background/roommate already failed `whole` above).
        if voice.len() >= RATE * 7 / 2 {
            let parts = voice.len().div_ceil(2 * RATE);
            let mut best = 0.0f32;
            for part in voice.chunks(voice.len().div_ceil(parts)) {
                best = best.max(score(part)?);
            }
            if best < self.threshold {
                return Ok(out(false, best, "chunk"));
            }
        }
        Ok(out(true, whole, "ok"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(direction: [f32; 3]) -> Vec<Vec<f32>> {
        vec![normalize(direction.to_vec()).unwrap(); 3]
    }

    #[test]
    fn rejects_bad_samples_and_keeps_both_microphones() {
        assert!(normalize(vec![0.; 3]).is_err());
        assert!(normalize(vec![f32::NAN]).is_err());
        let mut p = Profile::default();
        p.enroll("array".into(), &samples([1., 0., 0.])).unwrap();
        p.enroll("headset".into(), &samples([0.8, 0.6, 0.])).unwrap();
        assert!(p.enroll("array".into(), &samples([0., 0., 1.])).is_err());
        let mut inconsistent = samples([1., 0., 0.]);
        inconsistent[1] = vec![0., 1., 0.];
        assert!(p.enroll("headset".into(), &inconsistent).is_err());
        assert_eq!(p.microphones(), ["array", "headset"]);
        assert!(p.score(&[1., 0., 0.]) > 0.99 && p.score(&[0.8, 0.6, 0.]) > 0.99);
        assert!(p.score(&[0., 0., 1.]) < 0.1);
        p.enroll("array".into(), &samples([0.9, 0.1, 0.])).unwrap();
        assert_eq!(p.references.len(), 2);
    }

    #[test]
    fn protected_profile_never_falls_back_to_open_mode_on_corruption() {
        let path = std::env::temp_dir().join(format!("sayhand-voice-{:x}.dat", u64::from_le_bytes(wincrypt::random())));
        let mut p = Profile::default();
        assert!(Profile::load(&path).unwrap().is_none());
        p.enroll("device123".into(), &samples([1., 0., 0.])).unwrap();
        p.save(&path).unwrap();
        p.save(&path).unwrap();
        assert_eq!(Profile::load(&path).unwrap().unwrap().microphones(), ["device123"]);
        let mut bytes = fs::read(&path).unwrap();
        assert!(!bytes.windows(9).any(|w| w == b"device123"));
        bytes.truncate(bytes.len() / 2);
        fs::write(&path, bytes).unwrap();
        assert!(Profile::load(&path).is_err());
        Profile::clear(&path).unwrap();
        assert!(!path.exists());
        fs::write(&path, b"other file").unwrap();
        assert!(Profile::clear(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"other file");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn speaker_checks_keep_short_words_but_split_at_a_pause() {
        let frames = |n: usize| vec![0.1; n * 160];
        let mut x = frames(70);
        x.extend(vec![0.0001; 16 * 160]);
        x.extend(frames(40));
        let parts = at_pauses(&x);
        assert_eq!(parts, [&x[..78 * 160], &x[78 * 160..]]);
        x[75 * 160..80 * 160].fill(0.05);
        assert_eq!(at_pauses(&x), [&x[..]]);
        assert_eq!(at_pauses(&[0.; 8000]).len(), 1);
    }

    #[test]
    fn embedding_input_trims_silence_but_keeps_edges() {
        assert!(voiced(&[0.; 3200]).is_empty());
        let mut x = vec![0.; 32000];
        x[8000..24160].fill(0.05);
        assert_eq!(voiced(&x), &x[7200..24960]);
        x[16000..].fill(0.);
        assert_eq!(voiced(&x), &x[5600..18400]);
    }
}
