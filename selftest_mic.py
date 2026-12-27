# -*- coding: utf-8 -*-
"""端到端自检：一边用扬声器播放已知句子，一边用麦克风录回来，再交给当前识别引擎

这样可以完全不依赖人说话，就能判断「麦克风是否真的在收音」「录音链路是否有问题」。
用法：python selftest_mic.py
"""
import sys, time
from pathlib import Path

BASE = Path(__file__).resolve().parent
sys.path.insert(0, str(BASE))

import numpy as np

import audio
import engines
from common import load_config

WAV = Path(r"C:\Users\borui\AppData\Local\Temp\stt_test\test.wav")
SENTENCE = "今天天气不错，我们下午去操场打篮球。"


def record_with_playback(device=None, lead=1.0, tail=1.5):
    chunks = []
    stream, info = audio.open_stream(lambda c: chunks.append(c), device=device)
    print("采集设备:", info.get("name"), "(", info.get("hostapi"), "原生", info.get("native_sr"), "Hz )")
    time.sleep(lead)
    print("开始播放测试语音，请让扬声器正常出声...")
    import winsound
    winsound.PlaySound(str(WAV), winsound.SND_FILENAME)
    time.sleep(tail)
    try:
        stream.stop()
        stream.close()
    except Exception:
        pass
    data = np.concatenate(chunks) if chunks else np.zeros(0, dtype=np.float32)
    return data


def main():
    if not WAV.exists():
        print("缺少测试音频:", WAV)
        return
    data = record_with_playback()
    dur = len(data) / 16000.0
    rms = float(np.sqrt(np.mean(data ** 2))) if data.size else 0.0
    db = 20 * np.log10(max(rms, 1e-9))
    peak = float(np.max(np.abs(data))) if data.size else 0.0
    print("录到 %.1f 秒音频，整体 %.1f dBFS，峰值 %.3f" % (dur, db, peak))

    if peak < 0.002:
        print("=> 麦克风几乎没收到任何声音（扬声器在响也没录进去），说明当前设备不是你在用的话筒，或者话筒被静音/没插。")
        return

    cfg = load_config()
    print("=> 麦克风有信号，下面用 %s 识别这段录音：" % cfg["engine"])
    eng = engines.build_engines(cfg, BASE)[cfg["engine"]]
    eng.preload()
    eng.wait_ready(180)
    if not eng.ready:
        print("模型加载失败:", eng.error)
        return
    t0 = time.time()
    text = eng.decode(data)
    print("识别结果 (%.1fs): %s" % (time.time() - t0, text))
    print("原句：", SENTENCE)
    print("相似度参考：", "基本一致" if text and SENTENCE[:6] in text else "不一致，需要排查")
    eng.shutdown()


if __name__ == "__main__":
    main()