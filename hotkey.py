# -*- coding: utf-8 -*-
"""全局低级键盘钩子：拦截 Win+H（或自定义组合键）并触发回调

Windows 11 默认把 Win+H 分配给系统「语音键入」，这里用 WH_KEYBOARD_LL
在系统看到按键之前把它吃掉，这样只会启动我们自己的语音输入。
"""
import ctypes
import ctypes.wintypes as wt
import threading

import inject

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

WH_KEYBOARD_LL = 13
WM_KEYDOWN = 0x0100
WM_KEYUP = 0x0101
WM_SYSKEYDOWN = 0x0104
WM_SYSKEYUP = 0x0105
WM_QUIT = 0x0012
LLKHF_INJECTED = 0x10

VK_LWIN = 0x5B
VK_RWIN = 0x5C
VK_LCONTROL = 0xA2
VK_CONTROL = 0x11
VK_MENU = 0x12
VK_SHIFT = 0x10

MOD_VKS = {
    "ctrl": (VK_CONTROL,),
    "alt": (VK_MENU,),
    "shift": (VK_SHIFT,),
}

# typedef LRESULT (CALLBACK *HOOKPROC)(int, WPARAM, LPARAM);
HOOKPROC = ctypes.CFUNCTYPE(ctypes.c_ssize_t, ctypes.c_int, wt.WPARAM, wt.LPARAM)


class KBDLLHOOKSTRUCT(ctypes.Structure):
    _fields_ = [
        ("vkCode", wt.DWORD),
        ("scanCode", wt.DWORD),
        ("flags", wt.DWORD),
        ("time", wt.DWORD),
        ("dwExtraInfo", ctypes.c_void_p),
    ]


user32.SetWindowsHookExW.restype = wt.HHOOK
user32.SetWindowsHookExW.argtypes = [ctypes.c_int, HOOKPROC, wt.HINSTANCE, wt.DWORD]
user32.CallNextHookEx.restype = ctypes.c_ssize_t
user32.CallNextHookEx.argtypes = [wt.HHOOK, ctypes.c_int, wt.WPARAM, wt.LPARAM]
user32.GetMessageW.argtypes = [ctypes.POINTER(wt.MSG), wt.HWND, wt.UINT, wt.UINT]
user32.PostThreadMessageW.argtypes = [wt.DWORD, wt.UINT, wt.WPARAM, wt.LPARAM]


def parse_hotkey(s):
    parts = [p.strip().lower() for p in str(s).replace(" ", "").split("+") if p.strip()]
    if not parts:
        raise ValueError("空快捷键")
    mods = set(parts[:-1])
    key = parts[-1]
    if key in ("win", "ctrl", "alt", "shift"):
        raise ValueError("快捷键缺少主键: %s" % s)
    if len(key) == 1 and key.isalnum():
        vk = ord(key.upper())
    elif key.startswith("f") and key[1:].isdigit() and 1 <= int(key[1:]) <= 12:
        vk = 0x70 + int(key[1:]) - 1
    else:
        raise ValueError("不支持的按键: %s" % key)
    for m in mods:
        if m not in ("win", "ctrl", "alt", "shift"):
            raise ValueError("不支持的修饰键: %s" % m)
    return mods, vk


class HotkeyListener:
    def __init__(self, hotkey, callback, process_injected=False):
        self.mods, self.vk = parse_hotkey(hotkey)
        self.callback = callback
        self.process_injected = process_injected
        self._thread = None
        self._hook = None
        self._proc = None
        self._tid = None
        self._ready = threading.Event()
        self._win_down = False
        self._win_combo_used = False
        self._swallow_key = None

    def start(self, wait=3.0):
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()
        self._ready.wait(wait)

    def stop(self):
        if self._tid:
            user32.PostThreadMessageW(self._tid, WM_QUIT, 0, 0)

    def _run(self):
        self._tid = kernel32.GetCurrentThreadId()
        self._proc = HOOKPROC(self._hook_proc)
        self._hook = user32.SetWindowsHookExW(WH_KEYBOARD_LL, self._proc, None, 0)
        self._ready.set()
        msg = wt.MSG()
        while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
            user32.TranslateMessage(ctypes.byref(msg))
            user32.DispatchMessageW(ctypes.byref(msg))

    # ---- 钩子内部 ----
    def _mods_match(self):
        have = set()
        if self._win_down:
            have.add("win")
        for name, vks in MOD_VKS.items():
            for vk in vks:
                if user32.GetAsyncKeyState(vk) & 0x8000:
                    have.add(name)
                    break
        return have == self.mods

    def _mask_start_menu(self):
        """Win 被当成组合键用过时，补一个 Ctrl 敲击再发 Win 抬起，避免弹出开始菜单"""
        try:
            inject.send_inputs([
                inject._vk_event(VK_LCONTROL),
                inject._vk_event(VK_LCONTROL, True),
                inject._vk_event(VK_LWIN, True),
            ])
        except Exception:
            pass

    def _hook_proc(self, nCode, wParam, lParam):
        if nCode < 0:
            return user32.CallNextHookEx(None, nCode, wParam, lParam)
        kb = ctypes.cast(lParam, ctypes.POINTER(KBDLLHOOKSTRUCT)).contents
        if (kb.flags & LLKHF_INJECTED) and not self.process_injected:
            return user32.CallNextHookEx(None, nCode, wParam, lParam)

        vk = kb.vkCode
        down = wParam in (WM_KEYDOWN, WM_SYSKEYDOWN)
        up = wParam in (WM_KEYUP, WM_SYSKEYUP)

        # 跟踪 Win 键（物理按下/抬起）
        if vk in (VK_LWIN, VK_RWIN):
            if down:
                self._win_down = True
                return user32.CallNextHookEx(None, nCode, wParam, lParam)
            if up:
                self._win_down = False
                if self._win_combo_used:
                    self._win_combo_used = False
                    if "win" in self.mods:
                        # 吞掉物理 Win 抬起，自行补发干净的事件序列
                        self._mask_start_menu()
                        return 1
                    return user32.CallNextHookEx(None, nCode, wParam, lParam)

        if vk == self.vk:
            if down:
                if self._swallow_key == vk:
                    return 1  # 按住不放的自动重复，一并吞掉
                if self._mods_match():
                    self._swallow_key = vk
                    if "win" in self.mods:
                        self._win_combo_used = True
                    try:
                        self.callback()
                    except Exception:
                        pass
                    return 1
            elif up and self._swallow_key == vk:
                self._swallow_key = None
                return 1

        return user32.CallNextHookEx(None, nCode, wParam, lParam)