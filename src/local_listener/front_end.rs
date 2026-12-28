//! Local microphone conditioning at 16 kHz. All state belongs to one continuous input stream.
use super::*;
use std::collections::VecDeque;

// sherpa-onnx 2.0.4 OnlineSpeechDenoiserConfig (one nested model config).
#[repr(C)]
struct DenoiseConfig {
    gtcrn: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
    dpdfnet: *const c_char,
    attenuation_limit_db: f32,
    enroll_model: *const c_char,
    chunk_model: *const c_char,
    voice_sample: *const c_char,
}

#[repr(C)]
struct CleanAudio {
    samples: *const f32,
    n: i32,
    rate: i32,
}

struct Denoiser<'a> {
    _lib: &'a SherpaLib,
    model: *const c_void,
    run: unsafe extern "C" fn(*const c_void, *const f32, i32, i32) -> *const CleanAudio,
    free: unsafe extern "C" fn(*const CleanAudio),
    reset: unsafe extern "C" fn(*const c_void),
    destroy: unsafe extern "C" fn(*const c_void),
    pending: VecDeque<f32>,
}

impl Drop for Denoiser<'_> {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.model) }
    }
}

impl<'a> Denoiser<'a> {
    fn new(lib: &'a SherpaLib, path: &Path) -> Result<Self> {
        let model = path_cstr(path)?;
        let mut config: DenoiseConfig = unsafe { std::mem::zeroed() };
        config.gtcrn = model.as_ptr();
        config.num_threads = 1;
        config.provider = c"cpu".as_ptr();
        let h = lib.main;
        unsafe {
            let create: unsafe extern "C" fn(*const DenoiseConfig) -> *const c_void = sym(h, b"SherpaOnnxCreateOnlineSpeechDenoiser\0")?;
            let rate: unsafe extern "C" fn(*const c_void) -> i32 = sym(h, b"SherpaOnnxOnlineSpeechDenoiserGetSampleRate\0")?;
            // Resolve all optional symbols before allocating a native model.
            let run = sym(h, b"SherpaOnnxOnlineSpeechDenoiserRun\0")?;
            let free = sym(h, b"SherpaOnnxDestroyDenoisedAudio\0")?;
            let reset = sym(h, b"SherpaOnnxOnlineSpeechDenoiserReset\0")?;
            let destroy = sym(h, b"SherpaOnnxDestroyOnlineSpeechDenoiser\0")?;
            let model = create(&config);
            if model.is_null() {
                bail!("无法加载降噪模型 {}", path.display());
            }
            let denoiser = Self { _lib: lib, model, run, free, reset, destroy, pending: VecDeque::new() };
            if rate(model) != ASR_RATE as i32 {
                bail!("降噪模型需要支持 16 kHz");
            }
            Ok(denoiser)
        }
    }

    fn push(&mut self, input: &[f32], output: &mut VecDeque<f32>, mix: f32) -> bool {
        self.pending.extend(input);
        unsafe {
            let audio = (self.run)(self.model, input.as_ptr(), input.len() as i32, ASR_RATE as i32);
            // The first call may buffer input without returning any output.
            if !audio.is_null() {
                let a = &*audio;
                let valid = a.rate == ASR_RATE as i32 && !a.samples.is_null() && (a.n as usize) <= self.pending.len();
                if valid {
                    let samples = std::slice::from_raw_parts(a.samples, a.n as usize);
                    // GTCRN returns aligned audio with variable buffering. Keep
                    // some dry signal to preserve quiet consonants and short words.
                    output.extend(
                        samples
                            .iter()
                            .zip(self.pending.drain(..samples.len()))
                            .map(|(wet, dry)| (mix * wet + (1. - mix) * dry).clamp(-1.0, 1.0)),
                    );
                }
                (self.free)(audio);
                if !valid {
                    return false;
                }
            }
        }
        self.pending.len() < ASR_RATE as usize / 4
    }
}

#[derive(Default)]
struct Gain {
    dc: f32,
    peak: f32,
}

impl Gain {
    fn apply(&mut self, samples: &mut [f32], limit: f32) {
        // Remove DC and low rumble before estimating the level. Fast attack
        // for a nearby mic, gradual release (~300 ms) after a loud syllable.
        self.peak *= 0.88;
        for s in samples.iter_mut() {
            self.dc += 0.027 * (*s - self.dc);
            *s -= self.dc;
            self.peak = self.peak.max(s.abs());
        }
        let gain = (0.22 / self.peak.max(0.0001)).clamp(1.0, limit);
        for s in samples {
            *s = (*s * gain).clamp(-1., 1.);
        }
    }
}

/// Fallback for installations without Silero. Do not open on one loud sample.
#[derive(Default)]
struct EnergyVad {
    noise: f32,
    consecutive: usize,
    hold: usize,
}

impl EnergyVad {
    fn detect(&mut self, frame: &[f32], hangover: usize) -> bool {
        let rms = (frame.iter().map(|v| v * v).sum::<f32>() / frame.len() as f32).sqrt();
        let above = rms > (self.noise * 2.5).max(0.006);
        if !above || self.hold == 0 {
            self.noise += (rms.min(0.08) - self.noise) * if rms < self.noise { 0.12 } else { 0.05 };
        }
        self.consecutive = if above { self.consecutive + 1 } else { 0 };
        if self.consecutive >= 3 {
            self.hold = hangover;
        } else {
            self.hold = self.hold.saturating_sub(1);
        }
        self.hold > 0
    }
}

struct Detector<'a> {
    lib: &'a SherpaLib,
    vad: *const VoiceActivityDetector,
}

impl Drop for Detector<'_> {
    fn drop(&mut self) {
        if !self.vad.is_null() {
            unsafe { (self.lib.destroy_vad)(self.vad) };
        }
    }
}

impl<'a> Detector<'a> {
    fn new(lib: &'a SherpaLib, cfg: &LocalVoice, tuning: Tuning) -> Result<Self> {
        let mut vad = ptr::null();
        let vad_path = Path::new(cfg.vad_model.trim());
        if !cfg.vad_model.trim().is_empty() && vad_path.exists() {
            let vad_c = path_cstr(vad_path)?;
            let mut vad_cfg: VadModelConfig = unsafe { std::mem::zeroed() };
            vad_cfg.silero_vad = SileroVadModelConfig {
                model: vad_c.as_ptr(),
                threshold: tuning.vad,
                min_silence_duration: tuning.silence,
                min_speech_duration: 0.096,
                window_size: VAD_WINDOW as i32,
                max_speech_duration: 30.0,
            };
            vad_cfg.sample_rate = ASR_RATE as i32;
            vad_cfg.num_threads = 1;
            vad_cfg.provider = c"cpu".as_ptr();
            vad_cfg.debug = 0;
            vad = unsafe { (lib.create_vad)(&vad_cfg, 30.0) };
        }
        Ok(Self { lib, vad })
    }

    fn feed_vad(&self, window: &[f32]) -> bool {
        debug_assert!(!self.vad.is_null());
        unsafe {
            (self.lib.vad_accept)(self.vad, window.as_ptr(), window.len() as i32);
            while (self.lib.vad_empty)(self.vad) == 0 {
                (self.lib.vad_pop)(self.vad);
            }
            (self.lib.vad_detected)(self.vad) != 0
        }
    }

    fn reset_vad(&self) {
        if !self.vad.is_null() {
            unsafe {
                (self.lib.vad_clear)(self.vad);
                (self.lib.vad_reset)(self.vad);
            }
        }
    }
}

pub(super) struct VoiceInput<'a> {
    detector: Detector<'a>,
    tuning: Tuning,
    resampler: Resampler,
    pcm: Vec<f32>,
    resampled: Vec<f32>,
    gain: Gain,
    denoiser: Option<Denoiser<'a>>,
    ready: VecDeque<f32>,
    fallback: EnergyVad,
    hangover: usize,
    history: VecDeque<f32>,
    speech: Vec<f32>,
}

pub(super) struct Speech<'a> {
    pub all: &'a [f32],
    pub delta: &'a [f32],
    pub end: bool,
}

impl<'a> VoiceInput<'a> {
    pub fn new(engine: &'a Engine, cfg: &LocalVoice, tuning: Tuning) -> Result<Self> {
        let path = Path::new(&cfg.denoise_model);
        let denoiser = if path.is_file() { Some(Denoiser::new(&engine.lib, path)?) } else { None };
        Ok(Self {
            detector: Detector::new(&engine.lib, cfg, tuning)?,
            tuning,
            denoiser,
            resampler: Resampler::new(RATE, ASR_RATE),
            pcm: vec![],
            resampled: vec![],
            gain: Gain::default(),
            ready: VecDeque::new(),
            fallback: EnergyVad::default(),
            hangover: (tuning.silence * ASR_RATE as f32 / VAD_WINDOW as f32).ceil() as usize,
            history: VecDeque::with_capacity(PREBUF_SAMPLES),
            speech: vec![],
        })
    }

    pub fn silero(&self) -> bool {
        !self.detector.vad.is_null()
    }

    pub fn change_device(&mut self, cfg: &LocalVoice, tuning: Tuning) -> Result<()> {
        self.reset();
        if self.tuning.vad != tuning.vad || self.tuning.silence != tuning.silence {
            self.detector = Detector::new(self.detector.lib, cfg, tuning)?;
        }
        self.tuning = tuning;
        self.hangover = (tuning.silence * ASR_RATE as f32 / VAD_WINDOW as f32).ceil() as usize;
        Ok(())
    }

    pub fn denoising(&self) -> bool {
        self.denoiser.is_some() && self.tuning.wet > 0.
    }

    pub fn reset(&mut self) {
        self.resampler = Resampler::new(RATE, ASR_RATE);
        self.gain = Gain::default();
        self.fallback = EnergyVad::default();
        self.ready.clear();
        self.history.clear();
        self.speech.clear();
        self.detector.reset_vad();
        if let Some(d) = &mut self.denoiser {
            unsafe { (d.reset)(d.model) };
            d.pending.clear();
        }
    }

    pub fn feed(&mut self, chunk: &[i16], mut visit: impl FnMut(Speech<'_>)) -> Result<()> {
        self.pcm.clear();
        self.pcm.extend(chunk.iter().map(|&s| s as f32 / 32768.0));
        self.resampled.clear();
        self.resampler.feed(&self.pcm, &mut self.resampled);
        self.gain.apply(&mut self.resampled, self.tuning.max_gain);
        if let Some(d) = &mut self.denoiser
            && self.tuning.wet > 0.
        {
            if !d.push(&self.resampled, &mut self.ready, self.tuning.wet) {
                bail!("降噪模型输出异常，请检查 denoise_model 配置");
            }
        } else {
            self.ready.extend(&self.resampled);
        }

        // Process every 32 ms decision in order, even when a single capture
        // callback spans two windows. Silero already waits for min_silence_s.
        while self.ready.len() >= VAD_WINDOW {
            let frame = &self.ready.make_contiguous()[..VAD_WINDOW];
            let active =
                if !self.detector.vad.is_null() { self.detector.feed_vad(frame) } else { self.fallback.detect(frame, self.hangover) };
            if active || !self.speech.is_empty() {
                let from = self.speech.len();
                if from == 0 {
                    self.speech.extend(self.history.drain(..));
                }
                self.speech.extend_from_slice(frame);
                let end = !active || self.speech.len() >= 20 * ASR_RATE as usize;
                visit(Speech { all: &self.speech, delta: &self.speech[from..], end });
                if end {
                    self.speech.clear();
                }
            } else {
                if self.history.len() >= PREBUF_SAMPLES {
                    self.history.drain(..VAD_WINDOW);
                }
                self.history.extend(frame);
            }
            self.ready.drain(..VAD_WINDOW);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_rejects_click_and_accepts_sustained_voice() {
        let mut vad = EnergyVad::default();
        let mut click = [0.; VAD_WINDOW];
        click[125] = 1.;
        assert!(!vad.detect(&click, 10));
        assert!(!vad.detect(&[0.; VAD_WINDOW], 10));
        for _ in 0..2 {
            assert!(!vad.detect(&[0.03; VAD_WINDOW], 10));
        }
        assert!(vad.detect(&[0.03; VAD_WINDOW], 10));
        for _ in 0..9 {
            assert!(vad.detect(&[0.; VAD_WINDOW], 10));
        }
        assert!(!vad.detect(&[0.; VAD_WINDOW], 10));
    }

    #[test]
    fn boosts_quiet_voice_and_handles_sudden_loud_input() {
        let mut gain = Gain::default();
        let mut quiet = [0.003, -0.003].repeat(320);
        gain.apply(&mut quiet, 32.);
        assert!(quiet[10] > 0.08 && quiet[10] <= 0.096);
        let mut loud = [0.9, -0.9].repeat(320);
        gain.apply(&mut loud, 32.);
        assert!(loud.iter().all(|s| s.abs() <= 1.0));
        assert!(loud[12] > 0.8 && loud[12] < 0.91);
    }
}
