//! メインウィンドウと、画面側の処理の流れ。

use crate::config::{self, Command, Config, Show};
use crate::latest::LatestButton;
use crate::log::{Line, Log};
use crate::placement::{self, Placement};
use crate::server::{self, Event, State};
use crate::tray::{self, Tray};
use crate::view::{BACKGROUND, View, pcwstr, wide};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{
    HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{ClientToScreen, CreateSolidBrush};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_CONTROL;
use windows::Win32::System::Threading::{INFINITE, SetEvent, WaitForSingleObject};
use windows::Win32::UI::Controls::RichEdit::CHARRANGE;
use windows::Win32::UI::Controls::RichEdit::EM_EXSETSEL;
use windows::Win32::UI::Controls::{LIM_SMALL, LoadIconMetric};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetFocus, VK_F5};
use windows::Win32::UI::Shell::{NIN_SELECT, NINF_KEY, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};

const ICON: PCWSTR = PCWSTR(1 as _);

const WM_LOG: u32 = WM_APP;
const WM_STATE: u32 = WM_APP + 1;
const WM_DONE: u32 = WM_APP + 2;
const WM_RESTART: u32 = WM_APP + 3;
const WM_STOP: u32 = WM_APP + 4;
const WM_TRAY: u32 = WM_APP + 5;

const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

const FLUSH_TIMER: usize = 1;
const RESIZE_TIMER: usize = 2;
const TRAY_TIMER: usize = 3;
const TRAY_RETRY_INTERVAL_MS: u32 = 1000;
const TRAY_RETRY_LIMIT: u32 = 60;
const STOPPING_INTERVAL: Duration = Duration::from_millis(10);
const FLUSH_INTERVAL_MS: u32 = 100;

const KEY_REPEATED: isize = 1 << 30;
const MENU_COPY: usize = 1;
const MENU_SELECT_ALL: usize = 2;
const MENU_BOTTOM: usize = 3;
const MENU_RESTART: usize = 4;
const MENU_OPEN: usize = 5;
const MENU_QUIT: usize = 6;
const MENU_GITHUB: usize = 7;
const MENU_CONFIG: usize = 8;
const MENU_SEPARATOR: (usize, PCWSTR) = (0, PCWSTR::null());

const DEFAULT_SIZE: (i32, i32) = (960, 540);

/// 開いているウィンドウの状態
struct App {
    hwnd: HWND,
    tray: Option<Tray>,
    tray_retries: u32,
    view: View,
    latest: LatestButton,
    log: Arc<Log>,
    waiting: Arc<AtomicBool>,
    sender: Sender<Event>,
    supervisor: Option<JoinHandle<()>>,
    title: String,
    config_path: PathBuf,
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

/// 別のプロセスとの間の合図
pub struct Signals {
    pub restart: HANDLE,
    pub accepted: HANDLE,
    pub quit: HANDLE,
}

/// ウィンドウを開き、終了を求められるまでサーバーを動かす処理
/// `signals.restart` が立つたびにサーバーを再起動し、`signals.quit` が立つと終了する。
/// 再起動の指示を受け付けるたびに `signals.accepted` を立てる。
pub fn run(
    config: Config,
    config_path: PathBuf,
    reload: impl Fn() -> std::result::Result<Command, String> + Send + 'static,
    signals: Signals,
    placement_path: PathBuf,
) -> Result<()> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.ok()?;
    let saved = placement::load(&placement_path);
    let hwnd = create(&config.window, saved)?;
    let target = Target(hwnd.0 as isize);
    let (view, missing_font) = View::new(hwnd, &config.log)?;

    let latest = LatestButton::new(hwnd)?;

    let waiting = Arc::new(AtomicBool::new(false));
    let notified = waiting.clone();
    let log = Arc::new(Log::new(
        config.log.max_lines,
        config.log.bold_pattern.clone(),
        config.log.bold_color,
        move || {
            if !notified.swap(true, Ordering::AcqRel) {
                target.post(WM_LOG, 0);
            }
        },
    ));
    if let Some(font) = missing_font {
        let text = format!("フォント「{font}」がないため、BIZ UDゴシックで表示する");
        log.push(Line::message(&text));
    }

    let (sender, receiver) = channel();
    let events = (sender.clone(), receiver);
    let shared_log = log.clone();
    let accepted = signals.accepted.0 as isize;
    let dir = config_path.parent().unwrap_or(&config_path).to_owned();
    let supervisor = std::thread::spawn(move || {
        let on_state = move |state| {
            if state == State::Stopping {
                let _ = unsafe { SetEvent(HANDLE(accepted as _)) };
            }
            target.post(WM_STATE, state as usize);
        };
        server::run(config.command, dir, shared_log, reload, events, on_state);
        target.post(WM_DONE, 0);
    });

    let resident = config.window.tray;
    let tray = if resident {
        let instance = unsafe { GetModuleHandleW(None)? }.into();
        let icon = unsafe { LoadIconMetric(Some(instance), ICON, LIM_SMALL)? };
        Some(Tray::new(hwnd, WM_TRAY, icon, &config.window.title))
    } else {
        None
    };
    let title = config.window.title;
    let supervisor = Some(supervisor);
    let app = App {
        hwnd,
        tray,
        tray_retries: TRAY_RETRY_LIMIT,
        view,
        latest,
        log,
        waiting,
        sender,
        supervisor,
        title,
        config_path,
        placement_path,
    };
    APP.set(Some(app));
    with_app(add_tray);
    show(hwnd, config.window.show, saved, resident);

    for (signal, message) in [(signals.restart, WM_RESTART), (signals.quit, WM_STOP)] {
        let signal = signal.0 as isize;
        std::thread::spawn(move || {
            while unsafe { WaitForSingleObject(HANDLE(signal as _), INFINITE) } == WAIT_OBJECT_0 {
                target.post(message, 0);
            }
        });
    }

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        if message.message == WM_KEYDOWN && message.wParam.0 == VK_F5.0 as usize {
            if message.lParam.0 & KEY_REPEATED == 0 {
                target.post(WM_RESTART, 0);
            }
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
                app.view.focus();
            }
            app.latest.show(!app.view.at_bottom());
        });
    }
    Ok(())
}

/// 表示前のウィンドウの作成（常駐するときは、隠した親を持たせてタスクバーに出さない）
fn create(settings: &config::Window, saved: Option<Placement>) -> Result<HWND> {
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
        let owner = if settings.tray {
            Some(create_owner()?)
        } else {
            None
        };
        let style = WS_OVERLAPPEDWINDOW & !WS_MAXIMIZEBOX;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            pcwstr(&wide(&settings.title)),
            if maximized {
                style | WS_MAXIMIZE
            } else {
                style
            },
            left,
            top,
            width,
            height,
            owner,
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

/// 表示しない親ウィンドウの作成
fn create_owner() -> Result<HWND> {
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_owner_message),
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: w!("tailpane-owner"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let owner = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(class.hInstance),
            None,
        )?;
        // Windows は、許可がないと、権限の低いプロセスからのメッセージを権限の高いウィンドウに届けない
        let _ = ChangeWindowMessageFilterEx(owner, tray::recreated_message(), MSGFLT_ALLOW, None);
        Ok(owner)
    }
}

/// 親ウィンドウへのメッセージの処理
extern "system" fn on_owner_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Windows は、全ウィンドウ宛てのメッセージを、親を持つウィンドウには届けない
    if message == tray::recreated_message() {
        with_app(|app| {
            app.tray_retries = TRAY_RETRY_LIMIT;
            add_tray(app);
        });
    }
    if message == WM_CLOSE {
        request(Event::Quit);
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// 通知領域への登録（失敗したら、上限の回数まで時間をおいてやり直す）
fn add_tray(app: &mut App) {
    let Some(tray) = &app.tray else { return };
    if tray.add() || app.tray_retries == 0 {
        let _ = unsafe { KillTimer(Some(app.hwnd), TRAY_TIMER) };
    } else {
        app.tray_retries -= 1;
        unsafe { SetTimer(Some(app.hwnd), TRAY_TIMER, TRAY_RETRY_INTERVAL_MS, None) };
    }
}

/// 前回の位置での表示（常駐していて最小化で始めるときは、隠したままにする）
fn show(hwnd: HWND, show: Show, saved: Option<Placement>, resident: bool) {
    let maximized = saved.is_some_and(|saved| saved.maximized);
    let command = match (show, maximized) {
        (Show::Minimized, _) if resident => SW_HIDE,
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
        WM_TIMER if wparam.0 == TRAY_TIMER => with_app(add_tray),
        WM_TIMER => {
            let _ = unsafe { KillTimer(Some(hwnd), wparam.0) };
            if unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() } {
                with_app(|app| {
                    app.waiting.store(false, Ordering::Release);
                    let _ = app.view.apply(app.log.take());
                });
            }
        }
        WM_STATE => with_app(|app| set_title(hwnd, app, wparam.0)),
        WM_RESTART => request(Event::Restart),
        WM_STOP => request(Event::Quit),
        WM_TRAY => on_tray(hwnd, wparam, lparam),
        WM_CLOSE if is_resident() => {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        WM_CLOSE => request(Event::Quit),
        WM_SIZE if wparam.0 == SIZE_MINIMIZED as usize && is_resident() => {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        WM_SHOWWINDOW if wparam.0 != 0 => {
            unsafe { SetTimer(Some(hwnd), FLUSH_TIMER, FLUSH_INTERVAL_MS, None) };
        }
        WM_DONE => {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        WM_ENDSESSION if wparam.0 != 0 => {
            // Windows は、表示中のウィンドウがないアプリの終了処理を 5 秒で打ち切る
            let _ = unsafe { ShowWindow(hwnd, SW_SHOWNA) };
            let mut supervisor = None;
            with_app(|app| {
                save_placement(hwnd, &app.placement_path);
                let _ = app.sender.send(Event::Quit);
                supervisor = app.supervisor.take();
            });
            if let Some(supervisor) = supervisor {
                wait_stopped(supervisor);
            }
        }
        WM_DESTROY => {
            with_app(|app| {
                app.tray = None;
                save_placement(hwnd, &app.placement_path);
            });
            unsafe { PostQuitMessage(0) };
        }
        WM_SIZE if wparam.0 != SIZE_MINIMIZED as usize => with_app(|app| {
            let (width, height) = (lparam.0 & 0xffff, lparam.0 >> 16 & 0xffff);
            app.view.resize(width as i32, height as i32);
            app.latest.place(width as i32, height as i32);
            unsafe { SetTimer(Some(hwnd), RESIZE_TIMER, FLUSH_INTERVAL_MS, None) };
        }),
        WM_SETFOCUS => with_app(|app| app.view.focus()),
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
        WM_CONTEXTMENU if wparam.0 != hwnd.0 as usize => show_menu(hwnd, lparam),
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    LRESULT(0)
}

/// ログとタイトルの表示を続けながらの、サーバーの停止の待機（ほかの指示は後に残す）
fn wait_stopped(supervisor: JoinHandle<()>) {
    const SHOWN: [(u32, u32); 3] = [
        (WM_LOG, WM_STATE),
        (WM_TIMER, WM_TIMER),
        (WM_PAINT, WM_PAINT),
    ];
    let mut message = MSG::default();
    while !supervisor.is_finished() {
        for (first, last) in SHOWN {
            unsafe {
                if PeekMessageW(&mut message, None, first, last, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
            }
        }
        std::thread::sleep(STOPPING_INTERVAL);
    }
    let _ = supervisor.join();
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
fn set_title(hwnd: HWND, app: &mut App, state: usize) {
    let suffix = match state {
        s if s == State::Stopping as usize => "（停止中）",
        s if s == State::ShuttingDown as usize => "（シャットダウン中）",
        s if s == State::Exited as usize => "（停止）",
        _ => "",
    };
    let title = format!("{}{suffix}", app.title);
    let _ = unsafe { SetWindowTextW(hwnd, pcwstr(&wide(&title))) };
    if let Some(tray) = &mut app.tray {
        tray.set_title(&title);
    }
}

/// ログの右クリックのメニュー
fn show_menu(hwnd: HWND, lparam: LPARAM) {
    let Some(view) = view_window() else { return };
    let mut point = to_point(lparam.0);
    if lparam.0 == -1 {
        point = POINT::default();
        let _ = unsafe { ClientToScreen(view, &mut point) };
    }
    let items = [
        (MENU_COPY, w!("コピー(&C)\tCtrl+C")),
        (MENU_SELECT_ALL, w!("すべて選択(&A)\tCtrl+A")),
        (MENU_BOTTOM, w!("末尾へ移動(&E)\tCtrl+End")),
        MENU_SEPARATOR,
        (MENU_RESTART, w!("サーバーを再起動(&R)\tF5")),
    ];
    match choose(hwnd, point, &items) {
        MENU_COPY => {
            unsafe { SendMessageW(view, WM_COPY, None, None) };
        }
        MENU_SELECT_ALL => {
            let all = CHARRANGE {
                cpMin: 0,
                cpMax: -1,
            };
            let all = LPARAM(&raw const all as isize);
            unsafe { SendMessageW(view, EM_EXSETSEL, None, Some(all)) };
        }
        MENU_BOTTOM => with_app(|app| app.view.scroll_to_bottom()),
        MENU_RESTART => request(Event::Restart),
        _ => {}
    }
}

/// 通知領域のアイコンで受けた操作の反映
fn on_tray(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
    match lparam.0 as u32 & 0xffff {
        NIN_SELECT | NIN_KEYSELECT => open(hwnd),
        WM_CONTEXTMENU => {
            let version = wide(concat!("tailpane v", env!("CARGO_PKG_VERSION")));
            let items = [
                (MENU_GITHUB, pcwstr(&version)),
                MENU_SEPARATOR,
                (MENU_OPEN, w!("開く(&O)")),
                (MENU_RESTART, w!("サーバーを再起動(&R)")),
                (MENU_CONFIG, w!("設定ファイルを開く(&S)")),
                MENU_SEPARATOR,
                (MENU_QUIT, w!("終了(&X)")),
            ];
            let _ = unsafe { SetForegroundWindow(hwnd) };
            let chosen = choose(hwnd, to_point(wparam.0 as isize), &items);
            // Windows は、これを送らないと、次に出すメニューをすぐ閉じることがある
            let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
            match chosen {
                MENU_OPEN => open(hwnd),
                MENU_RESTART => request(Event::Restart),
                MENU_CONFIG => {
                    if let Some(path) = config_path() {
                        open_externally(hwnd, path.as_os_str());
                    }
                }
                MENU_GITHUB => open_externally(hwnd, env!("CARGO_PKG_REPOSITORY").as_ref()),
                MENU_QUIT => request(Event::Quit),
                _ => {}
            }
        }
        _ => {}
    }
}

/// 隠したウィンドウの、前面への表示
fn open(hwnd: HWND) {
    unsafe {
        let minimized = IsIconic(hwnd).as_bool();
        let _ = ShowWindow(hwnd, if minimized { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
    }
}

/// ファイルか URL を既定のアプリで開く処理
fn open_externally(hwnd: HWND, target: &OsStr) {
    let target = HSTRING::from(target);
    unsafe { ShellExecuteW(Some(hwnd), None, &target, None, None, SW_SHOWNORMAL) };
}

/// メニューの表示（戻り値は選んだ項目で、選ばなければ 0）
fn choose(hwnd: HWND, point: POINT, items: &[(usize, PCWSTR)]) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        for item in items {
            let kind = if *item == MENU_SEPARATOR {
                MF_SEPARATOR
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, kind, item.0, item.1);
        }
        let flags = TPM_RETURNCMD | TPM_RIGHTBUTTON;
        let chosen = TrackPopupMenu(menu, flags, point.x, point.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    }
}

/// 2 つの 16 ビットに詰めた座標の読み取り
fn to_point(packed: isize) -> POINT {
    POINT {
        x: packed as i16 as i32,
        y: (packed >> 16) as i16 as i32,
    }
}

/// サーバーへの指示
fn request(event: Event) {
    with_app(|app| {
        let _ = app.sender.send(event);
    });
}

/// 通知領域に常駐しているかの判定
fn is_resident() -> bool {
    APP.with(|app| {
        app.try_borrow()
            .is_ok_and(|app| app.as_ref().is_some_and(|app| app.tray.is_some()))
    })
}

/// 起動に使った設定ファイル
fn config_path() -> Option<PathBuf> {
    APP.with(|app| Some(app.try_borrow().ok()?.as_ref()?.config_path.clone()))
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
