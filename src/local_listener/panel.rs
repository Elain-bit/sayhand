//! A private stdio connection to the local WPF panel. It never starts an agent.
use super::*;
use crate::{audio, config::Config, voice_prefs::Device};
use serde_json::Value;
use speaker::{Extractor, Profile, Verifier, voiced};
use std::io::{self, BufRead, Write};
use std::sync::atomic::AtomicU64;

fn send(event: Value) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{event}")?;
    out.flush()?;
    Ok(())
}

fn state(cfg: &Config, prefs: &Preferences) -> Result<Value> {
    let mics = std::thread::spawn(|| {
        audio::mics()
            .into_iter()
            .map(|(_, info)| {
                json!({"name":info.name, "default":info.default, "rate":info.rate, "channels":info.channels,
            "recommended":Device::recommended(&info.name)})
            })
            .collect::<Vec<_>>()
    })
    .join()
    .map_err(|_| anyhow::anyhow!("未能读取设备列表"))?;
    let lv = &cfg.local_voice;
    let profile = speaker::Profile::load(Path::new(&lv.speaker_profile));
    let registered = profile.as_ref().ok().and_then(Option::as_ref).map(|p| p.microphones()).unwrap_or_default();
    Ok(json!({"type":"state", "mics":mics, "prefs":prefs, "tomlMic":cfg.audio.microphone,
        "skin":cfg.screen.hud_skin, "registered":registered, "corrupt":profile.is_err(),
        "prompts":setup::PROMPTS, "wake":lv.wake_words.first().map(String::as_str).unwrap_or(intent::WAKE),
        "denoising":Path::new(&lv.denoise_model).is_file(), "speaker": Path::new(&lv.speaker_model).is_file(),
        "version": env!("CARGO_PKG_VERSION"), "updateRepo": cfg.update.repo}))
}

#[derive(Default)]
struct Enrollment {
    device: String,
    vectors: Vec<Vec<f32>>,
}

impl Enrollment {
    fn begin(&mut self, device: &str, index: usize) -> Result<()> {
        if index == 0 {
            *self = Self { device: device.to_owned(), vectors: vec![] };
        }
        if self.device != device || self.vectors.len() != index || index >= setup::PROMPTS.len() {
            bail!("设备已更改，请从第一句重新录入");
        }
        Ok(())
    }

    fn accept(&mut self, mut profile: Profile, path: &Path, vector: Vec<f32>, cancelled: impl Fn() -> bool) -> Result<Value> {
        if self.device.is_empty() || cancelled() {
            bail!("已取消");
        }
        let mut next = self.vectors.clone();
        next.push(vector);
        if next.len() == setup::PROMPTS.len() {
            profile.enroll(self.device.clone(), &next)?;
            if cancelled() {
                bail!("已取消");
            }
            profile.save(path)?;
            *self = Self::default();
            return Ok(json!({"type":"enrolled", "registered":profile.microphones()}));
        }
        self.vectors = next;
        Ok(json!({"type":"sampled", "index":self.vectors.len()}))
    }
}

fn microphone(want: &str) -> Result<String> {
    std::thread::scope(|scope| {
        scope.spawn(|| audio::find_mic(want).map(|(_, info)| info.name)).join().map_err(|_| anyhow::anyhow!("未能读取输入设备"))?
    })
}

fn test_result(config: &Config, prefs: &Preferences, engine: &Engine, mic: &str, sample: &[f32]) -> Result<Value> {
    let cfg = &config.local_voice;
    let mut verifier = Verifier::load(&engine.lib, cfg)?;
    if let Some(v) = &mut verifier {
        v.select_device(mic);
        if !v.verify(sample)? {
            return Ok(json!({"type":"tested", "text":"声纹未匹配", "message":"已忽略。请靠近麦克风说完整一句，或用当前设备补录声纹。"}));
        }
    } else if prefs.mode == Mode::Noisy {
        bail!("嘈杂模式需要先录入声纹");
    }
    engine.decode_local(sample);
    let text = engine.finish_guarded(&[0.; TAIL_PAD_SAMPLES], verifier.as_ref().map(|_| sample))?;
    let words = effective_wake_words(cfg, prefs.mode == Mode::Noisy || !cfg.wake_words.is_empty());
    let mut shortcuts = crate::shortcuts::Shortcuts::load(&config.session.shortcuts_file);
    let result = match intent::with_shortcuts(&text, prefs.mode, &words, false, &mut shortcuts) {
        _ if text.trim().is_empty() => bail!("检测到人声，但未识别出文字。请靠近麦克风再试。"),
        intent::Intent::Command(cmd) => {
            let words = if prefs.mode == Mode::Noisy { vec![] } else { cfg.wake_words.clone() };
            let mut gate = TextGate::new(words, cfg.wake_window_s);
            if gate.update(cmd, true, false, Instant::now()).iter().any(|v| matches!(v, GateOut::Emit { .. })) {
                "可识别为指令"
            } else {
                "未唤醒或语句太短"
            }
        }
        intent::Intent::Stop | intent::Intent::Refuse => "识别为本地停止或取消",
        intent::Intent::Ignore(reason) => reason,
    };
    let identity = if verifier.is_some() { "声纹匹配" } else { "未启用声纹" };
    Ok(json!({"type":"tested", "text":text.trim(), "message":format!("{identity} · {result} · 试音不会执行操作")}))
}

fn handle(cfg: &Config, enrollment: &mut Enrollment, request: Value, cancelled: impl Fn() -> bool) -> Result<Value> {
    let op = request["op"].as_str().context("缺少操作名称")?;
    let lv = &cfg.local_voice;
    let path = Path::new(&lv.preferences_file);
    let profile_path = Path::new(&lv.speaker_profile);
    match op {
        "refresh" => return state(cfg, &Preferences::load(path)?),
        "check_update" => {
            let info = crate::updater::check_sync(&cfg.update, &cfg.env_file)?;
            return Ok(json!({
                "type": "update_info",
                "current": info.current,
                "latest": info.latest,
                "hasUpdate": info.has_update,
                "noRelease": info.no_release,
                "title": info.title,
                "notes": info.notes,
                "publishedAt": info.published_at,
                "assetName": info.asset_name,
                "assetSize": info.asset_size,
                "downloadUrl": info.download_url,
                "sha256": info.sha256,
                "htmlUrl": info.html_url,
                "repo": info.repo,
            }));
        }
        "apply_update" => {
            let url = request["downloadUrl"].as_str().context("缺少更新包下载地址")?;
            let sha = request["sha256"].as_str().unwrap_or("");
            let app_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .or_else(|| path.parent().map(Path::to_path_buf))
                .context("无法确定程序目录")?;
            crate::updater::download_and_install_sync(&cfg.update, &cfg.env_file, &app_dir, url, sha, &cancelled, |pct, msg| {
                let _ = send(json!({"type": "update_progress", "percent": pct, "message": msg}));
            })?;
            return Ok(json!({"type": "update_ready", "message": "更新包已下载并校验完成，正在自动重启 SayHand 应用更新…"}));
        }
        "clear" => {
            if request["confirm"] != true {
                bail!("请先确认清除声纹");
            }
            let _guard = crate::tray::acquire_voice()?;
            if Preferences::load(path)?.mode == Mode::Noisy {
                bail!("请先切换至办公或安静模式并保存，再清除声纹");
            }
            Profile::clear(profile_path)?;
            *enrollment = Enrollment::default();
            return Ok(json!({"type":"cleared"}));
        }
        "save" | "sample" | "meter" | "test" => {}
        _ => bail!("无效的操作"),
    }
    let prefs: Preferences = serde_json::from_value(request["prefs"].clone()).context("无法读取语音设置")?;
    prefs.validate()?;
    let want = prefs.microphone.as_deref().unwrap_or(&cfg.audio.microphone);
    if op == "save" {
        if prefs.mode == Mode::Noisy && (Profile::load(profile_path)?.is_none() || !Path::new(&lv.speaker_model).is_file()) {
            bail!("请先在“声纹与试音”录入声纹，嘈杂模式需要声纹和唤醒词");
        }
        if !want.is_empty() && prefs.microphone.is_some() && microphone(want)? != want {
            bail!("选中的麦克风已断开，请刷新设备或选择跟随 Windows");
        }
        prefs.save(path)?;
        crate::tray::preferences_saved();
        return Ok(json!({"type":"saved","mode":prefs.mode.label()}));
    }

    // Reading/saving settings never touches audio. An explicit capture and a
    // command session cannot coexist, even with multiple windows or processes.
    let _guard = crate::tray::acquire_voice()?;
    let name = microphone(want)?;
    if request["device"].as_str() != Some(&name) {
        bail!("输入设备已更改，请刷新设备后重试");
    }
    let mut active = cfg.clone();
    active.audio.microphone = want.to_owned();
    let report = |level: Option<f32>, speaking| {
        if let Some(level) = level {
            let db = (20. * level.max(0.0001).log10()).round() as i32;
            send(json!({"type":"level", "db":db, "speaking":speaking}))
        } else {
            send(json!({"type":"ready"}))
        }
    };
    if op == "meter" {
        setup::capture_with(&active, None, &name, cancelled, report)?;
        return Ok(json!({"type":"measured"}));
    }
    let profile = Profile::load(profile_path)?.unwrap_or_default();
    if op == "sample" {
        let index = request["index"].as_u64().context("缺少样本编号")? as usize;
        enrollment.begin(&name, index)?;
    } else if prefs.mode == Mode::Noisy && profile.microphones().is_empty() {
        bail!("请先录入声纹，再测试嘈杂模式");
    }
    let engine = Engine::new(lv)?;
    let tuning = prefs.tuning(lv, &name);
    let mut input = VoiceInput::new(&engine, lv, if op == "sample" { tuning.enrollment() } else { tuning })?;
    let sample = setup::capture_with(&active, Some(&mut input), &name, &cancelled, report)?;
    if cancelled() {
        bail!("已取消");
    }
    if op == "test" {
        return test_result(cfg, &prefs, &engine, &name, &sample);
    }
    let voice = voiced(&sample);
    if voice.len() < ASR_RATE as usize * 3 / 2 {
        bail!("录入太短，请连贯读完整句，稍停后再试");
    }
    let vector = Extractor::new(&engine.lib, lv)?.features(voice)?;
    enrollment.accept(profile, profile_path, vector, cancelled)
}

pub fn serve_panel(cfg: &Config) -> Result<()> {
    let prefs = Preferences::load(Path::new(&cfg.local_voice.preferences_file))?;
    send(state(cfg, &prefs)?)?;
    // The reader remains responsive to Cancel while the worker loads models or
    // waits for speech. A closed parent invalidates all queued mic requests.
    let epoch = Arc::new(AtomicU64::new(0));
    let reader = epoch.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let request = serde_json::from_str::<Value>(&line).unwrap_or_default();
            if request["op"] == "quit" {
                break;
            }
            if request["op"] == "cancel" {
                reader.fetch_add(1, Ordering::AcqRel);
                continue;
            }
            if tx.send((reader.load(Ordering::Acquire), request)).is_err() {
                break;
            }
        }
        reader.fetch_add(1, Ordering::AcqRel);
    });
    let mut enrollment = Enrollment::default();
    for (id, request) in rx {
        let cancelled = || epoch.load(Ordering::Acquire) != id;
        let result = if cancelled() { None } else { Some(handle(cfg, &mut enrollment, request, cancelled)) };
        match result {
            Some(Ok(value)) => send(value)?,
            _ if cancelled() => send(json!({"type":"cancelled"}))?,
            Some(Err(error)) => send(json!({"type":"error", "message": format!("{error:#}")}))?,
            None => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrollment_is_local_to_one_device_and_only_commits_after_three_samples() {
        let path = std::env::temp_dir().join(format!("voice-panel-{}.dat", u64::from_le_bytes(crate::wincrypt::random())));
        let mut e = Enrollment::default();
        let v = vec![1., 0., 0.];
        for index in 0..2 {
            e.begin("阵列", index).unwrap();
            let result = e.accept(Profile::default(), &path, v.clone(), || false).unwrap();
            assert_eq!(result["index"], index + 1);
            assert!(!path.exists());
        }
        assert!(e.begin("DJI", 2).is_err());
        e.begin("阵列", 2).unwrap();
        assert!(e.accept(Profile::default(), &path, vec![0., 1., 0.], || false).is_err());
        assert!(e.accept(Profile::default(), &path, v.clone(), || true).is_err());
        assert!(!path.exists());
        let saved = e.accept(Profile::default(), &path, v.clone(), || false).unwrap();
        assert_eq!(saved["registered"], json!(["阵列"]));
        assert!(e.vectors.is_empty());
        for index in 0..3 {
            e.begin("DJI", index).unwrap();
            let profile = Profile::load(&path).unwrap().unwrap();
            e.accept(profile, &path, v.clone(), || false).unwrap();
        }
        assert_eq!(Profile::load(&path).unwrap().unwrap().microphones(), ["阵列", "DJI"]);
        Profile::clear(&path).unwrap();
    }

    #[test]
    fn noisy_never_falls_back_to_unverified_listening() {
        let dir = std::env::temp_dir().join(format!("voice-panel-{}", u64::from_le_bytes(crate::wincrypt::random())));
        std::fs::create_dir(&dir).unwrap();
        let cfg = Config::default().beside(&dir);
        let mut e = Enrollment::default();
        let p = Preferences { mode: Mode::Noisy, ..Default::default() };
        assert!(handle(&cfg, &mut e, json!({"op":"save","prefs":p}), || false).is_err());
        let path = Path::new(&cfg.local_voice.preferences_file);
        assert!(!path.exists());
        p.save(path).unwrap();
        assert!(session_settings(&cfg.local_voice).is_err());
        assert!(handle(&cfg, &mut e, json!({"op":"clear"}), || false).is_err());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
