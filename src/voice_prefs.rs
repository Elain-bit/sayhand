//! Local desktop preferences. No account settings, transcripts or voice features.
use crate::config::LocalVoice;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum Mode {
    Quiet,
    #[default]
    Office,
    Noisy,
}

impl Mode {
    pub fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Quiet,
            2 => Self::Noisy,
            _ => Self::Office,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Quiet => "安静",
            Self::Office => "办公",
            Self::Noisy => "嘈杂",
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub sensitivity: u8,
    pub noise_reduction: u8,
}

impl Device {
    pub fn recommended(name: &str) -> Self {
        let name = name.to_lowercase();
        if name.contains("dji") || name.contains("领夹") {
            Self { sensitivity: 46, noise_reduction: 76 }
        } else if name.contains("阵列") || name.contains("array") || name.contains("internal") {
            Self { sensitivity: 56, noise_reduction: 94 }
        } else {
            Self { sensitivity: 50, noise_reduction: 93 }
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Hud {
    pub opacity: u8,
    pub compact: bool,
    pub edge_hide: bool,
    pub skin: Option<crate::overlay::HudSkin>,
}

impl Default for Hud {
    fn default() -> Self {
        Self { opacity: 95, compact: true, edge_hide: false, skin: None }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub mode: Mode,
    /// None respects the user's existing TOML. An explicit empty string follows Windows.
    pub microphone: Option<String>,
    pub devices: BTreeMap<String, Device>,
    pub hud: Hud,
}

#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    pub vad: f32,
    pub silence: f32,
    pub wet: f32,
    pub max_gain: f32,
}

impl Tuning {
    /// Enrollment prompts can have a natural pause mid-sentence. A single
    /// click should capture the whole phrase even in fast endpoint modes.
    pub fn enrollment(self) -> Self {
        Self { silence: self.silence.max(0.80), ..self }
    }
}

impl Preferences {
    pub fn validate(&self) -> Result<()> {
        ensure!((55..=100).contains(&self.hud.opacity), "悬浮图标透明度超出范围");
        ensure!(self.devices.len() <= 128, "已保存的麦克风过多");
        for (key, d) in &self.devices {
            ensure!(!key.trim().is_empty() && key.len() <= 1024, "无效的麦克风名称");
            ensure!(d.sensitivity <= 100 && d.noise_reduction <= 100, "请将灵敏度与降噪强度设为 0 到 100");
        }
        ensure!(self.microphone.as_ref().is_none_or(|m| m.len() <= 1024 && !m.contains('\0')), "无效的输入设备");
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).context("读取语音设置失败"),
        };
        let prefs: Self = serde_json::from_slice(&bytes).context("语音设置损坏，已暂停聆听")?;
        prefs.validate()?;
        Ok(prefs)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)?;
        let tmp = path.with_extension(format!("json.{}.tmp", u64::from_le_bytes(crate::wincrypt::random())));
        let mut output = fs::File::create_new(&tmp).context("无法创建语音设置文件")?;
        let result = (|| -> Result<()> {
            output.write_all(&bytes)?;
            output.sync_all()?;
            drop(output);
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result.context("无法保存语音设置")
    }

    pub fn device(&self, name: &str) -> Device {
        self.devices.get(name).copied().unwrap_or_else(|| Device::recommended(name))
    }

    pub fn tuning(&self, cfg: &LocalVoice, name: &str) -> Tuning {
        let device = self.device(name);
        let sensitivity = (f32::from(device.sensitivity) - 50.) / 50.;
        let noise = f32::from(device.noise_reduction) / 100.;
        let (adjust_vad, endpoint) = match self.mode {
            Mode::Quiet => (-0.03, 0.38),
            Mode::Office => (0., 0.40),
            Mode::Noisy => (0.05, 0.45),
        };
        Tuning {
            vad: (cfg.vad_threshold - 0.23 * sensitivity + adjust_vad).clamp(0.08, 0.92),
            // Preserve explicit pauses such as those set to accommodate slower speech.
            silence: if (cfg.min_silence_s - 0.45).abs() < 0.001 { endpoint } else { cfg.min_silence_s },
            wet: noise,
            max_gain: (32. + sensitivity * 22.).clamp(10., 40.),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_input_tuning_survives_restart_and_switches_back() {
        let path = std::env::temp_dir().join(format!("voice-settings-{}.json", u64::from_le_bytes(crate::wincrypt::random())));
        let mut p = Preferences::load(&path).unwrap();
        let cfg = LocalVoice::default();
        assert_eq!(p.mode, Mode::Office);
        assert_ne!(p.device("麦克风阵列"), p.device("DJI Mic Mini"));
        p.devices.insert("麦克风阵列".into(), Device { sensitivity: 90, noise_reduction: 98 });
        p.microphone = Some(String::new());
        p.save(&path).unwrap();
        p.mode = Mode::Noisy;
        p.save(&path).unwrap();
        let saved = Preferences::load(&path).unwrap();
        assert_eq!(p, saved);
        let a = saved.tuning(&cfg, "麦克风阵列");
        let b = saved.tuning(&cfg, "DJI Mic Mini");
        assert!(a.vad < b.vad && a.wet > b.wet && a.max_gain > b.max_gain);
        p.hud.opacity = 0;
        assert!(p.save(&path).is_err());
        assert_eq!(saved, Preferences::load(&path).unwrap());
        fs::write(&path, b"{} broken").unwrap();
        assert!(Preferences::load(&path).is_err());
        fs::remove_file(path).unwrap();
    }
}
