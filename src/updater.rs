//! Built-in GitHub Releases updater for SayHand Settings UI.
//! Checks `repos/{owner}/{repo}/releases/latest`, streams the Windows x64 zip with live progress,
//! verifies optional SHA-256 digest, stages binaries, and hands off atomic replacement + restart
//! while strictly preserving user data (`.env`, `settings.toml`, `voiceprint.dat`, models, macros).
use crate::config::Update;
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::Value;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub has_update: bool,
    pub no_release: bool,
    pub title: String,
    pub notes: String,
    pub published_at: String,
    pub asset_name: String,
    pub asset_size: u64,
    pub download_url: String,
    pub sha256: String,
    pub html_url: String,
    pub repo: String,
}

/// Parse a SemVer tag such as `"v0.2.1"`, `"0.2.1"`, or `"v1.0.0-beta.1"` into `(major, minor, patch)`.
pub fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    let core = s.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

/// True when `latest` is strictly newer than `current` (by SemVer, or pre-release -> stable).
pub fn is_newer(current: &str, latest: &str) -> bool {
    let (Some(cur), Some(lat)) = (parse_semver(current), parse_semver(latest)) else {
        return false;
    };
    if lat != cur {
        return lat > cur;
    }
    let cur_pre = current.contains('-');
    let lat_pre = latest.contains('-');
    cur_pre && !lat_pre
}

/// Apply an optional download mirror prefix (e.g. `"https://ghfast.top/"`) to a GitHub release URL.
pub fn apply_mirror(url: &str, mirror: &str) -> String {
    let m = mirror.trim();
    if m.is_empty() || !url.starts_with("https://github.com/") {
        return url.to_string();
    }
    let prefix = if m.ends_with('/') { m.to_string() } else { format!("{m}/") };
    format!("{prefix}{url}")
}

/// Pick the best Windows x64 `.zip` asset from a GitHub Release `assets` array.
/// Returns `(name, size, download_url, optional_sha256)`.
#[cfg(test)]
pub fn select_windows_asset(assets: &[Value]) -> Option<(String, u64, String, String)> {
    select_windows_asset_for(assets, false)
}

fn select_windows_asset_for(assets: &[Value], prefer_api_url: bool) -> Option<(String, u64, String, String)> {
    let mut best: Option<(u8, String, u64, String, String)> = None;
    for a in assets {
        let name = a["name"].as_str().unwrap_or("").trim();
        let browser_url = a["browser_download_url"].as_str().unwrap_or("").trim();
        let api_url = a["url"].as_str().unwrap_or("").trim();
        let url = if prefer_api_url && !api_url.is_empty() { api_url } else { browser_url };
        if name.is_empty() || url.is_empty() || !name.to_ascii_lowercase().ends_with(".zip") {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let size = a["size"].as_u64().unwrap_or(0);
        let sha256 = a["digest"]
            .as_str()
            .and_then(|d| d.strip_prefix("sha256:").or_else(|| d.strip_prefix("SHA256:")))
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let tier = if (lower.contains("windows") || lower.contains("win")) && (lower.contains("x64") || lower.contains("amd64")) {
            0u8
        } else if lower.contains("windows") || lower.contains("win") {
            1u8
        } else if lower.contains("sayhand") {
            2u8
        } else {
            3u8
        };
        if best.as_ref().is_none_or(|b| tier < b.0) {
            best = Some((tier, name.to_string(), size, url.to_string(), sha256));
        }
    }
    best.map(|(_, n, s, u, h)| (n, s, u, h))
}

fn resolve_token(cfg: &Update, env_file: &Path) -> Option<crate::key::Key> {
    let var = cfg.token_env.trim();
    if var.is_empty() {
        return None;
    }
    crate::key::Key::load(var, env_file).ok()
}

fn build_client(timeout_s: u64) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(format!("SayHand/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(timeout_s))
        .build()?)
}

/// Query GitHub Releases for the latest version (synchronous wrapper for the stdio settings backend).
pub fn check_sync(cfg: &Update, env_file: &Path) -> Result<UpdateInfo> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(check_async(cfg, env_file))
}

async fn check_async(cfg: &Update, env_file: &Path) -> Result<UpdateInfo> {
    let repo = cfg.repo.trim();
    if repo.is_empty() || !repo.contains('/') {
        bail!("未配置有效的更新仓库（请在 settings.toml 的 [update] repo 填写 owner/repo）");
    }
    let current = env!("CARGO_PKG_VERSION").to_string();
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let client = build_client(20)?;
    let mut req = client.get(&api_url).header("Accept", "application/vnd.github+json");
    let token = resolve_token(cfg, env_file);
    if let Some(tok) = &token {
        req = req.header(reqwest::header::AUTHORIZATION, tok.bearer());
    }
    let resp = req.send().await.context("无法连接 GitHub，请检查网络或代理设置")?;
    let status = resp.status();
    if status.as_u16() == 404 {
        return Ok(UpdateInfo {
            current,
            latest: String::new(),
            has_update: false,
            no_release: true,
            title: "暂无可下载的 Release 版本".into(),
            notes: format!(
                "仓库 {repo} 尚未发布正式 Release（或当前为私有仓库且未配置 [update] token_env）。\n\n\
发布步骤：在项目根目录运行 .\\tools\\build-release.ps1 -Publish 即可一键打包并上传 Release；\
将仓库设为公开（或在 .env 配置 GITHUB_TOKEN 并在 settings.toml 设置 token_env = \"GITHUB_TOKEN\"）后，设置界面即可自动检测更新。"
            ),
            published_at: String::new(),
            asset_name: String::new(),
            asset_size: 0,
            download_url: String::new(),
            sha256: String::new(),
            html_url: format!("https://github.com/{repo}/releases"),
            repo: repo.to_string(),
        });
    }
    if status.as_u16() == 403 {
        bail!("GitHub API 请求受限（速率限制或无权限访问私有仓库），请稍后再试或配置 token_env");
    }
    if !status.is_success() {
        bail!("检查更新失败：HTTP {status}");
    }
    let body: Value = resp.json().await.context("解析 GitHub Release 响应失败")?;
    let tag = body["tag_name"].as_str().unwrap_or("").trim().to_string();
    let title = body["name"].as_str().unwrap_or(&tag).trim().to_string();
    let notes = body["body"].as_str().unwrap_or("本次更新未填写详细日志。").trim().chars().take(4000).collect();
    let published_at = body["published_at"].as_str().unwrap_or("").chars().take(10).collect();
    let html_url = body["html_url"].as_str().unwrap_or(&format!("https://github.com/{repo}/releases")).to_string();
    let assets = body["assets"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let prefer_api = token.is_some() && cfg.mirror.trim().is_empty();
    let (asset_name, asset_size, raw_url, sha256) = select_windows_asset_for(assets, prefer_api).unwrap_or_default();
    let download_url = if raw_url.is_empty() { String::new() } else { apply_mirror(&raw_url, &cfg.mirror) };
    let has_update = is_newer(&current, &tag);

    Ok(UpdateInfo {
        current,
        latest: tag,
        has_update,
        no_release: false,
        title,
        notes,
        published_at,
        asset_name,
        asset_size,
        download_url,
        sha256,
        html_url,
        repo: repo.to_string(),
    })
}

fn is_allowed_download_url(url: &str) -> bool {
    let u = url.trim();
    u.starts_with("https://") || u.starts_with("http://127.0.0.1:") || u.starts_with("http://localhost:")
}

/// Download the release zip with streaming progress, verify optional SHA-256, extract to staging,
/// and launch a detached silent PowerShell script that atomically swaps binaries and restarts SayHand.
pub fn download_and_install_sync(
    cfg: &Update,
    env_file: &Path,
    app_dir: &Path,
    download_url: &str,
    expected_sha256: &str,
    cancelled: impl Fn() -> bool,
    mut on_progress: impl FnMut(u8, &str),
) -> Result<()> {
    let url = download_url.trim();
    if !is_allowed_download_url(url) {
        bail!("下载地址不安全，仅支持 HTTPS 链接");
    }
    let staging = app_dir.join(".update_staging");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).context("无法创建更新临时目录")?;
    let zip_path = staging.join("sayhand-update.zip");

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let download_res = rt.block_on(async {
        on_progress(2, "正在连接下载服务器…");
        let client = build_client(300)?;
        let mut req = client.get(url);
        // Only attach GitHub token to github.com / api.github.com hosts, never to third-party mirrors.
        if url.starts_with("https://api.github.com/") {
            req = req.header("Accept", "application/octet-stream");
        }
        if (url.starts_with("https://github.com/") || url.starts_with("https://api.github.com/"))
            && let Some(tok) = resolve_token(cfg, env_file)
        {
            req = req.header(reqwest::header::AUTHORIZATION, tok.bearer());
        }
        let resp = req.send().await.context("下载更新包失败，请检查网络连接")?;
        if !resp.status().is_success() {
            bail!("下载失败：HTTP {}", resp.status());
        }
        let total = resp.content_length().unwrap_or(0);
        let mut file = std::fs::File::create(&zip_path).context("无法创建临时安装包")?;
        let mut hasher = Sha256::new();
        let mut stream = resp.bytes_stream();
        let mut got = 0u64;
        let mut last_pct = 0u8;
        while let Some(chunk) = stream.next().await {
            if cancelled() {
                bail!("已取消下载");
            }
            let bytes = chunk.context("下载中断，请重试")?;
            file.write_all(&bytes).context("写入安装包失败")?;
            hasher.update(&bytes);
            got += bytes.len() as u64;
            let pct = if total > 0 { ((got * 80) / total).clamp(2, 82) as u8 } else { (last_pct + 2).min(75) };
            if pct >= last_pct.saturating_add(2) || total == 0 {
                last_pct = pct;
                let msg = if total > 0 {
                    format!("正在下载更新包 {:.1} / {:.1} MB ({pct}%)", got as f64 / 1_048_576.0, total as f64 / 1_048_576.0)
                } else {
                    format!("正在下载更新包 {:.1} MB…", got as f64 / 1_048_576.0)
                };
                on_progress(pct, &msg);
            }
        }
        file.flush()?;
        Ok::<String, anyhow::Error>(hasher.finalize_hex())
    });

    let actual_sha = match download_res {
        Ok(h) => h,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };

    let want_sha = expected_sha256.trim().to_ascii_lowercase();
    if !want_sha.is_empty() && actual_sha != want_sha {
        let _ = std::fs::remove_dir_all(&staging);
        bail!("安装包 SHA-256 校验失败，已中止更新（安全保护）");
    }

    on_progress(86, "校验通过，正在解压更新包…");
    let extract_dir = staging.join("extracted");
    std::fs::create_dir_all(&extract_dir)?;
    let expand_cmd = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        zip_path.display().to_string().replace('\'', "''"),
        extract_dir.display().to_string().replace('\'', "''"),
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &expand_cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("解压更新包失败")?;
    if !out.status.success() {
        let _ = std::fs::remove_dir_all(&staging);
        bail!("解压更新包失败：{}", String::from_utf8_lossy(&out.stderr).trim());
    }

    // Support both flat zips (`sayhand.exe` at root) and single-folder zips (`sayhand-v0.2.0/sayhand.exe`).
    let payload_dir = locate_payload_dir(&extract_dir).ok_or_else(|| {
        let _ = std::fs::remove_dir_all(&staging);
        anyhow::anyhow!("更新包中未找到 sayhand.exe，请确认 Release 压缩包格式正确")
    })?;

    on_progress(95, "正在启动自动替换并重启 SayHand…");
    let script_path = staging.join("apply-update.ps1");
    let script = build_apply_script(app_dir, &payload_dir, &staging);
    std::fs::write(&script_path, format!("\u{feff}{script}")).context("无法写入更新脚本")?;

    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
            &script_path.to_string_lossy(),
        ])
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .spawn()
        .context("启动更新应用进程失败")?;

    on_progress(100, "更新包已就绪，正在自动重启完成安装…");
    Ok(())
}

fn locate_payload_dir(extract_dir: &Path) -> Option<PathBuf> {
    if extract_dir.join("sayhand.exe").is_file() {
        return Some(extract_dir.to_path_buf());
    }
    let entries = std::fs::read_dir(extract_dir).ok()?;
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() && p.join("sayhand.exe").is_file() {
            return Some(p);
        }
    }
    None
}

fn ps_quote(p: &Path) -> String {
    p.to_string_lossy().replace('\'', "''")
}

/// Generate a safe PowerShell replacement script that preserves all user configs/models/voiceprints
/// and automatically rolls back if replacing any executable fails.
fn build_apply_script(app_dir: &Path, payload_dir: &Path, staging_dir: &Path) -> String {
    let app = ps_quote(app_dir);
    let src = ps_quote(payload_dir);
    let stg = ps_quote(staging_dir);
    let bak = ps_quote(&app_dir.join(".update_backup"));
    format!(
        r#"$ErrorActionPreference = 'Stop'
$appDir = '{app}'
$srcDir = '{src}'
$stgDir = '{stg}'
$bakDir = '{bak}'

# Wait briefly for settings window to close cleanly, then stop running SayHand executables.
Start-Sleep -Milliseconds 900
foreach ($name in @('sayhand-settings', 'sayhand-app', 'sayhand')) {{
    Get-Process -Name $name -ErrorAction SilentlyContinue | ForEach-Object {{
        try {{
            if ($_.Path -and $_.Path.StartsWith($appDir, [System.StringComparison]::OrdinalIgnoreCase)) {{
                Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
            }}
        }} catch {{}}
    }}
}}
Start-Sleep -Milliseconds 800

$files = @('sayhand.exe', 'sayhand-app.exe', 'sayhand-settings.exe', 'sayhand.ico')
New-Item -ItemType Directory -Force -Path $bakDir | Out-Null
foreach ($f in $files) {{
    $cur = Join-Path $appDir $f
    if (Test-Path -LiteralPath $cur) {{
        Copy-Item -LiteralPath $cur -Destination (Join-Path $bakDir $f) -Force
    }}
}}

try {{
    foreach ($f in $files) {{
        $newFile = Join-Path $srcDir $f
        if (Test-Path -LiteralPath $newFile) {{
            Copy-Item -LiteralPath $newFile -Destination (Join-Path $appDir $f) -Force
        }}
    }}
    $newDefaults = Join-Path $srcDir 'defaults'
    if (Test-Path -LiteralPath $newDefaults) {{
        Copy-Item -LiteralPath $newDefaults -Destination $appDir -Recurse -Force
    }}
}} catch {{
    foreach ($f in $files) {{
        $oldFile = Join-Path $bakDir $f
        if (Test-Path -LiteralPath $oldFile) {{
            Copy-Item -LiteralPath $oldFile -Destination (Join-Path $appDir $f) -Force -ErrorAction SilentlyContinue
        }}
    }}
    exit 1
}}

$appExe = Join-Path $appDir 'sayhand-app.exe'
if (Test-Path -LiteralPath $appExe) {{
    Start-Process -FilePath $appExe -WorkingDirectory $appDir
}}
Start-Sleep -Milliseconds 600
Remove-Item -LiteralPath $stgDir -Recurse -Force -ErrorAction SilentlyContinue
"#
    )
}

// ---- Minimal zero-dependency FIPS-180-4 SHA-256 for release integrity checks ----

struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    len: usize,
    total: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
            buf: [0; 64],
            len: 0,
            total: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(Self::K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in self.h.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *dst = dst.wrapping_add(add);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        if self.len > 0 {
            let take = (64 - self.len).min(data.len());
            self.buf[self.len..self.len + take].copy_from_slice(&data[..take]);
            self.len += take;
            data = &data[take..];
            if self.len == 64 {
                let b = self.buf;
                self.compress(&b);
                self.len = 0;
            }
        }
        while data.len() >= 64 {
            let mut b = [0u8; 64];
            b.copy_from_slice(&data[..64]);
            self.compress(&b);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bits = self.total * 8;
        self.update(&[0x80]);
        if self.len > 56 {
            let pad = [0u8; 64];
            self.update(&pad[..64 - self.len]);
        }
        let pad = [0u8; 56];
        self.update(&pad[..56 - self.len]);
        self.update(&bits.to_be_bytes());
        let mut out = String::with_capacity(64);
        for word in self.h {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn semver_comparison_handles_v_prefix_and_prerelease() {
        assert_eq!(parse_semver("v0.2.1"), Some((0, 2, 1)));
        assert_eq!(parse_semver("1.3.0-beta.2"), Some((1, 3, 0)));
        assert!(is_newer("0.1.0", "v0.2.0"));
        assert!(is_newer("0.2.0-beta.1", "v0.2.0"));
        assert!(!is_newer("0.2.0", "v0.2.0"));
        assert!(!is_newer("0.3.0", "v0.2.9"));
        assert!(!is_newer("0.1.0", "invalid"));
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        let hash = |s: &[u8]| {
            let mut h = Sha256::new();
            h.update(s);
            h.finalize_hex()
        };
        assert_eq!(hash(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hash(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            hash(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn select_windows_asset_picks_x64_zip_and_digest() {
        let assets = vec![
            json!({"name": "SHA256SUMS.txt", "size": 120, "browser_download_url": "https://github.com/a/b/releases/download/v0.2.0/SHA256SUMS.txt"}),
            json!({"name": "sayhand-v0.2.0-source.zip", "size": 500, "browser_download_url": "https://github.com/a/b/releases/download/v0.2.0/src.zip"}),
            json!({"name": "sayhand-v0.2.0-windows-x64.zip", "size": 12345, "digest": "sha256:abcdef0123", "browser_download_url": "https://github.com/a/b/releases/download/v0.2.0/sayhand-v0.2.0-windows-x64.zip"}),
        ];
        let (name, size, url, sha) = select_windows_asset(&assets).unwrap();
        assert_eq!(name, "sayhand-v0.2.0-windows-x64.zip");
        assert_eq!(size, 12345);
        assert!(url.ends_with("windows-x64.zip"));
        assert_eq!(sha, "abcdef0123");
    }

    #[test]
    fn mirror_url_applies_only_to_github() {
        assert_eq!(
            apply_mirror("https://github.com/Elain-bit/sayhand/releases/download/v0.2.0/a.zip", "https://ghfast.top"),
            "https://ghfast.top/https://github.com/Elain-bit/sayhand/releases/download/v0.2.0/a.zip"
        );
        assert_eq!(apply_mirror("https://example.com/a.zip", "https://ghfast.top"), "https://example.com/a.zip");
        assert_eq!(apply_mirror("https://github.com/Elain-bit/sayhand/a.zip", ""), "https://github.com/Elain-bit/sayhand/a.zip");
    }
}
