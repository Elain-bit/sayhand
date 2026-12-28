//! Interactive, offline setup. This entry point never starts the desktop agent.
use super::*;
use crate::{audio, config::Config, level_meter, ui};
use speaker::{Extractor, Profile, Verifier, voiced};
use std::io::{self, Write};

pub(super) const PROMPTS: [&str; 3] =
    ["今天我会用自己的声音来操作电脑。", "请帮我找一下昨天保存的文件和图片。", "现在停止输入，取消并返回桌面。"];

fn ask(message: &str) -> Result<String> {
    print!("{message}");
    io::stdout().flush()?;
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        bail!("已取消");
    }
    Ok(line.trim().to_string())
}

fn capture(cfg: &Config, input: &mut VoiceInput<'_>, mic: &str) -> Result<Vec<f32>> {
    let sample = capture_with(
        cfg,
        Some(input),
        mic,
        || false,
        |level, speaking| {
            if let Some(level) = level {
                ui::live(format!("  {}   {}", level_meter::meter(level), if speaking { "检测到人声" } else { "等待说话…" }));
            } else {
                println!("  现在请说话，读完后稍停。");
            }
            Ok(())
        },
    );
    ui::live(String::new());
    sample
}

/// Only an explicit meter, sample, or test request opens the selected input.
/// With no decoder, just measure peak levels and never buffer a recording.
pub(super) fn capture_with(
    cfg: &Config,
    mut input: Option<&mut VoiceInput<'_>>,
    mic: &str,
    cancelled: impl Fn() -> bool,
    report: impl FnMut(Option<f32>, bool) -> Result<()>,
) -> Result<Vec<f32>> {
    if let Some(front) = input.as_mut() {
        front.reset();
    }
    if cancelled() {
        bail!("已取消");
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let signal = tx.clone();
    let expected = mic.to_owned();
    let _capture = audio::start(&audio::Source::Mic(cfg.audio.microphone.clone()), tx, move |event| {
        let lost = match event {
            audio::AudioEv::Opened(info) => info.name != expected,
            audio::AudioEv::Lost(_) => true,
            _ => false,
        };
        if lost {
            let _ = signal.send(Vec::new());
        }
    })?;
    receive_sample(&mut rx, input, cancelled, report)
}

fn receive_sample(
    rx: &mut mpsc::UnboundedReceiver<Vec<i16>>,
    mut input: Option<&mut VoiceInput<'_>>,
    cancelled: impl Fn() -> bool,
    mut report: impl FnMut(Option<f32>, bool) -> Result<()>,
) -> Result<Vec<f32>> {
    // Some Bluetooth microphones need time after play() before they deliver
    // PCM. Keep the first packet and only then prompt the user to speak.
    let mut ready = false;
    let mut deadline = Instant::now() + Duration::from_secs(4);
    let mut speech = None;
    let timeout = Duration::from_secs(if input.is_some() { 15 } else { 12 });
    while Instant::now() < deadline {
        if cancelled() {
            bail!("已取消");
        }
        let chunk = match rx.try_recv() {
            Ok(chunk) => chunk,
            Err(mpsc::error::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(mpsc::error::TryRecvError::Disconnected) => bail!("麦克风已断开"),
        };
        if chunk.is_empty() {
            bail!("麦克风已切换或中断，请刷新设备后重试");
        }
        if !ready {
            report(None, false)?;
            ready = true;
            deadline = Instant::now() + timeout;
        }
        let level = chunk.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0) as f32 / 32768.0;
        let mut speaking = false;
        if let Some(front) = input.as_mut() {
            front.feed(&chunk, |frame| {
                speaking = true;
                if frame.end && speech.is_none() {
                    speech = Some(frame.all.to_vec());
                }
            })?;
        }
        report(Some(level), speaking)?;
        if speech.is_some() {
            break;
        }
    }
    if !ready {
        bail!("未收到麦克风数据，请确认设备已连接并重试");
    }
    if input.is_none() {
        return Ok(vec![]);
    }
    speech.context("没有听到完整的一句话，请检查麦克风、靠近一点或稍停后再试")
}

fn enroll(cfg: &Config, engine: &Engine, input: &mut VoiceInput<'_>, mic: &str) -> Result<()> {
    let lv = &cfg.local_voice;
    let path = Path::new(&lv.speaker_profile);
    let mut profile = Profile::load(path)?.unwrap_or_default();
    let extractor = Extractor::new(&engine.lib, lv)?;
    let mut vectors = Vec::new();
    println!("\n请在安静环境中按平时的音量朗读，每句中间不要停太久。");
    for (i, prompt) in PROMPTS.iter().enumerate() {
        loop {
            println!("\n  第 {} / 3 句    {prompt}", i + 1);
            if !ask("  按回车打开麦克风，输入 q 取消：")?.is_empty() {
                return Ok(());
            }
            let sample = capture(cfg, input, mic)?;
            let speech = voiced(&sample);
            if speech.len() < ASR_RATE as usize * 3 / 2 {
                println!("  这一句太短，请重读完整句子。");
                continue;
            }
            vectors.push(extractor.features(speech)?);
            println!("  收到 {:.1} 秒人声。", speech.len() as f32 / ASR_RATE as f32);
            break;
        }
    }
    profile.enroll(mic.to_owned(), &vectors)?;
    profile.save(path)?;
    println!("\n声纹已保存。下次开始会话自动核对，无需重启。");
    println!("换用另一支麦克风时，可以再次选择 1 补录。选择 2 可试说指令。");
    Ok(())
}

fn test_voice(cfg: &Config, engine: &Engine, input: &mut VoiceInput<'_>, mic: &str) -> Result<()> {
    let mut verifier = Verifier::load(&engine.lib, &cfg.local_voice)?;
    if let Some(v) = &mut verifier {
        v.select_device(mic);
    }
    if !ask("按回车试说一句，例如“打开计算器”。输入 q 取消：")?.is_empty() {
        return Ok(());
    }
    let sample = capture(cfg, input, mic)?;
    if let Some(v) = &verifier {
        if !v.verify(&sample)? {
            println!("声纹未匹配，这句话已忽略。请试试完整句子，或用当前麦克风补录。");
            return Ok(());
        }
        println!("声纹匹配。");
    } else {
        println!("尚未录入声纹，本次只测试语音识别。");
    }
    engine.decode_local(&sample);
    let text = engine.finish_guarded(&[0.; TAIL_PAD_SAMPLES], verifier.as_ref().map(|_| sample.as_slice()))?;
    if text.trim().is_empty() {
        println!("检测到人声，但没有识别出文字。请靠近麦克风再试。");
    } else {
        println!("本地识别（不执行）：{}", text.trim());
    }
    Ok(())
}

fn menu(cfg: &Config) -> Result<()> {
    let _guard = crate::tray::acquire_voice()?;
    let lv = &cfg.local_voice;
    let prefs = Preferences::load(Path::new(&lv.preferences_file))?;
    let mut active = cfg.clone();
    if let Some(m) = &prefs.microphone {
        active.audio.microphone.clone_from(m);
    }
    let cfg = &active;
    let path = Path::new(&lv.speaker_profile);
    println!("\n  SayHand   /   声纹设置与试音");
    println!("  仅在本机处理，不联网、不执行指令、不保存录音。");
    println!("  录入后只保存当前 Windows 账户加密的声纹特征和麦克风名称。");
    loop {
        println!();
        match Profile::load(path) {
            Ok(Some(p)) => println!("  已录入  {}", p.microphones().join("、")),
            Ok(None) => println!("  尚未录入，当前不区分说话人。"),
            Err(e) => println!("  声纹读取失败：{e:#}"),
        }
        let mic = std::thread::scope(|scope| {
            scope.spawn(|| audio::find_mic(&cfg.audio.microphone).map(|(_, info)| info.name)).join().expect("microphone lookup")
        });
        match &mic {
            Ok(name) => println!("  当前输入  {name}"),
            Err(e) => println!("  当前输入不可用：{e:#}"),
        }
        println!("\n  1  录入或更新当前麦克风的声纹\n  2  测试一句话\n  3  清除全部声纹，恢复普通聆听\n  0  退出");
        let choice = ask("\n请选择：")?;
        match choice.as_str() {
            "1" | "2" => {
                let Ok(name) = mic else { continue };
                println!("正在加载本地模型…");
                let engine = Engine::new(lv)?;
                let tuning = prefs.tuning(lv, &name);
                let mut input = VoiceInput::new(&engine, lv, if choice == "1" { tuning.enrollment() } else { tuning })?;
                let result =
                    if choice == "1" { enroll(cfg, &engine, &mut input, &name) } else { test_voice(cfg, &engine, &mut input, &name) };
                if let Err(e) = result {
                    println!("\n{e:#}");
                }
            }
            "3" => {
                if prefs.mode == Mode::Noisy {
                    println!("请先在图形设置中切换至办公或安静模式并保存，再清除声纹。");
                    continue;
                }
                if !path.try_exists()? {
                    println!("没有已保存的声纹。");
                    continue;
                }
                if ask("清除后将不再区分说话人。输入 DELETE 确认：")? == "DELETE" {
                    Profile::clear(path)?;
                    println!("已清除。");
                }
            }
            "0" | "" | "q" => return Ok(()),
            _ => println!("请输入 0、1、2 或 3。"),
        }
    }
}

pub fn voice_setup(cfg: &Config) -> Result<()> {
    if let Err(e) = menu(cfg) {
        println!("声纹设置已结束：{e:#}");
        let _ = ask("按回车关闭。");
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_waits_for_pcm_and_the_first_packet_is_not_discarded() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut events = vec![];
        let polls = std::cell::Cell::new(0);
        let result = receive_sample(&mut rx, None, || {
            polls.set(polls.get() + 1);
            if polls.get() == 3 {
                tx.send(vec![8192; audio::CHUNK]).unwrap();
                tx.send(vec![0; audio::CHUNK]).unwrap();
            }
            polls.get() == 5
        }, |level, _| {
            assert!(polls.get() >= 3, "ready before any PCM arrived");
            events.push(level);
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(events, [None, Some(0.25), Some(0.0)]);
        tx.send(vec![]).unwrap();
        assert!(receive_sample(&mut rx, None, || false, |_, _| panic!("disconnected before ready")).is_err());
    }
}
