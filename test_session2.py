# -*- coding: utf-8 -*-
"""端到端会话测试：用麦克风实录 + 静音间隔喂给默认引擎，验证断句、预览、标点、收尾"""
import sys, time, threading
from pathlib import Path

BASE = Path(r"C:\Users\borui\Doubao\chats\2026-12-18\new-chat\语音输入")
sys.path.insert(0, str(BASE))
import numpy as np
import soundfile as sf
import audio
import engines
from common import load_config

cfg = load_config()
print("engine:", cfg["engine"], "gain:", cfg["audio"]["gain_db"], "vad:", cfg["vad"])

# 构造测试音频：静音1s + 句子A + 静音1.2s + 句子B + 静音1s
a, sr = sf.read(r"C:\Users\borui\AppData\Local\Temp\stt_test\offline16k.wav", dtype="float32")
if a.ndim > 1:
    a = a[:, 0]
if sr != 16000:
    n = int(len(a) * 16000 / sr)
    a = np.interp(np.linspace(0, len(a) - 1, n), np.arange(len(a)), a).astype(np.float32)
a = a[int(16000 * 1.0):]  # 去掉开头播放前静音
SIM = np.concatenate([
    np.zeros(16000, dtype=np.float32), a,
    np.zeros(int(16000 * 1.3), dtype=np.float32), a,
    np.zeros(16000, dtype=np.float32),
])


class FakeStream:
    def __init__(self, samplerate, channels, dtype, blocksize, device, callback):
        self.cb = callback
        self.block = blocksize
        self.running = False
        self.idx = 0

    def start(self):
        self.running = True
        threading.Thread(target=self._run, daemon=True).start()

    def _run(self):
        while self.running and self.idx < len(SIM):
            chunk = SIM[self.idx:self.idx + self.block].reshape(-1, 1)
            self.idx += self.block
            self.cb(chunk[:, 0])
            time.sleep(self.block / 16000.0)

    def stop(self):
        self.running = False

    def close(self):
        self.running = False


def fake_open(cb, device=None, blocksize_ms=30):
    s = FakeStream(16000, 1, "float32", 480, None, cb)
    s.start()  # 真实 open_stream 内部就会 start，这里保持一致
    return s, {"name": "FAKE", "hostapi": "test", "native_sr": 16000}


audio.open_stream = fake_open

eng = engines.SenseVoiceEngine(cfg, BASE)
t0 = time.time()
eng.preload()
eng.wait_ready(60)
print("ready:", eng.ready, "load %.2fs" % (time.time() - t0), "err:", eng.error)

events = []
done = threading.Event()


class CB:
    n = 0
    def level(self, db, v):
        CB.n += 1
        if CB.n % 15 == 0:
            print("  level %.1f dB voiced=%s" % (db, v), flush=True)
    def partial(self, t):
        events.append(("P", t))
    def final(self, t):
        events.append(("F", t)); print("FINAL:", t)
    def error(self, m):
        events.append(("E", m)); print("ERROR:", m)
    def done(self):
        events.append(("D",)); print("DONE"); done.set()


eng.start_session(CB())
# 等音频播完（含静音）后主动停止
time.sleep(len(SIM) / 16000.0 + 1.0)
eng.stop_session()
done.wait(10)
finals = [e[1] for e in events if e[0] == "F"]
print("\n段落数:", len(finals))
print("拼接结果:", "".join(finals))
print("预览次数:", len([1 for e in events if e[0] == "P"]))