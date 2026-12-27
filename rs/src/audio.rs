//! 麦克风录音：winmm MME 采集 → 抗混叠重采样 → 16k 单声道 float32 块
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use crate::config::Device;
use crate::resampler::{Resampler, TARGET_SR};
use crate::win::*;

// 6 块 × 30ms = 180ms 缓冲：比旧版 8 块（240ms）少 60ms 采集缓冲，热键到开录/停止收尾更跟手；
// 仍留有足够余量，本机及常见 MME 驱动在 CPU 抖动下不会丢音。
const NBUF: usize = 6;

#[derive(Clone)]
pub struct InDevice {
    pub index: u32,
    pub name: String,
    pub channels: u16,
}

pub fn list_devices() -> Vec<InDevice> {
    let mut out = Vec::new();
    let n = unsafe { waveInGetNumDevs() };
    for i in 0..n {
        let mut caps = WAVEINCAPSW::default();
        let r = unsafe { waveInGetDevCapsW(i as usize, &mut caps, size_of::<WAVEINCAPSW>() as u32) };
        if r != MMSYSERR_NOERROR {
            continue;
        }
        let len = caps.szPname.iter().position(|&c| c == 0).unwrap_or(32);
        let name = String::from_utf16_lossy(&caps.szPname[..len]);
        out.push(InDevice { index: i, name, channels: caps.wChannels });
    }
    out
}

pub fn device_name(id: u32) -> String {
    let mut caps = WAVEINCAPSW::default();
    let r = unsafe { waveInGetDevCapsW(id as usize, &mut caps, size_of::<WAVEINCAPSW>() as u32) };
    if r != MMSYSERR_NOERROR {
        return format!("device#{}", id);
    }
    let len = caps.szPname.iter().position(|&c| c == 0).unwrap_or(32);
    String::from_utf16_lossy(&caps.szPname[..len])
}

/// 默认输入设备：MME 的 WAVE_MAPPER 在本机会映射到不出声的虚拟源，
/// 所以优先挑名字里带 Microphone / 麦克风 的实体麦克风（排除 Pico、阵列等虚拟设备）。
fn pick_default_device() -> u32 {
    let devs = list_devices();
    let is_virtual = |n: &str| {
        let n = n.to_lowercase();
        n.contains("pico") || n.contains("virtual") || n.contains("阵列") || n.contains("stereo") || n.contains("映射器") || n.contains("mapper")
    };
    if let Some(d) = devs.iter().find(|d| {
        let n = d.name.to_lowercase();
        (n.contains("microphone") || n.contains("麦克风")) && !is_virtual(&d.name)
    }) {
        return d.index;
    }
    if let Some(d) = devs.iter().find(|d| !is_virtual(&d.name)) {
        return d.index;
    }
    WAVE_MAPPER
}

pub fn resolve_device(dev: &Device) -> u32 {
    let n = unsafe { waveInGetNumDevs() };
    match dev {
        Device::Default => pick_default_device(),
        Device::Index(i) => {
            if *i < n {
                *i
            } else {
                WAVE_MAPPER
            }
        }
        Device::Name(key) => {
            let k = key.trim().to_lowercase();
            for d in list_devices() {
                if d.name.to_lowercase().contains(&k) {
                    return d.index;
                }
            }
            WAVE_MAPPER
        }
    }
}

#[derive(Clone)]
pub struct CaptureInfo {
    pub index: u32,
    pub name: String,
    pub hostapi: String,
    pub native_sr: u32,
}

struct CapCtx {
    rs: Resampler,
    tx: Sender<Vec<f32>>,
    stop: AtomicBool,
    /// 采集设备是否仍正常（回调里 waveInAddBuffer 失败时置 false）
    alive: AtomicBool,
    /// 最近一次收到 WIM_DATA 的 tick（毫秒）；长时间没有回调视为麦克风被拔掉
    last_cb_ms: AtomicU64,
}

struct WaveBuf {
    hdr: WAVEHDR,
    data: Vec<i16>,
}

pub struct CapHandle {
    hwi: HANDLE,
    bufs: Vec<Box<WaveBuf>>,
    ctx: Box<CapCtx>,
    info: CaptureInfo,
    closed: bool,
}

unsafe impl Send for CapHandle {}

unsafe extern "system" fn wave_in_cb(hwi: HANDLE, u_msg: u32, dw_instance: usize, dw_param1: usize, _dw_param2: usize) {
    if u_msg != WIM_DATA {
        return;
    }
    let ctx = &mut *(dw_instance as *mut CapCtx);
    let hdr = dw_param1 as *mut WAVEHDR;
    if hdr.is_null() {
        return;
    }
    if ctx.stop.load(Ordering::Relaxed) {
        return;
    }
    ctx.last_cb_ms.store(GetTickCount64(), Ordering::Relaxed);
    let bytes = (*hdr).dwBytesRecorded as usize;
    let frames = bytes / 2;
    if frames > 0 && !(*hdr).lpData.is_null() {
        let data = std::slice::from_raw_parts((*hdr).lpData as *const i16, frames);
        let mut f = Vec::with_capacity(frames);
        for &s in data {
            f.push(s as f32 / 32768.0);
        }
        let out = ctx.rs.process(&f);
        if !out.is_empty() {
            let _ = ctx.tx.send(out);
        }
    }
    if !ctx.stop.load(Ordering::Relaxed) {
        let r = waveInAddBuffer(hwi, hdr, size_of::<WAVEHDR>() as u32);
        if r != MMSYSERR_NOERROR {
            // 设备被拔掉或驱动失效：标记为断开，由 Session 自动重开
            ctx.alive.store(false, Ordering::Relaxed);
        }
    }
}

pub fn open_capture(device: &Device, tx: Sender<Vec<f32>>) -> Result<(CapHandle, CaptureInfo), String> {
    let dev_id = resolve_device(device);
    let rates: [u32; 3] = [44100, 48000, 16000];
    let mut errors: Vec<String> = Vec::new();
    for &rate in rates.iter() {
        let frames = ((rate as f64 * 30.0 / 1000.0).round() as usize).max(64);
        let wfx = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM,
            nChannels: 1,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut ctx = Box::new(CapCtx {
            rs: Resampler::new(rate, TARGET_SR),
            tx: tx.clone(),
            stop: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            last_cb_ms: AtomicU64::new(unsafe { GetTickCount64() }),
        });
        let ctx_ptr: *mut CapCtx = &mut *ctx;
        let mut hwi: HANDLE = std::ptr::null_mut();
        let r = unsafe {
            waveInOpen(&mut hwi, dev_id, &wfx, wave_in_cb as usize, ctx_ptr as usize, CALLBACK_FUNCTION)
        };
        if r != MMSYSERR_NOERROR {
            errors.push(format!("sr={} err={}", rate, r));
            continue;
        }
        let mut bufs: Vec<Box<WaveBuf>> = Vec::with_capacity(NBUF);
        let mut ok = true;
        for _ in 0..NBUF {
            let mut data = vec![0i16; frames];
            let hdr = WAVEHDR {
                lpData: data.as_mut_ptr() as *mut u8,
                dwBufferLength: (frames * 2) as u32,
                dwBytesRecorded: 0,
                dwUser: 0,
                dwFlags: 0,
                dwLoops: 0,
                lpNext: std::ptr::null_mut(),
                reserved: 0,
            };
            let mut b = Box::new(WaveBuf { hdr, data });
            let pr = unsafe { waveInPrepareHeader(hwi, &mut b.hdr, size_of::<WAVEHDR>() as u32) };
            let ar = unsafe { waveInAddBuffer(hwi, &mut b.hdr, size_of::<WAVEHDR>() as u32) };
            // data 的堆缓冲在 prepar 后不能移动：把 hdr.lpData 重新指向 Box 内的 data
            b.hdr.lpData = b.data.as_mut_ptr() as *mut u8;
            bufs.push(b);
            if pr != MMSYSERR_NOERROR || ar != MMSYSERR_NOERROR {
                ok = false;
                errors.push(format!("sr={} prepare/add err={}/{}", rate, pr, ar));
                break;
            }
        }
        if !ok {
            unsafe {
                waveInClose(hwi);
            }
            continue;
        }
        let sr = unsafe { waveInStart(hwi) };
        if sr != MMSYSERR_NOERROR {
            errors.push(format!("sr={} start err={}", rate, sr));
            unsafe {
                waveInClose(hwi);
            }
            continue;
        }
        let name = if dev_id == WAVE_MAPPER {
            let dn = device_name(WAVE_MAPPER);
            if dn.starts_with("device#") { format!("{} (默认输入)", dn) } else { dn }
        } else {
            device_name(dev_id)
        };
        let info = CaptureInfo { index: dev_id, name, hostapi: "MME".into(), native_sr: rate };
        return Ok((CapHandle { hwi, bufs, ctx, info: info.clone(), closed: false }, info));
    }
    Err(format!("无法打开麦克风：{}", errors.join(" | ")))
}

impl CapHandle {
    pub fn info(&self) -> &CaptureInfo {
        &self.info
    }

    /// 采集是否仍在正常工作：设备被拔掉时 MME 要么停止回调，要么 waveInAddBuffer 返回错误
    pub fn is_alive(&self) -> bool {
        if self.closed {
            return false;
        }
        if !self.ctx.alive.load(Ordering::Relaxed) {
            return false;
        }
        let now = unsafe { GetTickCount64() };
        let last = self.ctx.last_cb_ms.load(Ordering::Relaxed);
        now.saturating_sub(last) < 2500
    }

    pub fn stop(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.ctx.stop.store(true, Ordering::SeqCst);
        unsafe {
            waveInStop(self.hwi);
            waveInReset(self.hwi);
            std::thread::sleep(std::time::Duration::from_millis(12));
            for b in self.bufs.iter_mut() {
                waveInUnprepareHeader(self.hwi, &mut b.hdr, size_of::<WAVEHDR>() as u32);
            }
            waveInClose(self.hwi);
        }
    }
}

impl Drop for CapHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 测一次电平（dBFS），给 --check-mic 自检用
pub fn mic_level(duration_s: f64, device: &Device) -> Result<(f64, CaptureInfo), String> {
    let (tx, rx) = std::sync::mpsc::channel::<Vec<f32>>();
    let (mut cap, info) = open_capture(device, tx)?;
    std::thread::sleep(std::time::Duration::from_secs_f64(duration_s));
    cap.stop();
    drop(cap);
    let mut sumsq = 0.0f64;
    let mut n = 0usize;
    while let Ok(c) = rx.try_recv() {
        for s in c {
            sumsq += (s as f64) * (s as f64);
            n += 1;
        }
    }
    if n == 0 {
        return Ok((-120.0, info));
    }
    let rms = (sumsq / n as f64).sqrt();
    Ok((20.0 * rms.max(1e-9).log10(), info))
}

/// 带实时电平回调的麦克风测试：每收到一块音频就更新 `live`（dBFS），结束时返回整体平均 dBFS。
pub fn mic_monitor(
    duration_s: f64,
    device: &Device,
    live: std::sync::Arc<std::sync::Mutex<f32>>,
) -> Result<(f64, CaptureInfo), String> {
    use std::sync::mpsc::RecvTimeoutError;
    let (tx, rx) = std::sync::mpsc::channel::<Vec<f32>>();
    let (mut cap, info) = open_capture(device, tx)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(duration_s);
    let mut sumsq = 0.0f64;
    let mut n = 0usize;
    let mut smooth_db = -120.0f32;
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        let wait = (deadline - now).min(std::time::Duration::from_millis(80));
        match rx.recv_timeout(wait) {
            Ok(c) => {
                if c.is_empty() {
                    continue;
                }
                let mut csum = 0.0f64;
                for &s in &c {
                    csum += (s as f64) * (s as f64);
                }
                sumsq += csum;
                n += c.len();
                let rms = (csum / c.len() as f64 + 1e-12).sqrt();
                let db = (20.0 * rms.max(1e-9).log10()) as f32;
                // 轻微平滑，读数不会每 30ms 乱跳
                smooth_db = if smooth_db <= -119.0 { db } else { smooth_db * 0.55 + db * 0.45 };
                if let Ok(mut g) = live.lock() {
                    *g = smooth_db;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    cap.stop();
    drop(cap);
    while let Ok(c) = rx.try_recv() {
        for s in c {
            sumsq += (s as f64) * (s as f64);
            n += 1;
        }
    }
    if n == 0 {
        return Ok((-120.0, info));
    }
    let rms = (sumsq / n as f64).sqrt();
    Ok((20.0 * rms.max(1e-9).log10(), info))
}