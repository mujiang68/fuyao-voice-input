//! SenseVoice 离线识别：直接调用 sherpa-onnx 的 C API（动态加载 DLL）
use core::ffi::{c_char, c_void, CStr};
use std::ffi::CString;
use std::mem::{offset_of, size_of};
use std::path::PathBuf;
use std::ptr;

use crate::common;
use crate::config::Config;
use crate::payload;
use crate::resampler::normalize;
use crate::text::clean_text;
use crate::win::*;

// ---------------- 与 c-api.h 一一对应的结构体 ----------------
#[repr(C)]
pub struct OfflineTransducerModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub joiner: *const c_char,
}
#[repr(C)]
pub struct OfflineParaformerModelConfig {
    pub model: *const c_char,
}
#[repr(C)]
pub struct OfflineNemoEncDecCtcModelConfig {
    pub model: *const c_char,
}
#[repr(C)]
pub struct OfflineWhisperModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub language: *const c_char,
    pub task: *const c_char,
    pub tail_paddings: i32,
    pub enable_token_timestamps: i32,
    pub enable_segment_timestamps: i32,
}
#[repr(C)]
pub struct OfflineTdnnModelConfig {
    pub model: *const c_char,
}
#[repr(C)]
pub struct OfflineSenseVoiceModelConfig {
    pub model: *const c_char,
    pub language: *const c_char,
    pub use_itn: i32,
}
#[repr(C)]
pub struct OfflineMoonshineModelConfig {
    pub preprocessor: *const c_char,
    pub encoder: *const c_char,
    pub uncached_decoder: *const c_char,
    pub cached_decoder: *const c_char,
    pub merged_decoder: *const c_char,
}
#[repr(C)]
pub struct OfflineFireRedAsrModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
}
#[repr(C)]
pub struct OfflineDolphinModelConfig {
    pub model: *const c_char,
}
#[repr(C)]
pub struct OfflineZipformerCtcModelConfig {
    pub model: *const c_char,
}
#[repr(C)]
pub struct OfflineCanaryModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub src_lang: *const c_char,
    pub tgt_lang: *const c_char,
    pub use_pnc: i32,
}
#[repr(C)]
pub struct OfflineWenetCtcModelConfig {
    pub model: *const c_char,
}
#[repr(C)]
pub struct OfflineOmnilingualAsrCtcModelConfig {
    pub model: *const c_char,
}
#[repr(C)]
pub struct OfflineMedAsrCtcModelConfig {
    pub model: *const c_char,
}
#[repr(C)]
pub struct OfflineFunASRNanoModelConfig {
    pub encoder_adaptor: *const c_char,
    pub llm: *const c_char,
    pub embedding: *const c_char,
    pub tokenizer: *const c_char,
    pub system_prompt: *const c_char,
    pub user_prompt: *const c_char,
    pub max_new_tokens: i32,
    pub temperature: f32,
    pub top_p: f32,
    pub seed: i32,
    pub language: *const c_char,
    pub itn: i32,
    pub hotwords: *const c_char,
}
#[repr(C)]
pub struct OfflineFireRedAsrCtcModelConfig {
    pub model: *const c_char,
}
#[repr(C)]
pub struct OfflineQwen3ASRModelConfig {
    pub conv_frontend: *const c_char,
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub tokenizer: *const c_char,
    pub max_total_len: i32,
    pub max_new_tokens: i32,
    pub temperature: f32,
    pub top_p: f32,
    pub seed: i32,
    pub hotwords: *const c_char,
}
#[repr(C)]
pub struct OfflineCohereTranscribeModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub language: *const c_char,
    pub use_punct: i32,
    pub use_itn: i32,
}
#[repr(C)]
pub struct OfflineW2vBertCtcModelConfig {
    pub model: *const c_char,
}
#[repr(C)]
pub struct KaldiModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub struct OfflineModelConfig {
    pub transducer: OfflineTransducerModelConfig,
    pub paraformer: OfflineParaformerModelConfig,
    pub nemo_ctc: OfflineNemoEncDecCtcModelConfig,
    pub whisper: OfflineWhisperModelConfig,
    pub tdnn: OfflineTdnnModelConfig,
    pub tokens: *const c_char,
    pub num_threads: i32,
    pub debug: i32,
    pub provider: *const c_char,
    pub model_type: *const c_char,
    pub modeling_unit: *const c_char,
    pub bpe_vocab: *const c_char,
    pub telespeech_ctc: *const c_char,
    pub sense_voice: OfflineSenseVoiceModelConfig,
    pub moonshine: OfflineMoonshineModelConfig,
    pub fire_red_asr: OfflineFireRedAsrModelConfig,
    pub dolphin: OfflineDolphinModelConfig,
    pub zipformer_ctc: OfflineZipformerCtcModelConfig,
    pub canary: OfflineCanaryModelConfig,
    pub wenet_ctc: OfflineWenetCtcModelConfig,
    pub omnilingual: OfflineOmnilingualAsrCtcModelConfig,
    pub medasr: OfflineMedAsrCtcModelConfig,
    pub funasr_nano: OfflineFunASRNanoModelConfig,
    pub fire_red_asr_ctc: OfflineFireRedAsrCtcModelConfig,
    pub qwen3_asr: OfflineQwen3ASRModelConfig,
    pub cohere_transcribe: OfflineCohereTranscribeModelConfig,
    pub w2v_bert_ctc: OfflineW2vBertCtcModelConfig,
    pub kaldi: KaldiModelConfig,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FeatureConfig {
    pub sample_rate: i32,
    pub feature_dim: i32,
}

#[repr(C)]
pub struct OfflineLMConfig {
    pub model: *const c_char,
    pub scale: f32,
}

#[repr(C)]
pub struct HomophoneReplacerConfig {
    pub dict_dir: *const c_char,
    pub lexicon: *const c_char,
    pub rule_fsts: *const c_char,
}

#[repr(C)]
pub struct OfflineCtcFstDecoderConfig {
    pub graph: *const c_char,
    pub max_active: i32,
}

#[repr(C)]
pub struct OfflineRecognizerConfig {
    pub feat_config: FeatureConfig,
    pub model_config: OfflineModelConfig,
    pub lm_config: OfflineLMConfig,
    pub decoding_method: *const c_char,
    pub max_active_paths: i32,
    pub hotwords_file: *const c_char,
    pub hotwords_score: f32,
    pub rule_fsts: *const c_char,
    pub rule_fars: *const c_char,
    pub blank_penalty: f32,
    pub hr: HomophoneReplacerConfig,
    pub ctc_fst_decoder_config: OfflineCtcFstDecoderConfig,
}

// 与 C 编译器实测的布局逐项对照（x64 用 MSVC x64 实测；x86 用 MSVC x86 编译 c-api.h 实测，指针 4 字节）
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<OfflineRecognizerConfig>() == 640);
    assert!(offset_of!(OfflineRecognizerConfig, feat_config) == 0);
    assert!(offset_of!(OfflineRecognizerConfig, model_config) == 8);
    assert!(offset_of!(OfflineRecognizerConfig, lm_config) == 528);
    assert!(offset_of!(OfflineRecognizerConfig, decoding_method) == 544);
    assert!(offset_of!(OfflineRecognizerConfig, max_active_paths) == 552);
    assert!(offset_of!(OfflineRecognizerConfig, hotwords_file) == 560);
    assert!(offset_of!(OfflineRecognizerConfig, hotwords_score) == 568);
    assert!(offset_of!(OfflineRecognizerConfig, rule_fsts) == 576);
    assert!(offset_of!(OfflineRecognizerConfig, rule_fars) == 584);
    assert!(offset_of!(OfflineRecognizerConfig, blank_penalty) == 592);
    assert!(offset_of!(OfflineRecognizerConfig, hr) == 600);
    assert!(offset_of!(OfflineRecognizerConfig, ctc_fst_decoder_config) == 624);
    assert!(size_of::<OfflineModelConfig>() == 520);
    assert!(offset_of!(OfflineModelConfig, transducer) == 0);
    assert!(offset_of!(OfflineModelConfig, paraformer) == 24);
    assert!(offset_of!(OfflineModelConfig, nemo_ctc) == 32);
    assert!(offset_of!(OfflineModelConfig, whisper) == 40);
    assert!(offset_of!(OfflineModelConfig, tdnn) == 88);
    assert!(offset_of!(OfflineModelConfig, tokens) == 96);
    assert!(offset_of!(OfflineModelConfig, num_threads) == 104);
    assert!(offset_of!(OfflineModelConfig, debug) == 108);
    assert!(offset_of!(OfflineModelConfig, provider) == 112);
    assert!(offset_of!(OfflineModelConfig, model_type) == 120);
    assert!(offset_of!(OfflineModelConfig, modeling_unit) == 128);
    assert!(offset_of!(OfflineModelConfig, bpe_vocab) == 136);
    assert!(offset_of!(OfflineModelConfig, telespeech_ctc) == 144);
    assert!(offset_of!(OfflineModelConfig, sense_voice) == 152);
    assert!(offset_of!(OfflineModelConfig, moonshine) == 176);
    assert!(offset_of!(OfflineModelConfig, fire_red_asr) == 216);
    assert!(offset_of!(OfflineModelConfig, dolphin) == 232);
    assert!(offset_of!(OfflineModelConfig, zipformer_ctc) == 240);
    assert!(offset_of!(OfflineModelConfig, canary) == 248);
    assert!(offset_of!(OfflineModelConfig, wenet_ctc) == 288);
    assert!(offset_of!(OfflineModelConfig, omnilingual) == 296);
    assert!(offset_of!(OfflineModelConfig, medasr) == 304);
    assert!(offset_of!(OfflineModelConfig, funasr_nano) == 312);
    assert!(offset_of!(OfflineModelConfig, fire_red_asr_ctc) == 400);
    assert!(offset_of!(OfflineModelConfig, qwen3_asr) == 408);
    assert!(offset_of!(OfflineModelConfig, cohere_transcribe) == 472);
    assert!(offset_of!(OfflineModelConfig, w2v_bert_ctc) == 504);
    assert!(offset_of!(OfflineModelConfig, kaldi) == 512);
    assert!(size_of::<OfflineSenseVoiceModelConfig>() == 24);
    assert!(size_of::<OfflineLMConfig>() == 16);
    assert!(size_of::<HomophoneReplacerConfig>() == 24);
    assert!(size_of::<OfflineCtcFstDecoderConfig>() == 16);
};

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(size_of::<OfflineRecognizerConfig>() == 352);
    assert!(offset_of!(OfflineRecognizerConfig, feat_config) == 0);
    assert!(offset_of!(OfflineRecognizerConfig, model_config) == 8);
    assert!(offset_of!(OfflineRecognizerConfig, lm_config) == 296);
    assert!(offset_of!(OfflineRecognizerConfig, decoding_method) == 304);
    assert!(offset_of!(OfflineRecognizerConfig, max_active_paths) == 308);
    assert!(offset_of!(OfflineRecognizerConfig, hotwords_file) == 312);
    assert!(offset_of!(OfflineRecognizerConfig, hotwords_score) == 316);
    assert!(offset_of!(OfflineRecognizerConfig, rule_fsts) == 320);
    assert!(offset_of!(OfflineRecognizerConfig, rule_fars) == 324);
    assert!(offset_of!(OfflineRecognizerConfig, blank_penalty) == 328);
    assert!(offset_of!(OfflineRecognizerConfig, hr) == 332);
    assert!(offset_of!(OfflineRecognizerConfig, ctc_fst_decoder_config) == 344);
    assert!(size_of::<OfflineModelConfig>() == 288);
    assert!(offset_of!(OfflineModelConfig, transducer) == 0);
    assert!(offset_of!(OfflineModelConfig, paraformer) == 12);
    assert!(offset_of!(OfflineModelConfig, nemo_ctc) == 16);
    assert!(offset_of!(OfflineModelConfig, whisper) == 20);
    assert!(offset_of!(OfflineModelConfig, tdnn) == 48);
    assert!(offset_of!(OfflineModelConfig, tokens) == 52);
    assert!(offset_of!(OfflineModelConfig, num_threads) == 56);
    assert!(offset_of!(OfflineModelConfig, debug) == 60);
    assert!(offset_of!(OfflineModelConfig, provider) == 64);
    assert!(offset_of!(OfflineModelConfig, model_type) == 68);
    assert!(offset_of!(OfflineModelConfig, modeling_unit) == 72);
    assert!(offset_of!(OfflineModelConfig, bpe_vocab) == 76);
    assert!(offset_of!(OfflineModelConfig, telespeech_ctc) == 80);
    assert!(offset_of!(OfflineModelConfig, sense_voice) == 84);
    assert!(offset_of!(OfflineModelConfig, moonshine) == 96);
    assert!(offset_of!(OfflineModelConfig, fire_red_asr) == 116);
    assert!(offset_of!(OfflineModelConfig, dolphin) == 124);
    assert!(offset_of!(OfflineModelConfig, zipformer_ctc) == 128);
    assert!(offset_of!(OfflineModelConfig, canary) == 132);
    assert!(offset_of!(OfflineModelConfig, wenet_ctc) == 152);
    assert!(offset_of!(OfflineModelConfig, omnilingual) == 156);
    assert!(offset_of!(OfflineModelConfig, medasr) == 160);
    assert!(offset_of!(OfflineModelConfig, funasr_nano) == 164);
    assert!(offset_of!(OfflineModelConfig, fire_red_asr_ctc) == 216);
    assert!(offset_of!(OfflineModelConfig, qwen3_asr) == 220);
    assert!(offset_of!(OfflineModelConfig, cohere_transcribe) == 260);
    assert!(offset_of!(OfflineModelConfig, w2v_bert_ctc) == 280);
    assert!(offset_of!(OfflineModelConfig, kaldi) == 284);
    assert!(size_of::<OfflineSenseVoiceModelConfig>() == 12);
    assert!(size_of::<OfflineLMConfig>() == 8);
    assert!(size_of::<HomophoneReplacerConfig>() == 12);
    assert!(size_of::<OfflineCtcFstDecoderConfig>() == 8);
};

type CreateRecognizerFn = unsafe extern "C" fn(*const OfflineRecognizerConfig) -> *const c_void;
type DestroyRecognizerFn = unsafe extern "C" fn(*const c_void);
type CreateStreamFn = unsafe extern "C" fn(*const c_void) -> *const c_void;
type AcceptWaveformFn = unsafe extern "C" fn(*const c_void, i32, *const f32, i32);
type DecodeStreamFn = unsafe extern "C" fn(*const c_void, *const c_void);
type GetResultFn = unsafe extern "C" fn(*const c_void) -> *const c_void;
type DestroyResultFn = unsafe extern "C" fn(*const c_void);
type DestroyStreamFn = unsafe extern "C" fn(*const c_void);

pub struct Recognizer {
    lib: HMODULE,
    rec: *const c_void,
    f_destroy_rec: DestroyRecognizerFn,
    f_create_stream: CreateStreamFn,
    f_accept: AcceptWaveformFn,
    f_decode: DecodeStreamFn,
    f_get_result: GetResultFn,
    f_destroy_result: DestroyResultFn,
    f_destroy_stream: DestroyStreamFn,
    tidy_english: bool,
}

unsafe impl Send for Recognizer {}
unsafe impl Sync for Recognizer {}

fn proc_addr(lib: HMODULE, name: &str) -> Result<*const c_void, String> {
    let cname = CString::new(name).map_err(|_| "bad symbol name".to_string())?;
    let p = unsafe { GetProcAddress(lib, cname.as_ptr() as *const u8) };
    if p.is_null() {
        Err(format!("DLL 缺少导出函数 {}", name))
    } else {
        Ok(p)
    }
}

/// 找模型：显式 model_path → models/sensevoice → models 根 → exe 载荷
fn find_model(cfg: &Config) -> Option<(PathBuf, PathBuf)> {
    if let Some(mp) = &cfg.model_path {
        let p = PathBuf::from(mp);
        let p = if p.is_absolute() { p } else { common::base_dir().join(p) };
        let t = p.parent().map(|d| d.join("tokens.txt"));
        if p.exists() {
            if let Some(t) = t {
                if t.exists() {
                    return Some((p, t));
                }
            }
        }
    }
    let root = common::base_dir().join(&cfg.model_dir);
    for nm in ["model.int8.onnx", "model.onnx"] {
        let m = root.join("sensevoice").join(nm);
        let t = root.join("sensevoice").join("tokens.txt");
        if m.exists() && t.exists() {
            return Some((m, t));
        }
    }
    for nm in ["model.int8.onnx", "model.onnx"] {
        let m = root.join(nm);
        let t = root.join("tokens.txt");
        if m.exists() && t.exists() {
            return Some((m, t));
        }
    }
    let m = payload::find_file("model.int8.onnx")?;
    let t = payload::find_file("tokens.txt")?;
    if m.exists() && t.exists() {
        return Some((m, t));
    }
    None
}

/// Parakeet 英文模型来源
enum PkModel {
    /// 外置 0.6B TDT（encoder/decoder/joiner + tokens）
    Transducer { enc: PathBuf, dec: PathBuf, joi: PathBuf, tok: PathBuf },
    /// 单文件 NeMo CTC（内置 110M 轻量模型，或外置 model.int8.onnx）
    Ctc { model: PathBuf, tok: PathBuf },
}

/// 找 Parakeet 英文模型：优先外置 models/parakeet（放 0.6B 四个文件即可恢复最高精度），
/// 否则用内置的 110M 轻量模型（parakeet110.int8.onnx + parakeet110_tokens.txt）
fn find_parakeet_model() -> Option<PkModel> {
    let root = common::base_dir().join("models").join("parakeet");
    let enc = root.join("encoder.int8.onnx");
    let dec = root.join("decoder.int8.onnx");
    let joi = root.join("joiner.int8.onnx");
    let tok = root.join("tokens.txt");
    if enc.exists() && dec.exists() && joi.exists() && tok.exists() {
        return Some(PkModel::Transducer { enc, dec, joi, tok });
    }
    let single = root.join("model.int8.onnx");
    if single.exists() && tok.exists() {
        return Some(PkModel::Ctc { model: single, tok });
    }
    let m = payload::find_file("parakeet110.int8.onnx")?;
    let t = payload::find_file("parakeet110_tokens.txt")?;
    if m.exists() && t.exists() {
        return Some(PkModel::Ctc { model: m, tok: t });
    }
    None
}

/// 英文模型偶尔漏掉句尾句号：只补一个标点，不改动其它内容
fn tidy_english(text: String) -> String {
    let t = text.trim();
    if t.is_empty() {
        return String::new();
    }
    if let Some(last) = t.chars().last() {
        if last.is_ascii_alphanumeric() {
            let mut s = t.to_string();
            s.push('.');
            return s;
        }
    }
    t.to_string()
}

impl Recognizer {
    pub fn load(cfg: &Config) -> Result<(Recognizer, String), String> {
        let parakeet = cfg.engine == "parakeet";
        let mut pk_trans: Option<(PathBuf, PathBuf)> = None;
        let mut pk_ctc: Option<PathBuf> = None;
        let (model_path, tokens_path) = if parakeet {
            match find_parakeet_model()
                .ok_or_else(|| "找不到 Parakeet 英文模型（内置 110M 轻量模型 / 外置 models/parakeet）".to_string())?
            {
                PkModel::Transducer { enc, dec, joi, tok } => {
                    pk_trans = Some((dec, joi));
                    (enc, tok)
                }
                PkModel::Ctc { model, tok } => {
                    pk_ctc = Some(model.clone());
                    (model, tok)
                }
            }
        } else {
            find_model(cfg).ok_or_else(|| "找不到 SenseVoice 模型（model.int8.onnx / tokens.txt）".to_string())?
        };
        let dll_path = payload::find_file("sherpa-onnx-c-api.dll")
            .ok_or_else(|| "找不到 sherpa-onnx-c-api.dll".to_string())?;
        // sherpa-onnx-c-api.dll 静态依赖同目录的 onnxruntime.dll，加载前先确保它也被解压出来
        let _ = payload::find_file("onnxruntime.dll");
        // ARM64 版运行库是 /MD 动态 CRT 构建，还依赖同目录的 VC++ 运行库（x64 版没有这些载荷，会自动跳过）
        for extra in ["MSVCP140.dll", "MSVCP140_1.dll", "VCRUNTIME140.dll"] {
            let _ = payload::find_file(extra);
        }
        let dll_w = wide(&dll_path.to_string_lossy());
        let lib = unsafe { LoadLibraryExW(dll_w.as_ptr(), ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if lib.is_null() {
            return Err(format!("加载 {} 失败（err={}）", dll_path.display(), unsafe { GetLastError() }));
        }
        let load_err = |e: String| -> String {
            unsafe { FreeLibrary(lib) };
            e
        };
        let f_create: CreateRecognizerFn = unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxCreateOfflineRecognizer").map_err(load_err)?) };
        let f_destroy_rec: DestroyRecognizerFn = unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxDestroyOfflineRecognizer").map_err(load_err)?) };
        let f_create_stream: CreateStreamFn = unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxCreateOfflineStream").map_err(load_err)?) };
        let f_accept: AcceptWaveformFn = unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxAcceptWaveformOffline").map_err(load_err)?) };
        let f_decode: DecodeStreamFn = unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxDecodeOfflineStream").map_err(load_err)?) };
        let f_get_result: GetResultFn = unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxGetOfflineStreamResult").map_err(load_err)?) };
        let f_destroy_result: DestroyResultFn = unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxDestroyOfflineRecognizerResult").map_err(load_err)?) };
        let f_destroy_stream: DestroyStreamFn = unsafe { std::mem::transmute(proc_addr(lib, "SherpaOnnxDestroyOfflineStream").map_err(load_err)?) };

        let c_model = CString::new(model_path.to_string_lossy().as_bytes()).map_err(|_| "模型路径非法".to_string())?;
        let c_tokens = CString::new(tokens_path.to_string_lossy().as_bytes()).map_err(|_| "tokens 路径非法".to_string())?;
        let c_lang = CString::new(cfg.language.as_str()).unwrap_or_else(|_| CString::new("zh").unwrap());
        let c_provider = CString::new("cpu").unwrap();
        let c_decoding = CString::new("greedy_search").unwrap();
        let c_pk_dec = match &pk_trans {
            Some((d, _)) => Some(CString::new(d.to_string_lossy().as_bytes()).map_err(|_| "decoder 路径非法".to_string())?),
            None => None,
        };
        let c_pk_joi = match &pk_trans {
            Some((_, j)) => Some(CString::new(j.to_string_lossy().as_bytes()).map_err(|_| "joiner 路径非法".to_string())?),
            None => None,
        };
        let c_pk_ctc = match &pk_ctc {
            Some(m) => Some(CString::new(m.to_string_lossy().as_bytes()).map_err(|_| "CTC 模型路径非法".to_string())?),
            None => None,
        };
        let c_model_type = if parakeet {
            Some(CString::new(if pk_ctc.is_some() { "nemo_ctc" } else { "nemo_transducer" }).unwrap())
        } else {
            None
        };

        let nt = common::effective_threads(cfg.num_threads as i32);
        let mut conf: OfflineRecognizerConfig = unsafe { std::mem::zeroed() };
        conf.feat_config.sample_rate = 16000;
        conf.feat_config.feature_dim = 80;
        conf.model_config.tokens = c_tokens.as_ptr();
        conf.model_config.num_threads = nt;
        conf.model_config.debug = 0;
        conf.model_config.provider = c_provider.as_ptr();
        if parakeet {
            if let Some(c) = &c_pk_ctc {
                // 110M 单文件 NeMo CTC 模型
                conf.model_config.nemo_ctc.model = c.as_ptr();
                conf.model_config.model_type = c_model_type.as_ref().unwrap().as_ptr();
            } else {
                conf.model_config.transducer.encoder = c_model.as_ptr();
                conf.model_config.transducer.decoder = c_pk_dec.as_ref().unwrap().as_ptr();
                conf.model_config.transducer.joiner = c_pk_joi.as_ref().unwrap().as_ptr();
                conf.model_config.model_type = c_model_type.as_ref().unwrap().as_ptr();
            }
        } else {
            conf.model_config.sense_voice.model = c_model.as_ptr();
            conf.model_config.sense_voice.language = c_lang.as_ptr();
            conf.model_config.sense_voice.use_itn = if cfg.use_itn { 1 } else { 0 };
        }
        conf.decoding_method = c_decoding.as_ptr();

        let rec = unsafe { f_create(&conf) };
        if rec.is_null() {
            return Err("SherpaOnnxCreateOfflineRecognizer 返回空（模型文件可能损坏）".into());
        }
        let tag = if parakeet {
            if pk_ctc.is_some() { "parakeet-110m" } else { "parakeet-0.6b" }
        } else {
            "sensevoice"
        };
        common::log(format!("[{}] model: {} (threads={}, cfg={})", tag, model_path.display(), nt, cfg.num_threads));
        Ok((
            Recognizer {
                lib,
                rec,
                f_destroy_rec,
                f_create_stream,
                f_accept,
                f_decode,
                f_get_result,
                f_destroy_result,
                f_destroy_stream,
                tidy_english: parakeet,
            },
            model_path.to_string_lossy().into_owned(),
        ))
    }

    /// 把一段 16k float32 音频转成文字（会先在副本上做电平拉齐，不改调用者数据）
    pub fn decode(&self, samples: &[f32]) -> String {
        let mut data = samples.to_vec();
        normalize(&mut data);
        if data.len() < 320 {
            return String::new();
        }
        unsafe {
            let stream = (self.f_create_stream)(self.rec);
            if stream.is_null() {
                return String::new();
            }
            (self.f_accept)(stream, 16000, data.as_ptr(), data.len() as i32);
            (self.f_decode)(self.rec, stream);
            let res = (self.f_get_result)(stream);
            let mut text = String::new();
            if !res.is_null() {
                let text_ptr = *(res as *const *const c_char);
                if !text_ptr.is_null() {
                    let cs = CStr::from_ptr(text_ptr);
                    text = String::from_utf8_lossy(cs.to_bytes()).into_owned();
                }
                (self.f_destroy_result)(res);
            }
            (self.f_destroy_stream)(stream);
            let cleaned = clean_text(&text);
            if self.tidy_english {
                tidy_english(cleaned)
            } else {
                cleaned
            }
        }
    }
}

impl Drop for Recognizer {
    fn drop(&mut self) {
        unsafe {
            if !self.rec.is_null() {
                (self.f_destroy_rec)(self.rec);
            }
            if !self.lib.is_null() {
                FreeLibrary(self.lib);
            }
        }
    }
}