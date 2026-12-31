#!/usr/bin/env python3
# vim: set ft=python ff=unix fenc=utf-8 ts=4 sw=4 sts=4 et :
# /// script
# requires-python = ">=3.12"
# ///
#
# ==================================================
# tailpane の画面テスト
# リリースビルドの tailpane.exe を、見えない別のデスクトップで動かして確かめる。
# 利用者の画面とキー操作には触れない。場面ごとに別のプロセスで並行して実行する。
# 検査の番号は spec.md の要件に対応する。
#
# 引数:
#   sys.argv[1:]: 実行する場面の名前（省略時はすべて）
#
# 依存ツール:
#   - wslc（container の場面だけで使い、イメージ tailpane-test は tests/Dockerfile から作る）
# ==================================================

import contextlib
import ctypes as C
import ctypes.wintypes as W
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from pathlib import Path

ROOT = Path(__file__).parent.parent
EXE = ROOT / "target" / "release" / "tailpane.exe"
DESKTOP = f"tailpane-test-{os.getpid()}"
CONTAINER = "tailpane-test-server"

WM_CLOSE, WM_GETTEXT, WM_GETTEXTLENGTH = 0x10, 0x0D, 0x0E
WM_QUERYENDSESSION, WM_ENDSESSION = 0x11, 0x16
WM_KEYDOWN, WM_CHAR, WM_VSCROLL = 0x100, 0x102, 0x115
WM_CUT, WM_PASTE = 0x300, 0x302
WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP = 0x200, 0x201, 0x202
WM_RBUTTONDOWN, WM_RBUTTONUP, WM_MOUSEWHEEL = 0x204, 0x205, 0x20A
EM_GETSEL, EM_SETSEL, EM_LINESCROLL = 0xB0, 0xB1, 0xB6
EM_GETLINECOUNT, EM_LINEINDEX, EM_GETFIRSTVISIBLELINE, EM_POSFROMCHAR = 0xBA, 0xBB, 0xCE, 0xD6
SB_TOP, SB_BOTTOM, VK_F5 = 6, 7, 0x74
SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE = 3, 6, 9
WM_COPYDATA, WM_CONTEXTMENU, WM_SYSCOMMAND, SC_MINIMIZE = 0x4A, 0x7B, 0x112, 0xF020
NIM_ADD, NIM_MODIFY, NIM_DELETE, NIM_SETVERSION, NIN_SELECT, GW_OWNER = 0, 1, 2, 4, 0x400, 4
MF_BYPOSITION, MF_GRAYED = 0x400, 1
GWL_STYLE, WS_MINIMIZEBOX, WS_MAXIMIZEBOX = -16, 0x20000, 0x10000
WM_NCHITTEST, HTCAPTION, MN_GETHMENU, SC_RESTORE, VK_ESCAPE = 0x84, 2, 0x1E1, 0xF120, 0x1B
LOGOFF = -0x80000000
WHEEL_PAGESCROLL = 0xFFFFFFFF

user = C.WinDLL("user32", use_last_error=True)
gdi = C.WinDLL("gdi32")
kernel = C.WinDLL("kernel32", use_last_error=True)
user.SetProcessDpiAwarenessContext(C.c_void_p(-4))
user.CreateDesktopW.restype = C.c_void_p
kernel.CreateJobObjectW.restype = C.c_void_p
user.SetThreadDesktop.argtypes = [C.c_void_p]
for name in ("SendMessageW", "PostMessageW"):
    getattr(user, name).argtypes = [W.HWND, W.UINT, C.c_size_t, C.c_ssize_t]
user.SendMessageW.restype = C.c_ssize_t
user.FindWindowExW.argtypes = [W.HWND, W.HWND, W.LPCWSTR, W.LPCWSTR]
user.FindWindowExW.restype = W.HWND
user.GetWindow.restype = W.HWND
user.CreateWindowExW.argtypes = [W.DWORD, W.LPCWSTR, W.LPCWSTR, W.DWORD, *[C.c_int] * 4, W.HWND, W.HMENU, W.HINSTANCE, C.c_void_p]
user.CreateWindowExW.restype = W.HWND
user.DefWindowProcW.argtypes = [W.HWND, W.UINT, C.c_size_t, C.c_ssize_t]
user.DefWindowProcW.restype = C.c_ssize_t
user.GetWindowDC.argtypes = [W.HWND]
user.GetWindowDC.restype = W.HDC
user.ReleaseDC.argtypes = [W.HWND, W.HDC]
gdi.CreateCompatibleDC.argtypes = [W.HDC]
gdi.CreateCompatibleDC.restype = W.HDC
gdi.CreateCompatibleBitmap.argtypes = [W.HDC, C.c_int, C.c_int]
gdi.CreateCompatibleBitmap.restype = W.HBITMAP
gdi.SelectObject.argtypes = [W.HDC, W.HGDIOBJ]
gdi.GetDIBits.argtypes = [W.HDC, W.HBITMAP, W.UINT, W.UINT, C.c_void_p, C.c_void_p, W.UINT]
gdi.BitBlt.argtypes = [W.HDC, *[C.c_int] * 4, W.HDC, C.c_int, C.c_int, W.DWORD]


class StartupInfo(C.Structure):
    """STARTUPINFOW"""

    _fields_ = [
        ("cb", W.DWORD), ("reserved", W.LPWSTR), ("desktop", W.LPWSTR), ("title", W.LPWSTR),
        ("numbers", W.DWORD * 8), ("show", W.WORD), ("cb2", W.WORD), ("reserved2", C.c_void_p),
        ("handles", W.HANDLE * 3),
    ]


class ProcessInfo(C.Structure):
    """PROCESS_INFORMATION"""

    _fields_ = [("process", W.HANDLE), ("thread", W.HANDLE), ("pid", W.DWORD), ("tid", W.DWORD)]


class Memory(C.Structure):
    """PROCESS_MEMORY_COUNTERS_EX"""

    _fields_ = [("cb", W.DWORD), ("faults", W.DWORD), ("sizes", C.c_size_t * 8), ("private", C.c_size_t)]


class GuiThreadInfo(C.Structure):
    """GUITHREADINFO"""

    _fields_ = [
        ("cb", W.DWORD), ("flags", W.DWORD), ("active", W.HWND), ("focus", W.HWND),
        ("others", W.HWND * 4), ("caret", W.RECT),
    ]


WindowProc = C.WINFUNCTYPE(C.c_ssize_t, W.HWND, W.UINT, C.c_size_t, C.c_ssize_t)


class WindowClass(C.Structure):
    """WNDCLASSW"""

    _fields_ = [
        ("style", W.UINT), ("proc", WindowProc), ("extra", C.c_int * 2), ("instance", W.HINSTANCE),
        ("icon", W.HANDLE), ("cursor", W.HANDLE), ("brush", W.HANDLE), ("menu", W.LPCWSTR), ("name", W.LPCWSTR),
    ]


class CopyData(C.Structure):
    """COPYDATASTRUCT"""

    _fields_ = [("kind", C.c_size_t), ("size", W.DWORD), ("data", C.c_void_p)]


class FakeTray:
    """見えないデスクトップに置く、偽の通知領域

    Windows はアイコンの指示を、同じデスクトップの Shell_TrayWnd へ WM_COPYDATA で送る。
    """

    def __init__(self, refusals=0, delete_delay=0):
        self.refusals, self.delete_delay, self.registered = refusals, delete_delay, False
        self.calls, self.title, self.window, self.message, self.version = [], "", None, 0, 0
        ready = threading.Event()
        threading.Thread(target=self._run, args=(ready,), daemon=True).start()
        assert ready.wait(5)

    def _run(self, ready):
        """通知領域のウィンドウに届くメッセージの処理"""
        assert user.SetThreadDesktop(DESKTOP_HANDLE), C.get_last_error()
        self.proc = WindowProc(self._receive)
        user.RegisterClassW(C.byref(WindowClass(proc=self.proc, name="Shell_TrayWnd")))
        assert user.CreateWindowExW(0, "Shell_TrayWnd", None, 0x80000000, 0, 0, 1, 1, None, None, None, None)
        ready.set()
        message = W.MSG()
        while user.GetMessageW(C.byref(message), None, 0, 0) > 0:
            user.DispatchMessageW(C.byref(message))

    def _receive(self, window, message, wparam, lparam):
        """指示の記録"""
        if message != WM_COPYDATA:
            return user.DefWindowProcW(window, message, wparam, lparam)
        copy = C.cast(lparam, C.POINTER(CopyData))[0]
        raw = C.string_at(copy.data, copy.size)
        call, _, self.window, _, flags, notify = struct.unpack_from("<6I", raw, 4)
        if call in (NIM_ADD, NIM_MODIFY) and flags & 4:
            self.title = raw[32:288].decode("utf-16-le").split("\0")[0]
            self.message = notify
        if call == NIM_ADD:
            self.registered = self.refusals == 0
            self.refusals = max(self.refusals - 1, 0)
        if call == NIM_SETVERSION and self.registered:
            self.version = struct.unpack_from("<I", raw, 808)[0]
        self.calls.append(call)
        if call == NIM_DELETE:
            time.sleep(self.delete_delay)
        return int(self.registered)

    def act(self, event):
        """アイコンの操作の通知"""
        user.PostMessageW(self.window, self.message, 60 << 16 | 60, 1 << 16 | event)


class App:
    """見えないデスクトップで動かす tailpane"""

    def __init__(self, config=None, exe=EXE, option=""):
        startup = StartupInfo(cb=C.sizeof(StartupInfo), desktop=DESKTOP)
        info = ProcessInfo()
        line = C.create_unicode_buffer(f'"{exe}" {option} "{config}"' if config else f'"{exe}"')
        made = kernel.CreateProcessW(None, line, None, None, False, 0, None, None, C.byref(startup), C.byref(info))
        assert made, C.get_last_error()
        self.process, self.pid = W.HANDLE(info.process), info.pid

    def find(self):
        """ウィンドウが現れるまでの待機"""
        assert until(self._found, 5), "ウィンドウが現れない"
        self.view = user.FindWindowExW(self.window, None, "RICHEDIT50W", None)
        return self

    def _found(self):
        """表示中のウィンドウの検索"""
        self.window, pid = None, W.DWORD()
        while found := user.FindWindowExW(None, self.window, "tailpane", None):
            self.window = found
            user.GetWindowThreadProcessId(W.HWND(found), C.byref(pid))
            if pid.value == self.pid and user.IsWindowVisible(W.HWND(found)):
                return True
        return False

    def send(self, message, wparam=0, lparam=0):
        """表示部品へのメッセージの送信"""
        return user.SendMessageW(self.view, message, wparam, lparam)

    def text(self):
        """ログの全文"""
        return read_text(self.view)

    def title(self):
        """ウィンドウのタイトル"""
        return read_text(self.window)

    def shows(self, text, count=1, limit=8):
        """文字列が指定の数だけ現れるまでの待機"""
        return until(lambda: self.text().count(text) >= count, limit)

    def top_line(self):
        """画面の先頭にある行"""
        start = self.send(EM_LINEINDEX, self.send(EM_GETFIRSTVISIBLELINE))
        return self.text().replace("\r\n", "\r")[start:start + 11]

    def lines_below(self):
        """画面の下に隠れている行の数"""
        last = self.send(EM_LINEINDEX, self.send(EM_GETLINECOUNT) - 1)
        y = C.c_short(self.send(EM_POSFROMCHAR, last) >> 16).value
        return (y - client_height(self.view)) // self.line_height() + 1

    def stays_on_wheel_down(self):
        """ホイールを下へ回しても表示位置が変わらないか"""
        first = self.send(EM_GETFIRSTVISIBLELINE)
        user.PostMessageW(self.view, WM_MOUSEWHEEL, (-240 & 0xFFFF) << 16, 0)
        time.sleep(0.2)
        return self.send(EM_GETFIRSTVISIBLELINE) == first

    def input_state(self):
        """アプリの中で、アクティブなウィンドウと、キー入力を受け取るウィンドウ"""
        info = GuiThreadInfo(cb=C.sizeof(GuiThreadInfo))
        thread = user.GetWindowThreadProcessId(W.HWND(self.window), None)
        assert user.GetGUIThreadInfo(thread, C.byref(info)), C.get_last_error()
        return info

    def line_height(self):
        """1 行の高さ"""
        dpi = user.GetDpiForWindow(W.HWND(self.window))
        return round(17 * dpi / 96)

    def rect(self):
        """ウィンドウの範囲"""
        area = W.RECT()
        user.GetWindowRect(W.HWND(self.window), C.byref(area))
        return area.left, area.top, area.right, area.bottom

    def move(self, width, height):
        """大きさの変更"""
        user.MoveWindow(W.HWND(self.window), 100, 100, width, height, True)
        time.sleep(0.4)

    def show(self, command):
        """最大化や最小化の切り替え"""
        user.ShowWindow(W.HWND(self.window), command)
        time.sleep(0.4)

    def close(self, limit=5):
        """ウィンドウを閉じた後の終了の待機"""
        user.PostMessageW(self.window, WM_CLOSE, 0, 0)
        return self.exited(limit)

    def exited(self, limit=5):
        """プロセスの終了の待機"""
        return kernel.WaitForSingleObject(self.process, int(limit * 1000)) == 0

    def exit_code(self, limit=5):
        """プロセスの終了コード（終わらなければ None）"""
        code = W.DWORD()
        kernel.GetExitCodeProcess(self.process, C.byref(code))
        return code.value if self.exited(limit) and kernel.GetExitCodeProcess(self.process, C.byref(code)) else None

    def visible(self):
        """ウィンドウを表示しているか"""
        return bool(user.IsWindowVisible(W.HWND(self.window)))

    def cpu_seconds(self):
        """使った CPU 時間"""
        times = [W.FILETIME() for _ in range(4)]
        kernel.GetProcessTimes(self.process, *[C.byref(value) for value in times])
        return sum((value.dwHighDateTime << 32 | value.dwLowDateTime) / 1e7 for value in times[2:])

    def memory(self):
        """メモリの使用量の記録"""
        memory = Memory(cb=C.sizeof(Memory))
        kernel.K32GetProcessMemoryInfo(self.process, C.byref(memory), memory.cb)
        return memory

    def private_mb(self):
        """私有メモリの量"""
        return self.memory().private / 1e6

    def peak_mb(self):
        """起動してからの私有メモリの最大量（PeakPagefileUsage）"""
        return self.memory().sizes[7] / 1e6

    def modules(self):
        """読み込んでいる DLL の名前"""
        handles, size, name = (W.HMODULE * 1024)(), W.DWORD(), C.create_unicode_buffer(260)
        assert kernel.K32EnumProcessModules(self.process, handles, C.sizeof(handles), C.byref(size)), C.get_last_error()
        names = []
        for handle in handles[:size.value // C.sizeof(W.HMODULE)]:
            kernel.K32GetModuleBaseNameW(self.process, W.HMODULE(handle), name, 260)
            names.append(name.value.lower())
        return names

    def pixels(self):
        """実際に描いた画面の左側の画素（1 行ずつ、青、緑、赤、予備の順）"""
        width, height = 200, client_height(self.view)
        source = user.GetWindowDC(self.view)
        target = gdi.CreateCompatibleDC(source)
        bitmap = gdi.CreateCompatibleBitmap(source, width, height)
        gdi.SelectObject(target, bitmap)
        gdi.BitBlt(target, 0, 0, width, height, source, 0, 0, 0xCC0020)
        header = C.create_string_buffer(struct.pack("<IiiHHIIiiII", 40, width, -height, 1, 32, *[0] * 6) + bytes(16))
        pixels = C.create_string_buffer(width * height * 4)
        gdi.GetDIBits(target, bitmap, 0, height, pixels, header, 0)
        user.ReleaseDC(self.view, source)
        gdi.DeleteDC(W.HDC(target))
        gdi.DeleteObject(W.HGDIOBJ(bitmap))
        raw = pixels.raw
        return [raw[y * width * 4:(y + 1) * width * 4] for y in range(height)]

    def blank_below(self):
        """最後の文字から下端までの画素数"""
        rows = self.pixels()
        return len(rows) - max((y for y, row in enumerate(rows) if max(row) > 100), default=0)

    def text_rows(self):
        """画面に描いた文字を行ごとに分けた、上端の位置と画素"""
        found, inside = [], False
        for y, row in enumerate(self.pixels()):
            lit = max(row) > 100
            if lit and not inside:
                found.append((y, []))
            if lit:
                found[-1][1].append(row)
            inside = lit
        return found


def monitors():
    """すべての画面の範囲"""
    areas = []

    @C.WINFUNCTYPE(W.BOOL, W.HMONITOR, W.HDC, C.POINTER(W.RECT), W.LPARAM)
    def add(_monitor, _context, area, _data):
        areas.append((area[0].left, area[0].top, area[0].right, area[0].bottom))
        return True

    user.EnumDisplayMonitors(None, None, add, 0)
    return areas


def wheel_lines():
    """ホイールの 1 目盛りで動かす行数の設定"""
    lines = W.UINT()
    user.SystemParametersInfoW(0x68, 0, C.byref(lines), 0)
    return lines.value


def client_height(window):
    """ウィンドウの中の高さ"""
    area = W.RECT()
    user.GetClientRect(W.HWND(window), C.byref(area))
    return area.bottom


def read_text(window):
    """ウィンドウの文字列"""
    length = user.SendMessageW(window, WM_GETTEXTLENGTH, 0, 0)
    buffer = C.create_unicode_buffer(length + 2)
    user.SendMessageW(window, WM_GETTEXT, length + 1, C.addressof(buffer))
    return buffer.value


def static_texts(dialog):
    """ダイアログの文字列"""
    texts, child = [], None
    while child := user.FindWindowExW(dialog, child, "Static", None):
        texts.append(read_text(child))
    return texts


def menu_items(popup):
    """開いているメニューの項目（文字と、選べるか）"""
    menu, items = W.HMENU(user.SendMessageW(popup, MN_GETHMENU, 0, 0)), []
    for index in range(user.GetMenuItemCount(menu)):
        text = C.create_unicode_buffer(100)
        user.GetMenuStringW(menu, index, text, 100, MF_BYPOSITION)
        items.append((text.value, not user.GetMenuState(menu, index, MF_BYPOSITION) & MF_GRAYED))
    return items


def until(condition, limit):
    """条件が成り立つまでの待機"""
    end = time.monotonic() + limit
    while not (result := condition()) and time.monotonic() < end:
        time.sleep(0.03)
    return result


def check(name, passed, detail=""):
    """1 件の検査の記録"""
    global failed
    failed |= not passed
    print(f"{'PASS' if passed else 'FAIL'} {name} {'' if passed else detail}".rstrip(), flush=True)


def measure(name, value, limit, unit):
    """1 件の計測の記録（合格しても値を示す）"""
    check(f"{name}：{value:.2f}{unit}（上限 {limit}{unit}）", value <= limit)


def config(name, command, log="", window="", tray="tray = false"):
    """設定ファイルの作成"""
    path = HERE / f"{name}.toml"
    path.write_text(f"[window]\n{window}\n{tray}\n[log]\n{log}\n[command]\n{command}\n", encoding="utf-8")
    return path


def script(name, text):
    """Python のスクリプトを動かす start の作成"""
    path = HERE / f"{name}.py"
    path.write_text(text, encoding="utf-8")
    return f"start = 'python -X utf8 -u \"{path}\"'"


SERVER = "start = 'echo up& ping -n 1000 127.0.0.1 >nul'"
ROWS = "import sys, time, pathlib\ndef rows(a, b, gap=0):\n    for i in range(a, b): print('row %07d' % i); time.sleep(gap)\n"


def scene_output():
    """出力の表示"""
    console = "import ctypes\nprint('console', ctypes.windll.kernel32.GetConsoleWindow())\n"
    stamp = "print('stamp', time.time())\ntime.sleep(1000)\n"
    app = App(config("output", script("output", "import time\ntime.sleep(.5)\n" + console + stamp), window='title = "試験"')).find()
    shown = app.shows("stamp ")
    delay = time.time() - float(app.text().split("stamp ")[1].split()[0]) if shown else None
    check("OUT-1 1 秒以内に表示する", shown and delay < 1, delay)
    check("WIN-1 設定したタイトルを出す", app.title() == "試験", app.title())
    check("RUN-8 コンソールのウィンドウを出さない", "console 0\n" in app.text().replace("\r", "\n"), app.text())
    check("OUT-14 1 画面に収まるログは動かない", app.stays_on_wheel_down())
    gpu = [name for name in app.modules() if name.startswith(("d3d", "dxgi", "opengl", "vulkan"))]
    check("OUT-13 GPU を使わない", not gpu, gpu)
    size = len(app.text())
    for char in "abc\r\x08\x16\x18":
        app.send(WM_CHAR, ord(char))
    for message in (WM_CUT, WM_PASTE):
        app.send(message)
    check("OUT-10 入力を受け付けない", len(app.text()) == size)
    app.send(EM_SETSEL, 0, 7)
    check("OUT-10 選択できる", app.send(EM_GETSEL) == 7 << 16)
    check("END-3 停止コマンドがなくても閉じる", app.close())


def scene_direct():
    """コマンドプロンプトを介さない起動"""
    code = "import ctypes, os, sys, time\nprint('parent', os.getppid(), 'folder', sys.argv[1])\n"
    script("direct", code + "print('console', ctypes.windll.kernel32.GetConsoleWindow())\ntime.sleep(1000)\n")
    start = f"start = '\"{sys._base_executable}\" -X utf8 -u direct.py \"%CD%\"'\nstart_direct = true"
    app = App(config("direct", start)).find()
    check("RUN-11 サーバーを直接起動し、%CD% をフォルダーに置き換える", app.shows(f"parent {app.pid} folder {HERE}"), app.text())
    check("RUN-8 直接起動でもコンソールのウィンドウを出さない", app.shows("\nconsole 0"), app.text())
    check("END-3 直接起動でも停止コマンドなしで閉じる", app.close())
    app = App(config("missing", "start = 'tailpane-no-such-command'\nstart_direct = true")).find()
    check("RUN-12 起動できない理由を示す", app.shows("コマンドを起動できない"), app.text())
    check("RUN-12 WIN-1 起動できなくても停止を示して残る", until(lambda: app.title().endswith("（停止）"), 2), app.title())
    app.close()


def scene_scroll():
    """行数の上限とスクロール"""
    if not 2 <= wheel_lines() < WHEEL_PAGESCROLL:
        sys.exit("FAIL この場面は、Windows のホイールの設定が 2 行以上のときだけ確かめられる（「1 画面ずつ」は不可）")
    go = HERE / "go"
    code = ROWS + f"rows(0, 700)\nwhile not pathlib.Path(r'{go}').exists(): time.sleep(.02)\nrows(700, 800, .005)\nprint('last')\ntime.sleep(1000)\n"
    app = App(config("scroll", script("scroll", code), log="max_lines = 500")).find()
    app.shows("row 0000699")
    time.sleep(0.3)
    check("OUT-3 上限の行数だけ残す", app.text().count("row") == 500, app.text().count("row"))
    check("OUT-8 末尾に追従する", app.lines_below() <= 1, app.lines_below())
    check("OUT-14 末尾より先へは動かない", app.stays_on_wheel_down())
    first = app.send(EM_GETFIRSTVISIBLELINE)
    for delta in (120, 60, 60):
        user.PostMessageW(app.view, WM_MOUSEWHEEL, delta << 16, 0)
    time.sleep(0.1)
    moved = first - app.send(EM_GETFIRSTVISIBLELINE)
    check("OUT-14 ホイールですぐに動く", moved == 2 * wheel_lines(), moved)
    button = user.FindWindowExW(app.window, None, "Button", "最新")
    shown = lambda: bool(user.IsWindowVisible(W.HWND(button)))
    check("OUT-15 過去の行を見ている間はボタンを出す", until(shown, 1))
    user.PostMessageW(button, WM_LBUTTONDOWN, 1, 5 << 16 | 5)
    pressed = until(lambda: app.input_state().focus == button, 1)
    outside = (-50 & 0xFFFF) << 16 | 5
    user.PostMessageW(button, WM_MOUSEMOVE, 1, outside)
    user.PostMessageW(button, WM_LBUTTONUP, 0, outside)
    returned = until(lambda: app.input_state().focus == app.view, 1)
    check("OUT-10 ボタンの外で離してもコピーのキーが届く", pressed and returned, f"{pressed} {returned}")
    check("OUT-16 ボタンの外で離すと移らない", app.lines_below() > 2, app.lines_below())
    for message in (WM_LBUTTONDOWN, WM_LBUTTONUP):
        user.PostMessageW(button, message, 0, 5 << 16 | 5)
    check("OUT-16 ボタンで末尾へ戻る", until(lambda: app.lines_below() <= 1, 1), app.lines_below())
    check("OUT-15 末尾ではボタンを隠す", until(lambda: not shown(), 1))
    app.send(EM_LINESCROLL, 0, -250)
    top = app.top_line()
    go.touch()
    app.shows("last")
    time.sleep(0.3)
    check("OUT-9 さかのぼった位置を保つ", app.top_line() == top, f"{top} -> {app.top_line()}")
    app.send(WM_VSCROLL, SB_BOTTOM)
    check("OUT-8 末尾へ戻れる", app.lines_below() <= 1, app.lines_below())
    app.close()


def scene_evict():
    """見ている行が消えるときの表示位置"""
    go = HERE / "go"
    code = ROWS + f"rows(0, 500)\nwhile not pathlib.Path(r'{go}').exists(): time.sleep(.02)\nrows(500, 800, .002)\ntime.sleep(1000)\n"
    app = App(config("evict", script("evict", code), log="max_lines = 500")).find()
    app.shows("row 0000499")
    time.sleep(0.3)
    app.send(WM_VSCROLL, SB_TOP)
    go.touch()
    app.shows("row 0000799")
    time.sleep(0.3)
    check("OUT-9 見ている行が消えたら最も古い行を見せる", app.top_line() == app.text()[:11] == "row 0000300", app.top_line())
    app.close()


def scene_look():
    """色、太字、太字の行の色、上書き、フォント、行の高さ"""
    code = (
        "import time\nprint('step 1', end='\\r', flush=True)\ntime.sleep(1)\nprint('step 2')\n"
        "print('\\x1b[38;2;255;0;0mWWWWWWWW\\x1b[0m\\nWWWWWWWW\\n\\x1b[1mWWWWWWWW\\x1b[0m', end='')\ntime.sleep(1000)\n"
    )
    server = script("look", code)

    def draw(name, log):
        """設定を変えて描いた、最後の 3 行"""
        app = App(config(name, server, log=log)).find()
        app.shows("WWWWWWWW", count=3)
        time.sleep(0.3)
        rows = app.text_rows()[-3:]
        app.close()
        return rows

    app = App(config("look", server)).find()
    before = app.shows("step 1")
    after = app.shows("step 2")
    check("OUT-6 行頭復帰で同じ行を書き換える", before and after and "step 1" not in app.text())
    dpi = user.GetDpiForWindow(W.HWND(app.window))
    app.close()

    ink = lambda pixels: sum(max(row[x:x + 3]) > 100 for row in pixels for x in range(0, len(row), 4))
    peak = lambda pixels, channel: max(max(row[channel::4]) for row in pixels)
    (top, red), (_, plain), (last, bold) = draw("normal", "")
    check("OUT-5 指定した文字色で描く", peak(red, 2) > 150 and max(peak(red, 0), peak(red, 1)) < 60)
    check("OUT-5 太字で描く", ink(bold) > ink(plain) * 1.1, f"{ink(plain)} {ink(bold)}")
    matched, _, _ = (ink(pixels) for _, pixels in draw("bold", "bold_pattern = '^W+$'"))
    check("OUT-17 パターンに合う行を太字で描く", matched > ink(red) * 1.1, f"{ink(red)} {matched}")
    _, (_, tinted), _ = draw("tint", "bold_pattern = '^W+$'\nbold_color = '#0000ff'")
    check("OUT-18 パターンに合う行を指定した色で描く", peak(tinted, 0) > 150 and peak(tinted, 2) < 60, peak(tinted, 2))
    (large_top, _), _, (large_last, _) = draw("large", "font_size = 22\nline_spacing = 2.0")
    for name, height, expected in (
        ("既定の大きさと行の高さ", (last - top) / 2, 11 * 1.1 * dpi / 72),
        ("指定した大きさと行の高さ", (large_last - large_top) / 2, 22 * 2.0 * dpi / 72),
    ):
        check(f"OUT-11 {name}で描く", abs(height - expected) <= expected * 0.1, f"{height} {expected}")
    check("OUT-11 指定したフォントで描く", draw("font", 'font = "Consolas"')[1][1] != plain)
    app = App(config("symbol", SERVER, log='font = "Wingdings"')).find()
    started = app.shows("\nup")
    check("OUT-11 欧文の文字セットに対応しないフォントも使う", started and "がないため" not in app.text(), app.text())
    app.close()


def scene_paint():
    """流れている間の描画"""
    code = ROWS + "rows(0, 697)\ntime.sleep(.3)\nrows(697, 760, .03)\nprint('last')\ntime.sleep(1000)\n"
    app = App(config("paint", script("paint", code), log="max_lines = 500")).find()
    app.shows("row 0000700")
    blanks = set()
    while not app.shows("last", limit=0):
        blanks.add(app.blank_below())
    check("OUT-8 流れている間も下端まで描く", blanks and max(blanks) <= 3 * app.line_height(), blanks)
    app.close()


def scene_resize():
    """大きさの変更と最小化"""
    code = ROWS + "rows(0, 100)\nrows(100, 180, .05)\nprint('last')\ntime.sleep(1000)\n"
    server = script("resize", code)
    app = App(config("resize", server)).find()
    app.shows("row 0000099")
    for name, change in (
        ("縮めた後", lambda: app.move(700, 300)),
        ("広げた後", lambda: app.move(700, 600)),
        ("最小化から戻した後", lambda: (app.show(SW_MINIMIZE), app.show(SW_RESTORE))),
    ):
        change()
        check(f"OUT-8 {name}も追従する", app.shows("row 0000099") and app.lines_below() <= 1, app.lines_below())
    app.shows("last")
    app.send(WM_VSCROLL, SB_TOP)
    app.move(700, 420)
    check("OUT-9 大きさを変えても位置を保つ", app.send(EM_GETFIRSTVISIBLELINE) == 0)
    app.move(700, 1)
    collapsed = client_height(app.window) == 0
    app.move(700, 420)
    first = app.send(EM_GETFIRSTVISIBLELINE)
    check("OUT-9 タイトルバーだけの高さまで縮めて戻しても位置を保つ", collapsed and first == 0, f"{collapsed} {first}")
    app.close()
    app = App(config("minimized", server, window='show = "minimized"')).find()
    check("WIN-3 最小化して始める", bool(user.IsIconic(W.HWND(app.window))))
    time.sleep(1)
    app.show(SW_RESTORE)
    check("OUT-8 最小化して始めても追従する", app.shows("row 0000099") and app.lines_below() <= 1, app.lines_below())
    app.close()
    app = App(config("drag", script("drag", ROWS + "rows(0, 1000, .05)\n"))).find()
    app.shows("row 0000010")
    count = lambda: app.text().count("row")
    before, end, step = count(), time.monotonic() + 1.5, 0
    while time.monotonic() < end:
        step += 1
        user.MoveWindow(W.HWND(app.window), 100, 100, 700 + step % 2 * 20, 400, True)
        time.sleep(0.03)
    after = count()
    check("OUT-1 大きさを変え続ける間も表示する", after > before + 10, f"{before} {after}")
    app.close()


def scene_show():
    """起動したときのウィンドウの出し方"""
    for show, active in (("inactive", False), ("normal", True)):
        app = App(config(show, SERVER, window=f'show = "{show}"')).find()
        app.shows("\nup")
        check(f"WIN-3 {show} で始める", bool(app.input_state().active) == active, app.input_state().active)
        app.close()


def scene_beside():
    """引数のない起動"""
    exe = shutil.copy(EXE, HERE / "tailpane.exe")
    config("tailpane", "start = 'cd& ping -n 1000 127.0.0.1 >nul'")
    app = App(exe=exe).find()
    check("CFG 引数がなければ同じ場所の設定を使い、そこで実行する", app.shows(f"\n{HERE}"), app.text())
    app.close()


def scene_failure():
    """サーバーの終了と設定の誤り"""
    app = App(config("exit", "start = 'echo dying& exit 3'", log='font = "No Such Font"')).find()
    check("OUT-12 ないフォントを知らせる", app.shows("No Such Font"))
    brightness = lambda: max(max(row) for row in app.pixels()[:app.line_height()])
    check("OUT-12 ないフォントの知らせを灰色で示す", until(lambda: 60 < brightness() < 150, 2), brightness())
    check("RUN-3 終了コードを示す", app.shows("終了コード 3"))
    check("RUN-3 WIN-1 停止を示して残る", until(lambda: app.title().endswith("（停止）"), 2), app.title())
    user.PostMessageW(app.view, WM_KEYDOWN, VK_F5, 1 << 30)
    check("RUN-7 F5 を押し続けても再起動を繰り返さない", not app.shows("終了コード 3", count=2, limit=1))
    user.PostMessageW(app.view, WM_KEYDOWN, VK_F5, 0)
    check("RUN-7 F5 で再起動する", app.shows("終了コード 3", count=2))
    check("終了した後も閉じられる", app.close())
    app = App(config("nofont", SERVER, log='font = ""')).find()
    check("OUT-12 空のフォント名も知らせる", app.shows("フォント「」がない"), app.text())
    app.close()
    broken = HERE / "broken.toml"
    broken.write_text("[command", encoding="utf-8")
    remote = Path(f"\\\\?\\{config('remote', SERVER)}")
    for name, path in (("CFG-5 誤った設定", broken), ("CFG-4 ない設定", HERE / "none.toml"), ("CFG-6 ネットワーク上の設定", remote)):
        app = App(path)
        dialog = until(lambda: user.FindWindowExW(None, None, "#32770", "tailpane"), 5)
        shown = until(lambda: path.name in " ".join(static_texts(dialog)), 3)
        check(f"{name}のパスを示す", shown, static_texts(dialog))
        user.PostMessageW(dialog, WM_CLOSE, 0, 0)
        check(f"{name}で終了する", app.exited())


def scene_lifecycle():
    """再起動、終了、位置の復元"""
    mark = HERE / "stopped.txt"
    stops = lambda: mark.read_text().count("x") if mark.exists() else 0
    command = f"{SERVER}\nstop = 'echo x>>\"{mark}\"'\nstop_timeout_sec = 1"
    path = config("lifecycle", command)
    app = App(path).find()
    app.shows("\nup")
    check("RUN-6 2 つ目はすぐ終わる", App(path).exited(2))
    check("RUN-6 同じウィンドウで再起動する", app.shows("> echo up", count=2) and stops() == 1, stops())
    boxes = user.GetWindowLongW(W.HWND(app.window), GWL_STYLE) & (WS_MINIMIZEBOX | WS_MAXIMIZEBOX)
    check("WIN-4 最大化ボタンを使えなくする", boxes == WS_MINIMIZEBOX, hex(boxes))
    user.MoveWindow(W.HWND(app.window), 140, 90, 700, 420, True)
    normal = app.rect()
    check("END-1 END-2 END-9 停止コマンドの後に閉じる", app.close() and stops() == 2, stops())
    app = App(path).find()
    check("WIN-2 位置と大きさを戻す", app.rect() == normal, f"{normal} {app.rect()}")
    app.show(SW_MAXIMIZE)
    app.close()
    app = App(path).find()
    check("WIN-2 最大化を戻す", bool(user.IsZoomed(W.HWND(app.window))))
    app.show(SW_RESTORE)
    check("WIN-2 最大化の前の大きさも戻す", app.rect() == normal, f"{normal} {app.rect()}")
    user.PostMessageW(app.view, WM_KEYDOWN, VK_F5, 0)
    check("WIN-1 再起動のための停止中であることを示す", until(lambda: app.title().endswith("（停止中）"), 2), app.title())
    user.PostMessageW(app.window, WM_CLOSE, 0, 0)
    check("WIN-1 閉じるとシャットダウン中と示す", until(lambda: app.title().endswith("（シャットダウン中）"), 2), app.title())
    user.PostMessageW(app.view, WM_KEYDOWN, VK_F5, 0)
    check("WIN-1 END-4 再起動に変えると停止中に戻す", until(lambda: app.title().endswith("（停止中）"), 2), app.title())
    app.shows("> echo up", count=2)
    before = stops()
    user.SendMessageW(app.window, WM_QUERYENDSESSION, 0, LOGOFF)
    user.SendMessageW(app.window, WM_ENDSESSION, 1, LOGOFF)
    check("END-5 サインアウトで停止コマンドを実行する", stops() == before + 1, stops())
    kernel.TerminateProcess(app.process, 1)
    slow = f"{SERVER}\nstop = 'echo stopping& ping -n 3 127.0.0.1 >nul'\nstop_timeout_sec = 3"
    app = App(config("signout", slow)).find()
    app.shows("\nup")
    user.PostMessageW(app.window, WM_ENDSESSION, 1, LOGOFF)
    shown = until(lambda: app.title().endswith("（シャットダウン中）"), 2)
    check("WIN-1 サインアウトの間もシャットダウン中と示す", shown and not app.exited(0), app.title())
    check("OUT-1 サインアウトの間も停止コマンドの出力を示す", app.shows("\nstopping", limit=1) and not app.exited(0))
    app.exited()
    beat = HERE / "beat"
    code = f"import time, pathlib\nwhile True: pathlib.Path(r'{beat}').write_text(str(time.time())); time.sleep(.05)\n"
    app = App(config("orphan", script("orphan", code))).find()
    until(beat.exists, 5)
    kernel.TerminateProcess(app.process, 1)
    time.sleep(0.5)
    last = beat.read_text()
    time.sleep(0.5)
    check("END-6 強制終了で子も終わる", beat.read_text() == last)


def scene_container():
    """WSLC のコンテナの起動、再起動、停止、回収"""
    remains = lambda: CONTAINER in subprocess.run(["wslc", "ps", "-a"], capture_output=True).stdout.decode(errors="replace")
    path = config("container", (
        f'before = "wslc stop {CONTAINER} >nul 2>&1 & exit 0"\n'
        f'start = "wslc run --rm --name {CONTAINER} tailpane-test"\nstop = "wslc stop {CONTAINER}"'
    ))
    try:
        app = App(path).find()
        check("RUN-1 コンテナを起動する", app.shows("\nready", limit=20), app.text())
        check("OUT-1 コンテナの標準エラーも表示する", app.shows("warning"))
        check("OUT-6 コンテナの出力でも同じ行を書き換える", app.shows("load 100%") and "load 50%" not in app.text())
        user.PostMessageW(app.view, WM_KEYDOWN, VK_F5, 0)
        check("RUN-5 コンテナを止めてから起動し直す", app.shows("\nready", count=2, limit=20) and app.text().count("\nstopped") == 1, app.text())
        check("END-1 閉じるとコンテナも止まる", app.close(20) and not remains())
        app = App(path).find()
        app.shows("\nready", limit=20)
        kernel.TerminateProcess(app.process, 1)
        app.exited()
        check("END-6 強制終了ではコンテナが残る", remains())
        direct = config("container-direct", (
            f'before = "wslc stop {CONTAINER} >nul 2>&1 & exit 0"\n'
            f"start = 'wslc run --rm --name {CONTAINER} -v \"%CD%:/work\" tailpane-test'\nstart_direct = true\n"
            f'stop = "wslc stop {CONTAINER}"'
        ))
        app = App(direct).find()
        check("RUN-1 RUN-11 残ったコンテナを before で回収し、直接起動する", app.shows("\nready", limit=20), app.text())
        check("END-1 直接起動したコンテナも閉じると止まる", app.close(20) and not remains())
    finally:
        subprocess.run(["wslc", "stop", CONTAINER], capture_output=True)


def scene_menu():
    """右クリックのメニュー"""
    app = App(config("menu", SERVER)).find()
    app.shows("\nup")
    menu = lambda: user.FindWindowExW(None, None, "#32768", None)
    for message in (WM_RBUTTONDOWN, WM_RBUTTONUP):
        user.PostMessageW(app.view, message, 0, 40 << 16 | 40)
    popup = until(menu, 2)
    items = [text.split("(")[0] for text, enabled in menu_items(popup) if enabled and text] if popup else []
    check("RUN-7 OUT-19 右クリックでメニューが出る", items == ["コピー", "すべて選択", "末尾へ移動", "サーバーを再起動"], items)
    user.PostMessageW(app.window, WM_KEYDOWN, ord("R"), 0)
    check("RUN-7 メニューから再起動する", app.shows("> echo up", count=2, limit=4))
    left, top, _, _ = app.rect()
    points = [y << 16 | (left + 100) for y in range(top, top + 100)]
    caption = next(point for point in points if user.SendMessageW(app.window, WM_NCHITTEST, 0, point) == HTCAPTION)
    user.PostMessageW(app.window, WM_CONTEXTMENU, app.window, caption)
    popup = until(menu, 2)
    first = user.GetMenuItemID(W.HMENU(user.SendMessageW(popup, MN_GETHMENU, 0, 0)), 0) if popup else None
    check("タイトルバーの右クリックでシステムメニューが出る", first == SC_RESTORE, first)
    user.PostMessageW(app.window, WM_KEYDOWN, VK_ESCAPE, 0)
    until(lambda: not menu(), 2)
    app.close()


def scene_tray():
    """通知領域への常駐（tray は既定のまま）"""
    tray, mark, go = FakeTray(), HERE / "stopped.txt", HERE / "go"
    code = ROWS + f"rows(0, 100)\nwhile not pathlib.Path(r'{go}').exists(): time.sleep(.02)\nrows(100, 200)\ntime.sleep(1000)\n"
    command = f"{script('tray', code)}\nstop = 'echo x>>\"{mark}\"'\nstop_timeout_sec = 1"
    path = config("tray", command, window='title = "常駐"', tray="")
    app = App(path).find()
    app.shows("row 0000099")
    check("WIN-5 通知領域にアイコンを出す", tray.calls[:2] == [NIM_ADD, NIM_SETVERSION] and tray.version == 4, tray.calls)
    owner = user.GetWindow(W.HWND(app.window), GW_OWNER)
    check("WIN-5 タスクバーに出さない", owner and not user.IsWindowVisible(W.HWND(owner)), owner)
    check("WIN-9 アイコンにタイトルを付ける", tray.title == "常駐", tray.title)

    user.PostMessageW(app.window, WM_CLOSE, 0, 0)
    hidden = until(lambda: not app.visible(), 2)
    go.touch()
    check("WIN-6 閉じると隠れて動き続ける", hidden and not app.exited(0.5) and not mark.exists())
    tray.act(NIN_SELECT)
    check("WIN-7 アイコンのクリックで開く", until(app.visible, 2) and app.input_state().active == app.window)
    check("OUT-8 WIN-11 隠れている間の行も表示して末尾にいる", app.shows("row 0000199") and app.lines_below() == 0, app.lines_below())
    user.PostMessageW(app.window, WM_SYSCOMMAND, SC_MINIMIZE, 0)
    check("WIN-6 最小化でも隠れる", until(lambda: not app.visible(), 2))
    tray.act(NIN_SELECT)
    check("WIN-7 最小化で隠れた後も元の大きさで開く", until(app.visible, 2) and not user.IsIconic(W.HWND(app.window)))
    app.show(SW_MINIMIZE)
    check("WIN-6 ほかのアプリが最小化しても隠れる", until(lambda: not app.visible(), 2))

    calls = len(tray.calls)
    user.PostMessageW(owner, user.RegisterWindowMessageW("TaskbarCreated"), 0, 0)
    check("WIN-10 通知領域が作り直されたら出し直す", until(lambda: NIM_ADD in tray.calls[calls:], 2), tray.calls[calls:])

    def choose(key):
        """アイコンのメニューから項目を選ぶ操作"""
        tray.act(WM_CONTEXTMENU)
        shown = until(lambda: user.FindWindowExW(None, None, "#32768", None), 2)
        user.PostMessageW(app.window, WM_KEYDOWN, ord(key), 0)
        return shown

    tray.act(WM_CONTEXTMENU)
    popup = until(lambda: user.FindWindowExW(None, None, "#32768", None), 2)
    items = menu_items(popup) if popup else []
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    names = [f"tailpane v{version}", "開く(&O)", "サーバーを再起動(&R)", "設定ファイルを開く(&S)", "終了(&X)"]
    check("WIN-8 メニューの項目を上から順に出す", [item for item in items if item[0]] == [(name, True) for name in names], items)
    user.PostMessageW(app.window, WM_KEYDOWN, VK_ESCAPE, 0)
    until(lambda: not user.FindWindowExW(None, None, "#32768", None), 2)
    check("WIN-8 アイコンの右クリックでメニューを出して開く", choose("O") and until(app.visible, 2))
    choose("R")
    check("WIN-9 状態をアイコンにも出す", until(lambda: tray.title == "常駐（停止中）", 2), tray.title)
    check("WIN-8 メニューから再起動する", until(lambda: tray.title == "常駐", 5) and mark.read_text().count("x") == 1, tray.title)
    choose("X")
    check("WIN-8 END-1 メニューから終了する", app.exited() and mark.read_text().count("x") == 2)
    check("WIN-5 終了するとアイコンを消す", tray.calls[-1] == NIM_DELETE, tray.calls)

    app = App(path).find()
    app.shows("row 0000199")
    user.PostMessageW(app.window, WM_CLOSE, 0, 0)
    until(lambda: not app.visible(), 2)
    user.SendMessageW(app.window, WM_QUERYENDSESSION, 0, LOGOFF)
    user.SendMessageW(app.window, WM_ENDSESSION, 0, LOGOFF)
    check("END-5 サインアウトが取り消されたら隠れたまま", not app.visible())
    user.PostMessageW(app.window, WM_ENDSESSION, 1, LOGOFF)
    check("END-5 隠れていても、サインアウトの間はウィンドウを出す", until(app.visible, 0.8) and not app.exited(0))
    check("END-5 隠れていても、サインアウトで停止コマンドを実行する", app.exited() and mark.read_text().count("x") == 3)

    app = App(path).find()
    app.shows("row 0000199")
    owner = user.GetWindow(W.HWND(app.window), GW_OWNER)
    for window in (app.window, owner):
        user.PostMessageW(W.HWND(window), WM_CLOSE, 0, 0)
    check("END-11 全ウィンドウを閉じると停止コマンドを実行して終わる", app.exited() and mark.read_text().count("x") == 4, mark.read_text())


def scene_tray_retry():
    """通知領域への登録の失敗とやり直し"""
    tray = FakeTray(refusals=1)
    path = config("retry", SERVER, tray="")
    app = App(path).find()
    check("WIN-12 アイコンの登録に失敗したらやり直す", until(lambda: tray.version == 4, 5), tray.calls)
    time.sleep(1.5)
    check("WIN-12 登録できたらやり直しを止める", tray.calls.count(NIM_ADD) == 2, tray.calls)
    App(path, option="--quit").exited()
    app.exited()


def scene_quit():
    """コマンドラインからの終了"""
    FakeTray()
    mark = HERE / "stopped.txt"
    path = config("quit", f"{SERVER}\nstop = 'echo x>>\"{mark}\"'\nstop_timeout_sec = 1", window='show = "minimized"', tray="")
    app = App(path)
    check("WIN-3 常駐して minimized で始めるとウィンドウを出さない", not until(app._found, 1.5) and not app.exited(0))
    order = App(path, option="--quit")
    check("END-7 --quit で終了させる", order.exit_code() == 0 and app.exited(0) and mark.exists(), mark.exists())
    check("END-7 動いていなければ何もしない", App(path, option="--quit").exit_code() == 0)
    app = App(config("other", SERVER)).find()
    App(path, option="--quit").exited()
    check("END-7 別の設定ファイルの tailpane は終わらせない", not app.exited(0.3))
    app.close()
    wrong = subprocess.run([EXE, "--quit", HERE / "none.toml"], capture_output=True, timeout=10)
    check("END-8 設定ファイルがなければ標準エラーに示す", wrong.returncode == 1 and "none.toml" in wrong.stderr.decode(), wrong)
    path = config("cancel", f"{SERVER}\nstop = 'ping -n 3 127.0.0.1 >nul'\nstop_timeout_sec = 3")
    app = App(path).find()
    app.shows("\nup")
    order = subprocess.Popen([EXE, "--quit", path], stderr=subprocess.PIPE)
    until(lambda: app.title().endswith("（シャットダウン中）"), 2)
    again = App(path)
    ended = until(lambda: order.poll() is not None, 5)
    reason = order.stderr.read().decode() if ended else ""
    check("END-10 終了を待つ間に再起動を求められたら標準エラーに示して終わる", order.poll() == 1 and "再起動" in reason, (order.poll(), reason))
    check("END-4 RUN-6 --quit の後の起動に従って再起動する", again.exit_code() == 0 and app.shows("> echo up", count=2) and not app.exited(0))
    app.close()


def scene_overlap():
    """終わりかけの tailpane に重なった起動"""
    tray = FakeTray(delete_delay=1.5)
    path = config("overlap", SERVER, tray="")
    app = App(path).find()
    app.shows("\nup")
    App(path, option="--quit")
    until(lambda: NIM_DELETE in tray.calls, 5)
    late = App(path)
    waited = not late.exited(0.5) and not app.exited(0)
    check("RUN-10 先の tailpane が終わるのを待って起動する", waited and app.exited() and until(late._found, 5), waited)
    check("RUN-10 待った後に起動したサーバーを動かし続ける", not late.exited(0.5))
    App(path, option="--quit").exited()
    late.exited()


def scene_monitors():
    """画面ごとの位置の復元"""
    areas = monitors()
    path = config("monitors", SERVER)
    for number, (left, top, _, _) in enumerate(areas, 1):
        app = App(path).find()
        app.show(SW_RESTORE)
        for _ in range(2):
            user.MoveWindow(W.HWND(app.window), left + 60, top + 60, 800, 500, True)
            time.sleep(0.3)
        normal = app.rect()
        app.close()
        app = App(path).find()
        check(f"WIN-2 画面 {number}/{len(areas)} の位置と大きさを戻す", app.rect() == normal, f"{normal} {app.rect()}")
        app.show(SW_MAXIMIZE)
        maximized = app.rect()
        app.close()
        app = App(path).find()
        check(f"WIN-2 画面 {number}/{len(areas)} の最大化を戻す", app.rect() == maximized, f"{maximized} {app.rect()}")
        app.show(SW_RESTORE)
        check(f"WIN-2 画面 {number}/{len(areas)} の最大化の前へ戻す", app.rect() == normal, f"{normal} {app.rect()}")
        app.close()


def scene_load():
    """待機中と、ログが流れている間の CPU とメモリ"""
    go = HERE / "go"
    code = ROWS + f"rows(0, 1000)\nwhile not pathlib.Path(r'{go}').exists(): time.sleep(.02)\nrows(1000, 100000, .01)\n"
    app = App(config("load", script("load", code))).find()
    app.shows("row 0000999")
    time.sleep(1)

    def cpu_percent():
        """10 秒間の CPU 使用率（1 コアを使い切ると 100%）"""
        start, before = time.monotonic(), app.cpu_seconds()
        time.sleep(10)
        return (app.cpu_seconds() - before) / (time.monotonic() - start) * 100

    def last_row():
        """表示している最後の行の番号"""
        return int(re.findall(r"row (\d{7})", app.text())[-1])

    measure("OUT-13 待機中の CPU", cpu_percent(), 0.2, "%")
    measure("待機中のメモリ", app.private_mb(), 8, "MB")
    go.touch()
    time.sleep(1)
    first = last_row()
    used = cpu_percent()
    rate = (last_row() - first) / 10
    check("計測の間に毎秒 50 行以上が届く", rate >= 50, rate)
    measure("毎秒約 100 行を流す間の CPU", used, 5, "%")
    measure("毎秒約 100 行を流した後のメモリ", app.private_mb(), 10, "MB")
    app.close()


def scene_memory():
    """大量の出力での CPU とメモリ"""
    code = (
        "import sys, time\nout = sys.stdout.buffer\nfor part in range(100):\n"
        "    out.write(''.join(f'\\x1b[32m{part * 10000 + i:07d}\\x1b[0m ログの行が続いてもメモリは増えない 1.29 秒\\n'"
        " for i in range(10000)).encode())\n    time.sleep(.1)\nprint('flood-end')\ntime.sleep(1000)\n"
    )
    app = App(config("memory", script("memory", code), log="max_lines = 10000")).find()
    while not app.shows("flood-end", limit=0) and app.cpu_seconds() < 60:
        time.sleep(1)
    check("OUT-3 100 万行を流し終える", app.shows("flood-end"))
    measure("OUT-3 100 万行を流す間の最大のメモリ", app.peak_mb() or float("inf"), 40, "MB")
    measure("100 万行を流すのに使った CPU 時間", app.cpu_seconds(), 20, " 秒")
    app.close()


def scene_backlog():
    """最小化している間にたまった、色の多い行の表示と、その後の追加"""
    ready, go, added = HERE / "ready", HERE / "go", HERE / "added"
    code = (
        "import pathlib, sys, time\nline = ''.join(f'\\x1b[3{1 + i % 6}mcolor\\x1b[0m ' for i in range(20)) + '\\n'\n"
        "sys.stdout.write(line * 10000 + 'backlog-end\\n')\nsys.stdout.flush()\n"
        f"pathlib.Path(r'{ready}').touch()\nwhile not pathlib.Path(r'{go}').exists(): time.sleep(.02)\n"
        "for i in range(30): print(f'added {i}'); time.sleep(.1)\n"
        f"pathlib.Path(r'{added}').touch()\ntime.sleep(1000)\n"
    )
    app = App(config("backlog", script("backlog", code), log="max_lines = 10000", window='show = "minimized"')).find()
    filled = until(ready.exists, 20)
    time.sleep(1)
    before = app.cpu_seconds()
    app.show(SW_RESTORE)
    check("たまった行を表示する", filled and app.shows("backlog-end", limit=20))
    measure("たまった 1 万行を表示するのに使った CPU 時間", app.cpu_seconds() - before, 2, " 秒")
    time.sleep(0.5)
    before = app.cpu_seconds()
    go.touch()
    until(added.exists, 20)
    time.sleep(0.5)
    used = app.cpu_seconds() - before
    shown = app.text()
    check("OUT-3 上限に達したログに 30 行を足す", shown.count("added ") == 30 and shown.count("\r") == 10000, shown.count("\r"))
    measure("上限に達したログに 30 行を足すのに使った CPU 時間", used, 0.5, " 秒")
    app.close()


SCENES = {name.removeprefix("scene_"): scene for name, scene in globals().copy().items() if name.startswith("scene_")}


def tie_children():
    """この場面が終わったとき、起動したプロセスも必ず終わらせる設定"""
    job = W.HANDLE(kernel.CreateJobObjectW(None, None))
    limits = C.create_string_buffer(144)
    struct.pack_into("<I", limits, 16, 0x2000)
    assert kernel.SetInformationJobObject(job, 9, limits, 144), C.get_last_error()
    assert kernel.AssignProcessToJobObject(job, W.HANDLE(-1)), C.get_last_error()


def run_scene(name):
    """見えないデスクトップでの 1 場面の実行"""
    global DESKTOP_HANDLE
    tie_children()
    desktop = user.CreateDesktopW(DESKTOP, None, None, 0, 0x10000000, None)
    assert desktop and user.SetThreadDesktop(desktop), C.get_last_error()
    DESKTOP_HANDLE = desktop
    SCENES[name]()
    return failed


sys.stdout.reconfigure(encoding="utf-8")
failed = False
if len(sys.argv) == 3 and sys.argv[1] == "--scene":
    with tempfile.TemporaryDirectory(prefix="tailpane-ui-", ignore_cleanup_errors=True) as folder:
        HERE = Path(folder)
        os.environ["LOCALAPPDATA"] = folder
        sys.exit(run_scene(sys.argv[2]))

runs = {
    name: subprocess.Popen(
        [sys.executable, "-X", "utf8", __file__, "--scene", name],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8",
    )
    for name in sys.argv[1:] or SCENES
}
for name, run in runs.items():
    try:
        output, _ = run.communicate(timeout=60)
    except subprocess.TimeoutExpired:
        run.kill()
        output = f"{run.communicate()[0]}FAIL 60 秒以内に終わらない\n"
        if name == "container":
            with contextlib.suppress(subprocess.TimeoutExpired):
                subprocess.run(["wslc", "stop", CONTAINER], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)
    print(f"== {name}\n{output}", end="")
sys.exit(any(run.returncode for run in runs.values()))
