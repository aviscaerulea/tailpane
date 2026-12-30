//! サーバーを起動し、出力を専用のウィンドウに流すランチャー。

#![windows_subsystem = "windows"]

mod config;
mod latest;
mod log;
mod placement;
mod server;
mod tray;
mod view;
mod window;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use view::{pcwstr, wide};
use window::Signals;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, OpenEventW, ResetEvent, SYNCHRONIZATION_SYNCHRONIZE,
    SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::w;

/// 引数に応じた起動か終了の指示と、誤りの表示
fn main() {
    let mut args = std::env::args_os().skip(1).peekable();
    let quitting = args.next_if(|arg| arg == "--quit").is_some();
    let path = config_path(args.next());
    let (result, report): (_, fn(&str)) = if quitting {
        (path.and_then(|path| quit(&path)), print_error)
    } else {
        (path.and_then(start), show_error)
    };
    if let Err(reason) = result {
        report(&reason);
        std::process::exit(1);
    }
}

/// 誤りのダイアログの表示
fn show_error(reason: &str) {
    unsafe {
        MessageBoxW(
            None,
            pcwstr(&wide(reason)),
            w!("tailpane"),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// 呼び出し元のコンソールに出す誤りの表示
fn print_error(reason: &str) {
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    let _ = writeln!(std::io::stderr(), "{reason}");
}

/// 設定の読み込みから、終了まで
fn start(path: PathBuf) -> Result<(), String> {
    let config = config::load(&path)?;
    let id = identity(&path);
    let Some(signals) = claim(&id)? else {
        return Ok(());
    };
    let dir = path.parent().unwrap_or(&path).to_owned();
    let reload = move || config::load(&path).map(|config| config.command);
    window::run(config, dir, reload, signals, placement::path(&id))
        .map_err(|error| error.to_string())
}

/// 同じ設定ファイルで動いている tailpane の終了の指示と、終わるまでの待機
fn quit(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("設定ファイルがない：{}", path.display()));
    }
    let id = identity(path);
    let Some(quit) = open_signal(&quit_signal_name(&id))? else {
        return Ok(());
    };
    let (accepted, _) = create_signal(&accepted_signal_name(&id), true)?;
    if ask(&id, quit, accepted)? {
        Ok(())
    } else {
        Err("停止の間に起動か再起動を求められたため、tailpane は動き続けている".into())
    }
}

/// 動いている tailpane への合図と、その終了か再起動の受け付けの待機（終了したら `true`）
fn ask(id: &str, signal: HANDLE, accepted: HANDLE) -> Result<bool, String> {
    unsafe {
        ResetEvent(accepted)
            .and(SetEvent(signal))
            .and(CloseHandle(signal))
    }
    .map_err(|error| error.to_string())?;
    while let Some(quit) = open_signal(&quit_signal_name(id))? {
        let _ = unsafe { CloseHandle(quit) };
        if unsafe { WaitForSingleObject(accepted, 100) } == WAIT_OBJECT_0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// 設定ファイルの絶対パス（指定がなければ exe と同じ場所の同じ名前の `.toml`）
fn config_path(given: Option<OsString>) -> Result<PathBuf, String> {
    let path = match given {
        Some(path) => path.into(),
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
    let stem = Path::new(&text)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    format!("{stem}-{hash:016x}")
}

/// 終了の合図の名前
fn quit_signal_name(id: &str) -> String {
    format!("Local\\tailpane-{id}-quit")
}

/// 再起動を受け付けたことを示す合図の名前
fn accepted_signal_name(id: &str) -> String {
    format!("Local\\tailpane-{id}-accepted")
}

/// 多重起動の判定（動いているものが再起動を受け付ければ `None`、受け付けずに終われば引き継ぐ）
fn claim(id: &str) -> Result<Option<Signals>, String> {
    loop {
        let accepted = open_signal(&accepted_signal_name(id))?;
        let (restart, running) = create_signal(&format!("Local\\tailpane-{id}"), false)?;
        if !running {
            let (accepted, _) = create_signal(&accepted_signal_name(id), true)?;
            unsafe { SetEvent(accepted) }.map_err(|error| error.to_string())?;
            let (quit, _) = create_signal(&quit_signal_name(id), false)?;
            return Ok(Some(Signals {
                restart,
                accepted,
                quit,
            }));
        }
        let Some(accepted) = accepted else {
            unsafe { SetEvent(restart) }.map_err(|error| error.to_string())?;
            return Ok(None);
        };
        if !ask(id, restart, accepted)? {
            return Ok(None);
        }
        let _ = unsafe { CloseHandle(accepted) };
    }
}

/// 名前の付いた合図の作成（既にあれば、それを開いて `true` を添える）
fn create_signal(name: &str, manual_reset: bool) -> Result<(HANDLE, bool), String> {
    let name = wide(name);
    let signal = unsafe { CreateEventW(None, manual_reset, false, pcwstr(&name)) };
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    signal
        .map(|signal| (signal, existed))
        .map_err(|error| error.to_string())
}

/// 名前の付いた合図の検索
fn open_signal(name: &str) -> Result<Option<HANDLE>, String> {
    let access = EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE;
    match unsafe { OpenEventW(access, false, pcwstr(&wide(name))) } {
        Ok(signal) => Ok(Some(signal)),
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_2_設定ファイルごとに名前を分ける() {
        let id = |path: &str| identity(Path::new(path));
        assert_eq!(id("D:/a/x.toml"), id("d:/A/x.toml"));
        assert_eq!(id("D:/a/X.toml"), id("D:/a/x.toml"));
        assert_ne!(id("D:/a/x.toml"), id("D:/b/x.toml"));
        assert!(id("D:/a/x.toml").starts_with("x-"));
    }
}
