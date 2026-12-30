//! 過去の行を見ている間だけ出す「最新」ボタン。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateFontIndirectW, DeleteObject, HFONT};
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Result, w};

const SIZE: (i32, i32) = (88, 30);
const BOTTOM_GAP: i32 = 12;

/// 「最新」ボタン
pub struct LatestButton {
    pub hwnd: HWND,
    font: HFONT,
    dpi: u32,
    visible: bool,
}

impl LatestButton {
    /// 隠した状態での作成
    /// ユーザーがボタンを押すと、`parent` に `WM_COMMAND` が届く。
    pub fn new(parent: HWND) -> Result<Self> {
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                w!("最新"),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                None,
                None,
            )?
        };
        unsafe { SetWindowTheme(hwnd, w!("DarkMode_Explorer"), None)? };
        Ok(Self {
            hwnd,
            font: HFONT::default(),
            dpi: 0,
            visible: false,
        })
    }

    /// 親の大きさに合わせた、下端の中央への配置
    pub fn place(&mut self, width: i32, height: i32) {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi != self.dpi {
            self.dpi = dpi;
            self.set_font();
        }
        let scale = |size: i32| size * dpi as i32 / USER_DEFAULT_SCREEN_DPI as i32;
        let (button_width, button_height) = (scale(SIZE.0), scale(SIZE.1));
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOP),
                (width - button_width) / 2,
                height - button_height - scale(BOTTOM_GAP),
                button_width,
                button_height,
                SWP_NOACTIVATE,
            )
        };
    }

    /// 表示の切り替え
    pub fn show(&mut self, visible: bool) {
        if self.visible != visible {
            self.visible = visible;
            let _ = unsafe { ShowWindow(self.hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    /// 今の拡大率に合う、Windows 標準の文字の設定
    fn set_font(&mut self) {
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        unsafe {
            let _ = SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some((&raw mut metrics).cast()),
                0,
                self.dpi,
            );
            let old =
                std::mem::replace(&mut self.font, CreateFontIndirectW(&metrics.lfMessageFont));
            SendMessageW(
                self.hwnd,
                WM_SETFONT,
                Some(WPARAM(self.font.0 as usize)),
                Some(LPARAM(1)),
            );
            let _ = DeleteObject(old.into());
        }
    }
}
