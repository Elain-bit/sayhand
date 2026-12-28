// SayHand's local settings client. The backend is a private, non-agent child
// process. The UI receives no audio samples and never stores a transcript.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Text;
using System.Web.Script.Serialization;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Markup;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using Path = System.IO.Path;

public sealed class Tuning {
    public int sensitivity { get; set; }
    public int noise_reduction { get; set; }
}
public sealed class Appearance {
    public bool compact { get; set; }
    public bool edge_hide { get; set; }
    public int opacity { get; set; }
    public string skin { get; set; }
}
public sealed class Prefs {
    public string mode { get; set; }
    public string microphone { get; set; }
    public Dictionary<string,Tuning> devices { get; set; }
    public Appearance hud { get; set; }
}
public sealed class Mic {
    public bool @default { get; set; }
    public string name { get; set; }
    public int rate { get; set; }
    public int channels { get; set; }
    public Tuning recommended { get; set; }
}
public sealed class Notice {
    public string type { get; set; }
    public string message { get; set; }
    public string text { get; set; }
    public string wake { get; set; }
    public string skin { get; set; }
    public string tomlMic { get; set; }
    public bool corrupt { get; set; }
    public bool speaker { get; set; }
    public bool denoising { get; set; }
    public string[] registered { get; set; }
    public string[] prompts { get; set; }
    public Mic[] mics { get; set; }
    public Prefs prefs { get; set; }
    public bool speaking { get; set; }
    public int index { get; set; }
    public int db { get; set; }
    public string version { get; set; }
    public string updateRepo { get; set; }
    public string current { get; set; }
    public string latest { get; set; }
    public bool hasUpdate { get; set; }
    public bool noRelease { get; set; }
    public string title { get; set; }
    public string notes { get; set; }
    public string publishedAt { get; set; }
    public string assetName { get; set; }
    public long assetSize { get; set; }
    public string downloadUrl { get; set; }
    public string sha256 { get; set; }
    public string htmlUrl { get; set; }
    public string repo { get; set; }
    public int percent { get; set; }
}

internal sealed class SettingsPanel {
    readonly Window window;
    readonly JavaScriptSerializer json = new JavaScriptSerializer();
    Process backend;
    StreamWriter input;
    Notice state;
    Mic mic;
    readonly List<string> options = new List<string>();
    Prefs prefs;
    bool updating, dirty, closed, offline, replacing, profileReady, refreshing;
    readonly DispatcherTimer deviceWatch = new DispatcherTimer { Interval=TimeSpan.FromSeconds(4) };
    string pending = "", details = "";
    int sample, peak = -80;
    Notice updateInfo;
    readonly string[] headings = { "麦克风与识别", "声纹与试音", "悬浮图标", "软件更新" };
    readonly string[] intro = {
        "切换麦克风时，自动使用这支设备的灵敏度和降噪设置。",
        "请在安静的环境中按平时的音量读三句话。每支常用麦克风都可以单独录入。",
        "调整图标的外观和空闲时的显示方式。执行任务或等待确认时会保持展开。",
        "直接在此检查并一键更新到最新版，无需打开 GitHub 手动下载替换。"
    };
    readonly string[] pageNames = { "MicPage", "VoicePage", "HudPage", "UpdatePage" };
    const string Normal = "语音设置在下次开始会话时生效。";
    static readonly Brush Teal = BrushFor("#08776D"), Muted = BrushFor("#627778"), Error = BrushFor("#A7463E");
    static readonly Brush Empty = BrushFor("#E1EBE9"), Fill = BrushFor("#17AE92"), Hot = BrushFor("#EB974A");

    static Brush BrushFor(string color) {
        Brush b = (Brush)new BrushConverter().ConvertFromString(color);
        b.Freeze();
        return b;
    }
    T Get<T>(string name) where T : FrameworkElement {
        var c = window.FindName(name) as T;
        if (c == null) throw new Exception("无法加载控件 " + name);
        return c;
    }
    TextBlock Label(string name) { return Get<TextBlock>(name); }
    Button Button(string name) { return Get<Button>(name); }
    Slider Slider(string name) { return Get<Slider>(name); }
    ComboBox Combo(string name) { return Get<ComboBox>(name); }
    RadioButton Radio(string name) { return Get<RadioButton>(name); }
    void Visible(string name, bool show) { Get<FrameworkElement>(name).Visibility = show ? Visibility.Visible : Visibility.Collapsed; }
    void Status(string message, bool error = false) {
        Label("Status").Foreground = error ? Error : Muted;
        Label("Status").Text = message;
        Label("Status").ToolTip = message;
    }
    void Changed() {
        if (updating || prefs == null) return;
        dirty = true;
        Status("尚未保存。试音会使用当前设置。");
    }
    void ShowPage(int index) {
        for (int i=0; i<pageNames.Length; i++) Visible(pageNames[i], i == index);
        Label("Heading").Text = headings[index];
        Label("Intro").Text = intro[index];
        Get<ScrollViewer>("Scroll").ScrollToTop();
    }

    SettingsPanel() {
        using (Stream stream = Assembly.GetExecutingAssembly().GetManifestResourceStream("Panel.xaml")) {
            window = (Window)XamlReader.Load(stream);
        }
        Rect work = SystemParameters.WorkArea;
        window.MinHeight = Math.Min(work.Height-8, window.MinHeight);
        window.MinWidth = Math.Min(work.Width-8, window.MinWidth);
        window.Height = Math.Min(work.Height-8, window.Height);
        window.Width = Math.Min(work.Width-8, window.Width);
        using (Stream stream = Assembly.GetExecutingAssembly().GetManifestResourceStream("SayHand.ico")) {
            var decoder = new IconBitmapDecoder(stream, BitmapCreateOptions.PreservePixelFormat, BitmapCacheOption.OnLoad);
            var icon = decoder.Frames.OrderByDescending(frame => frame.PixelWidth).First();
            window.Icon = icon;
            Get<Image>("BrandIcon").Source = icon;
            Get<Image>("PreviewAurora").Source = icon;
        }
        foreach (string name in new[]{"MeterBars","VoiceBars"}) {
            var grid = Get<UniformGrid>(name);
            for (int i=0; i<36; i++) grid.Children.Add(new Border { Background=Empty, Margin=new Thickness(1.4,0,1.4,0), CornerRadius=new CornerRadius(2) });
        }
        Radio("NavMic").Checked += delegate { ShowPage(0); };
        Radio("NavVoice").Checked += delegate { ShowPage(1); };
        Radio("NavHud").Checked += delegate { ShowPage(2); };
        Radio("NavUpdate").Checked += delegate { ShowPage(3); };
        foreach (string name in new[]{"Quiet", "Office", "Noisy"}) {
            Radio(name).Checked += delegate {
                if (updating || prefs == null) return;
                prefs.mode = Radio("Noisy").IsChecked == true ? "noisy" : Radio("Quiet").IsChecked == true ? "quiet" : "office";
                ModeHint(); VoiceInfo(); Changed();
            };
        }
        Combo("Devices").SelectionChanged += delegate {
            if (updating || prefs == null || Combo("Devices").SelectedIndex < 0) return;
            prefs.microphone = options[Combo("Devices").SelectedIndex];
            SelectMic(); Changed();
        };
        Slider("Sensitivity").ValueChanged += delegate { TuningChanged(); };
        Slider("Reduction").ValueChanged += delegate { TuningChanged(); };
        Slider("Opacity").ValueChanged += delegate { AppearanceChanged(); };
        foreach (string name in new[]{"Compact", "Edge"}) {
            Get<CheckBox>(name).Checked += delegate { AppearanceChanged(); };
            Get<CheckBox>(name).Unchecked += delegate { AppearanceChanged(); };
        }
        Combo("Skin").SelectionChanged += delegate { AppearanceChanged(); };
        Get<FrameworkElement>("PreviewArea").MouseEnter += delegate { Preview(true); };
        Get<FrameworkElement>("PreviewArea").MouseLeave += delegate { Preview(false); };
        Button("ToVoice").Click += delegate { Radio("NavVoice").IsChecked = true; };
        Button("Refresh").Click += delegate { Send("refresh"); };
        Button("ResetMic").Click += delegate {
            if (mic == null) return;
            prefs.devices.Remove(mic.name);
            SelectMic(); Changed();
        };
        Button("Sample").Click += delegate {
            if (profileReady) {
                replacing = true;
                VoiceInfo();
                Status("原声纹会保留到新录入完成。");
            } else Capture("sample");
        };
        Button("Test").Click += delegate { Capture("test"); };
        Button("Meter").Click += delegate { Capture("meter"); };
        Button("Restart").Click += delegate {
            sample = 0;
            if (replacing) replacing = false;
            VoiceInfo();
            Status(profileReady ? "仍然使用原声纹。" : "已重置进度，请从第一句开始。");
        };
        Button("Clear").Click += delegate {
            if (MessageBox.Show(window, "清除所有麦克风已录入的声纹？清除后无法区分说话人，需要重新录入。", "清除声纹",
                    MessageBoxButton.YesNo, MessageBoxImage.Warning, MessageBoxResult.No) == MessageBoxResult.Yes) Send("clear");
        };
        Button("Save").Click += delegate {
            if (prefs.mode == "noisy" && (state.corrupt || state.registered.Length == 0)) {
                Radio("NavVoice").IsChecked = true;
                Status("嘈杂模式需要先录入声纹。录满三句后再保存。", true);
                return;
            }
            Send("save");
        };
        Button("CheckUpdate").Click += delegate {
            if (pending != "" || offline) return;
            pending = "check_update";
            Label("UpdateBadgeText").Text = "检查中…";
            Label("UpdateBadgeText").Foreground = Muted;
            Get<Border>("UpdateBadge").Background = BrushFor("#EEF3F3");
            Status("正在连接 GitHub 检查最新版本…");
            Enable();
            Write(new { op = "check_update" });
        };
        Button("InstallUpdate").Click += delegate {
            if (pending != "" || offline || updateInfo == null || String.IsNullOrEmpty(updateInfo.downloadUrl)) return;
            string sizeHint = updateInfo.assetSize > 0 ? String.Format("（约 {0:0.1} MB）", updateInfo.assetSize / 1048576.0) : "";
            if (MessageBox.Show(window,
                    "确认下载并更新到 " + updateInfo.latest + sizeHint + "？\n\n更新完成后将自动重启 SayHand，您的 API Key、声纹、个人设置和本地模型均不会丢失。",
                    "一键更新 SayHand", MessageBoxButton.YesNo, MessageBoxImage.Question, MessageBoxResult.Yes) != MessageBoxResult.Yes)
                return;
            pending = "apply_update";
            Visible("UpdateProgressBox", true);
            Get<ProgressBar>("UpdateBar").Value = 2;
            Label("UpdateProgressText").Text = "正在连接下载服务器…";
            Status("正在下载更新包…");
            Enable();
            Write(new { op = "apply_update", downloadUrl = updateInfo.downloadUrl, sha256 = updateInfo.sha256 ?? "" });
        };
        Button("CancelUpdate").Click += delegate {
            if (pending == "apply_update") {
                Write(new { op = "cancel" });
                Status("正在取消下载…");
            }
        };
        Button("Close").Click += delegate { window.Close(); };
        // A default endpoint can change while the panel is already open.
        // Only enumerate devices in the foreground. This never requests audio.
        deviceWatch.Tick += delegate { WatchDevices(); };
        window.Activated += delegate { WatchDevices(); deviceWatch.Start(); };
        window.Deactivated += delegate { deviceWatch.Stop(); };
        window.Closing += delegate(object sender, System.ComponentModel.CancelEventArgs args) {
            if (pending == "save" || pending == "clear") {
                args.Cancel = true;
                return;
            }
            if (dirty && !offline && !Capturing() && MessageBox.Show(window, "关闭并放弃尚未保存的设置？已完成的声纹录入会保留。",
                "SayHand 设置", MessageBoxButton.YesNo, MessageBoxImage.Question, MessageBoxResult.No) != MessageBoxResult.Yes) {
                args.Cancel = true;
                return;
            }
            Shutdown();
        };
        Enable();
    }

    void WatchDevices() {
        if (refreshing || closed || offline || pending!="" || input==null || state==null ||
            Combo("Devices").IsDropDownOpen || Combo("Skin").IsDropDownOpen ||
            Radio("NavHud").IsChecked==true || Radio("NavUpdate").IsChecked==true) return;
        refreshing=true;
        Write(new {op="refresh"});
    }
    void UpdateDevices(Notice current) {
        if (pending!="" || current.type!="state" || Combo("Devices").IsDropDownOpen) return;
        if (json.Serialize(state.mics)==json.Serialize(current.mics) &&
            json.Serialize(state.registered)==json.Serialize(current.registered) && current.corrupt==state.corrupt) return;
        string before = mic == null ? "" : mic.name;
        if (!dirty) prefs=current.prefs;
        LoadState(current);
        if (mic==null) Status("当前麦克风不可用，请连接设备或更换输入。", true);
        else if (before!=mic.name) Status("已切换麦克风，已载入对应的设置。");
        else if (dirty) Status("设备列表已更新，当前调节值仍未保存。");
    }
    void LoadState(Notice m) {
        bool first = prefs == null;
        string last = mic == null ? null : mic.name;
        state = m;
        if (first) prefs = state.prefs;
        updating = true;
        var list = Combo("Devices");
        list.Items.Clear(); options.Clear();
        string want = prefs.microphone ?? m.tomlMic ?? "";
        list.Items.Add("跟随 Windows 默认设备");
        options.Add("");
        foreach (var dev in m.mics) {
            list.Items.Add(dev.name);
            options.Add(dev.name);
        }
        if (prefs.microphone == null && !String.IsNullOrEmpty(m.tomlMic)) {
            list.Items.Add("沿用配置文件 · " + m.tomlMic);
            options.Add(null);
            list.SelectedIndex = options.Count-1;
        } else {
            if (!options.Contains(want)) {
                list.Items.Add("未连接 · " + want);
                options.Add(want);
            }
            list.SelectedIndex = options.IndexOf(want);
        }
        Radio(prefs.mode == "quiet" ? "Quiet" : prefs.mode == "noisy" ? "Noisy" : "Office").IsChecked = true;
        Slider("Opacity").Value = prefs.hud.opacity;
        Get<CheckBox>("Compact").IsChecked = prefs.hud.compact;
        Get<CheckBox>("Edge").IsChecked = prefs.hud.edge_hide;
        string skin = (prefs.hud.skin ?? m.skin ?? "wave").Trim().ToLowerInvariant();
        Combo("Skin").SelectedIndex = skin == "aurora" || skin == "cloud" ? 1 : 0;
        updating = false;
        SelectMic();
        if (last != null && mic != null && last != mic.name) Status("设备已切换，已载入对应的设置。");
        else Status(first ? Normal : "已刷新麦克风列表，保留当前设置。");
        if (!String.IsNullOrEmpty(m.version)) Label("UpdateCurrent").Text = "当前版本 v" + m.version;
        if (!String.IsNullOrEmpty(m.updateRepo)) Label("UpdateRepo").Text = "更新源：" + m.updateRepo + "（GitHub Releases）";
        ModeHint();
        Preview(false);
    }
    void ModeHint() {
        bool noisy = prefs.mode == "noisy";
        Label("ModeHint").Text = noisy ? "每条指令先说“" + state.wake + "”，停止和取消除外。" :
            prefs.mode == "quiet" ? "适合独处时使用，可直接说出完整需求。" :
            "可直接说“打开计算器”，复杂需求先说“" + state.wake + "”。";
        Button("ToVoice").Content = state.registered.Length > 0 ? "声纹与试音  ›" : "去录入声纹  ›";
    }
    void SelectMic() {
        var previous = mic;
        string want = prefs.microphone ?? state.tomlMic ?? "";
        mic = String.IsNullOrEmpty(want) ? state.mics.FirstOrDefault(m => m.@default) : state.mics.FirstOrDefault(m => m.name == want);
        if (mic == null && prefs.microphone == null && want.Length > 0)
            mic = state.mics.FirstOrDefault(m => m.name.IndexOf(want, StringComparison.OrdinalIgnoreCase) >= 0);
        if (previous == null || mic == null || previous.name != mic.name) {
            sample = 0; replacing = false;
            Meter(-80);
            Label("TestHint").Text = "试音只显示识别结果，不执行指令。";
        }
        string info = mic == null ? "设备不可用，请连接麦克风后刷新。" :
            mic.name + "   ·   " + (mic.rate/1000.0).ToString("0.#") + " kHz   ·   " + mic.channels + " 声道";
        Label("MicInfo").Text = info;
        Label("MicInfo").ToolTip = info;
        Combo("Devices").ToolTip = info;
        Tuning t = null;
        if (mic != null && !prefs.devices.TryGetValue(mic.name, out t)) t = mic.recommended;
        updating = true;
        Slider("Sensitivity").Value = t != null ? t.sensitivity : 0;
        Slider("Reduction").Value = t != null && state.denoising ? t.noise_reduction : 0;
        updating = false;
        Label("DeviceHint").Text = !state.denoising ? "降噪模型不可用，请检查模型文件。" : "漏听轻声时，可适当提高灵敏度。";
        Numbers(); VoiceInfo(); Enable();
    }
    void Numbers() {
        Label("SenseNumber").Text = mic == null ? "—" : ((int)Slider("Sensitivity").Value).ToString();
        Label("NoiseNumber").Text = mic == null || !state.denoising ? "—" : ((int)Slider("Reduction").Value).ToString();
    }
    void TuningChanged() {
        if (updating || prefs == null || mic == null) return;
        Tuning old;
        if (!prefs.devices.TryGetValue(mic.name, out old)) old = mic.recommended;
        prefs.devices[mic.name] = new Tuning {
            sensitivity=(int)Slider("Sensitivity").Value,
            noise_reduction=state.denoising ? (int)Slider("Reduction").Value : old.noise_reduction
        };
        Numbers(); Changed();
    }
    void AppearanceChanged() {
        if (updating || prefs == null) return;
        prefs.hud.opacity = (int)Slider("Opacity").Value;
        prefs.hud.compact = Get<CheckBox>("Compact").IsChecked == true;
        prefs.hud.edge_hide = Get<CheckBox>("Edge").IsChecked == true;
        prefs.hud.skin = Combo("Skin").SelectedIndex == 1 ? "aurora" : "wave";
        Preview(false);
        Changed();
    }
    void Preview(bool hover) {
        if (prefs == null) return;
        var p = Get<FrameworkElement>("Preview");
        p.Opacity = prefs.hud.opacity / 100.0;
        Label("OpacityNumber").Text = prefs.hud.opacity + "%";
        bool aurora = Combo("Skin").SelectedIndex == 1;
        Visible("PreviewAurora", aurora); Visible("PreviewWave", !aurora);
        bool edge = prefs.hud.edge_hide && !hover;
        bool minimal = !hover && (prefs.hud.compact || edge);
        Visible("PreviewPill", !minimal);
        p.HorizontalAlignment = edge ? HorizontalAlignment.Right : HorizontalAlignment.Center;
        p.Margin = edge ? new Thickness(0,0,-21,0) : new Thickness(0);
        Label("PreviewHint").Text = edge ? "贴边收起" : minimal ? "空闲时只显示图标" : "图标和状态条";
    }
    void VoiceInfo() {
        bool enrolled = mic != null && state.registered.Contains(mic.name);
        bool any = state.registered.Length > 0;
        Label("RegState").Text = state.corrupt ? "声纹不可用" : enrolled ? "已录入" : any ? "可补录" : "尚未录入";
        Label("RegState").Foreground = state.corrupt ? Error : enrolled ? Teal : Muted;
        Get<Border>("RegBadge").Background = BrushFor(enrolled ? "#DBF6EC" : "#EEF3F3");
        Label("RegDevice").Text = mic == null ? "请在麦克风页选择输入设备" : mic.name;
        Label("RegDevice").ToolTip = any ? "已录入\n" + String.Join("\n", state.registered) : Label("RegDevice").Text;
        Label("EnrollHint").Text = !state.speaker ? "找不到声纹模型，请检查本地模型文件。" :
            state.corrupt ? "无法读取原声纹。请使用录入时的 Windows 账户，或确认清除后重试。" :
            enrolled ? "当前麦克风已启用声纹核对。重新录满三句后才会替换原声纹。" :
            any ? "当前使用另一支麦克风的声纹。补录当前设备可减少漏听。" :
            "还无法区分说话人。录入后，系统会先核对声纹，再处理指令。";
        profileReady = enrolled && !replacing && sample==0;
        Label("ReadIndex").Text = profileReady ? "已完成 3 / 3 句" : "第 " + (sample+1) + " / 3 句";
        Label("ReadText").Text = profileReady ? "声纹已就绪" : state.prompts[sample];
        Label("CaptureHint").Text = profileReady ? "可在下方试说一句，检查识别结果。" : "点击后等提示再朗读，每句读完停一下。";
        for (int i=1; i<=3; i++) Get<Border>("Part"+i).Background = profileReady || i<=sample ? Fill : i==sample+1 ? BrushFor("#87D7C6") : BrushFor("#D6E5E2");
        Visible("Restart", replacing || sample>0);
        Button("Restart").Content = replacing ? "取消重录" : "从头录入";
        Visible("Clear", any || state.corrupt);
        Label("TestText").Text = "试着说“" + (prefs.mode=="noisy" ? state.wake + "，" : "") + "打开计算器”";
        Label("TestHint").Text = "试音只显示识别结果，不执行指令。";
        Enable();
    }
    void Meter(int db) {
        foreach (string name in new[]{"MeterBars","VoiceBars"}) {
            var grid = Get<UniformGrid>(name);
            int n = Math.Max(0, Math.Min(36, (db+60)*36/60));
            for (int i=0; i<36; i++) ((Border)grid.Children[i]).Background = i>=n ? Empty : i>=33 ? Hot : Fill;
        }
        Label("MeterText").Text = Label("TestLevel").Text = db<=-80 ? "— dB" : db + " dB";
    }

    bool Capturing() { return pending == "meter" || pending == "sample" || pending == "test" || pending == "apply_update"; }
    void Enable() {
        bool ready = state != null && pending == "" && !offline;
        bool device = ready && mic != null;
        Get<StackPanel>("Tabs").IsEnabled = !Capturing();
        Button("Save").IsEnabled = ready;
        Button("Close").IsEnabled = pending != "save" && pending != "clear" && pending != "apply_update";
        Button("Refresh").IsEnabled = ready;
        Button("ToVoice").IsEnabled = ready;
        Button("ResetMic").IsEnabled = device;
        Button("Clear").IsEnabled = ready;
        Button("Restart").IsEnabled = ready;
        Button("CheckUpdate").IsEnabled = ready;
        bool canInstall = ready && updateInfo != null && updateInfo.hasUpdate && !String.IsNullOrEmpty(updateInfo.downloadUrl);
        Visible("InstallUpdate", updateInfo != null && updateInfo.hasUpdate && !String.IsNullOrEmpty(updateInfo.downloadUrl) && pending != "apply_update");
        Button("InstallUpdate").IsEnabled = canInstall;
        Visible("CancelUpdate", pending == "apply_update");
        Button("CancelUpdate").IsEnabled = pending == "apply_update";
        Combo("Devices").IsEnabled = ready;
        Get<StackPanel>("HudPage").IsEnabled = ready;
        Slider("Sensitivity").IsEnabled = device;
        Slider("Reduction").IsEnabled = device && state.denoising;
        foreach (string name in new[]{"Quiet", "Office", "Noisy"}) Radio(name).IsEnabled = ready;
        Button("Meter").IsEnabled = device || pending == "meter";
        Button("Sample").IsEnabled = device && state.speaker && !state.corrupt || pending == "sample";
        Button("Test").IsEnabled = device && !state.corrupt || pending == "test";
        Button("Meter").Content = pending=="meter" ? "停止测试" : "测试音量";
        Button("Sample").Content = pending=="sample" ? "取消录入" : profileReady ? "重新录入" : "录入第 " + (sample+1) + " 句";
        Button("Test").Content = pending=="test" ? "取消试音" : "试说一句";
    }
    void Capture(string op) {
        if (pending == op) {
            Write(new { op="cancel" });
            Status("正在关闭麦克风…");
            return;
        }
        if (pending!="" || mic == null) return;
        if (op == "test" && prefs.mode == "noisy" && state.registered.Length==0) {
            Status("请先录入声纹，再测试嘈杂模式。", true);
            return;
        }
        Meter(-80);
        peak = -80;
        if (op == "test") Label("TestText").Text = "正在准备试音…";
        Send(op);
    }
    void Write(object value) {
        try {
            input.WriteLine(json.Serialize(value));
        } catch (Exception e) { Fail("设置服务已断开。" + e.Message); }
    }
    void Send(string op) {
        if (pending != "" || offline) return;
        pending = op;
        Status(Capturing() ? "正在准备麦克风，请稍候…" : "正在处理…");
        Enable();
        Write(new { op=op, prefs=prefs, device=mic==null ? null : mic.name, index=sample, confirm=op=="clear" });
    }
    void Fail(string message) {
        offline = true;
        pending = "";
        Status(message, true);
        Enable();
    }
    void Receive(Notice m) {
        if (closed || offline) return;
        // Replies arrive in request order. A passive refresh must never end a
        // capture, invalidate its Cancel button or clear a user's edits.
        if (refreshing && (m.type=="state" || m.type=="error")) {
            refreshing=false;
            UpdateDevices(m);
            return;
        }
        if (m.type == "level") {
            Meter(m.db); peak = Math.Max(m.db, peak);
            if (m.speaking && pending=="sample") Label("CaptureHint").Text = "检测到人声，读完后稍停。";
            if (m.speaking && pending=="test") Label("TestText").Text = "正在听，读完后稍停…";
            return;
        }
        if (m.type == "update_progress") {
            Visible("UpdateProgressBox", true);
            Get<ProgressBar>("UpdateBar").Value = Math.Max(0, Math.Min(100, m.percent));
            Label("UpdateProgressText").Text = m.message ?? "";
            Status(m.message ?? "正在下载更新…");
            return;
        }
        if (m.type == "ready") {
            if (pending == "sample") Label("CaptureHint").Text = "现在请读上面这句话。";
            if (pending == "test") Label("TestText").Text = "现在请说一句指令。";
            Status(pending == "meter" ? "请按平时的音量说话。12 秒后自动结束。" : "麦克风已打开，请开始说话。");
            return;
        }
        string previous = pending;
        pending = "";
        if (previous=="sample") Label("CaptureHint").Text = "点击后等提示再朗读，每句读完停一下。";
        if (previous=="test" && m.type!="tested") Label("TestText").Text = "试着说“" + (prefs.mode=="noisy" ? state.wake+"，" : "") + "打开计算器”";
        if (previous=="sample" || previous=="test") Meter(-80);
        switch (m.type) {
            case "state":
                LoadState(m);
                break;
            case "error":
                Status(m.message, true);
                if (previous=="test") Label("TestHint").Text = m.message;
                if (previous=="sample") Label("CaptureHint").Text = "录入未完成，可重试本句或重新开始。";
                if (previous=="check_update" || previous=="apply_update") {
                    Visible("UpdateProgressBox", false);
                    Label("UpdateBadgeText").Text = "检查失败";
                    Label("UpdateBadgeText").Foreground = Error;
                    Get<Border>("UpdateBadge").Background = BrushFor("#FBECEB");
                    Label("UpdateSummary").Text = m.message;
                }
                break;
            case "update_info":
                updateInfo = m;
                Visible("UpdateProgressBox", false);
                Label("UpdateCurrent").Text = "当前版本 v" + (m.current ?? "");
                if (!String.IsNullOrEmpty(m.repo)) Label("UpdateRepo").Text = "更新源：" + m.repo + "（GitHub Releases）";
                Label("UpdateDate").Text = String.IsNullOrEmpty(m.publishedAt) ? "" : "发布于 " + m.publishedAt;
                Label("UpdateNotes").Text = String.IsNullOrEmpty(m.notes) ? "暂无更新日志。" : m.notes;
                if (m.noRelease) {
                    Label("UpdateBadgeText").Text = "暂无发布";
                    Label("UpdateBadgeText").Foreground = Muted;
                    Get<Border>("UpdateBadge").Background = BrushFor("#EEF3F3");
                    Label("UpdateSummary").Text = m.title ?? "仓库暂未发布 Release 版本。";
                    Status("仓库暂未发布可下载的 Release。");
                } else if (m.hasUpdate) {
                    string sizeText = m.assetSize > 0 ? String.Format("（{0:0.1} MB）", m.assetSize / 1048576.0) : "";
                    Label("UpdateBadgeText").Text = "发现新版本 " + m.latest;
                    Label("UpdateBadgeText").Foreground = Teal;
                    Get<Border>("UpdateBadge").Background = BrushFor("#DBF6EC");
                    Label("UpdateSummary").Text = String.IsNullOrEmpty(m.downloadUrl)
                        ? "检测到新版本 " + m.latest + "，但该 Release 暂未上传 Windows zip 安装包。"
                        : "发现新版本 " + m.latest + sizeText + "，点击下方按钮即可一键自动下载并更新。";
                    Status("发现新版本 " + m.latest + "。");
                } else {
                    Label("UpdateBadgeText").Text = "已是最新";
                    Label("UpdateBadgeText").Foreground = Teal;
                    Get<Border>("UpdateBadge").Background = BrushFor("#DBF6EC");
                    Label("UpdateSummary").Text = "当前版本 v" + m.current + " 已是最新（远端最新：" + m.latest + "）。";
                    Status("当前已是最新版本。");
                }
                break;
            case "update_ready":
                Get<ProgressBar>("UpdateBar").Value = 100;
                Label("UpdateProgressText").Text = m.message ?? "正在重启并完成更新…";
                Status(m.message ?? "正在重启并完成更新…");
                dirty = false;
                window.Close();
                break;
            case "saved":
                dirty = false;
                Status("已保存。图标即刻更新，语音设置下次会话生效。");
                break;
            case "measured":
            case "cancelled":
                if (previous=="meter") {
                    Meter(peak);
                    Status(peak < -53 ? "输入很弱。请检查设备选择、静音开关或麦克风位置。" :
                        peak >= -1 ? "峰值接近上限。请稍微远离麦克风。" : "峰值 " + peak + " dB。可在“声纹与试音”检查识别结果。");
                } else if (previous=="apply_update") {
                    Visible("UpdateProgressBox", false);
                    Status("已取消更新下载。");
                } else Status("已取消，麦克风已关闭。");
                break;
            case "sampled":
                sample = m.index;
                VoiceInfo();
                Label("CaptureHint").Text = "上一句已收到，点击后继续读下一句。";
                Status("已完成 " + sample + " / 3 句。");
                break;
            case "cleared":
            case "enrolled":
                state.corrupt = false;
                state.registered = m.registered ?? new string[0];
                sample = 0; replacing = false;
                VoiceInfo(); ModeHint();
                if (m.type=="enrolled") {
                    Label("CaptureHint").Text = "三句已录入，下方可试说一句。";
                    Status("声纹已加密保存。下次会话自动核对。");
                } else Status("已清除声纹，下次会话不再区分说话人。");
                break;
            case "tested":
                Label("TestText").Text = m.text;
                Label("TestHint").Text = m.message;
                Status("本地试音已完成，麦克风已关闭。");
                break;
            default: Fail("设置组件的版本不一致。"); break;
        }
        Enable();
    }
    void Start(string config) {
        var utf8 = new UTF8Encoding(false);
        var path = Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"sayhand.exe");
        config = Path.GetFullPath(config);
        var start = new ProcessStartInfo(path, "voice-panel --config \"" + config + "\"") {
            UseShellExecute=false, CreateNoWindow=true, WorkingDirectory=Path.GetDirectoryName(config),
            RedirectStandardInput=true, RedirectStandardOutput=true, RedirectStandardError=true,
            StandardOutputEncoding=utf8, StandardErrorEncoding=utf8
        };
        backend = new Process { StartInfo=start };
        backend.ErrorDataReceived += delegate(object sender, DataReceivedEventArgs e) {
            if (!String.IsNullOrEmpty(e.Data) && details.Length < 650) details += e.Data + " ";
        };
        backend.OutputDataReceived += delegate(object sender, DataReceivedEventArgs e) {
            if (closed || window.Dispatcher.HasShutdownStarted) return;
            window.Dispatcher.BeginInvoke(new Action(delegate {
                if (closed || offline) return;
                if (e.Data==null) {
                    Fail("设置服务已退出。请检查程序和配置文件。" + details);
                    return;
                }
                try { Receive(json.Deserialize<Notice>(e.Data)); }
                catch (Exception err) { Fail("读取设置失败。" + err.Message); }
            }));
        };
        backend.Start();
        input = new StreamWriter(backend.StandardInput.BaseStream, utf8) { AutoFlush=true };
        backend.BeginErrorReadLine();
        backend.BeginOutputReadLine();
    }
    void Shutdown() {
        if (closed) return;
        closed = true;
        deviceWatch.Stop();
        if (input != null) {
            try { input.WriteLine("{\"op\":\"quit\"}"); input.Close(); } catch (IOException) {}
        }
        if (backend != null) {
            try { backend.WaitForExit(600); } catch (InvalidOperationException) {}
            backend.Dispose();
        }
    }

#if PREVIEW
    void Render(string path, int w, int h) {
        var root = Get<Grid>("Root");
        root.Measure(new Size(w,h));
        root.Arrange(new Rect(0,0,w,h));
        root.UpdateLayout();
        var bitmap = new RenderTargetBitmap(w,h,96,96,PixelFormats.Pbgra32);
        bitmap.Render(root);
        var png = new PngBitmapEncoder();
        png.Frames.Add(BitmapFrame.Create(bitmap));
        using (var f=File.Create(path)) png.Save(f);
    }
    void RunChecks(string dir) {
        Directory.CreateDirectory(dir);
        var builtin = new Mic { @default=true, name="麦克风阵列 (Senary Audio)", channels=2, rate=48000, recommended=new Tuning {sensitivity=56,noise_reduction=94} };
        var clip = new Mic { name="麦克风 (DJI Mic Mini)", channels=1, rate=48000, recommended=new Tuning {sensitivity=46,noise_reduction=76} };
        var fixture = new Notice {
            type="state", speaker=true, denoising=true, skin="wave", tomlMic="", registered=new string[0],
            prompts=new[]{"今天我会用自己的声音来操作电脑。","请帮我找一下昨天保存的文件和图片。","现在停止输入，取消并返回桌面。"}, wake="小手",
            mics=new[]{builtin,clip},
            prefs=new Prefs {mode="office", devices=new Dictionary<string,Tuning>(), hud=new Appearance {opacity=95,compact=true}}
        };
        Receive(json.Deserialize<Notice>(json.Serialize(fixture)));
        Render(Path.Combine(dir,"mic.png"),866,676);
        if (mic.name!=builtin.name || Slider("Sensitivity").Value!=56 || dirty) throw new Exception("initial selection");
        Slider("Sensitivity").Value=67;
        Combo("Devices").SelectedIndex=2;
        if (mic.name!=clip.name || Slider("Sensitivity").Value!=46) throw new Exception("switch");
        Slider("Reduction").Value=81;
        Combo("Devices").SelectedIndex=0;
        if (Slider("Sensitivity").Value!=67 || prefs.devices[clip.name].noise_reduction!=81) throw new Exception("recall");
        var changed = json.Deserialize<Notice>(json.Serialize(fixture));
        changed.mics[0].@default = false;
        changed.mics[1].@default = true;
        refreshing = true; Receive(changed);
        if (mic.name!=clip.name || Slider("Reduction").Value!=81 || !dirty) throw new Exception("automatic switch");
        refreshing = true; Receive(fixture);
        if (mic.name!=builtin.name || Slider("Sensitivity").Value!=67) throw new Exception("automatic restore");
        Radio("Noisy").IsChecked=true;
        Radio("NavVoice").IsChecked=true;
        Render(Path.Combine(dir,"voice.png"),866,676);
        pending="sample"; Enable();
        Receive(new Notice{type="ready"});
        Receive(new Notice{type="level",db=-15,speaking=true});
        Render(Path.Combine(dir,"record.png"),866,676);
        Receive(new Notice{type="sampled",index=1});
        Receive(new Notice{type="sampled",index=2});
        if (sample!=2 || !Button("Restart").IsVisible && Button("Restart").Visibility!=Visibility.Visible) throw new Exception("progress");
        Receive(new Notice{type="enrolled",registered=new[]{mic.name}});
        if (sample!=0 || Label("RegState").Text!="已录入" || !profileReady) throw new Exception("profile");
        Button("Sample").RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
        if (pending!="" || profileReady || !replacing) throw new Exception("replace");
        Button("Restart").RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
        if (replacing || !profileReady) throw new Exception("cancel replace");
        Receive(new Notice{type="tested",text="小手，打开计算器",message="声纹匹配 · 可识别为指令 · 试音不会执行操作"});
        Render(Path.Combine(dir,"tested.png"),866,676);
        Radio("NavHud").IsChecked=true;
        Render(Path.Combine(dir,"hud.png"),866,676);
        Radio("NavUpdate").IsChecked=true;
        Receive(new Notice{type="update_info",current="0.1.0",latest="v0.2.0",hasUpdate=true,title="v0.2.0",notes="- 新增一键更新\n- DeepSeek 极速精瞄",publishedAt="2026-12-28",assetName="sayhand-v0.2.0-windows-x64.zip",assetSize=26214400,downloadUrl="https://github.com/Elain-bit/sayhand/releases/download/v0.2.0/sayhand-v0.2.0-windows-x64.zip",repo="Elain-bit/sayhand"});
        if (Label("UpdateBadgeText").Text!="发现新版本 v0.2.0" || !Button("InstallUpdate").IsEnabled) throw new Exception("update UI state");
        Render(Path.Combine(dir,"update.png"),866,676);
        Radio("NavHud").IsChecked=true;
        Get<CheckBox>("Edge").IsChecked=true;
        Slider("Opacity").Value=72;
        Render(Path.Combine(dir,"edge.png"),756,600);
        if (prefs.hud.opacity!=72 || !prefs.hud.edge_hide || !dirty) throw new Exception("appearance");
        Combo("Skin").SelectedIndex=1;
        Preview(true);
        if (prefs.hud.skin!="aurora" || Get<Image>("PreviewAurora").Source==null) throw new Exception("aurora skin");
        Render(Path.Combine(dir,"aurora.png"),866,676);
        Radio("NavMic").IsChecked=true;
        fixture.mics=new Mic[0];
        Receive(fixture);
        if (Button("Meter").IsEnabled || Button("Sample").IsEnabled || mic!=null) throw new Exception("disconnected");
        Render(Path.Combine(dir,"no-mic.png"),756,610);
        Console.WriteLine("Panel layout and interaction checks passed.");
    }
    void WaitReply() {
        var wait = new DispatcherFrame();
        var check = new DispatcherTimer{Interval=TimeSpan.FromMilliseconds(30)};
        var sw = Stopwatch.StartNew();
        check.Tick += delegate { if (pending=="" || offline || sw.ElapsedMilliseconds>10000) wait.Continue=false; };
        check.Start(); Dispatcher.PushFrame(wait); check.Stop();
        if (pending!="" || offline) throw new Exception(Label("Status").Text);
    }
    void Smoke(string config, string dir, bool saveTest) {
        // The voice launcher selects its page before the backend replies.
        // Exercise this order without opening a microphone or invoking the agent.
        if (!saveTest) Radio("NavVoice").IsChecked=true;
        Start(config);
        var timer = new DispatcherTimer{Interval=TimeSpan.FromMilliseconds(40)};
        var frame = new DispatcherFrame();
        var sw = Stopwatch.StartNew();
        timer.Tick += delegate {
            if (state!=null || offline || sw.ElapsedMilliseconds>12000) frame.Continue = false;
        };
        timer.Start(); Dispatcher.PushFrame(frame); timer.Stop();
        if (state==null || offline) throw new Exception(Label("Status").Text);
        if (!saveTest) {
            bool canEnroll = mic!=null && state.speaker && !state.corrupt;
            if (Radio("NavVoice").IsChecked!=true || Get<FrameworkElement>(pageNames[1]).Visibility!=Visibility.Visible ||
                Button("Sample").IsEnabled!=canEnroll || Capturing() || dirty || state.prompts.Length!=3)
                throw new Exception("voice launcher not ready");
            Render(Path.Combine(dir,"ready.png"),866,676);
            Console.WriteLine("Voice page ready. Can enroll=" + canEnroll + " Capturing=" + Capturing());
            Radio("NavMic").IsChecked=true;
            Render(Path.Combine(dir,"connected.png"),866,676);
            Radio("NavHud").IsChecked=true;
            Render(Path.Combine(dir,"installed-hud.png"),866,676);
            if (dirty) throw new Exception("navigation changed preferences");
        }
        Console.WriteLine("Local bridge ready. Devices=" + state.mics.Length + " Mode=" + prefs.mode);
        if (saveTest) {
            Radio("Quiet").IsChecked=true;
            if (mic!=null) Slider("Sensitivity").Value=64;
            prefs.devices["临时 · 测试麦克风"] = new Tuning {sensitivity=58,noise_reduction=85};
            Radio("NavHud").IsChecked=true;
            Slider("Opacity").Value=73;
            Get<CheckBox>("Edge").IsChecked=true;
            Combo("Skin").SelectedIndex=1;
            Button("Save").RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
            WaitReply();
            if (dirty) throw new Exception(Label("Status").Text);
        }
        Send("refresh");
        WaitReply();
        if (saveTest) {
            var saved=state.prefs;
            if (saved.mode!="quiet" || saved.hud.opacity!=73 || !saved.hud.edge_hide || saved.hud.skin!="aurora" ||
                saved.devices["临时 · 测试麦克风"].noise_reduction!=85 ||
                (mic!=null && saved.devices[mic.name].sensitivity!=64)) throw new Exception("saved voice settings mismatch");
            Console.WriteLine("Saved and reloaded WPF settings with a temporary config.");
        }
        Shutdown();
    }
#endif
    [STAThread]
    public static int Main(string[] args) {
        try {

#if PREVIEW
            new Application();
#else
            var app = new Application();
#endif
            var panel = new SettingsPanel();
#if PREVIEW
            if (args.Length==3 && args[0]=="--smoke") panel.Smoke(args[1],args[2],false);
            else if (args.Length==2 && args[0]=="--save-test") {
                var temp=Path.Combine(Path.GetTempPath(),"SayHand 测试 "+Guid.NewGuid().ToString("N"));
                Directory.CreateDirectory(temp);
                try {
                    var file=Path.Combine(temp,"settings.toml");
                    using(var source=Assembly.GetExecutingAssembly().GetManifestResourceStream("defaults.toml"))
                    using(var fileStream=File.Create(file)) source.CopyTo(fileStream);
                    panel.Smoke(file,args[1],true);
                } finally {
                    panel.Shutdown();
                    File.Delete(Path.Combine(temp,"voice-settings.json"));
                    File.Delete(Path.Combine(temp,"settings.toml"));
                    Directory.Delete(temp);
                }
            }
            else panel.RunChecks(args[0]);
#else
            string config = args.Length>0 ? args[0] : Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "settings.toml");
            if (args.Length>1 && args[1]=="voice") panel.Radio("NavVoice").IsChecked=true;
            try { panel.Start(config); }
            catch (Exception e) { panel.Fail("无法启动本地设置服务。" + e.Message); }
            app.Run(panel.window);
            panel.Shutdown();
#endif
            return 0;
        } catch (Exception e) {
#if PREVIEW
            Console.Error.WriteLine(e);
#else
            MessageBox.Show("设置窗口打开失败。" + e.GetBaseException().Message, "SayHand 设置", MessageBoxButton.OK, MessageBoxImage.Error);
#endif
            return 1;
        }
    }
}
