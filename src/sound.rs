//! Lightweight non-blocking audio chimes (synthesized in-memory soft sine tones via Win32 PlaySoundW)
//! and optional local zero-VRAM Windows SAPI TTS voice replies (`ISpVoice`).
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;
use std::sync::mpsc::{self, SyncSender};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::Media::Speech::{ISpVoice, SPF_ASYNC, SPF_PURGEBEFORESPEAK, SpVoice};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chime {
    Wake,
    Fast,
    Done,
    Confirm,
    Standby,
}

/// Synthesize a gentle, low-volume 16-bit mono 44.1 kHz WAV buffer from `(freq_hz, duration_ms)` notes.
fn synth_wav(notes: &[(f32, u32)], volume: f32) -> Vec<u8> {
    const RATE: u32 = 44_100;
    let total_samples: usize = notes.iter().map(|(_, ms)| (RATE as usize * *ms as usize) / 1000).sum();
    let data_bytes = (total_samples * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());

    let amp = (volume.clamp(0.0, 0.35) * 32767.0) as f32;
    for &(freq, ms) in notes {
        let n = (RATE as usize * ms as usize) / 1000;
        for i in 0..n {
            let t = i as f32 / RATE as f32;
            let prog = i as f32 / n.max(1) as f32;
            // Smooth attack (first 12%) and exponential-like decay so there is never a harsh click.
            let env = if prog < 0.12 {
                prog / 0.12
            } else {
                ((1.0 - prog) / 0.88).powf(1.6)
            };
            let wave = (std::f32::consts::TAU * freq * t).sin() + 0.18 * (std::f32::consts::TAU * freq * 2.0 * t).sin();
            let sample = (wave * env * amp).clamp(-32767.0, 32767.0) as i16;
            wav.extend_from_slice(&sample.to_le_bytes());
        }
    }
    wav
}

struct Chimes {
    wake: Vec<u8>,
    fast: Vec<u8>,
    done: Vec<u8>,
    confirm: Vec<u8>,
    standby: Vec<u8>,
}

static CHIMES: OnceLock<Chimes> = OnceLock::new();

fn chimes() -> &'static Chimes {
    CHIMES.get_or_init(|| Chimes {
        wake: synth_wav(&[(587.33, 55), (880.0, 75)], 0.14),
        fast: synth_wav(&[(784.0, 48)], 0.12),
        done: synth_wav(&[(659.25, 60), (987.77, 85)], 0.13),
        confirm: synth_wav(&[(523.25, 70), (659.25, 85)], 0.15),
        standby: synth_wav(&[(659.25, 55), (493.88, 75)], 0.11),
    })
}

/// Play a soft non-blocking chime asynchronously (zero disk I/O, zero VRAM).
pub fn play(chime: Chime) {
    if cfg!(test) {
        return;
    }
    let c = chimes();
    let buf: &[u8] = match chime {
        Chime::Wake => &c.wake,
        Chime::Fast => &c.fast,
        Chime::Done => &c.done,
        Chime::Confirm => &c.confirm,
        Chime::Standby => &c.standby,
    };
    unsafe {
        let _ = PlaySoundW(PCWSTR(buf.as_ptr().cast::<u16>()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

enum TtsCmd {
    Speak(String),
    Stop,
}

static TTS_TX: OnceLock<SyncSender<TtsCmd>> = OnceLock::new();

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn tts_worker() -> &'static SyncSender<TtsCmd> {
    TTS_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<TtsCmd>(4);
        let _ = std::thread::Builder::new().name("sayhand-tts".into()).spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let voice: Option<ISpVoice> = CoCreateInstance(&SpVoice, None, CLSCTX_ALL).ok();
            while let Ok(cmd) = rx.recv() {
                let Some(v) = &voice else { continue };
                match cmd {
                    TtsCmd::Speak(text) => {
                        let w = wide(&text);
                        let _ = v.Speak(PCWSTR(w.as_ptr()), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32, None);
                    }
                    TtsCmd::Stop => {
                        let empty = wide("");
                        let _ = v.Speak(PCWSTR(empty.as_ptr()), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32, None);
                    }
                }
            }
            CoUninitialize();
        });
        tx
    })
}

/// Speak a short reply aloud using Windows built-in SAPI TTS (non-blocking, purges previous utterance).
pub fn speak(raw: &str) {
    if cfg!(test) {
        return;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let clean: String = trimmed
        .chars()
        .filter(|&c| !matches!(c, '*' | '#' | '`' | '_'))
        .take(140)
        .collect();
    if !clean.trim().is_empty() {
        let _ = tts_worker().try_send(TtsCmd::Speak(clean));
    }
}

/// Immediately stop any ongoing TTS playback (e.g. when the user starts speaking or hits stop).
pub fn stop_speaking() {
    if cfg!(test) {
        return;
    }
    if let Some(tx) = TTS_TX.get() {
        let _ = tx.try_send(TtsCmd::Stop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesized_chimes_have_valid_wav_headers() {
        let w = synth_wav(&[(587.33, 55), (880.0, 75)], 0.14);
        assert!(w.len() > 44);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..12], b"WAVE");
        assert_eq!(&w[36..40], b"data");
    }
}
