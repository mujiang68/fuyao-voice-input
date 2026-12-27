# -*- coding: utf-8 -*-
"""下载 SenseVoice 中文识别模型到 models/sensevoice/（仅源码运行需要；exe 已内置模型）"""
import os
import shutil
import sys
from pathlib import Path

os.environ.setdefault("HF_ENDPOINT", "https://hf-mirror.com")
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")

ROOT = Path(__file__).resolve().parent
OUT = ROOT / "models" / "sensevoice"
CACHE = ROOT / "models"
REPO = "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17"


def main():
    from huggingface_hub import snapshot_download
    OUT.mkdir(parents=True, exist_ok=True)
    print("下载 %s ..." % REPO)
    path = snapshot_download(REPO, cache_dir=str(CACHE), allow_patterns=["model.int8.onnx", "tokens.txt"])
    for name in ("model.int8.onnx", "tokens.txt"):
        src = Path(path) / name
        if src.exists():
            shutil.copy2(str(src), str(OUT / name))
            print("  ->", OUT / name)
    print("完成")


if __name__ == "__main__":
    main()