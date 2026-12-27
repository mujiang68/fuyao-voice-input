# -*- coding: utf-8 -*-
"""Win+H 语音输入（本地离线版）

- 按下 Win+H：拦截系统自带的「语音键入」，开始听写
- 再按 Win+H：结束本次听写
- 识别引擎二选一（托盘右键切换）：
    1. 本地 SenseVoice 模型（sherpa-onnx，准确、带标点）
    2. Windows 本地语音包（System.Speech，不占内存）
- 识别结果自动填到当前光标位置
"""
import ctypes
import ctypes.wintypes as wt
import queue
import sys
import threading
import time
import traceback
from pathlib import Path

if not getattr(sys, "frozen", False):
    _here = Path(__file__).resolve().parent
    if str(_here) not in sys.path:
        sys.path.insert(0, str(_here))

from common import BASE_DIR, DEFAULT_ENGINE, APP_VERSION, FROZEN, load_config, save_config, log, pretty_hotkey


class SessionCallbacks:
    def __init__(self, app, sid):
        self.app = app
        self.sid = sid

    def level(self, db, voiced):
        self.app.level_db = db

    def partial(self, text):
        self.app.post("partial", self.sid, text)

    def final(self, text):
        self.app.post("final", self.sid, text)

    def error(self, msg):
        self.app.post("error", self.sid, msg)

    def done(self):
        self.app.post("done", self.sid)


class App:
    def __init__(self, root, cfg, overlay):
        self.root = root
        self.cfg = cfg
        self.overlay = overlay
        self.q = queue.Queue()
        self.inject_q = queue.Queue()
        self.state = "idle"  # idle | arming | recording | finishing
        self.sid = 0
        self.cur_sid = 0
        self.session_text = ""
        self.pending_engine = None
        self.hide_job = None
        self.engines = {}
        self.engine = None
        self.hook = None
        self.tray = None
        self.level_db = -120.0

    # ---- 事件队列 ----
    def post(self, *ev):
        self.q.put(ev)

    def _poll(self):
        try:
            while True:
                ev = self.q.get_nowait()
                try:
                    self._handle(ev)
                except Exception:
                    log("handle event %r failed: %s" % (ev[:2], traceback.format_exc()))
        except queue.Empty:
            pass
        if self.state == "recording" and self.cfg["overlay"]["enabled"]:
            self.overlay.set_level(self.level_db)
        try:
            self.root.after(25, self._poll)
        except Exception:
            pass

    # ---- 启动 ----
    def start(self):
        from engines import build_engines
        from hotkey import HotkeyListener
        from ui import Tray

        self.engines = build_engines(self.cfg, BASE_DIR)
        self.engine = self.engines.get(self.cfg["engine"]) or self.engines[DEFAULT_ENGINE]
        # 只加载当前引擎，切换时再按需加载，省内存
        try:
            self.engine.preload()
        except Exception:
            log("preload failed: " + traceback.format_exc())

        threading.Thread(target=self._injector_loop, daemon=True).start()

        try:
            self.hook = HotkeyListener(self.cfg["hotkey"], lambda: self.post("hotkey"))
            self.hook.start()
            log("[app] hotkey hooked: %s" % self.cfg["hotkey"])
        except Exception:
            log("[app] hotkey hook failed: " + traceback.format_exc())

        try:
            self.tray = Tray(
                self.cfg,
                on_engine=lambda n: self.post("set_engine", n),
                on_method=lambda m: self.post("set_method", m),
                on_quit=lambda: self.post("quit"),
                on_toggle=lambda: self.post("hotkey"),
            )
            self.tray.start()
        except Exception:
            log("[app] tray failed: " + traceback.format_exc())

        self.root.after(25, self._poll)

    # ---- 浮窗定时隐藏 ----
    def _cancel_hide(self):
        if self.hide_job is not None:
            try:
                self.root.after_cancel(self.hide_job)
            except Exception:
                pass
            self.hide_job = None

    def _schedule_hide(self, ms):
        self._cancel_hide()

        def _do():
            self.hide_job = None
            if self.state == "idle":
                self.overlay.hide()

        self.hide_job = self.root.after(ms, _do)

    # ---- 文字注入 ----
    def _injector_loop(self):
        import inject
        while True:
            text = self.inject_q.get()
            if text is None:
                break
            out = self.cfg.get("output", {})
            try:
                if out.get("method") == "type":
                    inject.type_text(text)
                else:
                    inject.paste_text(
                        text,
                        restore=bool(out.get("restore_clipboard", True)),
                        press_enter=bool(out.get("press_enter", False)),
                    )
            except Exception:
                log("[inject] failed: " + traceback.format_exc())

    # ---- 引擎切换 ----
    def _set_engine(self, name):
        if name not in self.engines:
            return
        self.cfg["engine"] = name
        save_config(self.cfg)
        if self.state in ("recording", "arming"):
            self.pending_engine = name
            return
        self.engine = self.engines[name]
        self.engine.preload()
        log("[app] engine -> %s" % name)

    def _set_method(self, method):
        if method not in ("paste", "type"):
            return
        self.cfg["output"]["method"] = method
        save_config(self.cfg)
        log("[app] output method -> %s" % method)

    # ---- 热键逻辑 ----
    def _on_hotkey(self):
        if self.state == "idle":
            self._start_session()
        elif self.state == "arming":
            self.state = "idle"
            self._schedule_hide(10)
        elif self.state == "recording":
            self._stop_session()
        # finishing 状态下忽略，等待收尾

    def _start_session(self):
        if self.state != "idle":
            return
        eng = self.engine
        if eng.error and not eng.ready and not eng.loading:
            eng.error = None
            try:
                eng.preload()
            except Exception:
                pass
        if eng.error and not eng.ready and not eng.loading:
            self.overlay.flash_error("引擎不可用：" + str(eng.error))
            self._schedule_hide(4000)
            return

        self.sid += 1
        sid = self.sid
        self.cur_sid = sid
        self.session_text = ""
        self._cancel_hide()

        if not eng.ready:
            self.state = "arming"
            if self.cfg["overlay"]["enabled"]:
                self.overlay.begin(eng.display_name, pretty_hotkey(self.cfg["hotkey"]))
                self.overlay.set_status(
                    "正在加载引擎，请稍候…", "#fbbf24",
                    hint="再按 %s 取消" % pretty_hotkey(self.cfg["hotkey"]),
                    dot="#fbbf24",
                )
            threading.Thread(target=self._wait_engine, args=(eng, sid), daemon=True).start()
            return

        self._begin_session(sid)

    def _wait_engine(self, eng, sid):
        eng.wait_ready(timeout=300)
        self.post("armed", sid)

    def _begin_session(self, sid):
        eng = self.engine
        cb = SessionCallbacks(self, sid)
        try:
            eng.start_session(cb)
        except Exception as e:
            log("[app] start_session failed: " + traceback.format_exc())
            self.state = "idle"
            self.overlay.flash_error("无法开始录音：" + str(e))
            self._schedule_hide(4000)
            return
        self.state = "recording"
        if self.tray is not None:
            self.tray.set_recording(True)
        if self.cfg["overlay"]["enabled"]:
            self.overlay.begin(eng.display_name, pretty_hotkey(self.cfg["hotkey"]))

    def _stop_session(self):
        if self.state != "recording":
            return
        self.state = "finishing"
        if self.tray is not None:
            self.tray.set_recording(False)
        if self.cfg["overlay"]["enabled"]:
            self.overlay.set_status("正在收尾…", "#a1a1aa", hint="请稍候")
        try:
            self.engine.stop_session()
        except Exception:
            log("[app] stop_session failed: " + traceback.format_exc())
            self._on_done(self.cur_sid)

    # ---- 会话事件 ----
    def _on_partial(self, sid, text):
        if sid != self.cur_sid or self.state != "recording":
            return
        if self.cfg["overlay"]["enabled"]:
            self.overlay.set_interim(text)

    def _on_final(self, sid, text):
        if sid != self.cur_sid or self.state not in ("recording", "finishing"):
            return
        text = text.strip()
        if not text:
            return
        self.session_text += text
        if self.cfg["overlay"]["enabled"]:
            self.overlay.add_final(text)
        self.inject_q.put(text)

    def _on_error(self, sid, msg):
        if sid != self.cur_sid:
            return
        log("[app] engine error: %s" % msg)
        self.overlay.flash_error("出错了：" + str(msg))
        self._schedule_hide(4000)
        if self.state in ("recording", "finishing"):
            self.state = "idle"
            self.cur_sid = -1  # 忽略这次会话后续的 done
            if self.tray is not None:
                self.tray.set_recording(False)
            try:
                self.engine.stop_session()
            except Exception:
                pass

    def _on_done(self, sid):
        if sid != self.cur_sid or self.state not in ("recording", "finishing"):
            return
        self.state = "idle"
        if self.tray is not None:
            self.tray.set_recording(False)
        has_text = bool(self.session_text.strip())
        if self.cfg["overlay"]["enabled"] and self.overlay.visible:
            self.overlay.finish(has_text)
            self._schedule_hide(1600 if has_text else 2200)
        if self.pending_engine:
            name = self.pending_engine
            self.pending_engine = None
            self._set_engine(name)

    # ---- 总事件分发 ----
    def _handle(self, ev):
        kind = ev[0]
        if kind == "hotkey":
            self._on_hotkey()
        elif kind == "armed":
            sid = ev[1]
            if self.state != "arming" or sid != self.cur_sid:
                return
            eng = self.engine
            if eng.ready:
                self._begin_session(sid)
            elif eng.error:
                self.state = "idle"
                self.overlay.flash_error("加载失败：" + str(eng.error))
                self._schedule_hide(4000)
            # 还在加载就继续等下一次 armed
        elif kind == "partial":
            self._on_partial(ev[1], ev[2])
        elif kind == "final":
            self._on_final(ev[1], ev[2])
        elif kind == "error":
            self._on_error(ev[1], ev[2])
        elif kind == "done":
            self._on_done(ev[1])
        elif kind == "set_engine":
            self._set_engine(ev[1])
        elif kind == "set_method":
            self._set_method(ev[1])
        elif kind == "quit":
            self._quit()

    def _quit(self):
        log("[app] quit")
        self._cancel_hide()
        try:
            if self.hook is not None:
                self.hook.stop()
        except Exception:
            pass
        for e in self.engines.values():
            try:
                e.shutdown()
            except Exception:
                pass
        if self.tray is not None:
            self.tray.stop()
        self.inject_q.put(None)
        try:
            self.root.destroy()
        except Exception:
            pass


def main():
    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(1)
    except Exception:
        try:
            ctypes.windll.user32.SetProcessDPIAware()
        except Exception:
            pass

    # 单实例
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateMutexW.restype = wt.HANDLE
    kernel32.CreateMutexW.argtypes = [wt.LPVOID, wt.BOOL, wt.LPCWSTR]
    _mutex = kernel32.CreateMutexW(None, False, "Local\\WinHVoiceInput_SingleInstance")
    if ctypes.get_last_error() == 183:
        log("[app] another instance is already running, exit")
        return

    import tkinter as tk
    from ui import Overlay

    cfg = load_config()
    root = tk.Tk()
    overlay = Overlay(root)
    app = App(root, cfg, overlay)
    app.start()
    log("[app] started v%s (frozen=%s)" % (APP_VERSION, FROZEN))
    root.mainloop()


def mic_check():
    """诊断模式：语音输入.exe --check-mic 录 1 秒麦克风，把设备列表和电平写进 voice_input.log 后退出"""
    try:
        import audio as _audio
        devs = _audio.list_input_devices()
        log("[check-mic] input devices:")
        for d in devs:
            log("    #%s %s | %s | %sHz" % (d["index"], d["name"], d["hostapi"], d["default_sr"]))
        db, info = _audio.mic_level(1.0, device=None)
        log("[check-mic] level %.1f dBFS | device=%s (%s) native=%sHz" % (
            db, info.get("name"), info.get("hostapi"), info.get("native_sr")))
    except Exception:
        log("[check-mic] failed: " + traceback.format_exc())


if __name__ == "__main__":
    if "--check-mic" in sys.argv:
        mic_check()
        sys.exit(0)
    try:
        main()
    except Exception:
        log("[app] fatal: " + traceback.format_exc())
        try:
            ctypes.windll.user32.MessageBoxW(
                0, "语音输入启动失败：\n\n" + traceback.format_exc()[-600:], "语音输入", 0x10)
        except Exception:
            pass