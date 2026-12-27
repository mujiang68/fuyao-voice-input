# -*- coding: utf-8 -*-
"""把识别出的文字送进当前光标所在的窗口：剪贴板粘贴 或 模拟打字"""
import ctypes
import ctypes.wintypes as wt
import time

user32 = ctypes.WinDLL("user32", use_last_error=True)

KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_UNICODE = 0x0004

VK_CONTROL = 0x11
VK_MENU = 0x12
VK_RETURN = 0x0D
VK_V = 0x56


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", wt.WORD),
        ("wScan", wt.WORD),
        ("dwFlags", wt.DWORD),
        ("time", wt.DWORD),
        ("dwExtraInfo", ctypes.c_size_t),
    ]


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [
        ("dx", wt.LONG),
        ("dy", wt.LONG),
        ("mouseData", wt.DWORD),
        ("dwFlags", wt.DWORD),
        ("time", wt.DWORD),
        ("dwExtraInfo", ctypes.c_size_t),
    ]


class INPUTUNION(ctypes.Union):
    _fields_ = [("mi", MOUSEINPUT), ("ki", KEYBDINPUT)]


class INPUT(ctypes.Structure):
    _fields_ = [("type", wt.DWORD), ("u", INPUTUNION)]


INPUT_KEYBOARD = 1


def _key_input(vk=0, scan=0, flags=0):
    inp = INPUT()
    inp.type = INPUT_KEYBOARD
    inp.u.ki.wVk = vk
    inp.u.ki.wScan = scan
    inp.u.ki.dwFlags = flags
    inp.u.ki.time = 0
    inp.u.ki.dwExtraInfo = 0
    return inp


def _vk_event(vk, up=False):
    scan = user32.MapVirtualKeyW(vk, 0) & 0xFF
    flags = KEYEVENTF_KEYUP if up else 0
    return _key_input(vk=vk, scan=scan, flags=flags)


def _unicode_event(code, up=False):
    flags = KEYEVENTF_UNICODE | (KEYEVENTF_KEYUP if up else 0)
    return _key_input(vk=0, scan=code, flags=flags)


def send_inputs(events):
    if not events:
        return 0
    n = len(events)
    arr = (INPUT * n)(*events)
    return user32.SendInput(n, arr, ctypes.sizeof(INPUT))


def type_text(text, interval=0.0):
    """逐字符模拟键盘输入（Unicode），兼容大部分输入框"""
    data = text.encode("utf-16-le")
    events = []
    for i in range(0, len(data), 2):
        code = data[i] | (data[i + 1] << 8)
        events.append(_unicode_event(code, False))
        events.append(_unicode_event(code, True))
        if len(events) >= 40:
            send_inputs(events)
            events = []
            if interval:
                time.sleep(interval)
    if events:
        send_inputs(events)


def _get_clipboard_text():
    import win32clipboard
    import win32con
    for _ in range(10):
        try:
            win32clipboard.OpenClipboard()
            try:
                if win32clipboard.IsClipboardFormatAvailable(win32con.CF_UNICODETEXT):
                    return win32clipboard.GetClipboardData(win32con.CF_UNICODETEXT)
                return None
            finally:
                win32clipboard.CloseClipboard()
        except Exception:
            time.sleep(0.03)
    return None


def _set_clipboard_text(text):
    import win32clipboard
    import win32con
    last = None
    for _ in range(15):
        try:
            win32clipboard.OpenClipboard()
            try:
                win32clipboard.EmptyClipboard()
                win32clipboard.SetClipboardData(win32con.CF_UNICODETEXT, text)
                return
            finally:
                win32clipboard.CloseClipboard()
        except Exception as e:
            last = e
            time.sleep(0.03)
    raise RuntimeError("无法写入剪贴板: %r" % (last,))


def send_enter():
    send_inputs([_vk_event(VK_RETURN), _vk_event(VK_RETURN, True)])


def paste_text(text, restore=True, press_enter=False):
    """把文字放进剪贴板并 Ctrl+V 粘贴到当前窗口；可选恢复原剪贴板文字"""
    old = None
    if restore:
        try:
            old = _get_clipboard_text()
        except Exception:
            old = None
    _set_clipboard_text(text)
    time.sleep(0.04)
    send_inputs([
        _vk_event(VK_CONTROL),
        _vk_event(VK_V),
        _vk_event(VK_V, True),
        _vk_event(VK_CONTROL, True),
    ])
    if press_enter:
        time.sleep(0.06)
        send_enter()
    if restore and old is not None:
        time.sleep(0.35)
        try:
            if _get_clipboard_text() == text:
                _set_clipboard_text(old)
        except Exception:
            pass