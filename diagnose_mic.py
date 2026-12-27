# -*- coding: utf-8 -*-
"""逐个输入设备录 1.2 秒，测环境电平，找出真正在用的话筒"""
import sys, time
sys.path.insert(0, r"C:\Users\borui\Doubao\chats\2026-12-18\new-chat\语音输入")
import numpy as np
import sounddevice as sd

devs = sd.query_devices()
print("default in/out:", sd.default.device)
rows = []
for i, d in enumerate(devs):
    if d["max_input_channels"] < 1:
        continue
    name = d["name"]
    host = d["hostapi"]
    hostname = sd.query_hostapis(host)["name"]
    rec = None
    err = ""
    try:
        data = sd.rec(int(1.2 * 16000), samplerate=16000, channels=1, dtype="float32", device=i)
        sd.wait()
        rec = data[:, 0]
    except Exception as e:
        err = str(e)[:60]
    if rec is not None:
        rms = float(np.sqrt(np.mean(rec ** 2)))
        db = 20 * np.log10(max(rms, 1e-9))
        clip = float(np.max(np.abs(rec)))
        rows.append((i, hostname, name, db, clip, ""))
    else:
        rows.append((i, hostname, name, -999.0, 0, err))

rows.sort(key=lambda r: -r[3])
print("%-4s %-22s %-38s %8s %7s %s" % ("idx", "hostapi", "name", "dBFS", "peak", "note"))
for r in rows:
    print("%-4d %-22s %-38s %8.1f %7.3f %s" % r)