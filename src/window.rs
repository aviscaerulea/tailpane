//! メインウィンドウと、画面側の処理の流れ。

use crate::config::{Command, Config, Show};
use crate::latest::LatestButton;
use crate::log::{Line, Log, Style};
use crate::placement::{self, Placement};
use crate::server::{self, Event, State};
use crate::view::{BACKGROUND, View, pcwstr, wide};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{
    HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{ClientToScreen, CreateSolidBrush};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_CONTROL;
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
use windows::Win32::UI::Controls::RichEdit::CHARRANGE;
use windows::Win32::UI::Controls::RichEdit::EM_EXSETSEL;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetFocus, SetFocus, VK_F5};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

const ICON: PCWSTR = PCWSTR(1 as _);

const WM_LOG: u32 = WM_APP;
const WM_STATE: u32 = WM_APP + 1;
const WM_DONE: u32 = WM_APP + 2;
const WM_RESTART: u32 = WM_APP + 3;

const FLUSH_TIMER: usize = 1;
const FLUSH_INTERVAL_MS: u32 = 100;

const MENU_COPY: usize = 1;
const MENU_SELECT_ALL: usize = 2;
const MENU_BOTTOM: usize = 3;
const MENU_RESTART: usize = 4;

const DEFAULT_SIZE: (i32, i32) = (960, 540);

/// 開いているウィンドウの状態
struct App {
    view: View,
    latest: LatestButton,
    log: Arc<Log>,
    waiting: Arc<AtomicBool>,
    sender: Sender<Event>,
    supervisor: Option<JoinHandle<()>>,
    title: String,
    placement_path: PathBuf,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// スレッドをまたいで渡せる、メッセージの送り先
#[derive(Clone, Copy)]
struct Target(isize);

impl Target {
    /// メッセージの送信
    fn post(self, message: u32, wparam: usize) {
        let _ =
            unsafe { PostMessageW(Some(HWND(self.0 as _)), message, WPARAM(wparam), LPARAM(0)) };
    }
}

/// ウィンドウを開き、閉じるまでサーバーを動かす処理
/// `restart_signal` が立つたびにサーバーを再起動する。
pub fn run(
    config: Config,
    dir: PathBuf,
    reload: impl Fn() -> std::result::Result<Command, String> + Send + 'static,
    restart_signal: HANDLE,
    placement_path: PathBuf,
) -> Result<()> {
    let saved = placement::load(&placement_path);
    let hwnd = create(&config.window.title, saved)?;
    let target = Target(hwnd.0 as isize);
    let (view, missing_font) = View::new(hwnd, &config.log)?;

    let latest = LatestButton::new(hwnd)?;

    let waiting = Arc::new(AtomicBool::new(false));
    let notified = waiting.clone();
    let log = Arc::new(Log::new(
        config.log.max_lines,
        config.log.bold_pattern.clone(),
        move || {
            if !notified.swap(true, Ordering::AcqRel) {
                target.post(WM_LOG, 0);
            }
        },
    ));
    if let Some(font) = missing_font {
        let text = format!("フォント「{font}」がないため、BIZ UDゴシックで表示する");
        log.push(Line::plain(&text, Style::default()));
    }

    let (sender, receiver) = channel();
    let events = (sender.clone(), receiver);
    let shared_log = log.clone();
    let supervisor = std::thread::spawn(move || {
        let on_state = move |state| target.post(WM_STATE, state as usize);
        server::run(config.command, dir, shared_log, reload, events, on_state);
        target.post(WM_DONE, 0);
    });

    let title = config.window.title;
    let supervisor = Some(supervisor);
    let app = App {
        view,
        latest,
        log,
        waiting,
        sender,
        supervisor,
        title,
        placement_path,
    };
    APP.set(Some(app));
    show(hwnd, config.window.show, saved);

    let signal = restart_signal.0 as isize;
    std::thread::spawn(move || {
        while unsafe { WaitForSingleObject(HANDLE(signal as _), INFINITE) } == WAIT_OBJECT_0 {
            target.post(WM_RESTART, 0);
        }
    });

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        if message.message == WM_KEYDOWN && message.wParam.0 == VK_F5.0 as usize {
            target.post(WM_RESTART, 0);
            continue;
        }
        if message.message != WM_MOUSEWHEEL || !scroll_by_wheel(message.wParam.0) {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        with_app(|app| {
            let button = app.latest.hwnd;
            if unsafe { GetFocus() == button && GetCapture() != button } {
                let _ = unsafe { SetFocus(Some(app.view.hwnd)) };
            }
            app.latest.show(!app.view.at_bottom());
        });
    }
    Ok(())
}

/// 表示前のウィンドウの作成
fn create(title: &str, saved: Option<Placement>) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(Some(instance), ICON)?,
            hbrBackground: CreateSolidBrush(BACKGROUND),
            lpszClassName: w!("tailpane"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let maximized = saved.is_some_and(|saved| saved.maximized);
        let scale = |size: i32| size * GetDpiForSystem() as i32 / USER_DEFAULT_SCREEN_DPI as i32;
        let (left, top, width, height) = match saved {
            Some(saved) => (
                saved.left,
                saved.top,
                saved.right - saved.left,
                saved.bottom - saved.top,
            ),
            None => (
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                scale(DEFAULT_SIZE.0),
                scale(DEFAULT_SIZE.1),
            ),
        };
        let style = WS_OVERLAPPEDWINDOW & !WS_MAXIMIZEBOX;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            pcwstr(&wide(title)),
            if maximized {
                style | WS_MAXIMIZE
            } else {
                style
            },
            left,
            top,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )?;
        let dark = 1i32;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            4,
        )?;
        Ok(hwnd)
    }
}

/// 前回の位置での表示
fn show(hwnd: HWND, show: Show, saved: Option<Placement>) {
    let maximized = saved.is_some_and(|saved| saved.maximized);
    let command = match (show, maximized) {
        (Show::Minimized, _) => SW_SHOWMINNOACTIVE,
        (Show::Inactive, true) => SW_SHOWNA,
        (Show::Inactive, false) => SW_SHOWNOACTIVATE,
        (Show::Normal, true) => SW_SHOWMAXIMIZED,
        (Show::Normal, false) => SW_SHOWNORMAL,
    };
    unsafe {
        if let Some(saved) = saved {
            let placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                showCmd: SW_HIDE.0 as u32,
                rcNormalPosition: RECT {
                    left: saved.left,
                    top: saved.top,
                    right: saved.right,
                    bottom: saved.bottom,
                },
                ..Default::default()
            };
            let _ = SetWindowPlacement(hwnd, &placement);
        }
        let _ = ShowWindow(hwnd, command);
    }
}

/// ウィンドウの位置の保存
fn save_placement(hwnd: HWND, path: &std::path::Path) {
    let mut now = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    if unsafe { GetWindowPlacement(hwnd, &mut now) }.is_err() {
        return;
    }
    let RECT {
        left,
        top,
        right,
        bottom,
    } = now.rcNormalPosition;
    let maximized =
        now.showCmd == SW_SHOWMAXIMIZED.0 as u32 || now.flags.contains(WPF_RESTORETOMAXIMIZED);
    let _ = placement::save(
        path,
        &Placement {
            left,
            top,
            right,
            bottom,
            maximized,
        },
    );
}

/// ウィンドウへのメッセージの処理
extern "system" fn on_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_LOG => {
            unsafe { SetTimer(Some(hwnd), FLUSH_TIMER, FLUSH_INTERVAL_MS, None) };
        }
        WM_TIMER => {
            let _ = unsafe { KillTimer(Some(hwnd), FLUSH_TIMER) };
            if !unsafe { IsIconic(hwnd) }.as_bool() {
                with_app(|app| {
                    app.waiting.store(false, Ordering::Release);
                    let _ = app.view.apply(app.log.take());
                });
            }
        }
        WM_STATE => with_app(|app| set_title(hwnd, &app.title, wparam.0)),
        WM_RESTART => with_app(|app| {
            let _ = app.sender.send(Event::Restart);
        }),
        WM_CLOSE => with_app(|app| {
            let _ = app.sender.send(Event::Quit);
        }),
        WM_DONE => {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        WM_ENDSESSION if wparam.0 != 0 => with_app(|app| {
            save_placement(hwnd, &app.placement_path);
            let _ = app.sender.send(Event::Quit);
            if let Some(supervisor) = app.supervisor.take() {
                let _ = supervisor.join();
            }
        }),
        WM_DESTROY => {
            with_app(|app| save_placement(hwnd, &app.placement_path));
            unsafe { PostQuitMessage(0) };
        }
        WM_SIZE if wparam.0 != SIZE_MINIMIZED as usize => with_app(|app| {
            let (width, height) = (lparam.0 & 0xffff, lparam.0 >> 16 & 0xffff);
            app.view.resize(width as i32, height as i32);
            app.latest.place(width as i32, height as i32);
            unsafe { SetTimer(Some(hwnd), FLUSH_TIMER, FLUSH_INTERVAL_MS, None) };
        }),
        WM_SETFOCUS => {
            if let Some(view) = view_window() {
                let _ = unsafe { SetFocus(Some(view)) };
            }
        }
        WM_DPICHANGED => unsafe {
            let area = *(lparam.0 as *const RECT);
            let (width, height) = (area.right - area.left, area.bottom - area.top);
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(hwnd, None, area.left, area.top, width, height, flags);
        },
        WM_COMMAND => with_app(|app| {
            if lparam.0 == app.latest.hwnd.0 as isize {
                app.view.scroll_to_bottom();
            }
        }),
        WM_CTLCOLORBTN => {
            return LRESULT(unsafe { GetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND) } as isize);
        }
        WM_CONTEXTMENU => show_menu(hwnd, lparam),
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    LRESULT(0)
}

/// ホイールの回転の反映（Ctrl を押している間は、標準の拡大と縮小に任せる）
fn scroll_by_wheel(wparam: usize) -> bool {
    let mut handled = false;
    if wparam as u32 & MK_CONTROL.0 == 0 {
        with_app(|app| handled = app.view.scroll_by_wheel((wparam >> 16) as i16 as i32));
    }
    handled
}

/// 状態に応じたタイトルの設定
fn set_title(hwnd: HWND, title: &str, state: usize) {
    let suffix = match state {
        s if s == State::Stopping as usize => "（停止中）",
        s if s == State::ShuttingDown as usize => "（シャットダウン中）",
        s if s == State::Exited as usize => "（停止）",
        _ => "",
    };
    let _ = unsafe { SetWindowTextW(hwnd, pcwstr(&wide(&format!("{title}{suffix}")))) };
}

/// 右クリックのメニュー
fn show_menu(hwnd: HWND, lparam: LPARAM) {
    let Some(view) = view_window() else { return };
    let mut point = POINT {
        x: lparam.0 as i16 as i32,
        y: (lparam.0 >> 16) as i16 as i32,
    };
    unsafe {
        if lparam.0 == -1 {
            point = POINT::default();
            let _ = ClientToScreen(view, &mut point);
        }
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, MENU_COPY, w!("コピー(&C)\tCtrl+C"));
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_SELECT_ALL,
            w!("すべて選択(&A)\tCtrl+A"),
        );
        let _ = AppendMenuW(menu, MF_STRING, MENU_BOTTOM, w!("末尾へ移動(&E)\tCtrl+End"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_RESTART,
            w!("サーバーを再起動(&R)\tF5"),
        );
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        match chosen.0 as usize {
            MENU_COPY => {
                SendMessageW(view, WM_COPY, None, None);
            }
            MENU_SELECT_ALL => {
                let all = CHARRANGE {
                    cpMin: 0,
                    cpMax: -1,
                };
                SendMessageW(
                    view,
                    EM_EXSETSEL,
                    None,
                    Some(LPARAM(&raw const all as isize)),
                );
            }
            MENU_BOTTOM => with_app(|app| app.view.scroll_to_bottom()),
            MENU_RESTART => with_app(|app| {
                let _ = app.sender.send(Event::Restart);
            }),
            _ => {}
        }
    }
}

/// 表示部品のウィンドウ
fn view_window() -> Option<HWND> {
    APP.with(|app| app.try_borrow().ok()?.as_ref().map(|app| app.view.hwnd))
}

/// アプリの状態を使う処理（別の処理が使っている間は何もしない）
fn with_app(action: impl FnOnce(&mut App)) {
    APP.with(|app| {
        if let Ok(mut app) = app.try_borrow_mut() {
            if let Some(app) = app.as_mut() {
                action(app);
            }
        }
    });
}
