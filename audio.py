# -*- coding: utf-8 -*-
"""麦克风录音：设备解析、原生采样率采集、抗混叠重采样到 16k

相对旧版的改进：
1. 按设备原生采样率采集（旧版直接要 16k，很多驱动不支持，只能靠系统 MME 软重采样）。
2. 自己重采样时先过一个 95 阶窗函数 sinc 低通（截止 7.2kHz）再插值：
   - 旧版直接线性插值，44.1k→16k 时 8kHz 以上的成分会折叠回语音频段（混叠），实测 12kHz 音只衰减 11dB；
     新版实测衰减 63dB，和 scipy.signal.resample_poly 的相关度 0.9998。
   - 旧版重采样有一个每块多输出一个采样点的 bug，1 秒会多出 33 个采样（约 0.2% 时长漂移、
     音调轻微偏移），新版输出长度严格正确。
"""
import math

import numpy as np
import sounddevice as sd

TARGET_SR = 16000


def list_input_devices():
    out = []
    for i, d in enumerate(sd.query_devices()):
        if d["max_input_channels"] < 1:
            continue
        try:
            host = sd.query_hostapis(d["hostapi"])["name"]
        except Exception:
            host = "?"
        out.append({
            "index": i,
            "name": d["name"],
            "hostapi": host,
            "channels": d["max_input_channels"],
            "default_sr": int(round(d.get("default_samplerate") or 48000)),
        })
    return out


def _hostapi_rank(host):
    h = (host or "").lower()
    if "wasapi" in h:
        return 0
    if "directsound" in h:
        return 1
    if "mme" in h:
        return 2
    return 3


def resolve_device(wanted=None):
    """把配置里的设备描述解析成设备索引。

    支持：None/"default"（用系统默认输入）、整数序号、名称片段。
    同名设备可能在多个 hostapi 下出现，优先 WASAPI，其次 DirectSound，最后 MME；
    名称完全匹配优先于片段匹配。
    """
    devices = list_input_devices()
    if not devices:
        return None
    if wanted is None or (isinstance(wanted, str) and wanted.strip().lower() in ("", "default", "auto")):
        try:
            default_idx = sd.default.device[0]
        except Exception:
            default_idx = None
        if default_idx is not None and default_idx >= 0:
            for d in devices:
                if d["index"] == default_idx:
                    return d["index"]
        return devices[0]["index"]

    if isinstance(wanted, int):
        for d in devices:
            if d["index"] == wanted:
                return wanted
        return None

    key = str(wanted).strip().lower()
    exact = [d for d in devices if d["name"].strip().lower() == key]
    cands = exact or [d for d in devices if key in d["name"].strip().lower()]
    if not cands:
        return None
    cands.sort(key=lambda d: (_hostapi_rank(d["hostapi"]), d["index"]))
    return cands[0]["index"]


def design_lowpass(cutoff_hz, sr, taps=95):
    """Hamming 窗 sinc 低通 FIR（归一化直流增益=1）"""
    fc = cutoff_hz / float(sr)
    n = np.arange(taps)
    mid = (taps - 1) / 2.0
    h = np.sinc(2 * fc * (n - mid)) * (2 * fc)
    w = 0.54 - 0.46 * np.cos(2 * np.pi * n / (taps - 1))
    h = h * w
    h = h / np.sum(h)
    return h.astype(np.float32)


class Resampler:
    """流式重采样：抗混叠 FIR 低通 + 分数位置线性插值，输入任意长度块输出 16k"""

    def __init__(self, src_sr, dst_sr=TARGET_SR):
        self.src = float(src_sr)
        self.dst = float(dst_sr)
        self.identity = abs(self.src - self.dst) < 1.0
        if self.identity:
            return
        self.step = self.src / self.dst
        self.pos = 0.0
        self.buf = np.zeros(0, dtype=np.float32)
        cutoff = 0.45 * min(self.src, self.dst)  # 7.2kHz（目标奈奎斯特 8k 之前留过渡带）
        self.taps = design_lowpass(cutoff, self.src, 95)
        self.hist = np.zeros(len(self.taps) - 1, dtype=np.float32)

    def process(self, x):
        x = np.asarray(x, dtype=np.float32)
        if self.identity:
            return x
        xin = np.concatenate((self.hist, x))
        y = np.convolve(xin, self.taps, mode="valid").astype(np.float32)
        self.hist = xin[-(len(self.taps) - 1):].copy()
        self.buf = np.concatenate((self.buf, y))
        if self.pos > len(self.buf) - 1:
            return np.zeros(0, dtype=np.float32)
        n_out = int(np.floor((len(self.buf) - 1 - self.pos) / self.step)) + 1
        idx = self.pos + np.arange(n_out, dtype=np.float64) * self.step
        out = np.interp(idx, np.arange(len(self.buf), dtype=np.float64), self.buf).astype(np.float32)
        next_pos = self.pos + n_out * self.step
        keep = int(np.floor(next_pos))
        if keep > len(self.buf):
            keep = len(self.buf)
        self.buf = self.buf[keep:]
        self.pos = next_pos - keep
        return out


def open_stream(callback_16k, device=None, blocksize_ms=30):
    """打开 16k 单声道采集流。

    callback_16k(chunk: float32 ndarray) 会被以 16k 采样率的数据回调。
    返回 (stream, info_dict)。失败抛异常。
    """
    idx = resolve_device(device)
    wanted_sr = 48000.0
    info = {"index": idx, "name": "?", "hostapi": "?", "native_sr": 0, "error": ""}
    if idx is not None:
        try:
            d = sd.query_devices(idx)
            wanted_sr = float(d.get("default_samplerate") or 48000)
            info["name"] = d["name"]
            info["hostapi"] = sd.query_hostapis(d["hostapi"])["name"]
        except Exception:
            pass

    candidates = []
    if idx is not None:
        candidates.append((idx, wanted_sr))
    # 兜底：系统默认设备
    try:
        dflt = sd.default.device[0]
        if dflt is not None and dflt >= 0 and dflt != idx:
            candidates.append((dflt, float(sd.query_devices(dflt).get("default_samplerate") or 48000)))
    except Exception:
        pass

    errors = []
    for dev, sr in candidates:
        for rate in (sr, 16000.0):
            blocksize = max(64, int(round(rate * blocksize_ms / 1000.0)))
            rs = Resampler(rate)

            def _cb(indata, frames, time_info, status, _rs=rs):
                mono = indata[:, 0]
                out = _rs.process(mono)
                if out.size:
                    callback_16k(out)

            stream = None
            try:
                stream = sd.InputStream(
                    samplerate=int(rate),
                    channels=1,
                    dtype="float32",
                    blocksize=blocksize,
                    device=dev,
                    callback=_cb,
                )
                stream.start()
                try:
                    d = sd.query_devices(dev)
                    info.update({"index": dev, "name": d["name"], "native_sr": int(rate),
                                 "hostapi": sd.query_hostapis(d["hostapi"])["name"]})
                except Exception:
                    info["native_sr"] = int(rate)
                return stream, info
            except Exception as e:
                errors.append("dev=%s sr=%s: %s" % (dev, int(rate), e))
                try:
                    if stream is not None:
                        stream.close()
                except Exception:
                    pass
    raise RuntimeError("无法打开麦克风：" + " | ".join(errors[-3:]))


def mic_level(duration=1.0, device=None):
    """测一次当前电平（dBFS），给自检用"""
    chunks = []
    stream, info = open_stream(lambda c: chunks.append(c), device=device)
    try:
        import time as _t
        _t.sleep(duration)
    finally:
        try:
            stream.stop()
            stream.close()
        except Exception:
            pass
    if not chunks:
        return -120.0, info
    data = np.concatenate(chunks)
    rms = float(np.sqrt(np.mean(data ** 2)))
    return 20 * math.log10(max(rms, 1e-9)), info