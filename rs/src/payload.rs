//! 单文件 exe 的模型/运行库载荷（压缩自解压）
//!
//! v3.4「三合一」结构：
//!   外层是 x86 启动器（rs/src/launcher.rs），它内嵌三套架构内核 exe、三套运行库 DLL 和共享模型，
//!   启动时按本机架构把对应文件解压到 %LOCALAPPDATA%\WinHVoiceInput\payload\ 并写一份
//!   manifest-<x64|arm64|x86>.json，然后带着 WINH_PAYLOAD（缓存根目录）与 WINH_LAUNCHER（外层 exe 路径）
//!   环境变量启动对应的内核 exe。内核（本文件所在程序）启动后直接读取 WINH_PAYLOAD 下的这份清单，
//!   所有文件都已解压好，ensure() 只做存在性校验即可立即命中缓存。
//!
//! 兼容旧版（单架构 exe 把载荷追加在自己末尾）：尾部 24 字节索引
//!   [8 字节魔数 "DVPAY002"/"DVPAY003"][<u64 JSON 偏移>][<u64 JSON 长度>]
//! 清单 JSON: {"files": {"name": {"offset":..,"size":..,"csize":..,"sha256":"..","alg":"xpress_huff"}}}
//!   offset/size = 压缩后位置/长度；csize 可选，没有则视为未压缩（旧格式 "DVPAY001" 兼容）。
//! 首次运行把文件解压到 %LOCALAPPDATA%\WinHVoiceInput\payload\<sha前16位>\，之后直接用缓存。
use core::ffi::c_void;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::win::HANDLE;

const FOOTER_MAGIC: &[u8; 8] = b"DVPAY002";
const FOOTER_MAGIC_3: &[u8; 8] = b"DVPAY003";
const FOOTER_MAGIC_OLD: &[u8; 8] = b"DVPAY001";
const FOOTER_LEN: u64 = 24;
const CHUNK: usize = 1 << 20;
const COMPRESS_ALGORITHM_XPRESS_HUFF: u32 = 4;

#[link(name = "cabinet")]
extern "system" {
    fn CreateDecompressor(Algorithm: u32, AllocationRoutines: *const c_void, DecompressorHandle: *mut HANDLE) -> i32;
    fn Decompress(
        DecompressorHandle: HANDLE,
        CompressedData: *const c_void,
        CompressedDataSize: usize,
        UncompressedBuffer: *mut c_void,
        UncompressedBufferSize: usize,
        UncompressedDataSize: *mut usize,
    ) -> i32;
    fn CloseDecompressor(DecompressorHandle: HANDLE) -> i32;
}

pub fn arch_tag() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        "x64"
    }
    #[cfg(target_arch = "aarch64")]
    {
        "arm64"
    }
    #[cfg(target_arch = "x86")]
    {
        "x86"
    }
}

fn env_payload_root() -> Option<PathBuf> {
    std::env::var_os("WINH_PAYLOAD")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn exe_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("voice_input.exe"))
}

fn read_manifest() -> Option<Value> {
    // 三合一模式：读启动器写好的 per-arch 清单（键名与旧版一致，都是裸文件名）
    if let Some(root) = env_payload_root() {
        let p = root.join(format!("manifest-{}.json", arch_tag()));
        let buf = fs::read(&p).ok()?;
        return serde_json::from_slice(&buf).ok();
    }
    // 兼容旧版：载荷追加在 exe 末尾
    let exe = exe_path();
    let mut f = File::open(&exe).ok()?;
    let size = f.metadata().ok()?.len();
    if size < FOOTER_LEN {
        return None;
    }
    f.seek(SeekFrom::Start(size - FOOTER_LEN)).ok()?;
    let mut foot = [0u8; 24];
    f.read_exact(&mut foot).ok()?;
    if &foot[0..8] != FOOTER_MAGIC && &foot[0..8] != FOOTER_MAGIC_3 && &foot[0..8] != FOOTER_MAGIC_OLD {
        return None;
    }
    let json_off = u64::from_le_bytes(foot[8..16].try_into().ok()?);
    let json_len = u64::from_le_bytes(foot[16..24].try_into().ok()?);
    if json_off.checked_add(json_len)? > size || json_len > 4 * 1024 * 1024 {
        return None;
    }
    f.seek(SeekFrom::Start(json_off)).ok()?;
    let mut buf = vec![0u8; json_len as usize];
    f.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

pub fn manifest() -> Option<&'static Value> {
    static M: OnceLock<Option<Value>> = OnceLock::new();
    M.get_or_init(read_manifest).as_ref()
}

pub fn cache_root() -> PathBuf {
    if let Some(root) = env_payload_root() {
        let _ = fs::create_dir_all(&root);
        return root;
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("TEMP"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let d = base.join("WinHVoiceInput").join("payload");
    if fs::create_dir_all(&d).is_ok() {
        return d;
    }
    let fallback = std::env::temp_dir().join("WinHVoiceInput_payload");
    let _ = fs::create_dir_all(&fallback);
    fallback
}

/// 清单条目：(offset, 原始大小, 原始 sha256, 压缩后大小/算法)
struct Entry {
    offset: u64,
    size: u64,
    sha: String,
    csize: Option<u64>,
    alg: Option<String>,
}

fn entry(name: &str) -> Option<Entry> {
    let m = manifest()?;
    let e = m.get("files")?.get(name)?;
    let off = e.get("offset")?.as_u64()?;
    let size = e.get("size")?.as_u64()?;
    let sha = e.get("sha256")?.as_str()?.to_string();
    let csize = e.get("csize").and_then(|v| v.as_u64());
    let alg = e.get("alg").and_then(|v| v.as_str()).map(|s| s.to_string());
    Some(Entry { offset: off, size, sha, csize, alg })
}

/// 同一目录放多个 DLL（sherpa-onnx-c-api.dll 依赖同目录的 onnxruntime.dll）
fn subdir_for(name: &str, sha: &str) -> String {
    if name.to_ascii_lowercase().ends_with(".dll") {
        if let Some(e) = entry("sherpa-onnx-c-api.dll") {
            return e.sha.chars().take(16).collect();
        }
    }
    sha.chars().take(16).collect()
}

/// 读出 exe 里的（可能是压缩的）载荷并写到 tmp，返回原始内容的 sha256 hex
fn extract(offset: u64, size: u64, csize: Option<u64>, alg: Option<&str>, tmp: &Path) -> io::Result<String> {
    let mut src = File::open(exe_path())?;
    src.seek(SeekFrom::Start(offset))?;
    if let (Some(csize), Some("xpress_huff")) = (csize, alg) {
        // 压缩载荷：整块读入 → cabinet.dll 解压 → 校验 → 写盘
        let mut comp = vec![0u8; csize as usize];
        src.read_exact(&mut comp)?;
        let mut out = vec![0u8; size as usize];
        let mut out_len: usize = 0;
        unsafe {
            let mut h: HANDLE = core::ptr::null_mut();
            if CreateDecompressor(COMPRESS_ALGORITHM_XPRESS_HUFF, core::ptr::null(), &mut h) == 0 {
                return Err(io::Error::last_os_error());
            }
            let ok = Decompress(h, comp.as_ptr() as *const c_void, comp.len(), out.as_mut_ptr() as *mut c_void, out.len(), &mut out_len);
            let err = if ok == 0 { Some(io::Error::last_os_error()) } else { None };
            CloseDecompressor(h);
            if let Some(e) = err {
                return Err(e);
            }
        }
        if out_len as u64 != size {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "解压后大小不符"));
        }
        let digest = Sha256::digest(&out);
        let hex: String = digest.iter().map(|b| format!("{:02x}", b)).collect();
        let mut dst = OpenOptions::new().write(true).create(true).truncate(true).open(tmp)?;
        dst.write_all(&out)?;
        dst.flush()?;
        return Ok(hex);
    }
    // 未压缩（旧格式）：边拷贝边算 sha256
    let mut dst = OpenOptions::new().write(true).create(true).truncate(true).open(tmp)?;
    let mut hasher = Sha256::new();
    let mut remain = size;
    let mut buf = vec![0u8; CHUNK];
    while remain > 0 {
        let n = remain.min(CHUNK as u64) as usize;
        src.read_exact(&mut buf[..n])?;
        dst.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        remain -= n as u64;
    }
    dst.flush()?;
    let d = hasher.finalize();
    Ok(d.iter().map(|b| format!("{:02x}", b)).collect())
}

pub fn ensure(name: &str) -> Option<PathBuf> {
    let e = entry(name)?;
    let out_dir = cache_root().join(subdir_for(name, &e.sha));
    let out = out_dir.join(name);
    if let Ok(md) = fs::metadata(&out) {
        if md.len() == e.size {
            return Some(out);
        }
    }
    // 三合一模式下文件由外层启动器解压好；这里只处理旧版自解压（或缓存被手动删掉时尝试自解压）
    if env_payload_root().is_some() {
        return None;
    }
    let _ = fs::create_dir_all(&out_dir);
    let tmp = out_dir.join(format!("{}.part", name));
    match extract(e.offset, e.size, e.csize, e.alg.as_deref(), &tmp) {
        Ok(d) if d == e.sha => {
            let _ = fs::rename(&tmp, &out);
            if out.exists() {
                Some(out)
            } else {
                None
            }
        }
        _ => {
            let _ = fs::remove_file(&tmp);
            None
        }
    }
}

/// 找文件：先看 exe 载荷（三合一模式=启动器解压好的缓存），再看 exe 同目录 / models 目录 / 缓存目录（方便源码/开发运行）
pub fn find_file(name: &str) -> Option<PathBuf> {
    if manifest().is_some() {
        if let Some(p) = ensure(name) {
            return Some(p);
        }
    }
    let base = crate::common::base_dir();
    let candidates = [
        base.join(name),
        base.join("models").join("sensevoice").join(name),
        base.join("models").join(name),
        base.join("bin").join(name),
    ];
    for c in candidates.iter() {
        if c.exists() {
            return Some(c.clone());
        }
    }
    // 缓存目录按文件名兜底搜索
    let root = cache_root();
    if let Ok(rd) = fs::read_dir(&root) {
        for ent in rd.flatten() {
            let p = ent.path().join(name);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

/// 把内置的附加资源（图标、ps1 脚本）写到缓存目录，返回路径
pub fn materialize_bytes(dirs: &str, name: &str, bytes: &[u8]) -> Option<PathBuf> {
    let dir = cache_root().join(dirs);
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(name);
    if let Ok(md) = fs::metadata(&path) {
        if md.len() == bytes.len() as u64 {
            return Some(path);
        }
    }
    if fs::write(&path, bytes).is_ok() {
        Some(path)
    } else {
        None
    }
}

pub fn _unused(_: &Path) {}