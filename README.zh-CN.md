# sayhand（二次开发定制版）

[English](README.md)

> [!IMPORTANT]
> **致谢与原项目声明**
> 本项目基于开源项目 **[Lenfaa/sayhand](https://github.com/Lenfaa/sayhand)**（原作者：**[@Lenfaa](https://github.com/Lenfaa)**，MIT License）进行二次开发。
> 衷心感谢并致敬原作者 **Lenfaa** 打造了如此优雅、轻量、低延迟且工程设计极佳的原生 Rust 桌面语音助手底座！本项目完整保留原项目 [LICENSE](LICENSE) 与版权声明；若希望体验原版官方实现或跟进官方最新特性，请直接访问原项目仓库 [https://github.com/Lenfaa/sayhand](https://github.com/Lenfaa/sayhand)。

### 本仓库在原项目基础上的二次开发内容
- **本地纯 CPU / 0 显存流式语音链路**：集成 Sherpa-ONNX 160ms 中英流式 Zipformer + Silero VAD + GTCRN 本地降噪 + **3D-Speaker 个人声纹核对** + SentencePiece 热词表（不占显存、不影响打游戏与本地 AI 视频生成，支持免唤醒常开与宿舍/多人抗杂音）。
- **无终端托盘形态 & 原创「灵动星芒 Aurora」悬浮交互**：无黑框托盘应用 `sayhand-app.exe`、待机常驻与单击唤醒、悬停状态卡片、确认时悬浮条直接可点「确认 / 取消」、右键静音打字框，以及兼容 NVIDIA App / ShadowPlay 桌面录制的 `allow_recording` 选项。
- **DeepSeek 极速精瞄与防漂移**：接入小目标 2× 局部放大三路精瞄（`second_look`）、20 秒本地内存屏幕回放（`replay` / `watch`）、任务结束自动压缩历史截图防拖慢、任务中随时自然插话改道。
- **Windows 原生提速与隐私增强**：敏感窗口本地自动涂黑隐私遮罩、前台 UIA 控件坐标辅助、中文剪贴板无缝粘贴、微信 4.x 优先切回已登录窗口（防多开登录框）、0ms 本地快捷启动与多步场景宏、个人长期记忆 `memory.md`、轻柔提示音与 0 显存本地 SAPI TTS 播报。

---

用语音控制 Windows 桌面。你说要做什么，视觉模型看屏幕截图，操作鼠标键盘，或者直接在屏幕上画标注。用 Rust 编写，单个可执行文件，不装浏览器插件，也不用无障碍接口：模型只看截图，返回坐标。

- **模型**：OpenAI（API key 或 ChatGPT 订阅）或 DeepSeek，在设置里改一行即可切换。也可以接入其他兼容 Responses API 的服务。
- **语音**：用 `gpt-live-1.2` 持续接收声音和屏幕，或者按住按键说话再转写。也可以在终端里打字。
- **不抢鼠标**：程序有自己的光标，只在点击的几毫秒里借用系统光标，用完归位。你的点击、滚轮和按键会让它暂停。
- **默认只演练**：不加 `--execute` 时只输出将要执行的动作。

> [!WARNING]
> 加上 `--execute` 后，语言模型会实际操作你的电脑，可能看错、点错。截图会发给你选择的服务商；使用 Live 时，会话期间的声音和屏幕也会持续发送。请先阅读[隐私](#隐私)和[安全](#安全)。

终端输出、默认提示词和本地识别的“停止/确认”用语是中文。

## 运行要求

### 直接运行 exe

从 [Releases](https://github.com/Lenfaa/sayhand/releases) 下载 zip，解压到单独的目录。exe 没有代码签名，首次启动时 Windows 可能会提示。

| | |
|---|---|
| 系统 | Windows 10 2004（19041）或更高版本，或 Windows 11，x64。只在 Windows 11（26200）上开发和测试过 |
| 运行库 | 不需要。C 运行库已静态链接，不用安装 Rust、Python 或 Visual C++ Redistributable |
| 权限 | 普通用户即可。只有操作以管理员身份运行的窗口时才需要管理员权限 |
| 硬件 | 显卡驱动支持 DXGI 桌面复制，一般桌面环境都满足。语音需要麦克风；没有麦克风时，把 `live` 设为 `""` 可以打字使用 |
| 账号 | 下表任选一种 |

| 方式 | 需要 | 语音 |
|---|---|---|
| OpenAI，API key | `OPENAI_API_KEY` | Live 或按键说话 |
| OpenAI，ChatGPT 订阅 | `sayhand login` | 仅打字。订阅不包含 Live 和转写，要用语音还需 `OPENAI_API_KEY` |
| DeepSeek | `DEEPSEEK_API_KEY` | 按键说话，用 DeepSeek 转写 |

### 自己编译

- Rust stable，MSVC 工具链，edition 2024（使用 1.100.1 编译）
- Visual Studio 2022 生成工具，勾选“使用 C++ 的桌面开发”：包含编译器、链接器和 Windows SDK
- CMake，需在 `PATH` 中，用于编译 libopus
- 可选：NASM，需在 `PATH` 中，可加快 H.264 编码

```powershell
cargo build --release --bins
.\tools\build-settings.ps1
```

构建目录下的 sayhand.exe、sayhand-app.exe 和 sayhand-settings.exe 应放在同一个运行目录。设置窗口使用 Windows 64 位 .NET Framework 和 WPF，构建脚本调用系统自带的 C# 编译器。

## 使用

```powershell
.\sayhand.exe check           # 生成 settings.toml 和 prompts\，显示 key、麦克风、显示器状态，不联网
.\sayhand.exe run             # 演练
.\sayhand.exe run --execute   # 实际操作
```

`Ctrl+Alt+Shift+F9` 开始或结束会话。不用 Live 时，按住 `F8` 说话，或在终端输入。连按两次 `Esc` 停止当前任务。`sayhand --help` 列出全部命令。

### Key

按以下顺序查找：

1. `key_env` 指定的环境变量
2. 注册表中的用户环境变量（`HKCU\Environment`），刚设置的变量不用重开终端
3. `settings.toml` 同目录的 `.env` 文件，格式见 [.env.example](.env.example)

`settings.toml` 不接受 key。key 不会写入日志，错误信息中也会去除。

### ChatGPT 订阅

```powershell
.\sayhand.exe login
.\sayhand.exe run --auth chatgpt --execute    # 或在 [provider.openai] 设置 auth = "chatgpt"
```

使用 OpenAI 的 [Sign in with ChatGPT](https://developers.openai.com/siwc)，官方允许开源项目和在本机运行的个人项目使用。该功能是预览版，支持 Plus 和 Pro。请求计入你自己的订阅，可查看[用量](https://chatgpt.com/settings/usage)。令牌保存在 `%USERPROFILE%\.sayhand\chatgpt.dat`，用 DPAPI 按当前 Windows 账号加密。订阅额度用完时会话结束，程序不会自行改用付费的 API key。订阅不包含语音：设置了 `live` 时，语音费用计入 `OPENAI_API_KEY`。使用时须遵守 OpenAI 的[条款](https://openai.com/policies/sign-in-with-chatgpt-terms/)，例如只能用自己的账号，不能共用或转售。

### 设置

首次启动时生成 `settings.toml`，每一项都有注释，原文见 [defaults/settings.toml](defaults/settings.toml)。常改的有：

| 键 | 含义 |
|---|---|
| `[model] provider` | `openai`、`deepseek` 或自定义的 `[provider.<名称>]` |
| `[provider.*] model`、`effort`、`tier` | 模型、推理强度、服务档位 |
| `[provider.*] live` | 设为 `""` 时关闭持续会话，改为按键说话 |
| `[audio] microphone` | 设备名称的一部分，留空为 Windows 默认设备。`sayhand mic` 可测量全部麦克风 |
| `[session] ask_first` | 不可撤销的步骤先确认 |
| `[budget] daily_usd`、`total_usd` | 估算费用达到该值时停止，0 为不限 |
| `[log] keep_days`、`max_total_mb` | 运行日志的保留天数和总大小，默认 14 天、200 MB |

提示词和工具描述是 `prompts\<provider>\` 下的普通文件。`sayhand prompt` 输出实际发送的内容。`sayhand restore` 把改过的文件移到 `backup-<时间>\` 并恢复默认。

### 本地声纹和降噪

按住浮窗上方的声波图标可以拖动。松开鼠标后，位置会保存在配置文件旁的 `settings.hud.json` 中。切换显示器时会按屏幕比例调整。右键托盘图标，选择“恢复悬浮图标位置”，即可回到顶部中央。

在当前服务商下设置 `live = "local"`，使用本机 Sherpa-ONNX、Zipformer 和 Silero。已有这些运行文件的安装可以用 `tools/install-voice-models.ps1 -ModelDir <运行目录>\models` 补齐 [GTCRN 降噪](https://github.com/Xiaobin-Rong/gtcrn)和 [3D-Speaker CAM++ 声纹模型](https://github.com/modelscope/3D-Speaker)。脚本从 [Sherpa-ONNX 的发布页](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-recongition-models)下载并校验文件，程序本身不会自动下载。

右键托盘图标，打开 **语音与悬浮图标设置**，也可以双击运行目录里的 `sayhand-settings.exe`。打开窗口只读取设置和设备列表。录入和试音前请结束会话，防止测试语句触发操作。

1. 在 **麦克风与识别** 选择“跟随 Windows 默认设备”，或固定使用一支麦克风。点“测试音量”查看输入峰值，12 秒后自动结束。每支麦克风按名称独立记住灵敏度和降噪强度。
2. 在 **声纹与试音** 按提示读三句。每次点击录入后，等到窗口提示再说话。录满三句后自动保存。试说一句“打开计算器”查看识别结果，试音不会执行指令。常换设备时，建议每支麦克风各录一次。
3. 选择使用环境后点“保存设置”。语音设置下次会话生效，图标设置保存后即可看到。若没有图形界面，`sayhand.exe voice` 仍可用于声纹录入和试音。

| 环境 | 使用方法 |
| --- | --- |
| 安静 | 适合独处时自由说话。录入声纹后同样会逐句核对。 |
| 办公（默认） | 可直接说“打开计算器”。过滤常见闲聊。复杂需求可以先说“小手”。未录入声纹前，无法区分是谁发出了指令。 |
| 嘈杂 | 须先录入声纹。每句指令都加唤醒词，例如“小手，打开计算器”。确认也须带唤醒词，核对通过的“停止”“取消”可直接说。 |

语音偏好保存在 `voice-settings.json`，不包含声纹。命令行的 `--mic` 优先，其次为面板指定的麦克风，再次为 `[audio] microphone`。如设置了 `[local_voice] wake_words`，使用自定义唤醒词。嘈杂模式不沿用连续唤醒时间。声纹特征和设备名称保存在 `voiceprint.dat`，由当前 Windows 账户加密。面板不保存录音。要清除声纹，请先保存为办公或安静模式，再点“清除全部声纹”并确认。

办公模式下，录入声纹后可在一条指令后 25 秒内补充一次简短的选择或说明，例如“第二个”“右边那个”“内容是下午三点开会”。仍须通过声纹核对。静音、切换设备、核对失败和无关对话都会结束这次追问。自定义唤醒词的有效期仍以原设置为准。

“悬浮图标”页可在“灵动星芒”和“极简声波”之间切换，调节不透明度，开启或关闭空闲收起。开启贴边隐藏后，将图标拖到屏幕左侧或右侧，空闲 4 秒后会保留可拖动的一小截。说话、执行任务、等待确认或移动鼠标到图标上时会展开。

| 遇到的情况 | 建议 |
| --- | --- |
| 已闭麦 | 用闭麦快捷键或托盘菜单恢复监听。 |
| 麦克风启动中 | 蓝牙麦克风可能需要片刻才开始传输声音。等到显示“聆听中”再说话。录入声纹时，等提示“现在请读上面这句话”。 |
| 麦克风重连中 | 等提示消失，再从头说一遍。断开前的半句话会被丢弃。 |
| 音频线程初始化冲突 | 如果看到旧版错误码 `-2147417850`，请使用新版并重新打开设置。也可以在“输入设备”中直接选择具体的麦克风。 |
| Windows 拒绝了麦克风访问 | 在 Windows 的“设置 → 隐私和安全性 → 麦克风”中检查桌面应用访问权限。 |
| 声纹未匹配 | 用当前设备在常用距离补录。尽量说完整的“停止”或“停一下”。 |
| 声纹检查失败 | 检查本地模型和当前 Windows 账户。核对失败时不会放行指令。 |
| 轻声容易漏听 | 先检查音量和输入设备，再适当提高本设备的灵敏度。 |
| 旁人也能触发 | 确认已录入声纹，选择嘈杂模式，尽量让麦克风贴近自己。 |

正常执行期间，指令文本和截图仍按服务商配置使用。程序会检查停顿两侧和连续语音中的说话人变化。多人重叠讲话、相似声线或录音回放仍有可能误判。请保留操作确认，紧急停止可连按两次 `Esc`。

开发时可运行 `tools/test-voice.ps1` 测试标准模型，添加 `-Punctuated` 复测带标点的 160 ms 模型及逐句唤醒。添加 `-Device Array` 或 `-Device DJI` 可分别使用内置阵列和领夹麦的推荐参数，也可通过 `-Sensitivity 40 -NoiseReduction 88` 指定一组测试参数。测试使用临时合成语音和临时声纹，不开启麦克风，不执行指令。实际收音效果可在“声纹与试音”页检查。

`tools/build-settings.ps1 -Preview` 会在构建目录生成设置页预览并检查界面状态。添加 `-SmokeConfig` 并指定配置路径可测试设置窗口与同一目录下 `sayhand.exe` 的连接。

### 多早动手

使用 Live 时，你还在说话，程序就会询问模型。提示词要求它先猜：细节没说全，就先做能撤回的步骤（打开程序或网页、切换窗口、放好光标、先搜已经听到的部分），后面的话对不上再改。发送、删除、付款要等话说完整，并经过 `ask_confirm`。不是对助手说的话不处理。

| 设置 | 默认 | 更早 | 更晚 |
|---|---|---|---|
| `[live] ask_every_ms`：有新内容时至少隔多久看一次 | 1000 | 500 | 3000；0 为只看概率 |
| `[live] act_gate`：Live 判断“现在能执行”的概率 | 0.3 | 0.1 | 0.6 |
| `[live] pause_ms`：多久没有新内容就看一次 | 700 | 400 | 1200 |
| `[live] gate`：Live 判断“在对助手说话”的概率 | 0.6 | 调低后，旁人的对话也可能触发 | 0.8 |
| `prompts\<provider>\system.md` 的“# 听”一节 | 先猜着做 | | 改成“等话说完整再动手” |
| `prompts\live\questions.toml`、`watch.md` | | 向 Live 提的问题，以及它何时主动调用模型 | |

每多看一次就多一次带截图的请求。`ask_every_ms = 0` 加 `act_gate = 0.6` 时，只在 Live 比较确定时才请求。

需要定时器，是因为长句只靠 Live 的概率不可靠：实际使用中 25 字以上的 55 次请求，有 26 次在说完之前开始；其中一句 90 个字，概率始终没有超过 0.10。在 1234 段语音里，概率 0.3 到 0.6 时，后续回答引出操作的比例不低于 0.6 以上。按上面的默认值第一次试用时，有 3 句长话是空闲时说的，都在第一个字之后 1.7 到 2.6 秒开始执行，比说完早 5 到 8 秒，样本很小。同一次试用连续操作 3.5 分钟，OpenAI API key 加 Live 约花 1.5 美元。

Live API 的 `speech_eagerness` 没有做成设置：官方文档只说明它控制 Live 多快开口*说话*，而这里的 Live 不出声。

### 交给 agent 安装和配置

把下面这段粘贴给能在本机执行命令的 agent：

```text
在我的 Windows 电脑上安装并配置 sayhand（本仓库）。
1. 阅读 README.zh-CN.md 和 defaults/settings.toml。有 release 就用其中的 sayhand.exe；没有就检查 Rust（MSVC）、
   VS 2022 生成工具（C++）和 CMake，告诉我缺什么，然后用 cargo build --release 编译。
2. 把 sayhand.exe 放到单独的目录，在那里运行 sayhand check。
3. 问我用哪种方式：OpenAI API key、ChatGPT 订阅，还是 DeepSeek，并据此修改 settings.toml。
   不要让我把 key 发到对话里，告诉我该设置哪个环境变量或 .env 的哪一行，由我自己填写。
4. 默认麦克风不对时，运行 sayhand mic，然后设置 [audio] microphone。
5. 先用 sayhand run 演练。只有我明确要求时才加 --execute。
以后要调整行为，修改 settings.toml 和 prompts/<provider>/ 后重启；sayhand restore 可恢复默认。
```

## 架构

```mermaid
flowchart LR
  mic[麦克风] --> listener[listener / live_rtc<br>gpt-live-1.2，WebRTC]
  mic --> ptt[push_to_talk<br>transcriber]
  kb[终端输入] --> agent
  screen[DXGI 桌面复制] --> frames[(FrameStore)]
  frames --> listener
  listener -->|转写、判断| agent
  ptt -->|文字| agent
  frames --> agent[agent<br>单线程状态机]
  agent -->|截图、新事件| vision[vision / conversation]
  vision <-->|流式工具调用| api[(OpenAI / DeepSeek)]
  vision -->|动作| agent
  agent --> executor --> input[SendInput]
  agent --> annotate[annotate / Direct2D]
  frames --> executor
  hook[input_hook] -->|用户输入| executor
  hook --> agent
```

全部状态集中在一个事件循环里（[agent.rs](src/agent.rs)）。截屏、执行、绘制、键鼠钩子和网络各在自己的线程或任务中，通过 channel 与它通信。

| 模块 | 职责 |
|---|---|
| [agent.rs](src/agent.rs)、[push_to_talk.rs](src/push_to_talk.rs) | 何时请求、请求里放什么、哪些回答仍然有效、确认与停止 |
| [vision.rs](src/vision.rs)、[conversation.rs](src/conversation.rs)、[crops.rs](src/crops.rs) | 请求、流式解析、WebSocket 续接、局部放大 |
| [action.rs](src/action.rs)、[prompts.rs](src/prompts.rs) | 工具 schema、增量 JSON 解析、提示词文件 |
| [listener.rs](src/listener.rs)、[live_rtc.rs](src/live_rtc.rs)、[transcriber.rs](src/transcriber.rs)、[audio.rs](src/audio.rs) | Live 会话、经 WebRTC 发送 H.264 画面和 Opus 声音、转写、麦克风 |
| [capture.rs](src/capture.rs)、[frame.rs](src/frame.rs)、[displays.rs](src/displays.rs) | 截屏、画面变化与停稳判断、坐标换算、多显示器 |
| [executor.rs](src/executor.rs)、[input.rs](src/input.rs)、[pointer_lease.rs](src/pointer_lease.rs)、[overlay.rs](src/overlay.rs) | 光标路径、执行前检查、`SendInput`、借用系统光标、光标叠加层 |
| [annotate.rs](src/annotate.rs)、[annotate_window.rs](src/annotate_window.rs)、[track.rs](src/track.rs) | 屏幕标注，内容移动时跟随 |
| [auth.rs](src/auth.rs)、[key.rs](src/key.rs)、[chatgpt.rs](src/chatgpt.rs)、[wincrypt.rs](src/wincrypt.rs) | API key、ChatGPT 登录（OAuth PKCE）、DPAPI |
| [ledger.rs](src/ledger.rs)、[log.rs](src/log.rs) | 费用统计与上限、日志与清理 |

### 一次请求的过程

1. **语音。** Live 流式返回转写，并对每段新内容给出两个概率：是否在对助手说话、现在能否执行。后一个概率达到 `act_gate` 时立即发出带截图的请求；不论概率高低，只要有新内容，每隔 `ask_every_ms` 也会请求一次，这样话没说完就可以做第一步，见[多早动手](#多早动手)。按键说话时，松开按键后整段转写。
2. **并行两个请求**（`quick = true`）。纯文字请求只能打开程序、清除标注或等待；另一个带截图。先给出有效首个动作的一方生效。
3. **截图。** 取当前显示器的最新画面，缩放并编码为 JPEG，约 10 ms。发给 OpenAI 的像素数相当于 1067x600，模型可以要求相当于 1920x1080 的清晰版；发给 DeepSeek 的是其服务不再缩小的最大尺寸（16:9 为 1722x966）。
4. **流式执行。** 边接收边解析工具调用。一个步骤的 JSON 完整后立即执行，此时模型可能还在输出后面的步骤。
5. **每次输入前检查。** 如果前台窗口变了、显示器变了、目标周围与截图不一致、目标被标注遮挡，或用户按着修饰键，该步不执行，原因连同新截图返回给模型。
6. **等画面停稳。** 动作之后等画面变化，再等它静止 `quiet_ms`，最长 `max_settle_ms`，然后再次请求。
7. **结束。** 由模型调用 `done`、`reply` 或 `wait`，程序不自行判断任务完成。

### 动作格式

键鼠操作都通过 `act` 函数，参数是步骤列表：

```json
{"name": "act", "arguments": {"steps": [
  {"do": "click", "x": 312, "y": 88},
  {"do": "type_text", "text": "明天天气"},
  {"do": "hotkey", "keys": "enter"},
  {"do": "wait"}
]}}
```

用一个带列表的函数，而不是每种动作一个函数，是因为后者会让模型每次只返回一步。在模拟的数字键盘上，九次点击放在一次回答里共 2.6 秒，逐次回答共 10.9 秒。步骤有 `click`、`double_click`、`right_click`、`move`、`drag`、`hold`、`release`、`scroll`、`type_text`、`hotkey`、`open_app`、`pause`、`wait`、`task`、`take_note`。

其他函数：标注用 `draw`、`label`、`edit_text`、`move_mark`、`restyle`、`erase`；截图用 `look_closer`、`look_back`、`switch_display`；流程用 `ask_confirm`、`reply`、`wait`、`done`。

坐标是请求中那张截图的像素，先换算到显示器的物理像素，再换算到虚拟桌面。各显示器的分辨率、缩放、方向可以不同，原点可以为负，运行中可以插拔。

### 服务商

| | OpenAI，API key | OpenAI，ChatGPT 订阅 | DeepSeek |
|---|---|---|---|
| 传输 | Responses API，单条 WebSocket，失败时改用 HTTP | 相同 | Responses 风格的 API，HTTP |
| 上下文 | 连接内用 `previous_response_id` 续接，`store: false` | 相同 | 每次请求携带完整对话 |
| 长对话 | 超过 `keep_tokens` 时用状态摘要重新开始 | 相同 | 相同，上限更小 |
| 小字 | 模型可要求更大的截图 | 相同 | 模型可要求局部放大图 |
| 请求格式 | 普通工具，`service_tier: fast` | 工具放在 namespace 内，`service_tier: priority`，省略部分字段 | 普通工具 |

自定义服务商用 `api = "openai"` 或 `"deepseek"` 指定协议，并有自己的一份提示词。

## 延迟与费用

2026 年 12 月在一台 Windows 11、2560x1440 显示器的电脑上测得，家用网络，样本较小，仅供参考。

| | |
|---|---|
| 请求到首个动作，`gpt-6.1-terra`，`fast` | 0.75–0.85 秒 |
| 打开程序的纯文字请求 | 约 0.5 秒 |
| 同样的截图请求，ChatGPT 订阅对比 API key | 中位数慢 0.36 秒（12 对） |
| 请求到首个动作，`deepseek-flash`，`effort = "low"` | 中位数 1.5–1.6 秒；`none` 为 1.2 秒 |
| 实际使用中的完整一步，OpenAI | 平均 2.4 秒：停稳 0.37、编码 0.01、上传和排队 0.43、首个动作 0.60、输入 0.23、重复查看 0.80 |
| 带截图的请求，OpenAI | 实际使用中平均约 0.006 美元；纯文字约 0.0013 美元 |
| Live | 每分钟 0.05 美元，带屏幕 0.07 美元 |

默认值的取舍：

- OpenAI 用 `effort = "none"`：多数步骤靠识别而不是推理，推理会推迟首个动作。Live 判断任务需要规划时，第一次请求改用 `think`。
- `tier = "fast"` 价格是两倍，每次请求约快一秒。
- 用 600 行而不是 1080 行的截图，可减少上传时间和 token；需要时模型会要求更大的图。
- DeepSeek 的费用约为 1/20。在我们的模拟场景中，短任务通过 53/60（`gpt-6.1-terra` 为 80/80），长任务通过 7/34（对应 32/36），适合短而简单的指令。

## 安全

- 不加 `--execute` 时不发送任何键鼠输入。
- 连按两次 `Esc`、屏幕顶部的停止按钮和 `Ctrl+C` 会立即停止并释放所有按住的键。用户点击、滚轮和按键会暂停任务，仅移动鼠标不会。
- `ask_first = true` 时，提示词要求模型在发送、删除、付款前调用 `ask_confirm`。这是对模型的要求，不是技术上的强制限制。
- 提示词声明屏幕上的文字是内容而不是指令，但提示词注入仍然可能发生。不要在不可信的页面上无人值守运行。
- 程序自身没有管理员权限时，无法操作以管理员身份运行的窗口；UAC 和锁屏界面始终无法操作。

## 隐私

本项目没有服务器，也不收集数据。数据从你的电脑直接发给你选择的服务商，适用你的账号和该服务商的条款：

- 使用 Live：会话期间持续向 OpenAI 发送麦克风声音；`watch = true` 时还有屏幕画面。
- 按键说话：按住期间的录音发给转写服务。
- 每一步：一块显示器的截图和对话文字。发给 OpenAI 的请求带 `store: false`，服务商自己的数据保留规则仍然适用。

之前的画面只保存在内存中。日志只在本机，默认只记录语音和输入文字的长度，`[log] text = true` 时才记录内容。截图不写入磁盘。

## 已知限制

- 界面、默认提示词和本地识别的“停止/确认”用语是中文，其他语言请用快捷键确认。
- 模型同一时间只看一块显示器，可以切换。
- 截图的像素数最多相当于 1920x1080。4K 显示器使用 100% 缩放时，OpenAI 模型较难看清小字；DeepSeek 可以获得局部放大图。
- 受保护的内容（DRM 视频、部分密码管理器）在截图中是黑的。
- 早于 Windows 10 2004 的系统，光标叠加层会出现在截图中。
- 远程桌面、虚拟机，以及强制程序使用非显示输出显卡的笔记本，可能不支持桌面复制。
- 竖屏和运行中改变显示器布局只有离线测试，没有在真实硬件上测试。
- 没有 x86 和 ARM64 版本。ARM64 电脑可通过模拟运行 x64 版本，未测试。
- 费用按公开价格估算，不是服务商的账单。

## 开发

```powershell
$env:RUST_TEST_THREADS = 4; cargo test
```

测试全部离线：由本地程序模拟 API，[sim.rs](src/sim.rs) 用静态图片和“点击此区域则显示那张图”之类的规则代替桌面。少数测试会计时，请使用 debug 配置，不要加 `--release`。

模拟桌面也可以配合真实模型手动运行，会产生费用：

```powershell
.\target\release\sayhand.exe run --provider deepseek --sim testdata\sim\sim.json --say "打开计算器" --once 60
```

`testdata/sim` 中的图片由 [tools](tools) 里的脚本绘制（Python 和 Playwright）。`python tools/third_party.py THIRD-PARTY-LICENSES.txt` 汇总全部依赖的许可证文本，发布二进制文件时应一并附上。Rust 会把依赖的源码路径写进 exe，其中包含 Windows 用户名；编译发布版时，请把 `CARGO_HOME` 设到用户目录之外。

## 许可证

[MIT](LICENSE)。本项目与 OpenAI、DeepSeek 无关联，也未获其认可。产品名称归各自所有者。
