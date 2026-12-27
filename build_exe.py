# -*- coding: utf-8 -*-
"""打包单文件 exe

用法（在装有依赖的 Python 下）：
    python build_exe.py

流程：
1. 生成程序图标 assets/app.ico（用 Pillow 画一个蓝底白字「语」）
2. 调用 PyInstaller 打成 onefile、无控制台的 语音输入.exe
3. 把 SenseVoice 模型（models/sensevoice/model.int8.onnx + tokens.txt）追加到 exe 尾部，
   并写入尾部索引；程序首次运行时自动解到 %LOCALAPPDATA%\\WinHVoiceInput\\payload 下缓存
4. 把最终 exe 复制到项目根目录
"""
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent
DIST = ROOT / "dist"
BUILD = ROOT / "build"
EXE_NAME = "语音输入"
FINAL_EXE = ROOT / (EXE_NAME + ".exe")

FOOTER_MAGIC = b"DVPAY001"
FOOTER_STRUCT = struct.Struct("<8sQQ")
CHUNK = 1 << 20


def make_icon(path):
    from PIL import Image, ImageDraw, ImageFont
    sizes = [16, 24, 32, 48, 64, 128, 256]
    base = None
    for s in sizes:
        img = Image.new("RGBA", (s, s), (0, 0, 0, 0))
        d = ImageDraw.Draw(img)
        d.rounded_rectangle((1, 1, s - 2, s - 2), radius=max(2, int(s * 0.22)), fill=(37, 99, 235, 255))
        font = None
        for name in ("msyhbd.ttc", "msyh.ttc", "simhei.ttf"):
            try:
                font = ImageFont.truetype(os.path.join(r"C:\Windows\Fonts", name), int(s * 0.62))
                break
            except Exception:
                continue
        try:
            d.text((s // 2, s // 2 + max(1, s // 32)), "语", font=font, fill=(255, 255, 255, 255), anchor="mm")
        except Exception:
            pass
        if s == 256:
            base = img
    path.parent.mkdir(parents=True, exist_ok=True)
    base.save(str(path), format="ICO", sizes=[(s, s) for s in sizes])


def sha256_of(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            b = f.read(CHUNK)
            if not b:
                break
            h.update(b)
    return h.hexdigest()


def append_payload(exe_path, files):
    """把 files 追加到 exe 末尾并写索引"""
    pos = exe_path.stat().st_size
    manifest = {"files": {}}
    for p in files:
        p = Path(p)
        size = p.stat().st_size
        digest = sha256_of(p)
        manifest["files"][p.name] = {"offset": pos, "size": size, "sha256": digest}
        pos += size
        print("  payload: %s  %.2f MB  sha=%s..." % (p.name, size / 1048576.0, digest[:12]))
    with open(exe_path, "ab") as f:
        for p in files:
            with open(p, "rb") as src:
                shutil.copyfileobj(src, f, CHUNK)
        json_bytes = json.dumps(manifest).encode("utf-8")
        json_off = f.tell()
        f.write(json_bytes)
        f.write(FOOTER_STRUCT.pack(FOOTER_MAGIC, json_off, len(json_bytes)))
    print("  payload appended, exe size = %.1f MB" % (exe_path.stat().st_size / 1048576.0))


def main():
    model_dir = ROOT / "models" / "sensevoice"
    model = model_dir / "model.int8.onnx"
    tokens = model_dir / "tokens.txt"
    for p in (model, tokens):
        if not p.exists():
            print("缺少模型文件:", p)
            sys.exit(1)

    icon = ROOT / "assets" / "app.ico"
    make_icon(icon)
    print("icon:", icon)

    cmd = [
        sys.executable, "-m", "PyInstaller",
        "--noconfirm", "--clean", "--onefile", "--windowed",
        "--name", EXE_NAME,
        "--icon", str(icon),
        "--distpath", str(DIST),
        "--workpath", str(BUILD),
        "--specpath", str(BUILD),
        "--add-data", "%s;." % (ROOT / "win_dictation.ps1"),
        "--collect-all", "sherpa_onnx",
        "--collect-all", "sounddevice",
        "--collect-all", "_sounddevice_data",
        "--hidden-import", "pystray._win32",
        "--exclude-module", "faster_whisper",
        "--exclude-module", "ctranslate2",
        "--exclude-module", "av",
        "--exclude-module", "tokenizers",
        "--exclude-module", "huggingface_hub",
        "--exclude-module", "scipy",
        "--exclude-module", "matplotlib",
        "--exclude-module", "IPython",
        "--exclude-module", "pytest",
        "--exclude-module", "unittest",
        "--exclude-module", "pydoc",
        str(ROOT / "main.py"),
    ]
    print("running PyInstaller ...")
    t0 = time.time()
    r = subprocess.run(cmd, cwd=str(ROOT))
    if r.returncode != 0:
        print("PyInstaller failed, code", r.returncode)
        sys.exit(r.returncode)
    print("PyInstaller done in %.0fs" % (time.time() - t0))

    exe = DIST / (EXE_NAME + ".exe")
    if not exe.exists():
        print("exe not found:", exe)
        sys.exit(1)
    print("base exe size: %.1f MB" % (exe.stat().st_size / 1048576.0))

    append_payload(exe, [model, tokens])

    shutil.copy2(str(exe), str(FINAL_EXE))
    print("FINAL EXE:", FINAL_EXE, "%.1f MB" % (FINAL_EXE.stat().st_size / 1048576.0))


if __name__ == "__main__":
    main()