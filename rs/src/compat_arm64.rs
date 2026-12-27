//! ARM64 交叉链接补丁：本机只有 Windows SDK 的 ARM64 库，没有安装 MSVC 的 ARM64 CRT 库，
//! 所以用 rust-lld 链接时缺少 msvcrt.lib 里的 3 个符号：memcmp / atexit / type_info vftable。
//! 这里用纯 Rust 补齐（x64 构建不参与）。
#![cfg(target_arch = "aarch64")]

use core::sync::atomic::{AtomicUsize, Ordering};

/// PE TLS 目录里的模块索引变量：加载器会把本模块的 TLS 索引入口写进这里（必须在可写 .data 段）。
/// 初值 0x544C5349 ("TLSI") 是给 build_rust.py 定位用的标记，链接后脚本会把这里的地址填进 TLS 目录。
#[no_mangle]
pub static _tls_index: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0x544C5349);

/// MSVC CRT 的 `_tls_used`（IMAGE_TLS_DIRECTORY64）：lld-link 发现这个符号后，会把 PE 数据目录第 9 项
/// （TLS Directory）指向这 40 字节并写 Characteristics；没有它加载器就不会初始化线程局部存储。
/// 但地址字段 lld 不会填（本来由 msvcrt.lib 里的 CRT 模板带重定位填），
/// 所以用 4 个初值 0x544C5331..33 的标记，让 build_rust.py 链接后扫描这 40 字节并把真实地址写进来。
/// 必须非零初值才会放进有文件数据的 .data（全零会被放进 .bss）。
#[repr(C)]
pub struct TlsDirectory64 {
    start_raw: u64,
    end_raw: u64,
    index_addr: u64,
    callbacks: u64,
    zero_fill: u32,
    characteristics: u32,
}

#[used]
#[no_mangle]
pub static mut _tls_used: TlsDirectory64 = TlsDirectory64 {
    start_raw: 0x544C5331,
    end_raw: 0x544C5332,
    index_addr: 0x544C5333,
    callbacks: 0,
    zero_fill: 0,
    characteristics: 0x400000,
};

/// 异常分发桩：本程序 panic=abort，不使用 C++ 异常，被调用时直接返回 ExceptionContinueSearch
#[no_mangle]
pub unsafe extern "C" fn __CxxFrameHandler3(
    _exc: *mut u8,
    _establisher: u64,
    _ctx: *mut u8,
    _disp: *mut u8,
) -> i32 {
    1
}

/// 进程入口（PE /ENTRY:mainCRTStartup）：跳过 MSVC CRT 初始化，直接调用 Rust 生成的 main 包装函数，
/// 再以 ExitProcess 结束。本程序是 GUI 子系统，日志/配置/环境变量全部走 Win32 API，不依赖 CRT 全局状态。
/// 用汇编写是因为 Rust 里声明 extern "main" 会和本 crate 的 fn main 入口冲突。
core::arch::global_asm!(
    ".globl mainCRTStartup",
    ".p2align 2",
    ".seh_proc mainCRTStartup",
    "mainCRTStartup:",
    "stp x29, x30, [sp, #-16]!",
    ".seh_save_fplr_x 16",
    "mov x29, sp",
    ".seh_set_fp",
    ".seh_endprologue",
    "mov x0, #0",
    "mov x1, #0",
    "bl main",
    "bl ExitProcess",
    ".seh_endproc",
);

/// 等价于 C 的 memcmp（用 volatile 读，防止编译器把循环再优化成对 memcmp 的调用）
#[no_mangle]
pub unsafe extern "C" fn memcmp(s1: *const u8, s2: *const u8, n: usize) -> i32 {
    let mut i = 0usize;
    while i < n {
        let a = core::ptr::read_volatile(s1.add(i));
        let b = core::ptr::read_volatile(s2.add(i));
        if a != b {
            return a as i32 - b as i32;
        }
        i += 1;
    }
    0
}

const MAX_ATEXIT: usize = 32;
static ATEXIT_FNS: [AtomicUsize; MAX_ATEXIT] = [const { AtomicUsize::new(0) }; MAX_ATEXIT];
static ATEXIT_COUNT: AtomicUsize = AtomicUsize::new(0);

/// 记录退出回调（Rust std 用于 TLS 清理）；进程退出前由 run_atexit_handlers 统一调用
#[no_mangle]
pub unsafe extern "C" fn atexit(func: Option<unsafe extern "C" fn()>) -> i32 {
    let Some(f) = func else { return 0 };
    let idx = ATEXIT_COUNT.fetch_add(1, Ordering::SeqCst);
    if idx < MAX_ATEXIT {
        ATEXIT_FNS[idx].store(f as usize, Ordering::SeqCst);
        0
    } else {
        ATEXIT_COUNT.fetch_sub(1, Ordering::SeqCst);
        1
    }
}

/// 逆序执行 atexit 登记的回调（main 返回 / 退出时调用一次）
pub fn run_atexit_handlers() {
    let n = ATEXIT_COUNT.swap(0, Ordering::SeqCst).min(MAX_ATEXIT);
    for i in (0..n).rev() {
        let p = ATEXIT_FNS[i].swap(0, Ordering::SeqCst);
        if p != 0 {
            let f: unsafe extern "C" fn() = unsafe { core::mem::transmute(p) };
            unsafe { f() };
        }
    }
}

/// MSVC type_info 的 vftable 数据符号（panic=abort 下仅作为数据引用，不会真正虚调用）
#[export_name = "??_7type_info@@6B@"]
pub static TYPE_INFO_VFTABLE: [usize; 2] = [0, 0];

/// ARM64 大栈帧探测函数：rustc/LLVM 约定 x15 = 栈帧大小 / 16（16 字节单位），
/// 调用后由调用方执行 sub sp, sp, x15, lsl #4，所以必须原样保留 x15。
/// 本函数把 [sp - bytes, sp) 的每个 4KB 页都触碰一次，让 Windows 的栈保护页机制正确扩展栈。
core::arch::global_asm!(
    ".globl __chkstk",
    ".p2align 2",
    "__chkstk:",
    "lsl x16, x15, #4",
    "mov x17, sp",
    "1:",
    "sub x17, x17, #4096",
    "subs x16, x16, #4096",
    "str xzr, [x17]",
    "b.gt 1b",
    "ret",
);

/// 等价于 C 的 memset（volatile 防止 LLVM 把循环再识别成对 memset 的调用）
#[no_mangle]
pub unsafe extern "C" fn memset(dst: *mut u8, c: i32, n: usize) -> *mut u8 {
    let byte = c as u8;
    let mut i = 0usize;
    while i < n {
        core::ptr::write_volatile(dst.add(i), byte);
        i += 1;
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let mut i = 0usize;
    while i < n {
        let b = core::ptr::read_volatile(src.add(i));
        core::ptr::write_volatile(dst.add(i), b);
        i += 1;
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if (dst as usize) < (src as usize) {
        let mut i = 0usize;
        while i < n {
            let b = core::ptr::read_volatile(src.add(i));
            core::ptr::write_volatile(dst.add(i), b);
            i += 1;
        }
    } else {
        let mut i = n;
        while i > 0 {
            i -= 1;
            let b = core::ptr::read_volatile(src.add(i));
            core::ptr::write_volatile(dst.add(i), b);
        }
    }
    dst
}