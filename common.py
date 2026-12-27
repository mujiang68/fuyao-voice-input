# -*- coding: utf-8 -*-
"""公共配置、路径与日志"""
import json
import sys
import time
from pathlib import Path

APP_NAME = "语音输入"
APP_VERSION = "2.0"

FROZEN = bool(getattr(sys, "frozen", False))
if FROZEN:
    # 打包成 exe 后：配置/日志写在 exe 旁边；打包进去的只读资源在 _MEIPASS 里
    BASE_DIR = Path(sys.executable).resolve().parent
    RES_DIR = Path(getattr(sys, "_MEIPASS", BASE_DIR))
else:
    BASE_DIR = Path(__file__).resolve().parent
    RES_DIR = BASE_DIR

CONFIG_PATH = BASE_DIR / "config.json"
LOG_PATH = BASE_DIR / "voice_input.log"

DEFAULT_ENGINE = "sensevoice"
ENGINE_KEYS = ("sensevoice", "windows")

DEFAULT_CONFIG = {
    "hotkey": "win+h",
    "engine": "sensevoice",
    "sensevoice": {
        "model_dir": "models",
        "num_threads": 4,
        "language": "zh",
        "use_itn": True,
    },
    "windows_pack": {
        "culture": "zh-CN",
    },
    "audio": {
        "gain_db": 12,
    },
    "vad": {
        "energy_threshold": 0.006,
        "noise_multiplier": 2.0,
        "silence_ms": 800,
        "max_segment_s": 20,
        "min_segment_ms": 300,
    },
    "live_preview": True,
    "preview_interval_s": 0.5,
    "output": {
        "method": "paste",
        "restore_clipboard": True,
        "press_enter": False,
    },
    "overlay": {
        "enabled": True,
    },
    "input_device": None,
}


def log(msg):
    try:
        with open(LOG_PATH, "a", encoding="utf-8") as f:
            f.write(time.strftime("[%Y-%m-%d %H:%M:%S] ") + str(msg) + "\n")
    except Exception:
        pass


def _merge(user, base):
    out = dict(base)
    for k, v in (user or {}).items():
        if isinstance(v, dict) and isinstance(out.get(k), dict):
            out[k] = _merge(v, out[k])
        else:
            out[k] = v
    return out


def load_config():
    if CONFIG_PATH.exists():
        try:
            with open(CONFIG_PATH, "r", encoding="utf-8") as f:
                user = json.load(f)
            cfg = _merge(user, DEFAULT_CONFIG)
        except Exception as e:
            log("config load failed, use defaults: %r" % (e,))
            cfg = json.loads(json.dumps(DEFAULT_CONFIG))
    else:
        cfg = json.loads(json.dumps(DEFAULT_CONFIG))
        save_config(cfg)
    # 旧版配置里的 paraformer / whisper 引擎已经移除，回落到默认引擎
    if cfg.get("engine") not in ENGINE_KEYS:
        log("engine %r not available, fallback to %s" % (cfg.get("engine"), DEFAULT_ENGINE))
        cfg["engine"] = DEFAULT_ENGINE
    return cfg


def save_config(cfg):
    try:
        with open(CONFIG_PATH, "w", encoding="utf-8") as f:
            json.dump(cfg, f, ensure_ascii=False, indent=2)
    except Exception as e:
        log("config save failed: %r" % (e,))


def pretty_hotkey(s):
    names = {"win": "Win", "ctrl": "Ctrl", "alt": "Alt", "shift": "Shift"}
    parts = [p.strip() for p in str(s).replace(" ", "").split("+") if p.strip()]
    return "+".join(names.get(p.lower(), p.upper() if len(p) == 1 else p.capitalize()) for p in parts)