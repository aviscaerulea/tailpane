//! ログを表示する読み取り専用の部品。

use crate::config;
use crate::log::{Changes, Color, Line, Style};
use std::collections::VecDeque;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINTL, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ANSI_CHARSET, DEFAULT_CHARSET, EnumFontFamiliesExW, FONT_CHARSET, GetDC, LOGFONTW, ReleaseDC,
    TEXTMETRICW,
};
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::Win32::UI::Controls::RichEdit::*;
use windows::Win32::UI::Controls::{
    EM_CHARFROMPOS, EM_GETFIRSTVISIBLELINE, EM_GETLINECOUNT, EM_LINESCROLL, EM_POSFROMCHAR,
    EM_SETMARGINS, EM_SETREADONLY, SetWindowTheme,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BSTR, Interface, PCWSTR, Result, w};

/// 背景色
pub const BACKGROUND: COLORREF = rgb(Color(12, 12, 12));
const FOREGROUND: COLORREF = rgb(Color(204, 204, 204));
const FALLBACK_FONT: &str = "BIZ UDゴシック";
const WHEEL_PAGESCROLL: u32 = u32::MAX;
const TWIPS_PER_POINT: f32 = 20.0;
const LINE_SPACING_UNIT: f32 = 20.0;
const LINE_SPACING_MULTIPLE: u8 = 5;
const MARGIN: u32 = 8;
const FONT_SWITCHING: isize = (IMF_AUTOFONT | IMF_DUALFONT | IMF_AUTOFONTSIZEADJUST) as isize;

/// ログの表示部品
pub struct View {
    pub hwnd: HWND,
    document: ITextDocument,
    lengths: VecDeque<i32>,
    completed: i32,
    tail: Line,
    max_lines: usize,
    pinned: bool,
    wheel: i32,
}

impl View {
    /// 表示部品の作成
    /// 指定したフォントがなければ別のフォントを使い、使えなかった名前を 2 つ目の値で返す。
    pub fn new(parent: HWND, settings: &config::Log) -> Result<(Self, Option<String>)> {
        unsafe {
            LoadLibraryW(w!("msftedit.dll"))?;
            let style = WS_CHILD
                | WS_VISIBLE
                | WS_CLIPSIBLINGS
                | WS_VSCROLL
                | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                MSFTEDIT_CLASS,
                None,
                style,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                None,
                None,
            )?;
            SetWindowTheme(hwnd, w!("DarkMode_Explorer"), None)?;
            let mut ole: Option<IRichEditOle> = None;
            send(hwnd, EM_GETOLEINTERFACE, 0, &raw mut ole as isize);
            let document = ole.expect("msftedit は必ず返す").cast()?;

            let found = font_charset(hwnd, &settings.font);
            let missing = found.is_none().then(|| settings.font.clone());
            let (font, charset) = match found {
                Some(charset) => (settings.font.as_str(), charset),
                None => (FALLBACK_FONT, ANSI_CHARSET),
            };
            let options = send(hwnd, EM_GETLANGOPTIONS, 0, 0) & !FONT_SWITCHING;
            send(hwnd, EM_SETLANGOPTIONS, 0, options);
            set_format(hwnd, font, charset, settings);
            send(hwnd, EM_SETBKGNDCOLOR, 0, BACKGROUND.0 as isize);
            send(hwnd, EM_EXLIMITTEXT, 0, i32::MAX as isize);
            send(hwnd, EM_SETUNDOLIMIT, 0, 0);

            let view = Self {
                hwnd,
                document,
                lengths: VecDeque::new(),
                completed: 0,
                tail: Line::default(),
                max_lines: settings.max_lines,
                pinned: false,
                wheel: 0,
            };
            Ok((view, missing))
        }
    }

    /// 変更の反映
    /// 末尾を表示していれば新しい末尾へ進み、さかのぼっていれば同じ行を見せ続ける。
    pub fn apply(&mut self, changes: Changes) -> Result<()> {
        let following = self.at_bottom();
        if changes.lines.is_empty() && changes.tail == self.tail {
            if std::mem::take(&mut self.pinned) {
                self.scroll_to_bottom();
            }
            return Ok(());
        }
        self.pinned = false;
        let origin = POINTL::default();
        let top = send(self.hwnd, EM_CHARFROMPOS, 0, &raw const origin as isize) as i32;

        send(self.hwnd, EM_SETREADONLY, 0, 0);
        unsafe { self.document.Freeze()? };
        let edited = self.edit(changes);
        unsafe { self.document.Unfreeze()? };
        let removed = edited.and_then(|()| self.trim());
        send(self.hwnd, EM_SETREADONLY, 1, 0);
        if following {
            self.scroll_to_bottom();
        } else {
            self.scroll_to(top - removed.as_ref().unwrap_or(&0));
        }
        removed.map(|_| ())
    }

    /// 大きさの変更
    /// 末尾を表示していれば、次の `apply` で末尾へ戻す。
    /// 高さが 0 なら、表示位置を保つために何も変えない。
    pub fn resize(&mut self, width: i32, height: i32) {
        if height == 0 {
            return;
        }
        self.pinned = self.at_bottom();
        let _ = unsafe { MoveWindow(self.hwnd, 0, 0, width, height, true) };
    }

    /// ホイールの回転の反映（戻り値は、標準の動きに任せるなら `false`）
    /// 標準の動きは 1 目盛りごとに約 0.2 秒のアニメーションを挟むので、行数の設定なら直接動かす。
    pub fn scroll_by_wheel(&mut self, delta: i32) -> bool {
        let mut lines = 0u32;
        let found = unsafe {
            SystemParametersInfoW(
                SPI_GETWHEELSCROLLLINES,
                0,
                Some((&raw mut lines).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        if found.is_err() || lines == WHEEL_PAGESCROLL {
            return false;
        }
        self.wheel += delta * lines as i32;
        let moved = self.wheel / WHEEL_DELTA as i32;
        self.wheel %= WHEEL_DELTA as i32;
        send(self.hwnd, EM_LINESCROLL, 0, -moved as isize);
        true
    }

    /// 表示位置を保った、キー入力の受け取りの開始
    /// 標準の動きは、カーソルのある行（操作するまでは先頭）まで表示を戻す。
    pub fn focus(&self) {
        let first = send(self.hwnd, EM_GETFIRSTVISIBLELINE, 0, 0);
        let _ = unsafe { SetFocus(Some(self.hwnd)) };
        let moved = send(self.hwnd, EM_GETFIRSTVISIBLELINE, 0, 0);
        send(self.hwnd, EM_LINESCROLL, 0, first - moved);
    }

    /// 末尾への移動
    pub fn scroll_to_bottom(&self) {
        send(self.hwnd, EM_GETLINECOUNT, 0, 0);
        send(self.hwnd, WM_VSCROLL, SB_BOTTOM.0 as usize, 0);
    }

    /// 本文の末尾の書き換え
    fn edit(&mut self, changes: Changes) -> Result<()> {
        let start = self.completed;
        let mut text = String::new();
        let mut spans = Vec::new();
        for line in &changes.lines {
            text.push_str(&line.text);
            text.push('\r');
            let length = spans_length(line) + 1;
            self.lengths.push_back(length);
            self.completed += length;
            spans.extend(&line.spans);
            spans.push(LINE_BREAK);
        }
        text.push_str(&changes.tail.text);
        spans.extend(&changes.tail.spans);

        unsafe {
            let range = self
                .document
                .Range(start, start + spans_length(&self.tail))?;
            range.SetText(&BSTR::from(text))?;
            let font = range.GetFont()?;
            font.SetForeColor(FOREGROUND.0 as i32)?;
            font.SetBold(0)?;
            let mut position = start;
            for span in spans {
                let end = position + span.len as i32;
                if span.style != Style::default() {
                    range.SetRange(position, end)?;
                    let font = range.GetFont()?;
                    if let Some(color) = span.style.color {
                        font.SetForeColor(rgb(color).0 as i32)?;
                    }
                    if span.style.bold {
                        font.SetBold(-1)?;
                    }
                }
                position = end;
            }
        }
        self.tail = changes.tail;
        Ok(())
    }

    /// 上限を超えた古い行の削除（戻り値は消した文字数）
    fn trim(&mut self) -> Result<i32> {
        let excess = self.lengths.len().saturating_sub(self.max_lines);
        let removed: i32 = self.lengths.drain(..excess).sum();
        if removed > 0 {
            unsafe { self.document.Range(0, removed)?.SetText(&BSTR::new())? };
            self.completed -= removed;
        }
        Ok(removed)
    }

    /// 末尾を表示しているかの判定
    /// まだ大きさがなければ、表示しているとみなす。
    pub fn at_bottom(&self) -> bool {
        if self.pinned {
            return true;
        }
        let mut last = POINTL::default();
        let end = self.completed + spans_length(&self.tail);
        send(
            self.hwnd,
            EM_POSFROMCHAR,
            &raw mut last as usize,
            end as isize,
        );
        let mut area = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut area) };
        area.bottom == 0 || last.y < area.bottom
    }

    /// 指定した文字のある行を先頭に見せるスクロール
    fn scroll_to(&self, position: i32) {
        let line = send(self.hwnd, EM_EXLINEFROMCHAR, 0, position.max(0) as isize);
        let first = send(self.hwnd, EM_GETFIRSTVISIBLELINE, 0, 0);
        send(self.hwnd, EM_LINESCROLL, 0, line - first);
    }
}

const LINE_BREAK: &crate::log::Span = &crate::log::Span {
    len: 1,
    style: Style {
        color: None,
        bold: false,
    },
};

/// 行の長さ（UTF-16 の単位）
fn spans_length(line: &Line) -> i32 {
    line.spans.iter().map(|span| span.len as i32).sum()
}

/// 文字と行の書式の設定
fn set_format(hwnd: HWND, font: &str, charset: FONT_CHARSET, settings: &config::Log) {
    let mut chars = CHARFORMAT2W::default();
    chars.Base.cbSize = size_of::<CHARFORMAT2W>() as u32;
    chars.Base.dwMask = CFM_FACE | CFM_CHARSET | CFM_SIZE | CFM_COLOR;
    chars.Base.yHeight = (settings.font_size * TWIPS_PER_POINT) as i32;
    chars.Base.crTextColor = FOREGROUND;
    chars.Base.bCharSet = charset;
    copy_name(font, &mut chars.Base.szFaceName);
    send(
        hwnd,
        EM_SETCHARFORMAT,
        SCF_ALL as usize,
        &raw const chars as isize,
    );
    send(
        hwnd,
        EM_SETCHARFORMAT,
        SCF_DEFAULT as usize,
        &raw const chars as isize,
    );

    let mut paragraph = PARAFORMAT2::default();
    paragraph.Base.cbSize = size_of::<PARAFORMAT2>() as u32;
    paragraph.Base.dwMask = PFM_LINESPACING;
    paragraph.dyLineSpacing = (settings.line_spacing * LINE_SPACING_UNIT) as i32;
    paragraph.bLineSpacingRule = LINE_SPACING_MULTIPLE;
    send(hwnd, EM_SETPARAFORMAT, 0, &raw const paragraph as isize);

    let margin = MARGIN * unsafe { GetDpiForWindow(hwnd) } / USER_DEFAULT_SCREEN_DPI;
    let margins = (margin | margin << 16) as isize;
    send(
        hwnd,
        EM_SETMARGINS,
        (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize,
        margins,
    );
}

/// フォントの文字セットの検索（欧文を優先し、この PC にフォントがなければ `None`）
fn font_charset(hwnd: HWND, name: &str) -> Option<FONT_CHARSET> {
    if name.is_empty() {
        return None;
    }
    unsafe extern "system" fn found(
        font: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        result: LPARAM,
    ) -> i32 {
        let charset = unsafe { (*font).lfCharSet };
        unsafe { *(result.0 as *mut Option<FONT_CHARSET>) = Some(charset) };
        i32::from(charset != ANSI_CHARSET)
    }
    let mut font = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    copy_name(name, &mut font.lfFaceName);
    let mut charset = None::<FONT_CHARSET>;
    unsafe {
        let context = GetDC(Some(hwnd));
        EnumFontFamiliesExW(
            context,
            &font,
            Some(found),
            LPARAM(&raw mut charset as isize),
            0,
        );
        ReleaseDC(Some(hwnd), context);
    }
    charset
}

/// 名前を固定長の欄へ書き込む処理（終端の 0 を残す）
fn copy_name(name: &str, field: &mut [u16; 32]) {
    for (to, from) in field[..31].iter_mut().zip(name.encode_utf16()) {
        *to = from;
    }
}

/// Windows の形式の色
const fn rgb(Color(r, g, b): Color) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

/// 応答を待つメッセージの送信
fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    unsafe { SendMessageW(hwnd, message, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

/// 終端の 0 を付けた UTF-16 の文字列
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// `wide` の結果を Win32 API へ渡す形
pub fn pcwstr(text: &[u16]) -> PCWSTR {
    PCWSTR(text.as_ptr())
}
