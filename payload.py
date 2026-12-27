# -*- coding: utf-8 -*-
"""单文件 exe 的模型载荷支持

打包脚本会把模型文件追加在 exe 末尾，并写一个 24 字节的尾部索引：
    [8 字节魔数]["<8sQQ" 结构：魔数 + JSON 清单偏移 + JSON 长度]
JSON 清单里记录每个文件的 offset / size / sha256。
首次运行时把模型从 exe 里解压到 %LOCALAPPDATA%\\WinHVoiceInput\\payload\\<哈希前 16 位>\\，
之后每次启动直接读缓存文件，不再重复解压。
"""
import hashlib
import json
import os
import struct
import sys
from pathlib import Path

FOOTER_MAGIC = b"DVPAY001"
FOOTER_STRUCT = struct.Struct("<8sQQ")
CHUNK = 1 << 20


def _exe_path():
    return Path(sys.executable)


def read_manifest():
    """读取 exe 尾部清单；不是带载荷的 exe（比如源码运行）返回 None"""
    try:
        exe = _exe_path()
        if not exe.exists():
            return None
        with open(exe, "rb") as f:
            f.seek(0, 2)
            size = f.tell()
            if size < FOOTER_STRUCT.size:
                return None
            f.seek(size - FOOTER_STRUCT.size)
            magic, json_off, json_len = FOOTER_STRUCT.unpack(f.read(FOOTER_STRUCT.size))
            if magic != FOOTER_MAGIC:
                return None
            if json_off + json_len > size or json_len > 4 * 1024 * 1024:
                return None
            f.seek(json_off)
            data = f.read(json_len)
        return json.loads(data.decode("utf-8"))
    except Exception:
        return None


def cache_root():
    base = os.environ.get("LOCALAPPDATA") or os.environ.get("TEMP") or str(Path.home())
    d = Path(base) / "WinHVoiceInput" / "payload"
    try:
        d.mkdir(parents=True, exist_ok=True)
    except Exception:
        d = Path(os.environ.get("TEMP", str(Path.home()))) / "WinHVoiceInput_payload"
        d.mkdir(parents=True, exist_ok=True)
    return d


def has_payload():
    return read_manifest() is not None


def payload_has(name):
    m = read_manifest()
    return bool(m and name in (m.get("files") or {}))


def ensure(name):
    """确保载荷里的文件已解到本地缓存，返回 Path；失败返回 None"""
    m = read_manifest()
    if not m:
        return None
    ent = (m.get("files") or {}).get(name)
    if not ent:
        return None
    try:
        sha = str(ent["sha256"])
        size = int(ent["size"])
        offset = int(ent["offset"])
    except Exception:
        return None
    out_dir = cache_root() / sha[:16]
    out = out_dir / name
    try:
        if out.exists() and out.stat().st_size == size:
            return out
    except Exception:
        pass
    try:
        out_dir.mkdir(parents=True, exist_ok=True)
        tmp = out_dir / (name + ".part")
        h = hashlib.sha256()
        with open(_exe_path(), "rb") as src, open(tmp, "wb") as dst:
            src.seek(offset)
            remain = size
            while remain > 0:
                buf = src.read(min(CHUNK, remain))
                if not buf:
                    raise IOError("unexpected EOF in payload")
                dst.write(buf)
                h.update(buf)
                remain -= len(buf)
        if h.hexdigest() != sha:
            raise IOError("checksum mismatch")
        os.replace(tmp, out)
        return out
    except Exception:
        try:
            (out_dir / (name + ".part")).unlink()
        except Exception:
            pass
        return None


def all_payload_names():
    m = read_manifest()
    if not m:
        return []
    return list((m.get("files") or {}).keys())