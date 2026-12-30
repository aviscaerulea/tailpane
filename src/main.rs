//! サーバーを起動し、出力を専用のウィンドウに流すランチャー。

#![windows_subsystem = "windows"]

mod config;
mod latest;
mod log;
mod placement;
mod server;
mod view;
mod window;

use std::path::{Path, PathBuf};
use view::{pcwstr, wide};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::w;

/// 起動と、誤りのダイアログの表示
fn main() {
    if let Err(reason) = start() {
        unsafe {
            MessageBoxW(
                None,
                pcwstr(&wide(&reason)),
                w!("tailpane"),
                MB_OK | MB_ICONERROR,
            )
        };
        std::process::exit(1);
    }
}

/// 設定の読み込みから、ウィンドウを閉じるまで
fn start() -> Result<(), String> {
    let path = config_path()?;
    let config = config::load(&path)?;
    let id = identity(&path);
    let Some(signal) = claim(&id)? else {
        return Ok(());
    };
    let dir = path.parent().unwrap_or(&path).to_owned();
    let reload = move || config::load(&path).map(|config| config.command);
    window::run(config, dir, reload, signal, placement::path(&id))
        .map_err(|error| error.to_string())
}

/// 設定ファイルの絶対パス（引数がなければ exe と同じ場所の同じ名前の `.toml`）
fn config_path() -> Result<PathBuf, String> {
    let given = std::env::args_os().nth(1).map(PathBuf::from);
    let path = match given {
        Some(path) => path,
        None => std::env::current_exe()
            .map_err(|error| error.to_string())?
            .with_extension("toml"),
    };
    std::path::absolute(path).map_err(|error| error.to_string())
}

/// 設定ファイルごとに決まる名前
fn identity(path: &Path) -> String {
    let text = path.to_string_lossy().to_lowercase();
    let hash = text.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    format!("{stem}-{hash:016x}")
}

/// 多重起動の判定（動いているものがあれば、再起動の合図を送って `None` を返す）
fn claim(id: &str) -> Result<Option<HANDLE>, String> {
    unsafe {
        let name = wide(&format!("Local\\tailpane-{id}"));
        let signal =
            CreateEventW(None, false, false, pcwstr(&name)).map_err(|error| error.to_string())?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            SetEvent(signal).map_err(|error| error.to_string())?;
            return Ok(None);
        }
        Ok(Some(signal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_2_設定ファイルごとに名前を分ける() {
        let id = |path: &str| identity(Path::new(path));
        assert_eq!(id("D:/a/x.toml"), id("d:/A/x.toml"));
        assert_ne!(id("D:/a/x.toml"), id("D:/b/x.toml"));
        assert!(id("D:/a/x.toml").starts_with("x-"));
    }
}
