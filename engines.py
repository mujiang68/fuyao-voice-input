# -*- coding: utf-8 -*-
"""本地识别引擎（轻量版）

- SenseVoiceEngine  中文离线识别（sherpa-onnx SenseVoice-Small int8，自带标点与数字规范化）
                    默认引擎：模型 228MB、加载后约 330MB 内存、5 秒语音约 0.15 秒出字
- WindowsPackEngine  Windows 自带中文语音包（System.Speech），不占内存，应急用
"""
import os
import re
import json
import queue
import subprocess
import threading
import time
import traceback
from pathlib import Path

import numpy as np

from common import log, RES_DIR

os.environ.setdefault("HF_ENDPOINT", "https://hf-mirror.com")
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")

try:
    import sounddevice as sd
except Exception as _e:  # pragma: no cover
    sd = None
    log("[audio] sounddevice import failed: %r" % (_e,))

import audio

SENSEVOICE_REPOS = (
    "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17",
)


def find_snapshot(root, repo_prefix, filename):
    """在 HF 缓存目录里找某个仓库快照下的模型文件"""
    root = Path(root)
    if not root.exists():
        return None
    for d in sorted(root.glob("models--%s*" % repo_prefix.replace("/", "--"))):
        snaps = d / "snapshots"
        if not snaps.exists():
            continue
        for s in sorted(snaps.iterdir(), reverse=True):
            f = s / filename
            if f.exists():
                return f
    return None


def normalize(audio_data):
    """把电平拉齐：话筒声音偏小时识别率会明显下降"""
    if audio_data.size == 0:
        return audio_data
    peak = float(np.max(np.abs(audio_data)))
    if peak < 1e-4:
        return audio_data
    rms = float(np.sqrt(np.mean(np.square(audio_data))))
    gain = min(0.07 / max(rms, 1e-6), 0.92 / peak, 12.0)
    if gain > 1.15:
        return (audio_data * gain).astype(np.float32)
    return audio_data


_TAG_RE = re.compile(r"<\|[^|]*\|>")
_CJK_SPACE_RE = re.compile(r"(?<=[\u3400-\u9fff\u3000-\u303f\uff00-\uffef])\s+(?=[\u3400-\u9fff\u3000-\u303f\uff00-\uffef])")


def clean_text(text):
    """去掉 SenseVoice 可能带出的 <|zh|> 之类标签，并清理中文字符之间的多余空格"""
    if not text:
        return ""
    t = _TAG_RE.sub("", text)
    t = t.replace("\u3000", " ")
    t = _CJK_SPACE_RE.sub("", t)
    t = re.sub(r"[ \t]+", " ", t).strip()
    return t


# =====================================================================
#  公共基类：负责设备、会话、VAD 断句，子类只管把一段音频变成文字
# =====================================================================
class BaseStreamingEngine:
    display_name = "本地引擎"

    def __init__(self, cfg, base_dir):
        self.cfg = cfg
        self.base_dir = Path(base_dir)
        self.vad = cfg["vad"]
        self.input_device = cfg.get("input_device")
        self.gain_db = float(cfg.get("audio", {}).get("gain_db", 12))
        self.ready = False
        self.loading = False
        self.error = None
        self._ready_evt = threading.Event()
        self._load_lock = threading.Lock()
        self._session = None
        self._session_lock = threading.Lock()

    # ---- 生命周期 ----
    def preload(self):
        if self.ready or self.loading:
            return
        self.loading = True
        threading.Thread(target=self._load_safe, daemon=True).start()

    def _load_safe(self):
        with self._load_lock:
            if self.ready:
                return
            try:
                t0 = time.time()
                self._load()
                self.ready = True
                self.error = None
                log("[%s] ready in %.1fs" % (self.key, time.time() - t0))
            except Exception as e:
                self.error = str(e)
                log("[%s] load failed: %s" % (self.key, traceback.format_exc()))
            finally:
                self.loading = False
                self._ready_evt.set()

    def wait_ready(self, timeout=None):
        return self._ready_evt.wait(timeout)

    def _load(self):
        raise NotImplementedError

    def decode(self, audio_data, preview=False):
        """把一段 16k float32 音频转成文字；preview=True 时只求快"""
        raise NotImplementedError

    # ---- 会话 ----
    def start_session(self, cb):
        if sd is None:
            raise RuntimeError("缺少 sounddevice，请先运行 安装依赖.bat")
        if not self.ready:
            raise RuntimeError(self.error or "模型尚未加载完成")
        with self._session_lock:
            if self._session is not None:
                raise RuntimeError("上一次听写还在收尾")
            s = _VadSession(self, cb)
            self._session = s
            s.start()

    def stop_session(self):
        with self._session_lock:
            s = self._session
        if s is not None:
            s.stop()

    def shutdown(self):
        self.stop_session()


# =====================================================================
#  共用会话：录音 + VAD 断句 + 实时预览
# =====================================================================
class _VadSession:
    SR = 16000

    def __init__(self, engine, cb):
        self.engine = engine
        self.cb = cb
        self.q = queue.Queue()
        self.stop_evt = threading.Event()
        self.thread = threading.Thread(target=self._worker, daemon=True)
        self.stream = None
        self.tail_text = ""
        self.max_db = -120.0

    def start(self):
        self.stream, info = audio.open_stream(self.q.put, device=self.engine.input_device)
        log("[%s] capture: %s (%s) native=%sHz gain=%sdB" % (
            self.engine.key, info.get("name"), info.get("hostapi"),
            info.get("native_sr"), self.engine.gain_db))
        self.thread.start()

    def stop(self):
        self.stop_evt.set()
        try:
            self.stream.stop()
        except Exception:
            pass

    @staticmethod
    def _cut_point(buf, sr, search_s=1.8, window_ms=30):
        """在长段里挑能量最低的位置切开，避免把字切断"""
        w = int(sr * window_ms / 1000.0)
        start = max(0, len(buf) - int(sr * search_s))
        n = (len(buf) - start) // w
        if n < 2:
            return len(buf)
        best_i, best_e = start + (n - 1) * w, None
        for i in range(n):
            a = start + i * w
            e = float(np.mean(np.square(buf[a:a + w])))
            if best_e is None or e < best_e:
                best_e, best_i = e, a
        return best_i

    def _finish_segment(self, seg):
        text = self.engine.decode(seg, preview=False)
        log("[%s] segment %.2fs -> %r" % (self.engine.key, len(seg) / float(self.SR), text))
        if text:
            self.tail_text = (self.tail_text + text)[-80:]
            self.cb.final(text)

    def _worker(self):
        sr = self.SR
        vad = self.engine.vad
        gain = 10.0 ** (float(self.engine.gain_db) / 20.0)
        min_thr = float(vad.get("energy_threshold", 0.006))
        noise_mult = float(vad.get("noise_multiplier", 2.0))
        sil_n = int(sr * float(vad.get("silence_ms", 800)) / 1000.0)
        max_n = int(sr * float(vad.get("max_segment_s", 20)))
        min_n = int(sr * float(vad.get("min_segment_ms", 300)) / 1000.0)
        preroll_n = int(sr * 0.35)
        onset_n = 3  # 连续 3 帧（约 90ms）有声才认为开口
        preview_enabled = bool(self.engine.cfg.get("live_preview", True))
        preview_step = int(sr * float(self.engine.cfg.get("preview_interval_s", 0.5)))

        buf = np.zeros(0, dtype=np.float32)
        preroll = np.zeros(0, dtype=np.float32)
        in_speech = False
        silence_samples = 0
        onset_hits = 0
        noise_acc = []
        noise_floor = None
        last_preview_len = 0
        last_preview_at = 0.0
        seg_preview = ""
        log("[%s] session start" % self.engine.key)
        try:
            while True:
                try:
                    chunk = self.q.get(timeout=0.04)
                except queue.Empty:
                    chunk = None
                stopping = self.stop_evt.is_set()

                if chunk is not None:
                    if gain != 1.0:
                        chunk = np.clip(chunk * gain, -1.0, 1.0)
                    rms = float(np.sqrt(np.mean(np.square(chunk)) + 1e-12))
                    if noise_floor is None:
                        noise_acc.append(rms)
                        if len(noise_acc) >= 12:
                            noise_floor = float(np.percentile(noise_acc, 30))
                    thr = max(min_thr, (noise_floor or 0.0) * noise_mult)
                    voiced = rms > thr
                    notify = getattr(self.cb, "level", None)
                    if notify is not None:
                        db = 20.0 * np.log10(max(rms, 1e-9))
                        self.max_db = max(self.max_db, db)
                        try:
                            notify(db, voiced)
                        except Exception:
                            pass

                    if not in_speech:
                        preroll = np.concatenate((preroll, chunk))[-preroll_n:]
                        if noise_floor is not None and rms < thr * 1.4:
                            noise_floor = noise_floor * 0.99 + rms * 0.01
                        onset_hits = onset_hits + 1 if voiced else 0
                        if onset_hits >= onset_n and noise_floor is not None:
                            in_speech = True
                            onset_hits = 0
                            buf = preroll.copy()
                            preroll = np.zeros(0, dtype=np.float32)
                            silence_samples = 0
                            last_preview_len = 0
                            seg_preview = ""
                    else:
                        buf = np.concatenate((buf, chunk))
                        if rms > thr * 0.7:
                            silence_samples = 0
                        else:
                            silence_samples += len(chunk)

                if in_speech:
                    end_of_stream = stopping and self.q.empty()
                    cut = None
                    final_cut = True
                    if silence_samples >= sil_n:
                        cut = max(min_n // 2, len(buf) - silence_samples + int(sr * 0.18))
                    elif len(buf) >= max_n:
                        cut = self._cut_point(buf, sr)
                        final_cut = False
                    elif end_of_stream:
                        cut = len(buf)

                    if cut is not None:
                        seg = buf[:cut]
                        rest = buf[cut:]
                        buf = np.zeros(0, dtype=np.float32)
                        if final_cut:
                            preroll = rest[-preroll_n:].copy() if rest.size else np.zeros(0, dtype=np.float32)
                            in_speech = False
                            silence_samples = 0
                        else:
                            buf = rest
                            silence_samples = 0
                        seg_preview = ""
                        last_preview_len = 0
                        if len(seg) >= min_n:
                            self._finish_segment(seg)
                    elif (preview_enabled and silence_samples < int(sr * 0.3)
                          and sr > 0 and len(buf) >= int(sr * 0.5)
                          and (len(buf) - last_preview_len) >= preview_step):
                        now = time.time()
                        if now - last_preview_at >= 0.3:
                            last_preview_at = now
                            last_preview_len = len(buf)
                            pv = self.engine.decode(buf, preview=True)
                            if pv and pv != seg_preview:
                                seg_preview = pv
                                self.cb.partial(pv)

                if stopping and self.q.empty() and not in_speech:
                    break
        except Exception:
            log("[%s] worker error: %s" % (self.engine.key, traceback.format_exc()))
            try:
                self.cb.error("识别线程异常，详情见 voice_input.log")
            except Exception:
                pass
        finally:
            try:
                self.stream.close()
            except Exception:
                pass
            with self.engine._session_lock:
                if self.engine._session is self:
                    self.engine._session = None
            log("[%s] session end" % self.engine.key)
            try:
                self.cb.done()
            except Exception:
                pass


# =====================================================================
#  SenseVoice 中文（默认，轻量）
# =====================================================================
class SenseVoiceEngine(BaseStreamingEngine):
    key = "sensevoice"
    display_name = "SenseVoice 中文"

    def __init__(self, cfg, base_dir):
        super().__init__(cfg, base_dir)
        self.cfg_s = cfg.get("sensevoice", {})
        self.rec = None

    def _find_model(self):
        """按优先级找模型：显式路径 → models/sensevoice/ → models 根 → HF 缓存 → exe 载荷"""
        explicit = self.cfg_s.get("model_path")
        if explicit:
            p = Path(explicit)
            if not p.is_absolute():
                p = self.base_dir / p
            if p.exists():
                t = p.parent / "tokens.txt"
                if t.exists():
                    return p, t
        model_root = self.base_dir / self.cfg_s.get("model_dir", "models")
        # 干净的发布目录：models/sensevoice/model.int8.onnx
        for sub in ("sensevoice",):
            d = model_root / sub
            for nm in ("model.int8.onnx", "model.onnx"):
                if (d / nm).exists() and (d / "tokens.txt").exists():
                    return d / nm, d / "tokens.txt"
        for nm in ("model.int8.onnx", "model.onnx"):
            p = model_root / nm
            if p.exists() and (model_root / "tokens.txt").exists():
                return p, model_root / "tokens.txt"
        for repo in SENSEVOICE_REPOS:
            for nm in ("model.int8.onnx", "model.onnx"):
                m = find_snapshot(model_root, repo, nm)
                if m and (m.parent / "tokens.txt").exists():
                    return m, m.parent / "tokens.txt"
        # 单文件 exe：模型在 exe 尾部载荷里，首次运行解到本地缓存
        try:
            import payload
            m = payload.ensure("model.int8.onnx")
            t = payload.ensure("tokens.txt")
            if m and t:
                return m, t
        except Exception:
            log("[sensevoice] payload extract failed: " + traceback.format_exc())
        raise RuntimeError("找不到 SenseVoice 模型（models/sensevoice/model.int8.onnx），请重新运行安装脚本或使用完整的 exe")

    def _load(self):
        import sherpa_onnx

        model_path, tokens_path = self._find_model()
        self.rec = sherpa_onnx.OfflineRecognizer.from_sense_voice(
            model=str(model_path),
            tokens=str(tokens_path),
            num_threads=int(self.cfg_s.get("num_threads", 4)),
            sample_rate=16000,
            feature_dim=80,
            decoding_method="greedy_search",
            language=str(self.cfg_s.get("language", "zh") or "zh"),
            use_itn=bool(self.cfg_s.get("use_itn", True)),
            debug=False,
        )
        log("[sensevoice] model: %s" % model_path)

    def decode(self, audio_data, preview=False):
        audio_data = normalize(np.asarray(audio_data, dtype=np.float32))
        if audio_data.size < 320:
            return ""
        stream = self.rec.create_stream()
        stream.accept_waveform(16000, audio_data)
        self.rec.decode_stream(stream)
        text = (stream.result.text or "").strip()
        return clean_text(text)


# =====================================================================
#  Windows 本地语音包（System.Speech）
# =====================================================================
class WindowsPackEngine:
    key = "windows"
    display_name = "Windows 语音包"

    def __init__(self, cfg, base_dir):
        self.cfg = cfg["windows_pack"]
        self.base_dir = Path(base_dir)
        self.proc = None
        self.ready = False
        self.loading = False
        self.error = None
        self._lock = threading.Lock()
        self._ready_evt = threading.Event()
        self._cb = None
        self._stopping = False
        self._done_sent = False
        self._done_timer = None

    def preload(self):
        if self.loading or self.ready:
            return
        self.loading = True
        self.error = None
        self._ready_evt.clear()
        threading.Thread(target=self._start_proc, daemon=True).start()

    def wait_ready(self, timeout=None):
        return self._ready_evt.wait(timeout)

    def _script_path(self):
        p = RES_DIR / "win_dictation.ps1"
        if p.exists():
            return p
        return self.base_dir / "win_dictation.ps1"

    def _start_proc(self):
        with self._lock:
            if self.proc is not None and self.proc.poll() is None:
                self.loading = False
                self._ready_evt.set()
                return
            try:
                ps = os.path.join(
                    os.environ.get("SystemRoot", r"C:\Windows"),
                    r"System32\WindowsPowerShell\v1.0\powershell.exe",
                )
                script = self._script_path()
                cmd = [
                    ps, "-NoProfile", "-ExecutionPolicy", "Bypass",
                    "-File", str(script), "-Culture", str(self.cfg.get("culture", "zh-CN")),
                ]
                CREATE_NO_WINDOW = 0x08000000
                self.proc = subprocess.Popen(
                    cmd,
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.DEVNULL,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    bufsize=1,
                    creationflags=CREATE_NO_WINDOW,
                )
                threading.Thread(target=self._reader, args=(self.proc,), daemon=True).start()
            except Exception as e:
                self.error = str(e)
                self.loading = False
                self._ready_evt.set()
                log("[windows-pack] spawn failed: " + traceback.format_exc())

    def _reader(self, proc):
        try:
            for line in proc.stdout:
                line = line.strip()
                if not line.startswith("{"):
                    continue
                try:
                    msg = json.loads(line)
                except Exception:
                    continue
                t = msg.get("type")
                if t == "ready":
                    self.ready = True
                    self.loading = False
                    self.error = None
                    self._ready_evt.set()
                    log("[windows-pack] ready")
                elif t == "error":
                    self.error = msg.get("message", "unknown error")
                    log("[windows-pack] error: " + self.error)
                    if not self.ready:
                        self.loading = False
                        self._ready_evt.set()
                    if self._cb is not None:
                        self._cb.error(self.error)
                elif t == "partial":
                    if self._cb is not None and not self._stopping:
                        self._cb.partial(msg.get("text", ""))
                elif t == "final":
                    if self._cb is not None:
                        self._cb.final(msg.get("text", ""))
                elif t in ("stopped", "canceled"):
                    if self._stopping:
                        self._finish_done()
        except Exception:
            log("[windows-pack] reader error: " + traceback.format_exc())
        finally:
            with self._lock:
                self.proc = None
                was_ready = self.ready
                self.ready = False
                self.loading = False
                if not self._ready_evt.is_set():
                    self.error = self.error or "语音识别进程意外退出"
                    self._ready_evt.set()
            if was_ready:
                log("[windows-pack] process exited")
            if self._stopping:
                self._finish_done()

    def start_session(self, cb):
        proc = self.proc
        if not self.ready or proc is None or proc.poll() is not None:
            raise RuntimeError(self.error or "Windows 语音识别尚未就绪，请稍候再试")
        self._cb = cb
        self._stopping = False
        self._done_sent = False
        self.error = None
        self._send("start")

    def stop_session(self):
        self._stopping = True
        self._send("stop")
        t = threading.Timer(2.5, self._finish_done)
        t.daemon = True
        self._done_timer = t
        t.start()

    def _finish_done(self):
        with self._lock:
            if self._done_sent or not self._stopping:
                return
            self._done_sent = True
            cb = self._cb
        if self._done_timer is not None:
            try:
                self._done_timer.cancel()
            except Exception:
                pass
        if cb is not None:
            try:
                cb.done()
            except Exception:
                pass

    def _send(self, cmd):
        p = self.proc
        if p is None or p.poll() is not None:
            return
        try:
            p.stdin.write(cmd + "\n")
            p.stdin.flush()
        except Exception:
            log("[windows-pack] send failed: " + traceback.format_exc())

    def shutdown(self):
        try:
            p = self.proc
            if p is not None and p.poll() is None:
                self._send("quit")
                time.sleep(0.15)
                if p.poll() is None:
                    p.terminate()
        except Exception:
            pass


ENGINE_CLASSES = {
    "sensevoice": SenseVoiceEngine,
    "windows": WindowsPackEngine,
}


def build_engines(cfg, base_dir):
    return {k: cls(cfg, base_dir) for k, cls in ENGINE_CLASSES.items()}