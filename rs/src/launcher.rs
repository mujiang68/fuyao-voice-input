#![windows_subsystem = "windows"]
//! 三合一单文件 exe 的最外层启动器（x86 构建：在 x86 原生、x64 WOW64、ARM64 x86 模拟下都能启动）
//!
//! 同一个 exe 内嵌：
//!   - 共享模型：SenseVoice int8、Parakeet 110M int8、tokens
//!   - 三套运行库 DLL：x64 / ARM64 / x86（sherpa-onnx-c-api + onnxruntime + 对应 VC 运行库）
//!   - 三个架构的内核程序：x64 / ARM64 / x86（即 rs/src/main.rs 编译出的 voice_input.exe）
//!
//! 启动流程：
//!   1. GetNativeSystemInfo 判断本机真实架构（WOW64 下也返回原生架构）
//!      0=INTEL(x86) / 9=AMD64(x64) / 12=ARM64
//!   2. 把本架构需要的文件解压到 %LOCALAPPDATA%\WinHVoiceInput\payload\<sha16>\（与内核的缓存约定一致），
//!      内核 exe 解到 %LOCALAPPDATA%\WinHVoiceInput\core\<arch>-<sha16>\扶摇语音.exe
//!      并写一份 per-arch 清单 payload\manifest-<arch>.json 给内核读
//!   3. SetEnvironmentVariableW 设 WINH_PAYLOAD（缓存根）与 WINH_LAUNCHER（本 exe 路径），
//!      CreateProcessW 启动内核（配置 config.json / 日志仍在外层 exe 同目录）；
//!      命令行辅助模式（参数以 -- 开头）会等内核退出并返回退出码，正常 GUI 启动则直接退出不留后台。
//! 开发调试环境变量：WINH_FORCE_ARCH=x64|arm64|x86 强制选某套内核；WINH_EXTRACT_ONLY=1 只解压不启动。
use core::ffi::c_void;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::ptr;

type HWND = *mut c_void;
type HANDLE = *mut c_void;
type HDC = *mut c_void;
type HBRUSH = *mut c_void;
type HFONT = *mut c_void;
type HGDIOBJ = *mut c_void;
type WPARAM = usize;
type LPARAM = isize;
type LRESULT = isize;

const FOOTER_MAGIC: &[u8; 8] = b"DVPAY003";
const FOOTER_LEN: u64 = 24;
const COMPRESS_ALGORITHM_XPRESS_HUFF: u32 = 4;

#[repr(C)]
struct SYSTEM_INFO {
    wProcessorArchitecture: u16,
    wReserved: u16,
    dwPageSize: u32,
    lpMinimumApplicationAddress: *mut c_void,
    lpMaximumApplicationAddress: *mut c_void,
    dwActiveProcessorMask: usize,
    dwNumberOfProcessors: u32,
    dwProcessorType: u32,
    dwAllocationGranularity: u32,
    wProcessorLevel: u16,
    wProcessorRevision: u16,
}

#[repr(C)]
struct STARTUPINFOW {
    cb: u32,
    lpReserved: *mut u16,
    lpDesktop: *mut u16,
    lpTitle: *mut u16,
    dwX: u32,
    dwY: u32,
    dwXSize: u32,
    dwYSize: u32,
    dwXCountChars: u32,
    dwYCountChars: u32,
    dwFillAttribute: u32,
    dwFlags: u32,
    wShowWindow: u16,
    cbReserved2: u16,
    lpReserved2: *mut u8,
    hStdInput: *mut c_void,
    hStdOutput: *mut c_void,
    hStdError: *mut c_void,
}

#[repr(C)]
struct PROCESS_INFORMATION {
    hProcess: HANDLE,
    hThread: HANDLE,
    dwProcessId: u32,
    dwThreadId: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MSG {
    hwnd: HWND,
    message: u32,
    wParam: WPARAM,
    lParam: LPARAM,
    time: u32,
    pt: POINT,
    lPrivate: u32,
}
impl Default for MSG {
    fn default() -> Self {
        MSG { hwnd: ptr::null_mut(), message: 0, wParam: 0, lParam: 0, time: 0, pt: POINT::default(), lPrivate: 0 }
    }
}

#[repr(C)]
struct PAINTSTRUCT {
    hdc: HDC,
    fErase: i32,
    rcPaint: RECT,
    fRestore: i32,
    fIncUpdate: i32,
    rgbReserved: [u8; 32],
}
impl Default for PAINTSTRUCT {
    fn default() -> Self {
        PAINTSTRUCT { hdc: ptr::null_mut(), fErase: 0, rcPaint: RECT::default(), fRestore: 0, fIncUpdate: 0, rgbReserved: [0; 32] }
    }
}

type WNDPROC = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

#[repr(C)]
struct WNDCLASSEXW {
    cbSize: u32,
    style: u32,
    lpfnWndProc: Option<WNDPROC>,
    cbClsExtra: i32,
    cbWndExtra: i32,
    hInstance: *mut c_void,
    hIcon: *mut c_void,
    hCursor: *mut c_void,
    hbrBackground: HBRUSH,
    lpszMenuName: *const u16,
    lpszClassName: *const u16,
    hIconSm: *mut c_void,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetNativeSystemInfo(lpSystemInfo: *mut SYSTEM_INFO);
    fn GetCommandLineW() -> *const u16;
    fn GetLastError() -> u32;
    fn SetEnvironmentVariableW(lpName: *const u16, lpValue: *const u16) -> i32;
    fn CreateProcessW(
        lpApplicationName: *const u16,
        lpCommandLine: *mut u16,
        lpProcessAttributes: *const c_void,
        lpThreadAttributes: *const c_void,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: *const c_void,
        lpCurrentDirectory: *const u16,
        lpStartupInfo: *const STARTUPINFOW,
        lpProcessInformation: *mut PROCESS_INFORMATION,
    ) -> i32;
    fn WaitForSingleObject(hHandle: HANDLE, dwMilliseconds: u32) -> u32;
    fn GetExitCodeProcess(hProcess: HANDLE, lpExitCode: *mut u32) -> i32;
    fn CloseHandle(hObject: HANDLE) -> i32;
}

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

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(lpWndClass: *const WNDCLASSEXW) -> u16;
    fn CreateWindowExW(
        dwExStyle: u32,
        lpClassName: *const u16,
        lpWindowName: *const u16,
        dwStyle: u32,
        X: i32,
        Y: i32,
        nWidth: i32,
        nHeight: i32,
        hWndParent: HWND,
        hMenu: *mut c_void,
        hInstance: *mut c_void,
        lpParam: *mut c_void,
    ) -> HWND;
    fn ShowWindow(hWnd: HWND, nCmdShow: i32) -> i32;
    fn UpdateWindow(hWnd: HWND) -> i32;
    fn DestroyWindow(hWnd: HWND) -> i32;
    fn DefWindowProcW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    fn InvalidateRect(hWnd: HWND, lpRect: *const RECT, bErase: i32) -> i32;
    fn BeginPaint(hWnd: HWND, lpPaint: *mut PAINTSTRUCT) -> HDC;
    fn EndPaint(hWnd: HWND, lpPaint: *const PAINTSTRUCT) -> i32;
    fn PeekMessageW(lpMsg: *mut MSG, hWnd: HWND, wMsgFilterMin: u32, wMsgFilterMax: u32, wRemoveMsg: u32) -> i32;
    fn TranslateMessage(lpMsg: *const MSG) -> i32;
    fn DispatchMessageW(lpMsg: *const MSG) -> LRESULT;
    fn GetSystemMetrics(nIndex: i32) -> i32;
    fn MessageBoxW(hWnd: HWND, lpText: *const u16, lpCaption: *const u16, uType: u32) -> i32;
    fn GetWindowLongW(hWnd: HWND, nIndex: i32) -> isize;
    fn SetWindowLongW(hWnd: HWND, nIndex: i32, dwNewLong: isize) -> isize;
    fn GetDC(hWnd: HWND) -> HDC;
    fn ReleaseDC(hWnd: HWND, hDC: HDC) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateFontW(
        cHeight: i32,
        cWidth: i32,
        cEscapement: i32,
        cOrientation: i32,
        cWeight: i32,
        bItalic: u32,
        bUnderline: u32,
        bStrikeOut: u32,
        iCharSet: u32,
        iOutPrecision: u32,
        iClipPrecision: u32,
        iQuality: u32,
        iPitchAndFamily: u32,
        pszFaceName: *const u16,
    ) -> HFONT;
    fn CreateSolidBrush(color: u32) -> HBRUSH;
    fn FillRect(hdc: HDC, lprc: *const RECT, hbr: HBRUSH) -> i32;
    fn SelectObject(hdc: HDC, h: HGDIOBJ) -> HGDIOBJ;
    fn DeleteObject(h: HGDIOBJ) -> i32;
    fn SetBkMode(hdc: HDC, mode: i32) -> i32;
    fn SetTextColor(hdc: HDC, color: u32) -> u32;
    fn DrawTextW(hdc: HDC, lpchText: *const u16, cchText: i32, lprc: *mut RECT, format: u32) -> i32;
    fn GetDeviceCaps(hdc: HDC, index: i32) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

fn fail(msg: &str) -> i32 {
    unsafe {
        let t = wide(msg);
        let c = wide("扶摇语音");
        MessageBoxW(ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x10 /* MB_ICONERROR */);
    }
    1
}

fn native_arch() -> Option<&'static str> {
    if let Ok(f) = std::env::var("WINH_FORCE_ARCH") {
        match f.trim() {
            "x64" => return Some("x64"),
            "arm64" => return Some("arm64"),
            "x86" => return Some("x86"),
            _ => {}
        }
    }
    unsafe {
        let mut si: SYSTEM_INFO = std::mem::zeroed();
        GetNativeSystemInfo(&mut si);
        match si.wProcessorArchitecture {
            0 => Some("x86"),   // PROCESSOR_ARCHITECTURE_INTEL
            9 => Some("x64"),   // PROCESSOR_ARCHITECTURE_AMD64
            12 => Some("arm64"), // PROCESSOR_ARCHITECTURE_ARM64
            _ => None,
        }
    }
}

struct Entry {
    offset: u64,
    size: u64,
    csize: u64,
    sha: String,
}

fn get_entry(m: &Value, key: &str) -> Option<Entry> {
    let e = m.get("files")?.get(key)?;
    Some(Entry {
        offset: e.get("offset")?.as_u64()?,
        size: e.get("size")?.as_u64()?,
        csize: e.get("csize")?.as_u64()?,
        sha: e.get("sha256")?.as_str()?.to_string(),
    })
}

struct Job {
    key: String,
    plain_name: String,
    raw: Value,
    dest: PathBuf,
    entry: Entry,
    is_core: bool,
}

// =====================================================================
//  简单的解压进度窗口（首次启动时显示）
// =====================================================================
const PROG_W: i32 = 480;
const PROG_H: i32 = 164;

struct Progress {
    hwnd: HWND,
    msg: String,
    pct: f32,
    font_big: HFONT,
    font_small: HFONT,
}

impl Progress {
    fn create() -> Option<Box<Progress>> {
        unsafe {
            let cls = wide("WinHVoiceInputBoot");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(prog_wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: ptr::null_mut(),
                hIcon: ptr::null_mut(),
                hCursor: ptr::null_mut(),
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: cls.as_ptr(),
                hIconSm: ptr::null_mut(),
            };
            RegisterClassExW(&wc);
            let mut p = Box::new(Progress {
                hwnd: ptr::null_mut(),
                msg: String::from("准备中…"),
                pct: 0.0,
                font_big: ptr::null_mut(),
                font_small: ptr::null_mut(),
            });
            let sw = GetSystemMetrics(0 /* SM_CXSCREEN */);
            let sh = GetSystemMetrics(1 /* SM_CYSCREEN */);
            let x = ((sw - PROG_W) / 2).max(0);
            let y = ((sh - PROG_H) / 2).max(0);
            let this: *mut Progress = &mut *p;
            let title = wide("扶摇语音");
            let hwnd = CreateWindowExW(
                0x00000008 /* WS_EX_TOPMOST */ | 0x00000080 /* WS_EX_TOOLWINDOW */,
                cls.as_ptr(),
                title.as_ptr(),
                0x80000000 /* WS_POPUP */ | 0x10000000 /* WS_VISIBLE */,
                x,
                y,
                PROG_W,
                PROG_H,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                this as *mut c_void,
            );
            if hwnd.is_null() {
                return None;
            }
            p.hwnd = hwnd;
            let screen_dc = GetDC(ptr::null_mut());
            let dpi_y = GetDeviceCaps(screen_dc, 90 /* LOGPIXELSY */);
            ReleaseDC(ptr::null_mut(), screen_dc);
            let face = wide("Microsoft YaHei UI");
            p.font_big = CreateFontW(-((17 * dpi_y + 36) / 72), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            p.font_small = CreateFontW(-((10 * dpi_y + 36) / 72), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            ShowWindow(hwnd, 5 /* SW_SHOW */);
            UpdateWindow(hwnd);
            Some(p)
        }
    }

    fn update(&mut self, msg: String, pct: f32) {
        self.msg = msg;
        self.pct = pct.clamp(0.0, 1.0);
        unsafe {
            InvalidateRect(self.hwnd, ptr::null(), 0);
            UpdateWindow(self.hwnd);
            let mut m = MSG::default();
            while PeekMessageW(&mut m, ptr::null_mut(), 0, 0, 1 /* PM_REMOVE */) != 0 {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }

    fn close(mut self: Box<Self>) {
        unsafe {
            DestroyWindow(self.hwnd);
            if !self.font_big.is_null() {
                DeleteObject(self.font_big);
            }
            if !self.font_small.is_null() {
                DeleteObject(self.font_small);
            }
        }
    }

    unsafe fn paint(&self, hdc: HDC) {
        let full = RECT { left: 0, top: 0, right: PROG_W, bottom: PROG_H };
        let bg = CreateSolidBrush(0x0024241e); // #1e1e24 (BGR)
        FillRect(hdc, &full, bg);
        DeleteObject(bg);
        SetBkMode(hdc, 1 /* TRANSPARENT */);

        let old_font = SelectObject(hdc, self.font_big);
        SetTextColor(hdc, 0x00f5f4f4); // #f4f4f5
        let title: Vec<u16> = "扶摇语音".encode_utf16().collect();
        let mut r1 = RECT { left: 28, top: 22, right: PROG_W - 28, bottom: 54 };
        DrawTextW(hdc, title.as_ptr(), title.len() as i32, &mut r1, 0x20 /* DT_SINGLELINE */ | 0x800 /* DT_NOPREFIX */);

        SelectObject(hdc, self.font_small);
        SetTextColor(hdc, 0x00aaa1a1); // #a1a1aa
        let mw: Vec<u16> = self.msg.encode_utf16().collect();
        let mut r2 = RECT { left: 28, top: 62, right: PROG_W - 28, bottom: 88 };
        DrawTextW(
            hdc,
            mw.as_ptr(),
            mw.len() as i32,
            &mut r2,
            0x20 /* DT_SINGLELINE */ | 0x8000 /* DT_END_ELLIPSIS */ | 0x800 /* DT_NOPREFIX */,
        );

        // 进度条
        let track = RECT { left: 28, top: 112, right: PROG_W - 28, bottom: 122 };
        let tb = CreateSolidBrush(0x002a2727); // #27272a
        FillRect(hdc, &track, tb);
        DeleteObject(tb);
        let inner_w = (PROG_W - 56) as f32;
        let w = (inner_w * self.pct) as i32;
        if w > 0 {
            let fill = RECT { left: 28, top: 112, right: 28 + w, bottom: 122 };
            let fb = CreateSolidBrush(0x005ec522); // #22c55e
            FillRect(hdc, &fill, fb);
            DeleteObject(fb);
        }
        // 底部小字
        SetTextColor(hdc, 0x0071717a); // #71717a
        let tip: Vec<u16> = "仅首次启动需要解压，之后每次秒开".encode_utf16().collect();
        let mut r3 = RECT { left: 28, top: 132, right: PROG_W - 28, bottom: 152 };
        DrawTextW(hdc, tip.as_ptr(), tip.len() as i32, &mut r3, 0x20 | 0x800);
        SelectObject(hdc, old_font);
    }
}

unsafe extern "system" fn prog_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == 0x0081 /* WM_NCCREATE */ {
        let params = *(lp as *const *mut c_void);
        SetWindowLongW(hwnd, -21 /* GWLP_USERDATA */, params as isize);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    if msg == 0x0014 /* WM_ERASEBKGND */ {
        return 1;
    }
    if msg == 0x000F /* WM_PAINT */ {
        let p = GetWindowLongW(hwnd, -21) as *const Progress;
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if !p.is_null() {
            (*p).paint(hdc);
        }
        EndPaint(hwnd, &ps);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// =====================================================================
//  解压
// =====================================================================
fn sha16(sha: &str) -> String {
    sha.chars().take(16).collect()
}

fn file_size_ok(p: &Path, size: u64) -> bool {
    fs::metadata(p).map(|m| m.is_file() && m.len() == size).unwrap_or(false)
}

fn sha256_file(p: &Path) -> Option<String> {
    let mut f = File::open(p).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let d = Sha256::digest(&buf);
    Some(d.iter().map(|b| format!("{:02x}", b)).collect())
}

fn extract_file(archive: &mut File, job: &Job) -> Result<(), String> {
    archive
        .seek(SeekFrom::Start(job.entry.offset))
        .map_err(|e| format!("定位失败: {}", e))?;
    let mut comp = vec![0u8; job.entry.csize as usize];
    archive.read_exact(&mut comp).map_err(|e| format!("读取压缩数据失败: {}", e))?;
    let mut out = vec![0u8; job.entry.size as usize];
    let mut out_len: usize = 0;
    unsafe {
        let mut h: HANDLE = ptr::null_mut();
        if CreateDecompressor(COMPRESS_ALGORITHM_XPRESS_HUFF, ptr::null(), &mut h) == 0 {
            return Err(format!("CreateDecompressor 失败（{}）", GetLastError()));
        }
        let ok = Decompress(
            h,
            comp.as_ptr() as *const c_void,
            comp.len(),
            out.as_mut_ptr() as *mut c_void,
            out.len(),
            &mut out_len,
        );
        let err = if ok == 0 { Some(GetLastError()) } else { None };
        CloseDecompressor(h);
        if let Some(e) = err {
            return Err(format!("解压 {} 失败（{}）", job.plain_name, e));
        }
    }
    drop(comp);
    if out_len as u64 != job.entry.size {
        return Err(format!("解压 {} 后大小不符", job.plain_name));
    }
    let digest = Sha256::digest(&out);
    let hex: String = digest.iter().map(|b| format!("{:02x}", b)).collect();
    if hex != job.entry.sha {
        return Err(format!("{} 校验失败（文件损坏）", job.plain_name));
    }
    if let Some(parent) = job.dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
    }
    let fname = job.dest.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = job.dest.with_file_name(format!("{}.part", fname));
    {
        let mut f = File::create(&tmp).map_err(|e| format!("写入 {} 失败: {}", fname, e))?;
        f.write_all(&out).map_err(|e| format!("写入 {} 失败: {}", fname, e))?;
        f.flush().ok();
    }
    drop(out);
    let _ = fs::remove_file(&job.dest);
    fs::rename(&tmp, &job.dest).map_err(|e| format!("保存 {} 失败: {}", fname, e))?;
    Ok(())
}

/// 取 GetCommandLineW 里去掉 argv[0] 之后的原始参数字符串
fn command_line_rest() -> String {
    unsafe {
        let p = GetCommandLineW();
        if p.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while *p.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        let t = s.trim_start();
        let rest = if let Some(stripped) = t.strip_prefix('"') {
            match stripped.find('"') {
                Some(i) => &stripped[i + 1..],
                None => "",
            }
        } else {
            match t.find(char::is_whitespace) {
                Some(i) => &t[i..],
                None => "",
            }
        };
        rest.to_string()
    }
}

fn run() -> i32 {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return fail(&format!("获取程序路径失败：{}", e)),
    };
    // 1) 读尾部的清单（DVPAY003）
    let mut archive = match File::open(&exe) {
        Ok(f) => f,
        Err(e) => return fail(&format!("打开自身失败：{}", e)),
    };
    let m = (|| -> Option<Value> {
        let size = archive.metadata().ok()?.len();
        if size < FOOTER_LEN {
            return None;
        }
        // 数字签名会在文件末尾追加 Authenticode 证书表，载荷尾注不再位于文件最末尾；
        // 因此在末尾 64KB 内从后往前查找 DVPAY003 尾注。
        let tail_len = size.min(65536) as usize;
        if tail_len < FOOTER_LEN as usize {
            return None;
        }
        archive.seek(SeekFrom::Start(size - tail_len as u64)).ok()?;
        let mut tail = vec![0u8; tail_len];
        archive.read_exact(&mut tail).ok()?;
        for i in (0..=tail_len - FOOTER_LEN as usize).rev() {
            if &tail[i..i + 8] != FOOTER_MAGIC {
                continue;
            }
            let foot = &tail[i..i + 24];
            let off = u64::from_le_bytes(foot[8..16].try_into().ok()?);
            let len = u64::from_le_bytes(foot[16..24].try_into().ok()?) as usize;
            if len > 4 * 1024 * 1024 || off.saturating_add(len as u64) > size {
                continue;
            }
            archive.seek(SeekFrom::Start(off)).ok()?;
            let mut buf = vec![0u8; len];
            if archive.read_exact(&mut buf).is_err() {
                continue;
            }
            if let Ok(v) = serde_json::from_slice::<Value>(&buf) {
                return Some(v);
            }
        }
        None
    })();
    let Some(m) = m else {
        return fail("没有找到内置载荷：请运行完整的「扶摇语音.exe」单文件（三合一版）。");
    };

    // 2) 本机架构 + 缓存目录
    let Some(arch) = native_arch() else {
        return fail("不支持的处理器架构（仅支持 x64 / ARM64 / x86）。");
    };
    let local = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("TEMP"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let app_root = local.join("WinHVoiceInput");
    let payload_root = app_root.join("payload");
    let core_base = app_root.join("core");
    if let Err(e) = fs::create_dir_all(&payload_root).and_then(|_| fs::create_dir_all(&core_base)) {
        return fail(&format!("创建缓存目录失败：{}", e));
    }

    // 3) 组装本架构要用的文件清单
    let Some(arch_info) = m.get("arch").and_then(|a| a.get(arch)) else {
        return fail(&format!("内置载荷缺少 {} 架构的内核", arch));
    };
    let Some(core_key) = arch_info.get("core").and_then(|v| v.as_str()) else {
        return fail("载荷清单损坏（缺少 core）");
    };
    let mut jobs: Vec<Job> = Vec::new();
    if let Some(shared) = m.get("shared").and_then(|v| v.as_array()) {
        for sv in shared {
            let Some(name) = sv.as_str() else { continue };
            let Some(entry) = get_entry(&m, name) else {
                return fail(&format!("载荷清单缺少 {}", name));
            };
            let raw = m.get("files").and_then(|f| f.get(name)).cloned().unwrap_or(Value::Null);
            let dest = payload_root.join(sha16(&entry.sha)).join(name);
            jobs.push(Job { key: name.to_string(), plain_name: name.to_string(), raw, dest, entry, is_core: false });
        }
    }
    let runtime: Vec<String> = arch_info
        .get("runtime")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    let Some(sherpa_key) = runtime.iter().find(|n| n.eq_ignore_ascii_case("sherpa-onnx-c-api.dll")) else {
        return fail("载荷清单损坏（缺少运行库列表）");
    };
    let Some(sherpa_entry) = get_entry(&m, &format!("{}/{}", arch, sherpa_key)) else {
        return fail("载荷清单缺少 sherpa-onnx 运行库");
    };
    let rt_dir = payload_root.join(sha16(&sherpa_entry.sha));
    for dll in &runtime {
        let key = format!("{}/{}", arch, dll);
        let Some(entry) = get_entry(&m, &key) else {
            return fail(&format!("载荷清单缺少 {}", key));
        };
        let raw = m.get("files").and_then(|f| f.get(&key)).cloned().unwrap_or(Value::Null);
        jobs.push(Job { key, plain_name: dll.clone(), raw, dest: rt_dir.join(dll), entry, is_core: false });
    }
    let Some(core_entry) = get_entry(&m, core_key) else {
        return fail("载荷清单缺少内核程序");
    };
    let core_raw = m.get("files").and_then(|f| f.get(core_key)).cloned().unwrap_or(Value::Null);
    let core_dir_name = format!("{}-{}", arch, sha16(&core_entry.sha));
    let core_path = core_base.join(&core_dir_name).join("扶摇语音.exe");
    jobs.push(Job {
        key: core_key.to_string(),
        plain_name: "core".to_string(),
        raw: core_raw,
        dest: core_path.clone(),
        entry: core_entry,
        is_core: true,
    });

    // 4) 判断哪些文件需要解压（普通文件看大小；内核 exe 额外核对 sha256，防止半截/损坏）
    let needs_work: Vec<bool> = jobs
        .iter()
        .map(|j| {
            if !file_size_ok(&j.dest, j.entry.size) {
                return true;
            }
            if j.is_core {
                return sha256_file(&j.dest).as_deref() != Some(j.entry.sha.as_str());
            }
            false
        })
        .collect();
    let pending_count = needs_work.iter().filter(|b| **b).count();
    if pending_count > 0 {
        let total: u64 = jobs.iter().zip(needs_work.iter()).filter(|(_, w)| **w).map(|(j, _)| j.entry.size).sum();
        let mut done: u64 = 0;
        let mut ui = Progress::create();
        if let Some(u) = ui.as_mut() {
            u.update(format!("首次启动：正在解压内置模型与运行库（共 {:.0} MB，只需一次）…", total as f64 / 1048576.0), 0.0);
        }
        for (j, &need) in jobs.iter().zip(needs_work.iter()) {
            if !need {
                continue;
            }
            if let Some(u) = ui.as_mut() {
                let pct = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                let label = if j.is_core { "内核程序" } else { j.plain_name.as_str() };
                u.update(format!("正在解压 {}…  {:.0}%", label, pct * 100.0), pct);
            }
            if let Err(e) = extract_file(&mut archive, j) {
                if let Some(u) = ui.take() {
                    u.close();
                }
                return fail(&format!("首次解压失败：\n{}", e));
            }
            done += j.entry.size;
            if let Some(u) = ui.as_mut() {
                let pct = if total > 0 { done as f32 / total as f32 } else { 1.0 };
                u.update(format!("正在解压 {}…  {:.0}%", if j.is_core { "内核程序" } else { j.plain_name.as_str() }, pct * 100.0), pct);
            }
        }
        if let Some(u) = ui.take() {
            u.close();
        }
    }
    // 清理其它旧版本的同架构内核目录（保留当前这次用的）
    if let Ok(rd) = fs::read_dir(&core_base) {
        let prefix = format!("{}-", arch);
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) && name != core_dir_name && ent.path().is_dir() {
                let _ = fs::remove_dir_all(ent.path());
            }
        }
    }

    // 5) 写 per-arch 清单（给内核 payload.rs 读；键名=裸文件名）
    let mut files_map = Map::new();
    for j in &jobs {
        if j.is_core {
            continue;
        }
        files_map.insert(j.plain_name.clone(), j.raw.clone());
    }
    let manifest_json = json!({ "files": Value::Object(files_map) });
    let manifest_bytes = match serde_json::to_vec(&manifest_json) {
        Ok(b) => b,
        Err(e) => return fail(&format!("生成清单失败：{}", e)),
    };
    let manifest_path = payload_root.join(format!("manifest-{}.json", arch));
    let same = fs::read(&manifest_path).map(|old| old == manifest_bytes).unwrap_or(false);
    if !same {
        let tmp = payload_root.join(format!("manifest-{}.json.part", arch));
        if let Err(e) = fs::write(&tmp, &manifest_bytes).and_then(|_| fs::rename(&tmp, &manifest_path)) {
            return fail(&format!("写入清单失败：{}", e));
        }
    }

    // 6) 开发调试：只解压不启动
    if std::env::var_os("WINH_EXTRACT_ONLY").map(|v| !v.is_empty()).unwrap_or(false) {
        return 0;
    }

    // 7) 启动内核
    unsafe {
        let n = wide("WINH_PAYLOAD");
        let v = wide(&payload_root.to_string_lossy());
        SetEnvironmentVariableW(n.as_ptr(), v.as_ptr());
        let n2 = wide("WINH_LAUNCHER");
        let exe_str = exe.to_string_lossy().into_owned();
        let v2 = wide(&exe_str);
        SetEnvironmentVariableW(n2.as_ptr(), v2.as_ptr());
    }
    let rest = command_line_rest();
    let core_str = core_path.to_string_lossy().into_owned();
    let cmdline = format!("\"{}\"{}", core_str, rest);
    let app_w = wide(&core_str);
    let mut cmd_w = wide(&cmdline);
    let wait_mode = rest.trim_start().starts_with("--");
    unsafe {
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessW(
            app_w.as_ptr(),
            cmd_w.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            0,
            ptr::null(),
            ptr::null(),
            &si,
            &mut pi,
        );
        if ok == 0 {
            return fail(&format!("启动内核失败（错误码 {}）：\n{}", GetLastError(), core_str));
        }
        if wait_mode {
            WaitForSingleObject(pi.hProcess, 0xFFFFFFFF);
            let mut code: u32 = 0;
            GetExitCodeProcess(pi.hProcess, &mut code);
            CloseHandle(pi.hProcess);
            CloseHandle(pi.hThread);
            code as i32
        } else {
            CloseHandle(pi.hProcess);
            CloseHandle(pi.hThread);
            0
        }
    }
}

fn main() {
    let code = run();
    std::process::exit(code);
}