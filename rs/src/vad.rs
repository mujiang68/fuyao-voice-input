//! Silero VAD：通过 sherpa-onnx-c-api.dll 的 VoiceActivityDetector C API 做语音活动检测。
//! 模型 silero_vad.onnx 约 630KB，随单文件 exe 载荷分发；支持 x64 / ARM64 / x86。
use core::ffi::{c_char, c_void};
use std::ffi::CString;
use std::mem::{offset_of, size_of};
use std::path::Path;
use std::ptr;

use crate::common;
use crate::payload;
use crate::win::*;

#[repr(C)]
struct SileroVadConfig {
    model: *const c_char,
    threshold: f32,
    min_silence_duration: f32,
    min_speech_duration: f32,
    window_size: i32,
    max_speech_duration: f32,
}

#[repr(C)]
struct TenVadConfig {
    model: *const c_char,
    threshold: f32,
    min_silence_duration: f32,
    min_speech_duration: f32,
    window_size: i32,
    max_speech_duration: f32,
}

#[repr(C)]
struct VadModelConfig {
    silero_vad: SileroVadConfig,
    sample_rate: i32,
    num_threads: i32,
    provider: *const c_char,
    debug: i32,
    ten_vad: TenVadConfig,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<SileroVadConfig>() == 32);
    assert!(offset_of!(SileroVadConfig, model) == 0);
    assert!(offset_of!(SileroVadConfig, threshold) == 8);
    assert!(offset_of!(SileroVadConfig, min_silence_duration) == 12);
    assert!(offset_of!(SileroVadConfig, min_speech_duration) == 16);
    assert!(offset_of!(SileroVadConfig, window_size) == 20);
    assert!(offset_of!(SileroVadConfig, max_speech_duration) == 24);
    assert!(size_of::<VadModelConfig>() == 88);
    assert!(offset_of!(VadModelConfig, silero_vad) == 0);
    assert!(offset_of!(VadModelConfig, sample_rate) == 32);
    assert!(offset_of!(VadModelConfig, num_threads) == 36);
    assert!(offset_of!(VadModelConfig, provider) == 40);
    assert!(offset_of!(VadModelConfig, debug) == 48);
    assert!(offset_of!(VadModelConfig, ten_vad) == 56);
};

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(size_of::<SileroVadConfig>() == 24);
    assert!(offset_of!(SileroVadConfig, model) == 0);
    assert!(offset_of!(SileroVadConfig, threshold) == 4);
    assert!(offset_of!(SileroVadConfig, min_silence_duration) == 8);
    assert!(offset_of!(SileroVadConfig, min_speech_duration) == 12);
    assert!(offset_of!(SileroVadConfig, window_size) == 16);
    assert!(offset_of!(SileroVadConfig, max_speech_duration) == 20);
    assert!(size_of::<VadModelConfig>() == 64);
    assert!(offset_of!(VadModelConfig, silero_vad) == 0);
    assert!(offset_of!(VadModelConfig, sample_rate) == 24);
    assert!(offset_of!(VadModelConfig, num_threads) == 28);
    assert!(offset_of!(VadModelConfig, provider) == 32);
    assert!(offset_of!(VadModelConfig, debug) == 36);
    assert!(offset_of!(VadModelConfig, ten_vad) == 40);
};

type CreateVadFn = unsafe extern "C" fn(*const VadModelConfig, f32) -> *const c_void;
type DestroyVadFn = unsafe extern "C" fn(*const c_void);
type AcceptFn = unsafe extern "C" fn(*const c_void, *const f32, i32);
type EmptyFn = unsafe extern "C" fn(*const c_void) -> i32;
type DetectedFn = unsafe extern "C" fn(*const c_void) -> i32;
type PopFn = unsafe extern "C" fn(*const c_void);

pub struct SileroVad {
    lib: HMODULE,
    ptr: *const c_void,
    f_destroy: DestroyVadFn,
    f_accept: AcceptFn,
    f_empty: EmptyFn,
    f_detected: DetectedFn,
    f_pop: PopFn,
}

unsafe impl Send for SileroVad {}

fn proc_addr(lib: HMODULE, name: &str) -> Result<*const c_void, String> {
    let cname = CString::new(name).map_err(|_| "bad symbol name".to_string())?;
    let p = unsafe { GetProcAddress(lib, cname.as_ptr() as *const u8) };
    if p.is_null() {
        Err(format!("DLL 缺少导出函数 {}", name))
    } else {
        Ok(p)
    }
}

impl SileroVad {
    /// 加载模型并创建 VAD 检测器。失败时返回 Err，由调用方回退到音量阈值 VAD。
    pub fn load(
        model_path: &Path,
        threshold: f32,
        min_silence_s: f32,
        min_speech_s: f32,
        max_speech_s: f32,
    ) -> Result<SileroVad, String> {
        let dll_path = payload::find_file("sherpa-onnx-c-api.dll")
            .ok_or_else(|| "找不到 sherpa-onnx-c-api.dll".to_string())?;
        // 同目录 onnxruntime.dll 与（ARM64）VC++ 运行库需先就绪
        let _ = payload::find_file("onnxruntime.dll");
        for extra in ["MSVCP140.dll", "MSVCP140_1.dll", "VCRUNTIME140.dll"] {
            let _ = payload::find_file(extra);
        }
        let dll_w = common::wide(&dll_path.to_string_lossy());
        let lib = unsafe { LoadLibraryExW(dll_w.as_ptr(), ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if lib.is_null() {
            return Err(format!("加载 {} 失败（err={}）", dll_path.display(), unsafe { GetLastError() }));
        }
        let load_err = |e: String| -> String {
            unsafe { FreeLibrary(lib) };
            e
        };
        let f_create: CreateVadFn =
            unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxCreateVoiceActivityDetector").map_err(load_err)?) };
        let f_destroy: DestroyVadFn =
            unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxDestroyVoiceActivityDetector").map_err(load_err)?) };
        let f_accept: AcceptFn =
            unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxVoiceActivityDetectorAcceptWaveform").map_err(load_err)?) };
        let f_empty: EmptyFn =
            unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxVoiceActivityDetectorEmpty").map_err(load_err)?) };
        let f_detected: DetectedFn =
            unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxVoiceActivityDetectorDetected").map_err(load_err)?) };
        let f_pop: PopFn =
            unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxVoiceActivityDetectorPop").map_err(load_err)?) };

        let c_model = CString::new(model_path.to_string_lossy().as_bytes())
            .map_err(|_| "VAD 模型路径非法".to_string())
            .map_err(load_err)?;
        let c_provider = CString::new("cpu").unwrap();
        let mut conf: VadModelConfig = unsafe { std::mem::zeroed() };
        conf.silero_vad.model = c_model.as_ptr();
        conf.silero_vad.threshold = threshold.clamp(0.05, 0.95);
        conf.silero_vad.min_silence_duration = min_silence_s.clamp(0.1, 5.0);
        conf.silero_vad.min_speech_duration = min_speech_s.clamp(0.05, 2.0);
        conf.silero_vad.window_size = 512;
        conf.silero_vad.max_speech_duration = max_speech_s.clamp(5.0, 120.0);
        conf.sample_rate = 16000;
        conf.num_threads = 1;
        conf.provider = c_provider.as_ptr();
        conf.debug = 0;
        let buf_secs = (max_speech_s + 10.0).clamp(15.0, 180.0);
        let ptr = unsafe { f_create(&conf, buf_secs) };
        if ptr.is_null() {
            unsafe { FreeLibrary(lib) };
            return Err(format!(
                "SherpaOnnxCreateVoiceActivityDetector 返回空（模型可能损坏：{}）",
                model_path.display()
            ));
        }
        Ok(SileroVad { lib, ptr, f_destroy, f_accept, f_empty, f_detected, f_pop })
    }

    pub fn accept(&self, samples: &[f32]) {
        if !samples.is_empty() {
            unsafe {
                (self.f_accept)(self.ptr, samples.as_ptr(), samples.len() as i32);
            }
        }
    }

    pub fn detected(&self) -> bool {
        unsafe { (self.f_detected)(self.ptr) != 0 }
    }

    /// 清掉 VAD 内部已经结束的片段队列；我们用自己的缓冲区取音频，不需要这些片段对象
    pub fn drop_completed(&self) {
        unsafe {
            while (self.f_empty)(self.ptr) == 0 {
                (self.f_pop)(self.ptr);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_wav_mono16k(path: &Path) -> Vec<f32> {
        let b = std::fs::read(path).expect("read wav");
        let mut pos = 12usize;
        let mut fmt_tag = 1u16;
        let mut channels = 1usize;
        let mut bits = 16u16;
        while pos + 8 <= b.len() {
            let id = &b[pos..pos + 4];
            let sz = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let body = pos + 8;
            if id == b"fmt " && sz >= 16 {
                fmt_tag = u16::from_le_bytes([b[body], b[body + 1]]);
                channels = u16::from_le_bytes([b[body + 2], b[body + 3]]) as usize;
                bits = u16::from_le_bytes([b[body + 14], b[body + 15]]);
            } else if id == b"data" {
                let end = (body + sz).min(b.len());
                let raw = &b[body..end];
                let mono: Vec<f32> = if fmt_tag == 3 && bits == 32 {
                    raw.chunks_exact(4)
                        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect()
                } else {
                    raw.chunks_exact(2)
                        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                        .collect()
                };
                return if channels > 1 {
                    mono.chunks(channels).map(|fr| fr.iter().sum::<f32>() / channels as f32).collect()
                } else {
                    mono
                };
            }
            pos = body + sz + (sz & 1);
        }
        panic!("no data chunk");
    }

    /// 可选实测：设置 FY_TEST_VAD_WAV 和 FY_TEST_VAD_ONNX 后运行
    /// `cargo test --release --bin voice_input silero_ffi_env -- --nocapture`
    #[test]
    fn silero_ffi_env() {
        let (Ok(wav), Ok(model)) = (
            std::env::var("FY_TEST_VAD_WAV"),
            std::env::var("FY_TEST_VAD_ONNX"),
        ) else {
            return;
        };
        let mut samples = read_wav_mono16k(Path::new(&wav));
        // 测试音频末尾通常没有足够静音，补 2s 静音验证语音结束（Detected 回落）
        samples.extend(std::iter::repeat(0.0f32).take(16000 * 2));
        let vad = SileroVad::load(Path::new(&model), 0.35, 0.8, 0.3, 25.0).expect("load vad");
        let mut was = false;
        let mut first_on: Option<usize> = None;
        let mut first_off: Option<usize> = None;
        let mut onsets = 0usize;
        for (i, c) in samples.chunks(480).enumerate() {
            vad.accept(c);
            let det = vad.detected();
            vad.drop_completed();
            if det && !was {
                onsets += 1;
                if first_on.is_none() {
                    first_on = Some(i * 480);
                }
            }
            if !det && was && first_off.is_none() && first_on.is_some() {
                first_off = Some(i * 480);
            }
            was = det;
        }
        eprintln!(
            "silero ffi: samples={} first_on={:?} first_off={:?} onsets={}",
            samples.len(),
            first_on.map(|n| n as f64 / 16000.0),
            first_off.map(|n| n as f64 / 16000.0),
            onsets
        );
        assert!(first_on.is_some(), "VAD 没有检测到语音");
        assert!(first_off.is_some(), "VAD 没有在静音后结束语音");
    }
}

impl Drop for SileroVad {
    fn drop(&mut self) {
        unsafe {
            if !self.ptr.is_null() {
                (self.f_destroy)(self.ptr);
            }
            if !self.lib.is_null() {
                FreeLibrary(self.lib);
            }
        }
    }
}