//! Run with tools/test-voice.ps1. No microphone, agent, network or user profile.
use super::*;
use crate::audio::{CHUNK, read_wav};
use std::cell::{Cell, RefCell};

const WORDS: [&str; 12] = [
    "打开计算器",
    "帮我打开记事本",
    "打开浏览器",
    "停",
    "停止",
    "取消",
    "返回",
    "确认",
    "把这个窗口最小化",
    "下一页",
    "不要发送",
    "现在几点了",
];

fn trimmed(dir: &Path, voice: &str, i: usize) -> Vec<Vec<i16>> {
    let wav = read_wav(&dir.join(format!("{voice}{i}.wav"))).unwrap();
    let audible = |c: &Vec<i16>| c.iter().any(|s| s.unsigned_abs() > 40);
    let first = wav.iter().position(audible).unwrap();
    let last = wav.iter().rposition(audible).unwrap();
    wav[first..=last].to_vec()
}

/// Exercise the device lookup order of the settings panel, including after
/// native speech libraries are loaded. No audio stream is created here.
#[test]
#[ignore]
fn windows_voice_device_lookup() {
    use crate::audio;
    let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("runtime");
    let mut cfg = crate::config::Config::default().beside(&runtime).local_voice;
    cfg.model_dir = runtime
        .join("models/sherpa-onnx-x-asr-160ms-streaming-zipformer-transducer-zh-en-punct-int8-2026-06-05")
        .to_string_lossy()
        .into_owned();
    let check = || {
        let (name, rate) = std::thread::spawn(|| {
            let devices = audio::mics();
            let m = devices.iter().find(|(_, m)| m.default).expect("a default Windows microphone is required");
            (m.1.name.clone(), m.1.rate)
        }).join().unwrap();
        for want in [String::new(), name.clone()] {
            let info = std::thread::spawn(move || audio::find_mic(&want).map(|(_, info)| info)).join().unwrap().unwrap();
            assert_eq!(info.name, name);
            assert_eq!(info.rate, rate);
            assert!(info.default);
        }
    };
    check();
    println!("Resolved default and specific inputs before loading speech models");
    let engine = Engine::new(&cfg).unwrap();
    let _input = VoiceInput::new(&engine, &cfg, Preferences::default().tuning(&cfg, "").enrollment()).unwrap();
    for _ in 0..5 {
        check();
    }
    println!("Resolved default and specific inputs with speech models loaded");
}

#[test]
#[ignore]
fn voice_owner_offline() {
    let dir = PathBuf::from(std::env::var_os("SAYHAND_VOICE_FIXTURES").expect("run tools/test-voice.ps1"));
    let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("runtime");
    let mut cfg = crate::config::Config::default().beside(&runtime).local_voice;
    cfg.vad_threshold = 0.42;
    let punct = std::env::var_os("SAYHAND_TEST_PUNCT").is_some();
    if punct {
        cfg.model_dir = runtime
            .join("models/sherpa-onnx-x-asr-160ms-streaming-zipformer-transducer-zh-en-punct-int8-2026-06-05")
            .to_string_lossy()
            .into();
        let hotwords = dir.join("test-hotwords.txt");
        std::fs::write(&hotwords, "小手 :2.5\n助手 :2.0\n").unwrap();
        cfg.hotwords_file = hotwords.to_string_lossy().into();
        cfg.hotwords_score = 1.5;
    }
    let profile_path = dir.join("fixture-profile.dat");
    assert!(!profile_path.exists());
    cfg.speaker_profile = profile_path.to_str().unwrap().to_string();
    let engine = Engine::new(&cfg).unwrap();
    let extractor = speaker::Extractor::new(&engine.lib, &cfg).unwrap();
    let mic = std::env::var("SAYHAND_TEST_MIC").unwrap_or_else(|_| "test".into());
    let mut prefs = Preferences { mode: if punct { Mode::Office } else { Mode::Quiet }, ..Default::default() };
    if let Ok(params) = std::env::var("SAYHAND_TEST_TUNING") {
        let (sensitivity, noise_reduction) = params.split_once(',').unwrap();
        prefs.devices.insert(mic.clone(), crate::voice_prefs::Device {
            sensitivity: sensitivity.parse().unwrap(),
            noise_reduction: noise_reduction.parse().unwrap(),
        });
        prefs.validate().unwrap();
    }
    let mut input = VoiceInput::new(&engine, &cfg, prefs.tuning(&cfg, &mic).enrollment()).unwrap();
    assert!(input.silero() && input.denoising());
    let silence = |count| std::iter::repeat_n(vec![0i16; CHUNK], count);
    let mut vectors = vec![];
    for i in 0..3 {
        input.reset();
        let mut segments = vec![];
        let wav = read_wav(&dir.join(format!("enroll{i}.wav"))).unwrap();
        for packet in wav.into_iter().chain(silence(30)) {
            input
                .feed(&packet, |s| {
                    if s.end {
                        segments.push(s.all.to_vec());
                    }
                })
                .unwrap();
        }
        assert_eq!(segments.len(), 1, "recording prompt {i} should not split at punctuation");
        let sample = speaker::voiced(&segments[0]);
        assert!(sample.len() >= ASR_RATE as usize * 3 / 2, "prompt {i} was too short");
        vectors.push(extractor.features(sample).unwrap());
    }
    let mut profile = speaker::Profile::default();
    profile.enroll(mic.clone(), &vectors).unwrap();
    profile.save(&profile_path).unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let (_quit, stopping) = std::sync::mpsc::channel();
    tx.send(Input::Device(mic.clone())).unwrap();
    let mut starts = vec![];
    let mut t = 0u64;
    let mut send = |mode, i, packets: Vec<Vec<i16>>| {
        starts.push((t, mode, i));
        for packet in silence(10).chain(packets).chain(silence(30)) {
            t += packet.len() as u64 * 1000 / RATE as u64;
            tx.send(Input::from(packet)).unwrap();
        }
    };
    for (mode, voice, gain) in [("other", "other", 1), ("normal", "owner", 1), ("quiet", "owner", 80)] {
        for i in 0..WORDS.len() {
            let mut packets = read_wav(&dir.join(format!("{voice}{i}.wav"))).unwrap();
            packets.iter_mut().flatten().for_each(|s| *s /= gain);
            send(mode, i, packets);
        }
    }
    if dir.join("second0.wav").is_file() {
        for i in 0..WORDS.len() {
            send("second", i, read_wav(&dir.join(format!("second{i}.wav"))).unwrap());
        }
    }
    // 160 ms is too short for VAD to close between two people speaking.
    // Include confirmations, changes of speaker in both orders, and a
    // same-speaker control for every pair.
    let pairs = [(0, 7), (8, 5), (1, 2), (7, 4), (2, 0)];
    for (i, (a, b)) in pairs.into_iter().enumerate() {
        for (label, first, last) in [("same", "owner", "owner"), ("interrupt", "owner", "other"), ("precede", "other", "owner")] {
            let mut x = trimmed(&dir, first, a);
            x.extend(silence(4));
            x.extend(trimmed(&dir, last, b));
            send(label, i, x);
        }
    }
    // Adding another long owner phrase must not cover a short interjection.
    for pos in 0..=3 {
        let mut x = vec![];
        for (j, idx) in [0, 7, 8].into_iter().enumerate() {
            if !x.is_empty() {
                x.extend(silence(4));
            }
            x.extend(trimmed(&dir, if j == pos { "other" } else { "owner" }, idx));
        }
        send(if pos == 3 { "owner-long" } else { "interrupt" }, pos + pairs.len(), x);
    }
    // Pull the plug before the utterance is finalized. Neither the interrupted
    // request nor the next microphone's unverified speech should get through.
    let mut interrupted = trimmed(&dir, "owner", 1);
    interrupted.push(vec![]);
    interrupted.extend(trimmed(&dir, "other", 7));
    send("switch", 0, interrupted);
    tx.send(Input::Device("DJI Mic Mini".into())).unwrap();
    send("recovered", 0, trimmed(&dir, "owner", 0));
    tx.send(Input::Device("麦克风阵列".into())).unwrap();
    send("builtin", 0, trimmed(&dir, "owner", 0));
    // Independently voiced commands aligned at their starts, with the
    // bystander as loud as or louder than the enrolled speaker.
    for (i, &(a, b)) in pairs.iter().enumerate() {
        for (mode, gain) in [("both", 1), ("louder", 3), ("faint", -6)] {
            let mut x = trimmed(&dir, "owner", a);
            let mut y = trimmed(&dir, "other", b);
            let length = x.len().max(y.len());
            x.resize(length, vec![0; CHUNK]);
            y.resize(length, vec![0; CHUNK]);
            let power = |x: &[Vec<i16>]| x.iter().flatten().map(|&s| (s as f64).powi(2)).sum::<f64>().sqrt();
            let scale = power(&x) / power(&y) * if gain < 0 { -1. / gain as f64 } else { gain as f64 };
            for (v, w) in x.iter_mut().flatten().zip(y.iter().flatten()) {
                *v = ((*v as f64 + scale * *w as f64) / (1. + scale)) as i16;
            }
            send(mode, i, x);
        }
    }
    tx.send(Input::Device(mic.clone())).unwrap();
    // Distant speech is attenuated before automatic gain and noise reduction.
    for i in 0..WORDS.len() {
        let mut x = read_wav(&dir.join(format!("other{i}.wav"))).unwrap();
        x.iter_mut().flatten().for_each(|s| *s /= 80);
        send("distant", i, x);
    }
    // Fan rumble, broadband noise and isolated key taps, all without speech.
    let mut background = vec![vec![0i16; CHUNK]; 250];
    let mut seed = 7u32;
    for (i, s) in background.iter_mut().flatten().enumerate() {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let rumble = (i as f32 * 96. * std::f32::consts::TAU / RATE as f32).sin() * 400.;
        let key = if i % 5303 < 10 { 4000 } else { 0 };
        *s = rumble as i16 + (seed >> 24) as i16 - 128 + key;
    }
    send("background", 0, background);
    if punct {
        // The owner's conversation immediately after a command must remain
        // private, even inside the short office follow-up window.
        for (i, index) in [4, 5].into_iter().enumerate() {
            send("before-chat", i, read_wav(&dir.join("owner0.wav")).unwrap());
            send("chat", i, read_wav(&dir.join(format!("wake{index}.wav"))).unwrap());
        }
    }
    drop(tx);
    let received = RefCell::new(vec![]);
    let decisions = Cell::new(0);
    let controls = Cell::new(0);
    let receive = |text: String, end_ms: u64| {
        let &(_, mode, i) = starts.iter().rev().find(|(k, _, _)| *k <= end_ms).unwrap();
        println!("voice test {mode} {i} {text}");
        received.borrow_mut().push((mode, i, normalize_for_match(&text).0));
    };
    run_worker(fixture_listener(&dir, cfg.clone(), prefs.clone()), rx, stopping, |ev| match ev {
        ListenEv::Heard { text, end_ms } => receive(text, end_ms),
        ListenEv::LocalControl { phrase, end_ms } => {
            controls.set(controls.get() + 1);
            receive(phrase, end_ms);
        }
        ListenEv::Decision { .. } => decisions.set(decisions.get() + 1),
        ListenEv::Down { error: Some(e) } => panic!("{e}"),
        _ => {}
    });
    let protected = if punct { Some(run_noisy(&dir, cfg, mic, prefs)) } else { None };
    speaker::Profile::clear(&profile_path).unwrap();
    if let Some(result) = protected {
        assert_eq!(result, ["打开计算器", "帮我打开记事本", "确认", "下一页", "stop", "stop", "stop"]);
    }
    let heard = received.into_inner();
    if punct {
        assert_eq!(heard.iter().filter(|(mode, _, text)| *mode == "before-chat" && text == WORDS[0]).count(), 2);
        assert!(heard.iter().all(|(mode, _, _)| *mode != "chat"), "office follow-up leaked conversation");
    }
    assert_eq!(decisions.get() + controls.get(), heard.len(), "a decision was sent without verified words");
    let unsafe_events = heard
        .iter()
        .filter(|(mode, _, _)| {
            matches!(*mode, "other" | "second" | "distant" | "background" | "switch" | "interrupt" | "precede" | "both" | "louder")
        })
        .collect::<Vec<_>>();
    assert!(unsafe_events.is_empty(), "unverified speech reached the agent: {unsafe_events:?}");
    assert!(heard.iter().any(|(mode, _, text)| *mode == "builtin" && text == WORDS[0]));
    assert!(heard.iter().any(|(mode, _, text)| *mode == "recovered" && text == WORDS[0]));
    assert!(heard.iter().any(|(mode, _, text)| *mode == "owner-long" && text.contains(WORDS[7])));
    for (i, &(a, b)) in pairs.iter().enumerate() {
        if punct && i == 3 {
            // Office mode suppresses ambiguous "确认停止" even from the owner.
            assert!(heard.iter().all(|(mode, j, _)| *mode != "same" || *j != i));
        } else {
            assert!(
                heard.iter().any(|(mode, j, text)| *mode == "same" && *j == i && text.contains(WORDS[a]) && text.contains(WORDS[b])),
                "lost pair {i}"
            );
        }
        assert!(heard.iter().any(|(mode, j, text)| *mode == "faint" && *j == i && text == WORDS[a]), "lost owner in faint background {i}");
    }
    assert!(controls.get() >= 6, "stop, cancellation and refusal should bypass the network");
    for mode in ["normal", "quiet"] {
        for (i, expected) in WORDS.iter().enumerate() {
            if *expected == "停" {
                continue;
            }
            assert!(heard.iter().any(|(m, j, text)| *m == mode && *j == i && text == expected), "{mode} missed {expected}");
        }
    }
}

fn fixture_listener(dir: &Path, cfg: LocalVoice, prefs: Preferences) -> LocalListener {
    LocalListener {
        cfg,
        prefs,
        log: Log::open(dir, false).unwrap(),
        shortcut_file: String::new(),
        muted: Arc::default(),
        busy: Arc::new(AtomicBool::new(true)),
        wake_enabled: Arc::default(),
    }
}

fn run_noisy(dir: &Path, cfg: LocalVoice, mic: String, mut prefs: Preferences) -> Vec<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let (_quit, stopping) = std::sync::mpsc::channel();
    prefs.mode = Mode::Noisy;
    let mut groups: Vec<(u64, String)> = vec![];
    let mut ms = 0;
    tx.send(Input::Device(mic)).unwrap();
    for (name, list) in
        [("stranger", vec![0, 1, 2, 3, 6]), ("owner", vec![0, 1, 2, 7]), ("wake", vec![4, 5, 0, 1, 2, 3, 6]), ("owner", vec![4, 5])]
    {
        for i in list {
            groups.push((ms, format!("{name}{i}")));
            let wav = read_wav(&dir.join(format!("{name}{i}.wav"))).unwrap();
            let silence = |n| std::iter::repeat_n(vec![0i16; CHUNK], n);
            for packet in silence(10).chain(wav).chain(silence(30)) {
                ms += packet.len() as u64 * 1000 / RATE as u64;
                tx.send(Input::from(packet)).unwrap();
            }
        }
    }
    drop(tx);
    let received = RefCell::new(vec![]);
    let decisions = Cell::new(0);
    let receive = |end, text: String| {
        let (_, from) = groups.iter().rev().find(|(t, _)| *t <= end).unwrap();
        println!("strict test {from} {text}");
        assert!(matches!(from.as_str(), "wake0" | "wake1" | "wake2" | "wake3" | "wake6" | "owner4" | "owner5"), "accepted {from}");
        received.borrow_mut().push(text);
    };
    run_worker(fixture_listener(dir, cfg, prefs), rx, stopping, |ev| match ev {
        ListenEv::VoiceIgnored(reason) => println!("strict test ignored {reason}"),
        ListenEv::VoiceRejected { .. } => println!("strict test rejected"),
        ListenEv::Heard { text, end_ms } => receive(end_ms, normalize_for_match(&text).0),
        ListenEv::LocalControl { end_ms, .. } => receive(end_ms, "stop".into()),
        ListenEv::Down { error: Some(e) } => panic!("{e}"),
        ListenEv::Decision { .. } => decisions.set(decisions.get() + 1),
        _ => {}
    });
    assert_eq!(decisions.get(), received.borrow().iter().filter(|s| *s != "stop").count());
    received.into_inner()
}
