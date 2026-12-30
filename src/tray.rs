//! 通知領域（システムトレイ）のアイコン。

use std::sync::OnceLock;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NOTIFY_ICON_MESSAGE, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{HICON, RegisterWindowMessageW};
use windows::core::w;

/// 通知領域のアイコン。破棄すると消える。
pub struct Tray {
    data: NOTIFYICONDATAW,
}

impl Tray {
    /// アイコンの用意（表示するには `add` を呼ぶ）
    /// 操作があると、`hwnd` に `message` が届く（形式は `NOTIFYICON_VERSION_4`）。
    pub fn new(hwnd: HWND, message: u32, icon: HICON, title: &str) -> Self {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: message,
            hIcon: icon,
            ..Default::default()
        };
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let mut tray = Self { data };
        tray.write_title(title);
        tray
    }

    /// 通知領域への登録（戻り値は成功したか）
    /// 通知領域が作り直されたとき（`is_recreated`）にも呼ぶ。登録済みなら内容を更新する。
    pub fn add(&self) -> bool {
        (self.notify(NIM_ADD) || self.notify(NIM_MODIFY)) && self.notify(NIM_SETVERSION)
    }

    /// マウスを重ねたときに出す文字の変更
    pub fn set_title(&mut self, title: &str) {
        self.write_title(title);
        self.notify(NIM_MODIFY);
    }

    /// 長さの上限に合わせた文字の書き込み
    fn write_title(&mut self, title: &str) {
        let mut tip = [0; 128];
        for (slot, unit) in tip[..127].iter_mut().zip(title.encode_utf16()) {
            *slot = unit;
        }
        self.data.szTip = tip;
    }

    /// 通知領域への指示（戻り値は成功したか）
    fn notify(&self, message: NOTIFY_ICON_MESSAGE) -> bool {
        unsafe { Shell_NotifyIconW(message, &self.data) }.as_bool()
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.notify(NIM_DELETE);
    }
}

/// 通知領域が作り直されたことを知らせるメッセージかの判定
pub fn is_recreated(message: u32) -> bool {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    message == *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}
