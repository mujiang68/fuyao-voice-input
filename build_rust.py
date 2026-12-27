# -*- coding: utf-8 -*-
"""
构建 Rust 版三合一单文件 exe：扶摇语音（x64 + ARM64 + x86 合并，共享一份模型）

产物只有一个文件：扶摇语音.exe
  ┌ 外层：x86 启动器（rs/src/launcher.rs，32 位 PE，可在 x86 原生 / x64 WOW64 / ARM64 x86 模拟下运行）
  ├ 共享模型（只存一份）：SenseVoice model.int8.onnx + tokens.txt + Parakeet-110M int8 + tokens
  ├ 三套运行库：x64（2 个 DLL）、arm64（5 个 DLL）、x86（5 个 DLL）
  └ 三个架构的内核程序：rs/src/main.rs 编出的 voice_input.exe（各约 0.5MB）

全部用 cabinet.dll 的 XPRESS_HUFF 压缩追加到 exe 末尾，尾部 24 字节索引 [b"DVPAY003"][json 偏移][json 长度]。
运行时启动器用 GetNativeSystemInfo 判断本机真实架构，只解压本架构需要的运行库 + 内核，共享模型解压一次，
解压到 %LOCALAPPDATA%\\WinHVoiceInput\\ （模型按 sha16 目录、运行库按 sherpa-onnx-c-api.dll 的 sha16 目录，
与内核 payload.rs 的缓存约定一致），写 payload\\manifest-<arch>.json，设 WINH_PAYLOAD / WINH_LAUNCHER 后启动内核。

用法：
    python build_rust.py                 # 构建 x64 + arm64 + x86 三合一
    python build_rust.py --skip-cargo    # 只重新打包（用已编译好的内核/启动器）
"""
import ctypes
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import time
from ctypes import wintypes
from pathlib import Path

ALG_XPRESS_HUFF = 4
_cab = ctypes.WinDLL("cabinet.dll")
_cab.CreateCompressor.argtypes = [wintypes.DWORD, ctypes.c_void_p, ctypes.POINTER(wintypes.HANDLE)]
_cab.CreateCompressor.restype = wintypes.BOOL
_cab.Compress.argtypes = [wintypes.HANDLE, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_size_t)]
_cab.Compress.restype = wintypes.BOOL
_cab.CloseCompressor.argtypes = [wintypes.HANDLE]


def compress_xpress_huff(data: bytes) -> bytes:
    h = wintypes.HANDLE()
    if not _cab.CreateCompressor(ALG_XPRESS_HUFF, None, ctypes.byref(h)):
        raise SystemExit(f"CreateCompressor 失败: {ctypes.get_last_error()}")
    cap = int(len(data) * 1.02) + (2 << 20)
    out = ctypes.create_string_buffer(cap)
    outsz = ctypes.c_size_t(0)
    ok = _cab.Compress(h, data, len(data), out, cap, ctypes.byref(outsz))
    _cab.CloseCompressor(h)
    if not ok:
        raise SystemExit(f"Compress 失败: {ctypes.get_last_error()}")
    return out.raw[: outsz.value]


ROOT = Path(__file__).resolve().parent
RS_DIR = ROOT / "rs"
OUT_EXE = ROOT / "扶摇语音.exe"

VENV_PY_LIB = Path(r"C:\Users\borui\AppData\Local\Programs\Python\Python312\Lib\site-packages\sherpa_onnx\lib")

PE_MACHINE = {"x86": 0x14C, "x64": 0x8664, "arm64": 0xAA64}
ARCHS = {
    "x64": {"triple": "x86_64-pc-windows-msvc", "runtime": None},
    "arm64": {"triple": "aarch64-pc-windows-msvc", "runtime": ROOT / "build_support" / "arm64" / "runtime"},
    "x86": {"triple": "i686-pc-windows-msvc", "runtime": ROOT / "build_support" / "x86" / "runtime"},
}

# 共享载荷（只存一份，所有架构共用）
SHARED_NAMES = [
    "silero_vad.onnx",         # Silero VAD int8/float ONNX（约 630KB，智能断句）
    "model.int8.onnx",         # SenseVoice-Small int8（中/英/日/韩/粤）
    "tokens.txt",
    "parakeet110.int8.onnx",   # Parakeet-TDT_CTC 110M int8（英文轻量高精度）
    "parakeet110_tokens.txt",
]
EXTRA_CRT_DLLS = ["MSVCP140.dll", "MSVCP140_1.dll", "VCRUNTIME140.dll"]


def pe_machine(path: Path) -> int:
    with open(path, "rb") as f:
        head = f.read(4096)
    if len(head) < 0x40 or head[:2] != b"MZ":
        return -1
    pe = struct.unpack_from("<I", head, 0x3C)[0]
    if pe + 6 > len(head) or head[pe:pe + 4] != b"PE\0\0":
        return -1
    return struct.unpack_from("<H", head, pe + 4)[0]


def find_shared_sources():
    cache_root = Path(os.environ.get("LOCALAPPDATA", "")) / "WinHVoiceInput" / "payload"
    found = {}

    def reg(name, path: Path):
        if name in found or not path or not path.is_file():
            return
        found[name] = path

    for name in ("model.int8.onnx", "tokens.txt"):
        for sub in ("models/sensevoice", "models", ""):
            reg(name, ROOT / sub / name)
        if name not in found and cache_root.is_dir():
            for dirpath, _dirs, fns in os.walk(cache_root):
                if name in fns:
                    reg(name, Path(dirpath) / name)
                    break
    reg("silero_vad.onnx", ROOT / "build_support" / "vad" / "silero_vad.onnx")
    reg("silero_vad.onnx", ROOT / "silero_vad.onnx")
    reg("parakeet110.int8.onnx", ROOT / "build_support" / "parakeet110" / "parakeet110.int8.onnx")
    reg("parakeet110_tokens.txt", ROOT / "build_support" / "parakeet110" / "parakeet110_tokens.txt")
    if "silero_vad.onnx" not in found and cache_root.is_dir():
        for dirpath, _dirs, fns in os.walk(cache_root):
            if "silero_vad.onnx" in fns:
                reg("silero_vad.onnx", Path(dirpath) / "silero_vad.onnx")
                break
    missing = [n for n in SHARED_NAMES if n not in found]
    if missing:
        raise SystemExit(f"缺少共享载荷文件: {missing}")
    return found


def runtime_names(arch: str):
    return ["sherpa-onnx-c-api.dll", "onnxruntime.dll"] + ([] if arch == "x64" else EXTRA_CRT_DLLS)


def runtime_sources(arch: str):
    base = VENV_PY_LIB if arch == "x64" else ARCHS[arch]["runtime"]
    out = {}
    for name in runtime_names(arch):
        p = base / name
        if not p.is_file():
            raise SystemExit(f"[{arch}] 缺少运行库 {p}")
        m = pe_machine(p)
        want = PE_MACHINE[arch]
        if m != want:
            raise SystemExit(f"[{arch}] 运行库 {p.name} 的 PE machine={m:#x}，期望 {want:#x}，拒绝混入其它架构 DLL")
        out[name] = p
    return out


def cargo_build(arch: str) -> Path:
    env = os.environ.copy()
    triple = ARCHS[arch]["triple"]
    if arch == "x64":
        cmd = ["cargo", "build", "--release", "--bin", "voice_input"]
        exe = RS_DIR / "target" / "release" / "voice_input.exe"
    else:
        cmd = ["cargo", "build", "--release", "--target", triple, "--bin", "voice_input"]
        exe = RS_DIR / "target" / triple / "release" / "voice_input.exe"
        if arch == "arm64":
            bs = ROOT / "build_support" / "arm64"
            env["RUSTFLAGS"] = f"-C linker=rust-lld -L native={bs} -C link-arg={bs / 'ucrt.lib'}"
    print(f"[{arch}] {' '.join(cmd)}")
    r = subprocess.run(cmd, cwd=str(RS_DIR), env=env)
    if r.returncode != 0:
        raise SystemExit(f"[{arch}] cargo build 失败")
    if not exe.is_file():
        raise SystemExit(f"[{arch}] 找不到 {exe}")
    m = pe_machine(exe)
    if m != PE_MACHINE[arch]:
        raise SystemExit(f"[{arch}] 内核 PE machine={m:#x} 不正确")
    return exe


def build_launcher(skip_cargo: bool) -> Path:
    exe = RS_DIR / "target" / "i686-pc-windows-msvc" / "release" / "launcher.exe"
    if not skip_cargo or not exe.is_file():
        cmd = ["cargo", "build", "--release", "--target", "i686-pc-windows-msvc", "--bin", "launcher"]
        print(f"[launcher] {' '.join(cmd)}")
        r = subprocess.run(cmd, cwd=str(RS_DIR))
        if r.returncode != 0:
            raise SystemExit("[launcher] cargo build 失败")
    if not exe.is_file():
        raise SystemExit(f"[launcher] 找不到 {exe}")
    if pe_machine(exe) != PE_MACHINE["x86"]:
        raise SystemExit("[launcher] 启动器必须是 x86 PE")
    return exe


TLS_MARK_START = 0x544C5331
TLS_MARK_END = 0x544C5332
TLS_MARK_INDEX = 0x544C5333
TLS_MARK_INDEX_VAR = 0x544C5349


def patch_arm64_tls(exe_path: Path):
    """ARM64 内核没有 MSVC CRT 的 msvcrt.lib，rust-lld 只把 PE TLS 目录指向 _tls_used 并写了 Characteristics，
    没有填 .tls 段起止地址和 _tls_index 地址（详见 rs/src/compat_arm64.rs 注释）。
    这里在链接产物里找到带 0x544C5331..33 标记的 40 字节结构，补齐 4 个 VA 字段。不改变文件大小。"""
    with open(exe_path, "r+b") as f:
        head = bytearray(f.read(4 << 20))
        pe = struct.unpack_from("<I", head, 0x3C)[0]
        if head[pe:pe + 4] != b"PE\0\0":
            raise SystemExit("[arm64] 不是 PE 文件")
        machine, nsec = struct.unpack_from("<HH", head, pe + 4)
        if machine != 0xAA64:
            raise SystemExit(f"[arm64] PE machine={machine:#x} 不是 ARM64")
        optsz = struct.unpack_from("<H", head, pe + 20)[0]
        opt = pe + 24
        magic = struct.unpack_from("<H", head, opt)[0]
        if magic == 0x20B:
            image_base = struct.unpack_from("<Q", head, opt + 24)[0]
            dd = opt + 112
        else:
            image_base = struct.unpack_from("<I", head, opt + 28)[0]
            dd = opt + 96
        so = opt + optsz
        secs = []
        for k in range(nsec):
            nm = bytes(head[so + k * 40: so + k * 40 + 8]).rstrip(b"\0").decode("ascii", "ignore")
            vsz, va, rsz, ro = struct.unpack_from("<IIII", head, so + k * 40 + 8)
            secs.append((nm, va, vsz, ro, rsz))

        def off_to_rva(off):
            for nm, va, vsz, ro, rsz in secs:
                if ro <= off < ro + rsz:
                    return va + (off - ro)
            return None

        pat = struct.pack("<QQQQII", TLS_MARK_START, TLS_MARK_END, TLS_MARK_INDEX, 0, 0, 0x400000)
        pos = head.find(pat)
        if pos < 0:
            pos = head.find(struct.pack("<QQQQ", TLS_MARK_START, TLS_MARK_END, TLS_MARK_INDEX, 0))
        if pos < 0:
            raise SystemExit("[arm64] 找不到 _tls_used 标记")
        tls_used_rva = off_to_rva(pos)
        ipos = head.find(struct.pack("<I", TLS_MARK_INDEX_VAR))
        if ipos < 0:
            raise SystemExit("[arm64] 找不到 _tls_index 标记")
        tls_index_rva = off_to_rva(ipos)
        tls_dir_rva, _tls_dir_sz = struct.unpack_from("<II", head, dd + 9 * 8)
        if tls_dir_rva != tls_used_rva:
            raise SystemExit(f"[arm64] TLS 数据目录 {tls_dir_rva:#x} != _tls_used {tls_used_rva:#x}")
        tls_sec = next((s for s in secs if s[0] == ".tls"), None)
        if tls_sec is None or tls_sec[2] == 0:
            raise SystemExit("[arm64] 找不到 .tls 段")
        _, tls_va, tls_vsz, _, _ = tls_sec
        start = image_base + tls_va
        end = start + tls_vsz
        index_va = image_base + tls_index_rva
        filled = struct.pack("<QQQQII", start, end, index_va, 0, 0, 0x400000)
        head[pos:pos + len(filled)] = filled
        f.seek(pos)
        f.write(filled)
        f.seek(0)
        back = f.read(pos + len(filled))[pos:pos + len(filled)]
        if struct.unpack("<QQQQII", back) != (start, end, index_va, 0, 0, 0x400000):
            raise SystemExit("[arm64] TLS 目录回读校验失败")
    print(f"      [arm64] TLS 目录已修补: .tls={tls_va:#x}+{tls_vsz:#x} ({tls_vsz} 字节), _tls_index={tls_index_rva:#x}")


def build(skip_cargo: bool):
    t0 = time.time()
    launcher = build_launcher(skip_cargo)
    cores = {arch: cargo_build(arch) for arch in ("x64", "arm64", "x86")}
    shared = find_shared_sources()
    runtimes = {arch: runtime_sources(arch) for arch in ("x64", "arm64", "x86")}

    # 压缩任务列表：(manifest key, 源文件, 是否共享/给内核显示的裸文件名)
    jobs = []
    for name in SHARED_NAMES:
        jobs.append((name, shared[name]))
    for arch in ("x64", "arm64", "x86"):
        for name, src in runtimes[arch].items():
            jobs.append((f"{arch}/{name}", src))

    # ARM64 内核先复制一份并修补 TLS，再压缩
    tmp_dir = Path(os.environ.get("TEMP", ".")) / "stt_v34"
    tmp_dir.mkdir(parents=True, exist_ok=True)
    arm_core = tmp_dir / "voice_input_arm64_patched.exe"
    shutil.copyfile(cores["arm64"], arm_core)
    patch_arm64_tls(arm_core)
    cores_to_pack = {"x64": cores["x64"], "arm64": arm_core, "x86": cores["x86"]}
    for arch in ("x64", "arm64", "x86"):
        jobs.append((f"core/{arch}.exe", cores_to_pack[arch]))

    print(f"[pack] 启动器 {launcher.stat().st_size / 1024:.1f} KB，压缩打包三合一 ...")
    tmp_out = OUT_EXE.with_name(OUT_EXE.name + ".building")
    shutil.copyfile(launcher, tmp_out)
    manifest = {
        "format": "winh-triarch-1",
        "version": "3.10.0",
        "shared": SHARED_NAMES,
        "files": {},
        "arch": {
            "x64": {"core": "core/x64.exe", "runtime": runtime_names("x64")},
            "arm64": {"core": "core/arm64.exe", "runtime": runtime_names("arm64")},
            "x86": {"core": "core/x86.exe", "runtime": runtime_names("x86")},
        },
    }
    raw_total = 0
    comp_total = 0
    with open(tmp_out, "ab") as f:
        for key, src in jobs:
            data = src.read_bytes()
            raw_total += len(data)
            sha = hashlib.sha256(data).hexdigest()
            t1 = time.time()
            comp = compress_xpress_huff(data)
            dt = time.time() - t1
            size = len(data)
            del data
            offset = f.tell()
            f.write(comp)
            csize = len(comp)
            comp_total += csize
            manifest["files"][key] = {
                "offset": offset,
                "size": size,
                "csize": csize,
                "sha256": sha,
                "alg": "xpress_huff",
            }
            print(
                f"      + {key:<32} {size / 1048576:8.2f} -> {csize / 1048576:8.2f} MB "
                f"({csize / max(size, 1) * 100:5.1f}%)  压缩 {dt:5.1f}s  sha256={sha[:16]}…"
            )
            del comp
        jb = json.dumps(manifest, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        json_off = f.tell()
        f.write(jb)
        f.write(b"DVPAY003")
        f.write(struct.pack("<QQ", json_off, len(jb)))
    print(f"      载荷总计: {raw_total / 1048576:.1f} MB -> {comp_total / 1048576:.1f} MB（压缩率 {comp_total / raw_total * 100:.1f}%）")

    # 覆盖前结束正在运行的旧实例（外层启动器和内核进程文件名都叫 扶摇语音.exe；旧版叫 语音输入.exe 也一并结束）
    for im in ("扶摇语音.exe", "语音输入.exe"):
        subprocess.run(["taskkill", "/F", "/IM", im], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(0.5)
    try:
        os.replace(tmp_out, OUT_EXE)
    except PermissionError:
        raise SystemExit(f"无法覆盖 {OUT_EXE.name}：请先退出正在运行的扶摇语音")
    total = OUT_EXE.stat().st_size
    print(f"[pack] 完成: {OUT_EXE}")
    print(f"      单文件体积 {total / 1048576:.2f} MB（程序本体 {launcher.stat().st_size / 1024:.1f} KB，载荷 {comp_total / 1048576:.1f} MB），总耗时 {time.time() - t0:.1f}s")

    # 清理旧产物（改名前叫 语音输入*.exe；三合一后只保留 扶摇语音.exe）
    for old in ("语音输入.exe", "语音输入-ARM64.exe", "语音输入-x86.exe"):
        p = ROOT / old
        if p.exists():
            backup = tmp_dir / "old_v33"
            backup.mkdir(parents=True, exist_ok=True)
            try:
                if not (backup / old).exists():
                    shutil.move(str(p), str(backup / old))
                else:
                    p.unlink()
                print(f"[clean] 已移除旧版 {old}")
            except Exception as e:
                print(f"[clean] 移除旧版 {old} 失败: {e}")


def main():
    build("--skip-cargo" in sys.argv[1:])


if __name__ == "__main__":
    main()