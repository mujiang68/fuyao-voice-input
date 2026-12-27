# -*- coding: utf-8 -*-
"""屏幕底部的听写浮窗（不抢焦点）和系统托盘图标"""
import ctypes
import ctypes.wintypes as wt
import threading

import tkinter as tk
from PIL import Image, ImageDraw, ImageFont
import pystray

user32 = ctypes.WinDLL("user32", use_last_error=True)

SW_HIDE = 0
SW_SHOWNOACTIVATE = 4
GWL_EXSTYLE = -20
WS_EX_TOOLWINDOW = 0x00000080
WS_EX_NOACTIVATE = 0x08000000

HWND_TOPMOST = -1
SWP_NOSIZE = 0x0001
SWP_NOMOVE = 0x0002
SWP_NOACTIVATE = 0x0010

if hasattr(user32, "GetWindowLongPtrW"):
    _get_long = user32.GetWindowLongPtrW
    _get_long.restype = ctypes.c_ssize_t
    _get_long.argtypes = [wt.HWND, ctypes.c_int]
    _set_long = user32.SetWindowLongPtrW
    _set_long.restype = ctypes.c_ssize_t
    _set_long.argtypes = [wt.HWND, ctypes.c_int, ctypes.c_ssize_t]
else:  # 32 位 Python
    _get_long = user32.GetWindowLongW
    _set_long = user32.SetWindowLongW

user32.GetAncestor.restype = wt.HWND
user32.GetAncestor.argtypes = [wt.HWND, wt.UINT]


def make_icon_image(recording=False, size=64):
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    bg = (225, 29, 72, 255) if recording else (37, 99, 235, 255)
    d.rounded_rectangle((2, 2, size - 3, size - 3), radius=14, fill=bg)
    font = None
    for name in ("msyhbd.ttc", "msyh.ttc", "simhei.ttf"):
        try:
            font = ImageFont.truetype(r"C:\Windows\Fonts" + "\\" + name, int(size * 0.6))
            break
        except Exception:
            continue
    try:
        d.text((size // 2, size // 2 + 1), "语", font=font, fill=(255, 255, 255, 255), anchor="mm")
    except Exception:
        d.ellipse((size * 0.32, size * 0.2, size * 0.68, size * 0.55), fill=(255, 255, 255, 255))
        d.rectangle((size * 0.44, size * 0.5, size * 0.56, size * 0.72), fill=(255, 255, 255, 255))
    return img


class Overlay:
    W, H = 660, 116
    BG = "#18181b"

    def __init__(self, root):
        self.root = root
        self.visible = False
        self._text = ""
        root.overrideredirect(True)
        root.attributes("-topmost", True)
        try:
            root.attributes("-alpha", 0.0)  # 布局完成前完全透明，避免闪现
        except Exception:
            pass
        root.configure(bg=self.BG)

        header = tk.Frame(root, bg=self.BG)
        header.pack(fill="x", padx=16, pady=(9, 0))
        self.dot = tk.Canvas(header, width=10, height=10, bg=self.BG, highlightthickness=0)
        self.dot.pack(side="left")
        self.dot_id = self.dot.create_oval(1, 1, 9, 9, fill="#22c55e", outline="")
        self.lbl_status = tk.Label(
            header, text="", font=("Microsoft YaHei UI", 9), fg="#a1a1aa", bg=self.BG, anchor="w"
        )
        self.lbl_status.pack(side="left", padx=(6, 0))
        self.lbl_hint = tk.Label(
            header, text="", font=("Microsoft YaHei UI", 9), fg="#71717a", bg=self.BG, anchor="e"
        )
        self.lbl_hint.pack(side="right")

        self.lbl_text = tk.Label(
            root, text="", font=("Microsoft YaHei UI", 12), fg="#f4f4f5", bg=self.BG,
            anchor="w", justify="left", wraplength=self.W - 36, height=2,
        )
        self.lbl_text.pack(fill="x", padx=16, pady=(6, 0))
        self.lbl_interim = tk.Label(
            root, text="", font=("Microsoft YaHei UI", 12), fg="#8b8b95", bg=self.BG,
            anchor="w", justify="left", wraplength=self.W - 36,
        )
        self.lbl_interim.pack(fill="x", padx=16, pady=(2, 0))

        # 底部电平条：说话时应该跟着动，不动说明话筒没收到声音
        self.meter = tk.Canvas(root, height=4, bg="#27272a", highlightthickness=0)
        self.meter.pack(fill="x", padx=16, pady=(6, 10))
        self.meter_bar = self.meter.create_rectangle(0, 0, 0, 4, fill="#22c55e", outline="")

        root.update_idletasks()
        hwnd = root.winfo_id()
        top = user32.GetAncestor(hwnd, 2)  # GA_ROOT
        self.hwnd = top or hwnd
        ex = _get_long(self.hwnd, GWL_EXSTYLE)
        _set_long(self.hwnd, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)

        sw = root.winfo_screenwidth()
        sh = root.winfo_screenheight()
        self.x = max(0, (sw - self.W) // 2)
        self.y = max(0, sh - self.H - 86)
        root.geometry("%dx%d+%d+%d" % (self.W, self.H, self.x, self.y))
        root.update_idletasks()
        user32.ShowWindow(self.hwnd, SW_HIDE)
        try:
            root.attributes("-alpha", 0.95)
        except Exception:
            pass

    # ---- 显示控制 ----
    def _show(self):
        user32.SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)
        user32.ShowWindow(self.hwnd, SW_SHOWNOACTIVATE)
        self.visible = True

    def hide(self):
        user32.ShowWindow(self.hwnd, SW_HIDE)
        self.visible = False

    # ---- 内容 ----
    def begin(self, engine_name, hotkey_text):
        self._text = ""
        self.lbl_text.config(text="")
        self.lbl_interim.config(text="")
        self.set_status(engine_name + " · 正在听写", "#22c55e", hint="再按 %s 结束" % hotkey_text)
        self._show()

    def set_status(self, text, color="#a1a1aa", hint=None, dot="#22c55e"):
        self.lbl_status.config(text=text, fg=color)
        self.dot.itemconfig(self.dot_id, fill=dot)
        if hint is not None:
            self.lbl_hint.config(text=hint)

    def add_final(self, text):
        self._text += text
        self.lbl_interim.config(text="")
        self._render()

    def set_interim(self, text):
        self.lbl_interim.config(text=text or "")

    def set_level(self, db):
        try:
            w = self.meter.winfo_width() or (self.W - 32)
            ratio = max(0.0, min(1.0, (db + 55) / 45.0))
            self.meter.coords(self.meter_bar, 0, 0, int(w * ratio), 4)
            color = "#ef4444" if ratio > 0.85 else ("#22c55e" if ratio > 0.2 else "#52525b")
            self.meter.itemconfig(self.meter_bar, fill=color)
        except Exception:
            pass

    def _render(self):
        t = self._text
        if len(t) > 66:
            t = "…" + t[-64:]
        self.lbl_text.config(text=t)

    def finish(self, has_text):
        self.lbl_interim.config(text="")
        if has_text:
            self.set_status("完成，已填入光标处", "#22c55e", hint="", dot="#22c55e")
        else:
            self.set_status("没听清，请再说一次", "#f59e0b", hint="", dot="#f59e0b")
        if not self.visible:
            self._show()

    def flash_error(self, msg):
        if len(msg) > 46:
            msg = msg[:45] + "…"
        self.lbl_text.config(text="")
        self.lbl_interim.config(text="")
        self.set_status(msg, "#f87171", hint="", dot="#ef4444")
        self._show()


class Tray:
    def __init__(self, cfg, on_engine, on_method, on_quit, on_toggle):
        self.cfg = cfg
        self._img_idle = make_icon_image(False)
        self._img_rec = make_icon_image(True)
        menu = pystray.Menu(
            pystray.MenuItem("开始 / 停止听写", lambda icon, item: on_toggle(), default=True),
            pystray.MenuItem("识别引擎", pystray.Menu(
                pystray.MenuItem(
                    "SenseVoice 中文（推荐）",
                    lambda icon, item: on_engine("sensevoice"),
                    checked=lambda item: cfg["engine"] == "sensevoice",
                    radio=True,
                ),
                pystray.MenuItem(
                    "Windows 语音包（最轻）",
                    lambda icon, item: on_engine("windows"),
                    checked=lambda item: cfg["engine"] == "windows",
                    radio=True,
                ),
            )),
            pystray.MenuItem("输入方式", pystray.Menu(
                pystray.MenuItem(
                    "剪贴板粘贴（推荐）",
                    lambda icon, item: on_method("paste"),
                    checked=lambda item: cfg["output"].get("method") == "paste",
                    radio=True,
                ),
                pystray.MenuItem(
                    "模拟打字",
                    lambda icon, item: on_method("type"),
                    checked=lambda item: cfg["output"].get("method") == "type",
                    radio=True,
                ),
            )),
            pystray.MenuItem("退出", lambda icon, item: on_quit()),
        )
        self.icon = pystray.Icon("WinHVoiceInput", self._img_idle, "语音输入（Win+H）", menu)

    def start(self):
        threading.Thread(target=self.icon.run, daemon=True).start()

    def set_recording(self, on):
        try:
            self.icon.icon = self._img_rec if on else self._img_idle
            self.icon.title = "语音输入 · 正在听写（Win+H 结束）" if on else "语音输入（Win+H）"
        except Exception:
            pass

    def stop(self):
        try:
            self.icon.stop()
        except Exception:
            pass