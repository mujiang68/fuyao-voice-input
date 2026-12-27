# -*- coding: utf-8 -*-
"""麦克风设置：选择输入设备 + 实时电平自检

用法：
    python mic_tools.py            打开设置窗口
    python mic_tools.py --meter    命令行电平表（10 秒）
"""
import json
import sys
import threading
import time
from pathlib import Path

import numpy as np

BASE = Path(__file__).resolve().parent
sys.path.insert(0, str(BASE))

import audio

CONFIG_PATH = BASE / "config.json"


def load_cfg():
    if CONFIG_PATH.exists():
        try:
            with open(CONFIG_PATH, "r", encoding="utf-8") as f:
                return json.load(f)
        except Exception:
            return {}
    return {}


def save_cfg(cfg):
    with open(CONFIG_PATH, "w", encoding="utf-8") as f:
        json.dump(cfg, f, ensure_ascii=False, indent=2)


class Meter:
    """后台持续采集，提供当前 dBFS"""

    def __init__(self):
        self.stream = None
        self.db = -120.0
        self.peak_db = -120.0
        self.info = {}
        self.lock = threading.Lock()

    def start(self, device):
        self.stop()
        chunks = []

        def cb(chunk):
            rms = float(np.sqrt(np.mean(chunk ** 2)))
            db = 20 * np.log10(max(rms, 1e-9))
            with self.lock:
                self.db = self.db * 0.6 + db * 0.4
                if db > self.peak_db:
                    self.peak_db = db

        self.stream, self.info = audio.open_stream(cb, device=device)
        return self.info

    def stop(self):
        if self.stream is not None:
            try:
                self.stream.stop()
                self.stream.close()
            except Exception:
                pass
            self.stream = None
        with self.lock:
            self.db = -120.0
            self.peak_db = -120.0


def meter_cli(seconds=10):
    m = Meter()
    try:
        info = m.start(load_cfg().get("input_device"))
    except Exception as e:
        print("打开麦克风失败:", e)
        return
    print("设备: %s (%s, 原生 %s Hz)" % (info.get("name"), info.get("hostapi"), info.get("native_sr")))
    print("现在开始说话，%d 秒内看下面的条子。" % seconds)
    t0 = time.time()
    try:
        while time.time() - t0 < seconds:
            db = m.db
            level = max(0.0, min(1.0, (db + 60) / 50.0))
            bar = "#" * int(level * 46)
            print("\r%6.1f dBFS |%-46s|" % (db, bar), end="", flush=True)
            time.sleep(0.06)
    finally:
        m.stop()
    print("\n本次最高: %.1f dBFS" % m.peak_db)
    print("参考：说话时应在 -30 ~ -12 dBFS；长期低于 -45 说明话筒没收到声音或增益太低。")


def gui():
    import tkinter as tk
    from tkinter import ttk, messagebox

    cfg = load_cfg()
    devs = audio.list_input_devices()
    cur = cfg.get("input_device")

    root = tk.Tk()
    root.title("麦克风设置")
    root.geometry("560x430")
    root.attributes("-topmost", True)

    tk.Label(root, text="选择麦克风", font=("Microsoft YaHei UI", 11, "bold")).pack(anchor="w", padx=14, pady=(12, 4))

    frame = tk.Frame(root)
    frame.pack(fill="both", expand=True, padx=14)
    sb = tk.Scrollbar(frame)
    sb.pack(side="right", fill="y")
    lb = tk.Listbox(frame, font=("Microsoft YaHei UI", 9), yscrollcommand=sb.set, height=9)
    lb.pack(side="left", fill="both", expand=True)
    sb.config(command=lb.yview)

    labels = []
    for d in devs:
        labels.append(d)
        lb.insert("end", "%s  ·  %s  ·  %dHz" % (d["name"], d["hostapi"], d["default_sr"]))
    lb.insert("end", "（跟随系统默认）")
    if cur in (None, "", "default", "auto"):
        lb.selection_set(len(devs))
    else:
        for i, d in enumerate(devs):
            if str(d["index"]) == str(cur) or (isinstance(cur, str) and cur.lower() in d["name"].lower()):
                lb.selection_set(i)
                break

    tk.Label(root, text="实时电平（勾选后会自动开测，对着话筒说一句话看有没有反应）",
             font=("Microsoft YaHei UI", 9), fg="#666").pack(anchor="w", padx=14, pady=(10, 2))
    canvas = tk.Canvas(root, height=26, bg="#f3f4f6", highlightthickness=0)
    canvas.pack(fill="x", padx=14)
    bar = canvas.create_rectangle(0, 0, 0, 26, fill="#22c55e", outline="")
    lbl_level = tk.Label(root, text="-120.0 dBFS", font=("Consolas", 10), fg="#333")
    lbl_level.pack(anchor="w", padx=14, pady=(4, 0))
    lbl_info = tk.Label(root, text="", font=("Microsoft YaHei UI", 9), fg="#666", wraplength=520, justify="left")
    lbl_info.pack(anchor="w", padx=14)

    m = Meter()
    state = {"peak": -120.0}

    def selected():
        sel = lb.curselection()
        if not sel:
            return None
        if sel[0] >= len(devs):
            return None
        return devs[sel[0]]["index"]

    def start_meter(_evt=None):
        dev = selected()
        state["peak"] = -120.0
        try:
            info = m.start(dev)
            lbl_info.config(text="正在采集：%s（%s，原生 %s Hz）" % (
                info.get("name"), info.get("hostapi"), info.get("native_sr")))
        except Exception as e:
            lbl_info.config(text="打开失败：%s" % e)

    lb.bind("<<ListboxSelect>>", start_meter)

    def tick():
        if m.stream is not None:
            db = m.db
            state["peak"] = max(state["peak"], db)
            w = canvas.winfo_width()
            ratio = max(0.0, min(1.0, (db + 60) / 50.0))
            canvas.coords(bar, 0, 0, int(w * ratio), 26)
            color = "#ef4444" if ratio > 0.8 else ("#22c55e" if ratio > 0.25 else "#9ca3af")
            canvas.itemconfig(bar, fill=color)
            lbl_level.config(text="当前 %6.1f dBFS      本次最高 %6.1f dBFS" % (db, state["peak"]))
        root.after(60, tick)

    def do_save():
        dev = selected()
        if dev is None:
            cfg["input_device"] = None
        else:
            cfg["input_device"] = dev
        save_cfg(cfg)
        m.stop()
        messagebox.showinfo("已保存", "麦克风已设为：%s\n\n重启语音输入程序后生效。" % (
            "系统默认" if dev is None else devs[[d["index"] for d in devs].index(dev)]["name"]))
        root.destroy()

    btns = tk.Frame(root)
    btns.pack(fill="x", padx=14, pady=12)
    ttk.Button(btns, text="开始测电平", command=start_meter).pack(side="left")
    ttk.Button(btns, text="保存并关闭", command=do_save).pack(side="right")
    ttk.Button(btns, text="取消", command=lambda: (m.stop(), root.destroy())).pack(side="right", padx=8)

    root.protocol("WM_DELETE_WINDOW", lambda: (m.stop(), root.destroy()))
    root.after(60, tick)
    if devs:
        start_meter()
    root.mainloop()


if __name__ == "__main__":
    if "--meter" in sys.argv:
        meter_cli()
    else:
        gui()