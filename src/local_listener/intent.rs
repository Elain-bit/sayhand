//! A small, local, conservative gate for office and noisy environments.
//! Never feed rejected conversation into the agent, even as a partial transcript.
use super::{Mode, normalize_for_match, phrases};

pub const WAKE: &str = "小手";
pub const CHAT: &str = "未识别为指令";

#[derive(Debug, PartialEq)]
pub(super) enum Intent<'a> {
    Command(&'a str),
    Stop,
    Refuse,
    Ignore(&'static str),
}

fn prefix<'a>(spoken: &'a str, words: &[String]) -> Option<&'a str> {
    let (text, ends) = normalize_for_match(spoken);
    let try_word = |w: &str| {
        let word = normalize_for_match(w).0;
        if word.is_empty() || !text.starts_with(&word) {
            return None;
        }
        let end = *ends.get(word.chars().count() - 1)?;
        Some(spoken[end..].trim_start_matches(|c: char| !c.is_alphanumeric()))
    };
    if words.is_empty() { try_word(WAKE) } else { words.iter().find_map(|w| try_word(w)) }
}

fn office_command(text: &str) -> bool {
    // Match a request at the start. An action word quoted inside conversation
    // ("他说打开计算器") is not a command. A wake prefix explicitly opts in.
    let mut s = text;
    for group in [
        &["嗯", "那就", "好的", "好", "然后", "接下来"][..],
        &["能不能", "可以", "麻烦你", "麻烦", "请你", "请", "能否"],
        &["帮我", "给我", "替我", "我要你"],
        &["现在", "先", "再", "继续", "重新", "直接", "马上"],
    ] {
        if let Some(rest) = group.iter().find_map(|p| s.strip_prefix(p)) {
            s = rest;
        }
    }
    if ["了吗", "了没", "了吧", "的时候", "了没有", "了没啊"].iter().any(|end| s.ends_with(end)) {
        return false;
    }
    let starts = [
        "打开",
        "启动",
        "关掉",
        "关闭",
        "切换",
        "退出",
        "返回",
        "回到",
        "退回",
        "点一下",
        "点开",
        "点按",
        "点选",
        "点击",
        "双击",
        "右击",
        "右键",
        "单击",
        "选中",
        "选择",
        "取消选择",
        "全选",
        "复制",
        "粘贴",
        "剪切",
        "输入",
        "打字",
        "写上",
        "写入",
        "写个",
        "写一",
        "按下",
        "按住",
        "松开",
        "回车",
        "播放",
        "暂停",
        "静音",
        "调高",
        "调低",
        "调大",
        "调小",
        "设置",
        "切到",
        "撤销",
        "重做",
        "刷新",
        "保存",
        "另存",
        "重命名",
        "删除",
        "清空",
        "移除",
        "搜索",
        "搜一下",
        "查一下",
        "查找",
        "找一下",
        "查看",
        "显示",
        "隐藏",
        "标注",
        "标出",
        "圈出",
        "清除",
        "截图",
        "截屏",
        "上一页",
        "下一页",
        "上一个",
        "下一个",
        "滚动",
        "往上",
        "往下",
        "向上",
        "向下",
        "左滑",
        "右滑",
        "滑动",
        "最大化",
        "最小化",
        "放大",
        "缩小",
        "移到",
        "拖动",
        "拖到",
        "移动鼠标",
        "发送",
        "发出去",
        "发过去",
        "发吧",
        "发送吧",
        "发消息",
        "发信息",
        "发微信",
        "发一条",
        "发个",
        "发给",
        "回复",
        "回一下",
        "回个",
        "回消息",
        "联系",
        "私信",
        "留言",
        "打招呼",
        "问一下",
        "问问",
        "问他",
        "问她",
        "跟他说",
        "跟她说",
        "告诉他",
        "告诉她",
        "告诉",
        "通知",
        "转告",
        "转发",
        "按回车",
        "点发送",
        "点一下发送",
        "找到",
        "找个",
        "搜个",
        "开一下",
        "开个",
        "关一下",
        "进入",
        "切回",
        "换到",
        "跳到",
        "看下",
        "看一下",
        "看看",
        "记一下",
        "记录",
        "添加",
        "下一首",
        "上一首",
        "切歌",
        "提交",
        "新建",
        "创建",
        "下载",
        "上传",
        "安装",
        "解压",
        "排序",
        "导出",
        "导入",
        "打印",
        "修改",
        "换成",
        "改成",
        "调整",
        "翻译",
        "总结",
        "整理",
        "回答",
        "解释",
        "识别",
        "继续操作",
        "执行",
        "重试",
        "再来一次",
        "继续执行",
        "现在几点",
        "今天几号",
        "这个按钮怎么",
        "这个窗口怎么",
        "屏幕上有什么",
        "这个页面怎么",
        "这是什么",
        "怎么打开",
        "怎么关闭",
        "open",
        "close",
        "click",
        "scroll",
        "select",
        "type",
        "copy",
        "paste",
        "undo",
        "redo",
        "save",
        "search",
        "show",
        "launch",
    ];
    if matches!(text, "现在几点" | "现在几点了" | "现在几点钟" | "现在几点钟了" | "现在几号")
        || crate::fast_cmd::match_command(text).is_some()
    {
        return true;
    }
    if starts.iter().any(|v| s.starts_with(v)) {
        return true;
    }
    // Chinese object-first instructions, including "把这个窗口最小化" and "在微信里找张三发消息".
    if s.starts_with(['把', '将', '在', '到', '用', '从']) {
        return [
            "打开",
            "关掉",
            "关闭",
            "切换",
            "点击",
            "点一下",
            "复制",
            "粘贴",
            "输入",
            "打字",
            "写上",
            "改成",
            "移动",
            "拖到",
            "放到",
            "移到",
            "保存",
            "最大化",
            "最小化",
            "删除",
            "发送",
            "发消息",
            "发信息",
            "发微信",
            "发一条",
            "发个",
            "回复",
            "留言",
            "私信",
            "转发",
            "搜",
            "查找",
            "找",
            "翻译",
            "整理",
            "调到",
            "放大",
            "缩小",
            "标出来",
            "圈出来",
            "截图",
            "运行",
        ]
        .iter()
        .any(|v| s.contains(v));
    }
    // Chinese recipient-first messaging/sending instructions: "给张三发消息说你好", "向老王发送文件", "跟小红发微信".
    if s.starts_with(['给', '向', '往']) {
        // A report about a message already sent is not a request to send it.
        if ["发了", "发过了", "发过消息", "发送了", "发完了", "回复了"].iter().any(|v| s.contains(v)) {
            return false;
        }
        return [
            "发消息",
            "发信息",
            "发微信",
            "发一条",
            "发个",
            "发给",
            "发送",
            "发一句",
            "发语音",
            "发张",
            "发图",
            "发文件",
            "回复",
            "回消息",
            "回个",
            "留言",
            "私信",
            "转发",
            "打招呼",
            "打电话",
            "打视频",
            "说一句",
            "说声",
        ]
        .iter()
        .any(|v| s.contains(v));
    }
    if s.starts_with(['跟', '对']) {
        return ["发消息", "发信息", "发微信", "发一条", "发个", "发送", "回复", "留言", "私信", "打招呼", "打电话", "打视频"]
            .iter()
            .any(|v| s.contains(v));
    }
    matches!(text, "继续" | "接着做" | "下一步" | "下一张" | "上一张" | "往回" | "换一个" | "再试一次" | "再来一次" | "清屏" | "重试")
}

/// Short answers can be meaningful after an instruction. Keep this grammar
/// narrow: a recent command is not permission to transcribe conversation.
pub(super) fn office_reply(spoken: &str) -> bool {
    let clean = normalize_for_match(spoken).0;
    let s = clean.strip_suffix('吧').unwrap_or(&clean);
    let s = s.strip_prefix("就选").or_else(|| s.strip_prefix("就要")).unwrap_or(s);
    if matches!(s, "这个" | "那个" | "上一个" | "下一个" | "刚才那个" | "最后一个" | "左边那个" | "右边那个"
        | "上面那个" | "下面那个" | "中间那个" | "左边的" | "右边的" | "上面的" | "下面的" | "中间的"
        | "换个方式" | "再大一点" | "再小一点" | "大一点" | "小一点" | "然后呢" | "下一步呢") {
        return true;
    }
    if let Some(ordinal) = s.strip_prefix('第')
        && let Some(number) = ordinal.strip_suffix(['个', '项', '条', '行', '列', '张', '页'])
    {
        return (1..=3).contains(&number.chars().count())
            && number.chars().all(|c| c.is_ascii_digit() || "一二三四五六七八九十百零两".contains(c));
    }
    ["内容是", "消息内容是", "改为", "改成", "换成", "就发这句", "再往左", "再往右", "再往上", "再往下"]
        .iter()
        .any(|prefix| s.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty()))
}

pub(super) fn is_refusal(clean: &str) -> bool {
    matches!(clean, "不要" | "不要发" | "不要发送" | "不确认" | "别发" | "别删" | "算了" | "不发" | "不删" | "不行")
}

pub(super) fn judge<'a>(spoken: &'a str, mode: Mode, words: &[String], busy: bool) -> Intent<'a> {
    let spoken = spoken.trim();
    let explicit = prefix(spoken, words);
    let cmd = explicit.unwrap_or(spoken);
    if spoken.is_empty() {
        return Intent::Ignore("没听清，请再说一次");
    }
    if cmd.is_empty() {
        if mode != Mode::Noisy && !words.is_empty() && explicit.is_some() {
            return Intent::Command(spoken); // TextGate starts the configured wake window.
        }
        return Intent::Ignore("请接着说指令");
    }
    let clean = normalize_for_match(cmd).0;
    if mode != Mode::Quiet && matches!(clean.as_str(), "确认停止" | "停止确认" | "确认取消" | "取消确认") {
        return Intent::Ignore("请单独说确认或取消");
    }
    if phrases::is_stop(cmd) || clean == "stop" {
        return Intent::Stop;
    }
    if is_refusal(&clean) {
        return Intent::Refuse;
    }
    if mode == Mode::Noisy && explicit.is_none() {
        return Intent::Ignore("请先说唤醒词");
    }
    if phrases::is_confirm(cmd) && !busy {
        return Intent::Ignore("当前没有待确认的操作");
    }
    if mode == Mode::Office
        && explicit.is_none()
        && !office_command(&clean)
        && !(busy && (phrases::is_confirm(cmd) || phrases::is_finished(cmd)))
    {
        return Intent::Ignore(CHAT);
    }
    // Custom wake-word windows in quiet/office mode remain handled by TextGate.
    if mode == Mode::Noisy || words.is_empty() { Intent::Command(cmd) } else { Intent::Command(spoken) }
}

/// Only a complete, configured phrase can add to the office vocabulary.
/// This never overrides the speaker check, wake gate or confirmation rules.
pub(super) fn with_shortcuts<'a>(
    spoken: &'a str,
    mode: Mode,
    words: &[String],
    busy: bool,
    shortcuts: &mut crate::shortcuts::Shortcuts,
) -> Intent<'a> {
    match judge(spoken, mode, words, busy) {
        Intent::Ignore(CHAT) if mode == Mode::Office && shortcuts.match_utterance(spoken).is_some() => Intent::Command(spoken),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn office_filters_chat_before_any_action() {
        for sentence in
            ["我在和同事聊天", "他刚刚说打开浏览器", "下午几点下班", "吃饭了吗", "你打开电脑了吗", "我不停地讲", "打开文件了吗", "嗯嗯"]
        {
            assert!(matches!(judge(sentence, Mode::Office, &[], false), Intent::Ignore(_)), "{sentence}");
        }
        for sentence in [
            "请帮我打开计算器",
            "把这个窗口最小化",
            "然后点击左边",
            "下一页",
            "返回",
            "在这里输入你好",
            "打开浏览器",
            "给张三发消息说你好",
            "帮我给文件传输助手发个测试",
            "给老王发微信说在吗",
            "发消息给小明说晚上见",
            "在微信里找小红发一条消息",
            "回复他好的",
        ] {
            assert_eq!(judge(sentence, Mode::Office, &[], false), Intent::Command(sentence), "{sentence}");
        }
        for chat in ["给同事带了杯咖啡", "跟同事聊了半天"] {
            assert!(matches!(judge(chat, Mode::Office, &[], false), Intent::Ignore(_)), "{chat}");
        }
        assert_eq!(judge("小手，今天的安排", Mode::Office, &[], false), Intent::Command("今天的安排"));
        assert_eq!(judge("取消", Mode::Office, &[], true), Intent::Stop);
        assert_eq!(judge("不要发送", Mode::Office, &[], true), Intent::Refuse);
        assert!(matches!(judge("确认", Mode::Office, &[], false), Intent::Ignore(_)));
    }

    #[test]
    fn office_keeps_exact_user_macros_without_weakening_noisy_mode() {
        let mut shortcuts = crate::shortcuts::Shortcuts::from_toml(crate::shortcuts::DEFAULT_TEMPLATE);
        let phrase = "帮我进入工作模式吧";
        assert_eq!(with_shortcuts(phrase, Mode::Office, &[], false, &mut shortcuts), Intent::Command(phrase));
        assert!(matches!(with_shortcuts(phrase, Mode::Noisy, &[], false, &mut shortcuts), Intent::Ignore(_)));
        for text in ["他说帮我进入工作模式吧", "这个窗口真好看", "屏幕上出现了几行字", "帮忙搬一下椅子"] {
            assert!(matches!(with_shortcuts(text, Mode::Office, &[], false, &mut shortcuts), Intent::Ignore(_)));
        }
    }

    #[test]
    fn followups_do_not_turn_an_office_into_open_dictation() {
        for phrase in ["第二个", "就选第3项吧", "右边那个", "再大一点", "内容是下午三点开会"] {
            assert!(office_reply(phrase), "{phrase}");
        }
        for phrase in ["哦", "吃饭了吗", "我和同事正在说话", "他说打开计算器", "第二个同事", "确认停止", "就选第二个吧别点了"] {
            assert!(!office_reply(phrase), "{phrase}");
        }
        for phrase in ["确认停止", "小手，确认，取消", "给同事发了消息", "给张三理发", "给孩子剪头发", "给小明发过消息吗"] {
            assert!(matches!(judge(phrase, Mode::Office, &[], true), Intent::Ignore(_)), "{phrase}");
        }
    }

    #[test]
    fn noisy_requires_a_prefix_even_for_followups_and_confirmation() {
        for s in ["确认", "小王说小手打开文件", "点击发送", "请关闭"] {
            assert!(matches!(judge(s, Mode::Noisy, &[], true), Intent::Ignore(_)));
        }
        assert_eq!(judge("小手，确认", Mode::Noisy, &[], true), Intent::Command("确认"));
        assert_eq!(judge("停止", Mode::Noisy, &[], true), Intent::Stop);
        assert_eq!(judge("小明。点击", Mode::Noisy, &["小明".into()], false), Intent::Command("点击"));
    }
}
