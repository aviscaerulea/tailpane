//! 設定ファイルの読み込み。

use crate::log::Color;
use regex_lite::Regex;
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use std::path::Path;

/// 設定ファイル全体
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub command: Command,
    #[serde(default)]
    pub window: Window,
    #[serde(default)]
    pub log: Log,
}

/// 実行するコマンド
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub start: String,
    #[serde(default)]
    pub start_direct: bool,
    #[serde(default)]
    pub before: String,
    #[serde(default)]
    pub alongside: String,
    #[serde(default)]
    pub stop: String,
    #[serde(default = "default_stop_timeout_sec")]
    pub stop_timeout_sec: u64,
}

/// ウィンドウの見せ方
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Window {
    pub title: String,
    pub show: Show,
    pub tray: bool,
}

/// 起動時のウィンドウの出し方
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Show {
    Inactive,
    Normal,
    Minimized,
}

/// ログの表示
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    pub font: String,
    pub font_size: f32,
    pub line_spacing: f32,
    pub max_lines: usize,
    #[serde(deserialize_with = "read_pattern")]
    pub bold_pattern: Option<Regex>,
    #[serde(deserialize_with = "read_color")]
    pub bold_color: Option<Color>,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            title: "tailpane".into(),
            show: Show::Inactive,
            tray: true,
        }
    }
}

impl Default for Log {
    fn default() -> Self {
        Self {
            font: "BIZ UDゴシック".into(),
            font_size: 11.0,
            line_spacing: 1.1,
            max_lines: 500,
            bold_pattern: None,
            bold_color: None,
        }
    }
}

/// 正規表現の読み取り（空なら指定なし）
fn read_pattern<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Regex>, D::Error> {
    let pattern = String::deserialize(deserializer)?;
    if pattern.is_empty() {
        return Ok(None);
    }
    Regex::new(&pattern).map(Some).map_err(D::Error::custom)
}

/// `#RRGGBB` の色の読み取り（空なら指定なし）
fn read_color<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Color>, D::Error> {
    let text = String::deserialize(deserializer)?;
    if text.is_empty() {
        return Ok(None);
    }
    text.strip_prefix('#')
        .filter(|digits| digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|digits| u32::from_str_radix(digits, 16).ok())
        .map(|value| {
            let [_, red, green, blue] = value.to_be_bytes();
            Some(Color(red, green, blue))
        })
        .ok_or_else(|| D::Error::custom(format!("色は \"#ffd75f\" の形で書く：{text}")))
}

/// 停止を待つ秒数の既定値
fn default_stop_timeout_sec() -> u64 {
    30
}

/// 設定ファイルの読み込み
/// `path` を読み、同じ場所に `<名前>.local.toml` があれば、その値で上書きする。
/// 読めないとき、値が誤っているとき、`path` がネットワーク上にあるときは、原因のパスと理由を返す。
pub fn load(path: &Path) -> Result<Config, String> {
    let describe =
        |path: &Path, reason: String| format!("{}\n\n{}", path.display(), reason.trim_end());
    if path.to_string_lossy().starts_with(r"\\") {
        let reason = "ネットワーク上の設定ファイルは使えない。C: などのドライブに置く必要がある";
        return Err(describe(path, reason.into()));
    }
    let mut table = read(path).map_err(|reason| describe(path, reason))?;
    let local = path.with_extension("local.toml");
    let mut sources = path.to_owned();
    if local.exists() {
        merge(
            &mut table,
            read(&local).map_err(|reason| describe(&local, reason))?,
        );
        sources = format!("{}\n{}", path.display(), local.display()).into();
    }
    let mut config: Config = table
        .try_into()
        .map_err(|e: toml::de::Error| describe(&sources, e.to_string()))?;
    for command in [
        &mut config.command.start,
        &mut config.command.before,
        &mut config.command.alongside,
        &mut config.command.stop,
    ] {
        *command = join_lines(command);
    }
    validate(&config).map_err(|reason| describe(&sources, reason.into()))?;
    Ok(config)
}

/// 1 ファイル分の表の読み込み
fn read(path: &Path) -> Result<toml::Table, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    text.parse().map_err(|e: toml::de::Error| e.to_string())
}

/// 表の部分的な上書き
fn merge(base: &mut toml::Table, over: toml::Table) {
    for (key, value) in over {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(base)), toml::Value::Table(over)) => merge(base, over),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

/// 複数行で書いたコマンドの 1 行への連結
fn join_lines(command: &str) -> String {
    command
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// 値の範囲の検査
fn validate(config: &Config) -> Result<(), &'static str> {
    if config.command.start.is_empty() {
        return Err("[command] start にコマンドを書く必要がある");
    }
    if !(1..=10_000).contains(&config.log.max_lines) {
        return Err("[log] max_lines は 1〜10000 にする必要がある");
    }
    if !(4.0..=72.0).contains(&config.log.font_size) {
        return Err("[log] font_size は 4〜72 にする必要がある");
    }
    if !(1.0..=3.0).contains(&config.log.line_spacing) {
        return Err("[log] line_spacing は 1.0〜3.0 にする必要がある");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 試験の間だけ使うフォルダー
    struct Dir(PathBuf);

    impl Dir {
        /// 作成
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("tailpane-test-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        /// ファイルの書き込み
        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cfg_1_省略した項目は既定値になる() {
        let dir = Dir::new("defaults");
        let config = load(&dir.write("a.toml", "[command]\nstart = 'server'\n")).unwrap();
        assert_eq!(config.command.start, "server");
        assert!(!config.command.start_direct);
        assert_eq!(config.command.before, "");
        assert_eq!(config.command.alongside, "");
        assert_eq!(config.command.stop, "");
        assert_eq!(config.command.stop_timeout_sec, 30);
        assert_eq!(config.window.title, "tailpane");
        assert!(config.window.tray);
        assert_eq!(config.window.show, Show::Inactive);
        assert_eq!(config.log.font, "BIZ UDゴシック");
        assert_eq!(config.log.font_size, 11.0);
        assert_eq!(config.log.line_spacing, 1.1);
        assert_eq!(config.log.max_lines, 500);
        assert!(config.log.bold_pattern.is_none());
        assert!(config.log.bold_color.is_none());
    }

    #[test]
    fn cfg_2_コマンドの改行は空白として扱う() {
        let dir = Dir::new("multiline");
        let path = dir.write(
            "a.toml",
            "[command]\nstart = '''\nrun --name x\n  -p 1:2\n  image'''\n",
        );
        assert_eq!(
            load(&path).unwrap().command.start,
            "run --name x -p 1:2 image"
        );
        let path = dir.write(
            "b.toml",
            "[command]\nstart = '''\nrun  \n\n  \n  image'''\n",
        );
        assert_eq!(load(&path).unwrap().command.start, "run image");
    }

    #[test]
    fn cfg_6_ネットワーク上の設定ファイルを断る() {
        let dir = Dir::new("network");
        let path = dir.write("a.toml", "[command]\nstart = 'server'\n");
        let path = format!(r"\\?\{}", path.display());
        let reason = load(Path::new(&path)).unwrap_err();
        assert!(
            reason.contains(&path) && reason.contains("ドライブ"),
            "{reason}"
        );
    }

    #[test]
    fn cfg_3_local_の値で部分的に上書きする() {
        let dir = Dir::new("local");
        let path = dir.write(
            "a.toml",
            "[command]\nstart = 'server'\n[log]\nmax_lines = 5\nfont = 'A'\n",
        );
        dir.write("a.local.toml", "[log]\nmax_lines = 9\n");
        let config = load(&path).unwrap();
        assert_eq!((config.log.max_lines, config.log.font.as_str()), (9, "A"));
    }

    #[test]
    fn out_17_太字にするパターンを読み空なら使わない() {
        let dir = Dir::new("pattern");
        let text = "[command]\nstart = 'x'\n[log]\nbold_pattern = '^TTS:'\n";
        let path = dir.write("a.toml", text);
        let pattern = load(&path).unwrap().log.bold_pattern.unwrap();
        assert!(pattern.is_match("TTS: x") && !pattern.is_match("x TTS:"));
        dir.write("a.local.toml", "[log]\nbold_pattern = ''\n");
        assert!(load(&path).unwrap().log.bold_pattern.is_none());
    }

    #[test]
    fn out_18_太字にする行の色を読み空なら使わない() {
        let dir = Dir::new("color");
        let text = "[command]\nstart = 'x'\n[log]\nbold_color = '#FFd75f'\n";
        let path = dir.write("a.toml", text);
        assert_eq!(
            load(&path).unwrap().log.bold_color,
            Some(Color(255, 215, 95))
        );
        dir.write("a.local.toml", "[log]\nbold_color = ''\n");
        assert!(load(&path).unwrap().log.bold_color.is_none());
    }

    #[test]
    fn cfg_4_読めないときはパスと理由を返す() {
        let error = load(Path::new("C:/no-such-dir/x.toml")).unwrap_err();
        assert!(error.contains("C:/no-such-dir/x.toml"), "{error}");
        assert!(error.lines().count() >= 2, "{error}");
    }

    #[test]
    fn cfg_5_誤った値はパスと理由を返す() {
        let dir = Dir::new("invalid");
        for (name, text) in [
            ("syntax.toml", "[command"),
            ("typo.toml", "[command]\nstart = 'x'\nstpo = 'y'\n"),
            ("missing.toml", "[command]\nstop = 'x'\n"),
            ("empty.toml", "[command]\nstart = ' '\n"),
            (
                "lines.toml",
                "[command]\nstart = 'x'\n[log]\nmax_lines = 0\n",
            ),
            (
                "many.toml",
                "[command]\nstart = 'x'\n[log]\nmax_lines = 10001\n",
            ),
            (
                "pattern.toml",
                "[command]\nstart = 'x'\n[log]\nbold_pattern = '('\n",
            ),
            (
                "color.toml",
                "[command]\nstart = 'x'\n[log]\nbold_color = 'yellow'\n",
            ),
            (
                "sign.toml",
                "[command]\nstart = 'x'\n[log]\nbold_color = '#+12345'\n",
            ),
            (
                "size.toml",
                "[command]\nstart = 'x'\n[log]\nfont_size = 0\n",
            ),
            (
                "spacing.toml",
                "[command]\nstart = 'x'\n[log]\nline_spacing = 0.5\n",
            ),
        ] {
            let error = load(&dir.write(name, text)).unwrap_err();
            assert!(error.contains(name), "{name}: {error}");
        }
        let most = "[command]\nstart = 'x'\n[log]\nmax_lines = 10000\n";
        assert!(load(&dir.write("most.toml", most)).is_ok());
        let path = dir.write("base.toml", "[command]\nstart = 'x'\n");
        dir.write("base.local.toml", "[log]\nfont_size = 100\n");
        assert!(load(&path).unwrap_err().contains("base.local.toml"));
    }
}
