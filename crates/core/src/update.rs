//! 检查更新：在 GitHub 的发布列表里找这一端有没有比自己新的版本。
//!
//! 桌面端（Mac、Windows）发 `v*` 标签，Android 发 `android-v*`，iOS 发 `ios-v*`，三套版本号互不相干。
//! main 上每次提交还会更新滚动的 `nightly` 预发布，它的说明里每端一行，记着这一端最新构建的提交
//! （见 tools/publish-nightly.sh）。正式版只和同一端更高的正式版比；nightly 版只看这一端的
//! nightly 有没有换成别的提交。
//!
//! 这里只做判断、不联网：桌面端和手机端各自用自己的网络库取 [`RELEASES_URL`]，再交给 [`check`]。

use serde::{Deserialize, Serialize};

/// GitHub 的发布列表（新的在前；正式版、手机版和 nightly 都在里面）。
pub const RELEASES_URL: &str = "https://api.github.com/repos/unsciorg/uulan/releases?per_page=40";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Desktop,
    Android,
    Ios,
}

impl Channel {
    pub fn from_name(s: &str) -> Option<Channel> {
        match s {
            "desktop" => Some(Channel::Desktop),
            "android" => Some(Channel::Android),
            "ios" => Some(Channel::Ios),
            _ => None,
        }
    }

    fn tag_prefix(self) -> &'static str {
        match self {
            Channel::Desktop => "v",
            Channel::Android => "android-v",
            Channel::Ios => "ios-v",
        }
    }

    fn nightly_marker(self) -> &'static str {
        match self {
            Channel::Desktop => "<!-- nightly:desktop -->",
            Channel::Android => "<!-- nightly:android -->",
            Channel::Ios => "<!-- nightly:ios -->",
        }
    }
}

/// 发布页上的一个下载文件（GitHub Release asset）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
}

/// 比这一端新的版本。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Update {
    /// "0.5.0"；nightly 是它的提交号 "abc1234"。
    pub version: String,
    pub nightly: bool,
    /// 发布页，「前往下载」/「发布页」打开它。
    pub url: String,
    /// 发布日期 "2026-12-08"（UTC），可能为空。
    pub date: String,
    /// 更新说明的前几条（正式版才有）。
    pub notes: Vec<String>,
    /// 发布页附带的安装包和校验文件直链。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<Asset>,
}

impl Update {
    /// 给人看的版本："0.5.0"，nightly 是「测试版 abc1234」。
    pub fn label(&self) -> String {
        if self.nightly {
            format!("测试版 {}", self.version)
        } else {
            self.version.clone()
        }
    }

    /// 按文件名找对应的直链（空链接不算）。
    pub fn asset_url(&self, name: &str) -> Option<&str> {
        self.assets
            .iter()
            .find(|a| a.name == name && !a.url.is_empty())
            .map(|a| a.url.as_str())
    }

    /// 这一版对应的 SHA-256 校验文件直链：nightly 优先用 SHA256SUMS-desktop，正式版用 SHA256SUMS。
    pub fn checksums_url(&self) -> Option<&str> {
        if self.nightly {
            self.asset_url("SHA256SUMS-desktop").or_else(|| self.asset_url("SHA256SUMS"))
        } else {
            self.asset_url("SHA256SUMS")
        }
    }
}

#[derive(Deserialize)]
struct ReleaseAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

type Semver = (u32, u32, u32);

/// "0.4.0" -> (0, 4, 0)：正好三段数字，别的（"0.5.0-beta"）不算。
fn semver(s: &str) -> Option<Semver> {
    let mut it = s.trim().split('.').map(|p| p.parse::<u32>().ok());
    let v = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(v)
}

/// 这一份的版本，照各端「关于」里的写法："0.4.0"，或 CI 的 nightly 构建 "0.4.0-nightly (abc1234)"。
fn parse_current(s: &str) -> Option<(Semver, Option<String>)> {
    let s = s.trim();
    match s.split_once("-nightly") {
        Some((base, rest)) => {
            let sha: String = rest.chars().filter(|c| c.is_ascii_hexdigit()).collect();
            Some((semver(base)?, (!sha.is_empty()).then_some(sha.to_ascii_lowercase())))
        }
        None => Some((semver(s)?, None)),
    }
}

/// nightly 说明里这一端的那行：| 桌面端 | [`7902c18`](…/commit/…) | 2026-12-18 13:17 | … <!-- nightly:desktop --> |
fn nightly_row(body: &str, channel: Channel) -> Option<&str> {
    body.lines().find(|l| l.contains(channel.nightly_marker()))
}

/// 那行的提交号。
fn nightly_sha(line: &str) -> Option<String> {
    let start = line.find("[`")? + 2;
    let len = line[start..].find('`')?;
    let sha = &line[start..start + len];
    (sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit())).then(|| sha.to_ascii_lowercase())
}

/// 那行的「更新时间」里的日期（UTC）："2026-12-18"；还没构建（"—"）时是空的。不能用发布的 published_at：
/// nightly 一直是同一个发布，每次只换文件和说明，GitHub 记的发布时间停在第一次发布那天。
fn nightly_date(line: &str) -> String {
    let is_date = |c: &&str| {
        let b = c.as_bytes();
        b.len() >= 10 && b[..10].iter().enumerate().all(|(i, &x)| if i == 4 || i == 7 { x == b'-' } else { x.is_ascii_digit() })
    };
    line.split('|').map(str::trim).find(is_date).map(|c| c[..10].to_string()).unwrap_or_default()
}

/// 更新说明里的前三条要点（"- xxx"），跳过「下载」一节里列文件名的行。
fn highlights(body: &str) -> Vec<String> {
    body.lines()
        .filter_map(|l| l.trim().strip_prefix("- "))
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('`'))
        .take(3)
        .map(String::from)
        .collect()
}

fn date(r: &Release) -> String {
    r.published_at.as_deref().map(|d| d.chars().take(10).collect()).unwrap_or_default()
}

fn release_assets(r: &Release) -> Vec<Asset> {
    r.assets
        .iter()
        .filter(|a| !a.name.is_empty() && !a.browser_download_url.is_empty())
        .map(|a| Asset { name: a.name.clone(), url: a.browser_download_url.clone() })
        .collect()
}

/// 从 `SHA256SUMS`（`sha256sum` / `shasum -a 256` 格式）中查找 `filename` 的 64 位小写 SHA-256。
pub fn parse_sha256(sums: &str, filename: &str) -> Option<String> {
    for raw in sums.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let Some(hash) = parts.next().map(str::trim) else { continue };
        let Some(rest) = parts.next().map(str::trim_start) else { continue };
        let entry = rest.strip_prefix('*').unwrap_or(rest).trim();
        let base = entry.rsplit(['/', '\\']).next().unwrap_or(entry);
        if (entry == filename || base == filename)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// 流式计算 SHA-256 并返回 64 位小写十六进制字符串（标准 FIPS 180-4，零外部依赖）。
pub fn sha256_hex(mut reader: impl std::io::Read) -> std::io::Result<String> {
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
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let compress = |h: &mut [u32; 8], block: &[u8; 64]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    };

    let mut pending = [0u8; 64];
    let mut pending_len = 0usize;
    let mut total_bytes = 0u64;
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total_bytes = total_bytes.wrapping_add(n as u64);
        let mut slice = &buf[..n];
        if pending_len > 0 {
            let take = (64 - pending_len).min(slice.len());
            pending[pending_len..pending_len + take].copy_from_slice(&slice[..take]);
            pending_len += take;
            slice = &slice[take..];
            if pending_len == 64 {
                compress(&mut h, &pending);
                pending_len = 0;
            }
        }
        while slice.len() >= 64 {
            let block: &[u8; 64] = slice[..64].try_into().unwrap();
            compress(&mut h, block);
            slice = &slice[64..];
        }
        if !slice.is_empty() {
            pending[..slice.len()].copy_from_slice(slice);
            pending_len = slice.len();
        }
    }

    let bit_len = total_bytes.wrapping_mul(8);
    pending[pending_len] = 0x80;
    pending_len += 1;
    if pending_len > 56 {
        pending[pending_len..].fill(0);
        compress(&mut h, &pending);
        pending.fill(0);
    } else {
        pending[pending_len..56].fill(0);
    }
    pending[56..64].copy_from_slice(&bit_len.to_be_bytes());
    compress(&mut h, &pending);

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    Ok(out)
}

/// `releases_json` 是 [`RELEASES_URL`] 的内容，`current` 是这一份的版本（见 parse_current）。
/// Ok(None)：已经是最新。Err：内容不是发布列表（GitHub 限流的提示、要登录的 Wi-Fi 网页……）。
pub fn check(releases_json: &str, channel: Channel, current: &str) -> Result<Option<Update>, String> {
    let releases: Vec<Release> = serde_json::from_str(releases_json).map_err(|_| {
        let head: String = releases_json.trim().chars().take(120).collect();
        format!("GitHub 的回复不是发布列表：{head}")
    })?;
    let (mine, sha) = parse_current(current).ok_or_else(|| format!("看不懂这一份的版本号「{current}」"))?;
    if let Some(sha) = sha {
        // nightly 版：这一端的 nightly 换了提交，就是有新的测试版。
        let Some(r) = releases.iter().find(|r| r.tag_name == "nightly" && !r.draft) else { return Ok(None) };
        let Some(row) = r.body.as_deref().and_then(|b| nightly_row(b, channel)) else { return Ok(None) };
        let Some(latest) = nightly_sha(row) else { return Ok(None) };
        if latest.starts_with(&sha) || sha.starts_with(&latest) {
            return Ok(None);
        }
        return Ok(Some(Update {
            version: latest[..7].to_string(),
            nightly: true,
            url: r.html_url.clone(),
            date: nightly_date(row),
            notes: Vec::new(),
            assets: release_assets(r),
        }));
    }
    let best = releases
        .iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| Some((semver(r.tag_name.strip_prefix(channel.tag_prefix())?)?, r)))
        .max_by_key(|(v, _)| *v);
    Ok(best.filter(|(v, _)| *v > mine).map(|((a, b, c), r)| Update {
        version: format!("{a}.{b}.{c}"),
        nightly: false,
        url: r.html_url.clone(),
        date: date(r),
        notes: r.body.as_deref().map(highlights).unwrap_or_default(),
        assets: release_assets(r),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool, body: &str) -> serde_json::Value {
        serde_json::json!({
            "tag_name": tag,
            "html_url": format!("https://github.com/jizizr/uulan/releases/tag/{tag}"),
            "draft": false,
            "prerelease": prerelease,
            "body": body,
            "published_at": "2026-12-07T13:53:21Z",
        })
    }

    fn nightly_body(desktop: &str, android: &str) -> String {
        format!(
            "滚动测试版\n\n| 平台 | 最新构建提交 | 更新时间 (UTC) | 文件 |\n|---|---|---|---|\n\
             | 桌面端 | [`{desktop}`](https://github.com/jizizr/uulan/commit/{desktop}aaaa) | 2026-12-08 08:37 | x <!-- nightly:desktop --> |\n\
             | Android | {android} | — | y <!-- nightly:android --> |\n\
             | iOS | 尚未构建 | — | z <!-- nightly:ios --> |\n"
        )
    }

    fn list() -> String {
        serde_json::json!([
            release("nightly", true, &nightly_body("7902c18", "[`1234567`](https://x/commit/1234567)")),
            release("v0.5.0-beta", true, ""),
            release("v0.4.0", false, "## 功能\n\n- 系统服务\n- 传文件\n\n## 下载\n\n- `uulan.pkg`：Mac\n- 隐私屏\n- 第四条"),
            release("ios-v0.1.0", false, ""),
            release("android-v0.2.0", false, "## 功能\n\n- 触控板拖拽"),
            release("android-v0.1.0", false, ""),
            release("v0.3.0", false, ""),
        ])
        .to_string()
    }

    #[test]
    fn stable_builds_see_the_newest_release_of_their_own_platform() {
        let u = check(&list(), Channel::Desktop, "0.3.0").unwrap().unwrap();
        assert_eq!(u.version, "0.4.0");
        assert!(!u.nightly);
        assert_eq!(u.url, "https://github.com/jizizr/uulan/releases/tag/v0.4.0");
        assert_eq!(u.date, "2026-12-07");
        // The download lines are skipped; three points at most.
        assert_eq!(u.notes, ["系统服务", "传文件", "隐私屏"]);
        assert_eq!(check(&list(), Channel::Desktop, "0.4.0").unwrap(), None);
        // A pre-release (v0.5.0-beta) is not offered, nor is a newer version of another platform.
        assert_eq!(check(&list(), Channel::Desktop, "0.4.1").unwrap(), None);
        let a = check(&list(), Channel::Android, "0.1.0").unwrap().unwrap();
        assert_eq!((a.version.as_str(), a.notes.as_slice()), ("0.2.0", ["触控板拖拽".to_string()].as_slice()));
        assert_eq!(check(&list(), Channel::Ios, "0.1.0").unwrap(), None);
        // Versions compare as numbers, not text.
        let many = serde_json::json!([release("v0.10.0", false, ""), release("v0.9.0", false, "")]).to_string();
        assert_eq!(check(&many, Channel::Desktop, "0.9.0").unwrap().unwrap().version, "0.10.0");
    }

    #[test]
    fn nightly_builds_follow_their_platforms_nightly_commit() {
        assert_eq!(check(&list(), Channel::Desktop, "0.4.0-nightly (7902c18)").unwrap(), None);
        let u = check(&list(), Channel::Desktop, "0.4.0-nightly (c103bfa)").unwrap().unwrap();
        assert_eq!((u.version.as_str(), u.nightly, u.label()), ("7902c18", true, "测试版 7902c18".to_string()));
        assert_eq!(u.url, "https://github.com/jizizr/uulan/releases/tag/nightly");
        // The date is the row's build time, not the release's published_at (the day nightly was first published).
        assert_eq!(u.date, "2026-12-08");
        // Each platform reads its own row; a platform not built yet has nothing to offer.
        let a = check(&list(), Channel::Android, "0.1.0-nightly (c103bfa)").unwrap().unwrap();
        assert_eq!((a.version.as_str(), a.date.as_str()), ("1234567", ""));
        assert_eq!(check(&list(), Channel::Ios, "0.1.0-nightly (c103bfa)").unwrap(), None);
        // A nightly build is not offered stable releases.
        assert_eq!(check(&list(), Channel::Desktop, "0.3.0-nightly (7902c18)").unwrap(), None);
    }

    #[test]
    fn bad_replies_and_versions_are_errors() {
        let limited = r#"{"message":"API rate limit exceeded for 1.2.3.4.","documentation_url":"x"}"#;
        assert!(check(limited, Channel::Desktop, "0.4.0").unwrap_err().contains("rate limit"));
        assert!(check("<html>登录</html>", Channel::Desktop, "0.4.0").is_err());
        assert!(check("[]", Channel::Desktop, "dev").is_err());
        assert_eq!(check("[]", Channel::Desktop, "0.4.0").unwrap(), None);
        assert_eq!(parse_current("0.4.0 (12)"), None);
        assert_eq!(semver("1.2"), None);
        assert_eq!(semver("1.2.3.4"), None);
    }

    #[test]
    fn release_assets_and_checksums_are_parsed() {
        let json = serde_json::json!([
            {
                "tag_name": "v0.5.0",
                "html_url": "https://github.com/jizizr/uulan/releases/tag/v0.5.0",
                "draft": false,
                "prerelease": false,
                "body": "",
                "published_at": "2026-12-20T00:00:00Z",
                "assets": [
                    {
                        "name": "uulan-windows-x64-setup.exe",
                        "browser_download_url": "https://github.com/jizizr/uulan/releases/download/v0.5.0/uulan-windows-x64-setup.exe"
                    },
                    {
                        "name": "SHA256SUMS",
                        "browser_download_url": "https://github.com/jizizr/uulan/releases/download/v0.5.0/SHA256SUMS"
                    }
                ]
            },
            {
                "tag_name": "nightly",
                "html_url": "https://github.com/jizizr/uulan/releases/tag/nightly",
                "draft": false,
                "prerelease": true,
                "body": nightly_body("abcdef1", "尚未构建"),
                "published_at": "2026-12-20T00:00:00Z",
                "assets": [
                    {
                        "name": "uulan-macos-arm64-nightly.pkg",
                        "browser_download_url": "https://github.com/jizizr/uulan/releases/download/nightly/uulan-macos-arm64-nightly.pkg"
                    },
                    {
                        "name": "SHA256SUMS-desktop",
                        "browser_download_url": "https://github.com/jizizr/uulan/releases/download/nightly/SHA256SUMS-desktop"
                    }
                ]
            }
        ])
        .to_string();

        let stable = check(&json, Channel::Desktop, "0.4.0").unwrap().unwrap();
        assert_eq!(
            stable.asset_url("uulan-windows-x64-setup.exe"),
            Some("https://github.com/jizizr/uulan/releases/download/v0.5.0/uulan-windows-x64-setup.exe")
        );
        assert_eq!(
            stable.checksums_url(),
            Some("https://github.com/jizizr/uulan/releases/download/v0.5.0/SHA256SUMS")
        );

        let nightly = check(&json, Channel::Desktop, "0.4.0-nightly (1111111)").unwrap().unwrap();
        assert_eq!(
            nightly.asset_url("uulan-macos-arm64-nightly.pkg"),
            Some("https://github.com/jizizr/uulan/releases/download/nightly/uulan-macos-arm64-nightly.pkg")
        );
        assert_eq!(
            nightly.checksums_url(),
            Some("https://github.com/jizizr/uulan/releases/download/nightly/SHA256SUMS-desktop")
        );

        let sums = "\
# comment
single-word-header
0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef  uulan-macos-arm64.pkg
fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210 *dist/uulan-windows-x64-setup.exe
badhash  uulan-broken.exe
";
        assert_eq!(
            parse_sha256(sums, "uulan-macos-arm64.pkg").as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            parse_sha256(sums, "uulan-windows-x64-setup.exe").as_deref(),
            Some("fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210")
        );
        assert_eq!(parse_sha256(sums, "uulan-broken.exe"), None);
        assert_eq!(parse_sha256(sums, "missing.pkg"), None);
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(std::io::Cursor::new(b"")).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(std::io::Cursor::new(b"abc")).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(std::io::Cursor::new(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")).unwrap(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // 超过 16 KiB 缓冲的流式哈希（1_000_000 个 'a'，NIST 标准向量）
        let million_a = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_hex(std::io::Cursor::new(&million_a)).unwrap(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }
}
