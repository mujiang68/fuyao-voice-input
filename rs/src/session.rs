//! SenseVoice 听写会话：录音 + VAD 断句 + 实时预览（与 Python 版 _VadSession 逻辑一致）
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::app::{Event, EventTx};
use crate::audio::{open_capture, CapHandle};
use crate::common;
use crate::config::{Config, Device};
use crate::payload;
use crate::sv::Recognizer;
use crate::vad::SileroVad;

const SR: usize = 16000;

#[derive(Clone)]
pub struct SessionParams {
    pub tag: &'static str,
    /// "silero" = Silero VAD 智能断句；"energy" = 音量阈值
    pub vad_engine: String,
    pub gain_db: f64,
    pub energy_threshold: f64,
    pub noise_multiplier: f64,
    pub silence_ms: f64,
    pub adaptive_silence: bool,
    pub max_segment_s: f64,
    pub min_segment_ms: f64,
    pub live_preview: bool,
    pub preview_interval_s: f64,
    pub log_text: bool,
}

impl SessionParams {
    pub fn from_cfg(cfg: &Config) -> SessionParams {
        SessionParams {
            tag: if cfg.engine == "parakeet" { "parakeet" } else { "sensevoice" },
            vad_engine: cfg.vad_engine.clone(),
            gain_db: cfg.gain_db,
            energy_threshold: cfg.energy_threshold,
            noise_multiplier: cfg.noise_multiplier,
            silence_ms: cfg.silence_ms,
            adaptive_silence: cfg.adaptive_silence,
            max_segment_s: cfg.max_segment_s,
            min_segment_ms: cfg.min_segment_ms,
            live_preview: cfg.live_preview && cfg.overlay_enabled,
            preview_interval_s: cfg.preview_interval_s,
            log_text: cfg.log_text,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MicEvent {
    Ok,
    Lost,
    Reconnected,
}

pub struct Session {
    pub stop: Arc<AtomicBool>,
    cap: Option<CapHandle>,
    ctx_tx: Sender<Vec<f32>>,
    device: Device,
    retry_at: Option<Instant>,
}

impl Session {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(mut c) = self.cap.take() {
            c.stop(); // 关闭采集，发送端随之释放，工作线程会把剩余数据收尾
        }
    }

    /// 录音中由主线程轮询：发现麦克风被拔掉/驱动失效时自动重开并接着往同一个会话里送音频
    pub fn maintain(&mut self) -> MicEvent {
        if let Some(cap) = self.cap.as_ref() {
            if cap.is_alive() {
                return MicEvent::Ok;
            }
        }
        // 采集已断开：关掉旧句柄，稍后重试打开
        if let Some(mut c) = self.cap.take() {
            c.stop();
        }
        let now = Instant::now();
        if let Some(t) = self.retry_at {
            if now < t {
                return MicEvent::Lost;
            }
        }
        match open_capture(&self.device, self.ctx_tx.clone()) {
            Ok((cap, info)) => {
                self.cap = Some(cap);
                self.retry_at = None;
                common::log(format!(
                    "[audio] microphone reconnected: {} ({}) native={}Hz",
                    info.name, info.hostapi, info.native_sr
                ));
                MicEvent::Reconnected
            }
            Err(e) => {
                self.retry_at = Some(now + Duration::from_millis(800));
                common::log(format!("[audio] microphone disconnected, reconnect pending: {}", e));
                MicEvent::Lost
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start_session(
    rec: Arc<Recognizer>,
    p: SessionParams,
    device: Device,
    tx: EventTx,
    sid: u64,
    level: Arc<AtomicI32>,
) -> Result<Session, String> {
    let (ctx_tx, rx) = std::sync::mpsc::channel::<Vec<f32>>();
    let (cap, info) = open_capture(&device, ctx_tx.clone())?;
    common::log(format!(
        "[{}] capture: {} ({}) native={}Hz gain={}dB",
        p.tag, info.name, info.hostapi, info.native_sr, p.gain_db
    ));
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    thread::spawn(move || {
        run_worker(rec, p, rx, stop2, tx, sid, level);
    });
    Ok(Session { stop, cap: Some(cap), ctx_tx, device, retry_at: None })
}

fn percentile30(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = s.len();
    if n == 0 {
        return 0.0;
    }
    let idx = 0.3 * (n - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let frac = idx - lo as f64;
    s[lo] + (s[hi] - s[lo]) * frac
}

/// 在长段里挑能量最低的位置切开，避免把字切断
fn cut_point(buf: &[f32], sr: usize) -> usize {
    let w = sr * 30 / 1000;
    let start = buf.len().saturating_sub(sr * 1800 / 1000);
    let n = (buf.len() - start) / w;
    if n < 2 {
        return buf.len();
    }
    let mut best_i = start + (n - 1) * w;
    let mut best_e = f64::MAX;
    for i in 0..n {
        let a = start + i * w;
        let mut sum = 0.0f64;
        for &v in &buf[a..a + w] {
            sum += (v as f64) * (v as f64);
        }
        let e = sum / w as f64;
        if e < best_e {
            best_e = e;
            best_i = a;
        }
    }
    best_i
}

pub fn run_worker(
    rec: Arc<Recognizer>,
    p: SessionParams,
    rx: Receiver<Vec<f32>>,
    stop: Arc<AtomicBool>,
    tx: EventTx,
    sid: u64,
    level: Arc<AtomicI32>,
) {
    let gain = 10f64.powf(p.gain_db / 20.0);
    let min_thr = p.energy_threshold.max(0.0);
    let noise_mult = p.noise_multiplier.max(0.0);
    let mut sil_n = (SR as f64 * p.silence_ms / 1000.0).max(0.0) as usize;
    let max_n = ((SR as f64 * p.max_segment_s).max(1.0)) as usize;
    let min_n = ((SR as f64 * p.min_segment_ms / 1000.0).max(0.0)) as usize;
    // 预卷从 0.35s 增加到 0.50s：Silero VAD 需要约 min_speech_duration(默认 0.3s) 才确认进入语音，
    // 留足预卷可避免开头第一个字被切掉；音量 VAD 模式下少留 0.15s 空白也不影响识别。
    let preroll_n = (SR as f64 * 0.50) as usize;
    let onset_n = 3usize;
    let preview_enabled = p.live_preview;
    let preview_step = ((SR as f64 * p.preview_interval_s) as usize).max(1);
    // 自适应静音：Silero 内部先用 0.35s 快速结束，外层再按环境噪声补足 0 ~ 0.6s 的等待，
    // 这样安静环境断句更快、嘈杂环境更稳，又不会被 Silero 内部写死的 min_silence 限制住。
    let silero_internal_ms = if p.adaptive_silence { 0.35 } else { p.silence_ms / 1000.0 };
    let silero_internal_n = (SR as f64 * silero_internal_ms) as usize;

    let mut buf: Vec<f32> = Vec::new();
    let mut preroll: Vec<f32> = Vec::new();
    let mut in_speech = false;
    let mut silence_samples: usize = 0;
    let mut onset_hits = 0usize;
    let mut noise_acc: Vec<f64> = Vec::new();
    let mut noise_floor: Option<f64> = None;
    let mut last_preview_len: usize = 0;
    let mut last_preview_at: Option<Instant> = None;
    let mut seg_preview = String::new();
    let mut pending: VecDeque<Vec<f32>> = VecDeque::new();
    let mut disconnected = false;
    let mut vad_ended = false;
    let mut silero_hold_n: usize = 0;
    // 双门槛 VAD：能量先触发“预听写”（只做实时预览），Silero 确认后才正式计段。
    let mut pre_active = false;
    let mut pre_buf: Vec<f32> = Vec::new();
    let mut pre_voiced: usize = 0;
    let mut pre_preview_at: Option<Instant> = None;
    let mut pre_shown = false;

    let tag = p.tag;
    // 识别线程优先级提到 AboveNormal：后台有别的程序占 CPU 时，解码和实时预览也能及时抢到核
    unsafe {
        crate::win::SetThreadPriority(crate::win::GetCurrentThread(), 1 /* THREAD_PRIORITY_ABOVE_NORMAL */);
    }
    // Silero VAD：模型约 630KB，随 exe 内嵌；加载失败或找不到模型时自动回退音量阈值 VAD
    let silero: Option<SileroVad> = if p.vad_engine != "energy" {
        match payload::find_file("silero_vad.onnx") {
            Some(model_path) => {
                let min_sil = silero_internal_ms.clamp(0.1, 5.0) as f32;
                let min_sp = (p.min_segment_ms / 1000.0).clamp(0.05, 1.0) as f32;
                let max_sp = (p.max_segment_s + 5.0).clamp(10.0, 110.0) as f32;
                match SileroVad::load(&model_path, 0.35, min_sil, min_sp, max_sp) {
                    Ok(v) => {
                        common::log(format!(
                            "[{}] vad: silero (threshold=0.35, internal_silence={:.2}s, target_silence={:.0}ms{}, min_speech={:.2}s)",
                            tag,
                            min_sil,
                            p.silence_ms,
                            if p.adaptive_silence { ", adaptive=on" } else { "" },
                            min_sp
                        ));
                        Some(v)
                    }
                    Err(e) => {
                        common::log(format!("[{}] silero vad load failed, fallback to energy: {}", tag, e));
                        None
                    }
                }
            }
            None => {
                common::log(format!("[{}] silero_vad.onnx not found, fallback to energy vad", tag));
                None
            }
        }
    } else {
        common::log(format!(
            "[{}] vad: energy (configured, target_silence={:.0}ms{})",
            tag,
            p.silence_ms,
            if p.adaptive_silence { ", adaptive=on" } else { "" }
        ));
        None
    };
    let use_silero = silero.is_some();
    common::log(format!("[{}] session start", tag));
    loop {
        let stopping = stop.load(Ordering::Relaxed);
        let mut chunk: Option<Vec<f32>> = None;
        if let Some(c) = pending.pop_front() {
            chunk = Some(c);
        } else if !disconnected {
            match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(c) => chunk = Some(c),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => disconnected = true,
            }
        } else {
            thread::sleep(Duration::from_millis(15));
        }

        if let Some(mut c) = chunk {
            if (gain - 1.0).abs() > 1e-9 {
                // 直接在 f32 上乘增益（原来每个样本都转 f64 再转会 f32，音频回调链路上白白多一倍转换）
                let g = gain as f32;
                for s in c.iter_mut() {
                    *s = (*s * g).clamp(-1.0, 1.0);
                }
            }
            let n = c.len();
            if n > 0 {
                let mut sumsq = 0.0f64;
                for &v in c.iter() {
                    sumsq += (v as f64) * (v as f64);
                }
                let rms = (sumsq / n as f64 + 1e-12).sqrt();
                if noise_floor.is_none() {
                    noise_acc.push(rms);
                    if noise_acc.len() >= 12 {
                        let nf = percentile30(&noise_acc);
                        noise_floor = Some(nf);
                        if p.adaptive_silence {
                            let db = 20.0 * nf.max(1e-9).log10();
                            let factor = if db < -55.0 {
                                0.70
                            } else if db > -40.0 {
                                1.15
                            } else {
                                1.0
                            };
                            let eff_sil_ms = (p.silence_ms * factor).clamp(300.0, 1500.0);
                            sil_n = (SR as f64 * eff_sil_ms / 1000.0) as usize;
                            common::log(format!(
                                "[{}] adaptive silence: noise={:.1}dBFS base={:.0}ms -> {:.0}ms",
                                tag, db, p.silence_ms, eff_sil_ms
                            ));
                        }
                    }
                }
                let thr = min_thr.max(noise_floor.unwrap_or(0.0) * noise_mult);
                let voiced = rms > thr;
                let db = 20.0 * rms.max(1e-9).log10();
                level.store((db * 10.0) as i32, Ordering::Relaxed);

                if use_silero {
                    let v = silero.as_ref().unwrap();
                    // 送入增益后的音频：微弱麦克风经 +12dB 提升后 Silero 能更早检测到语音
                    v.accept(&c);
                    let det = v.detected();
                    v.drop_completed();
                    if !in_speech {
                        preroll.extend_from_slice(&c);
                        if preroll.len() > preroll_n {
                            let cutn = preroll.len() - preroll_n;
                            preroll.drain(..cutn);
                        }
                        // 空闲时慢速跟踪环境底噪，供自适应静音使用
                        if let Some(nf) = noise_floor {
                            if rms < thr * 1.4 {
                                noise_floor = Some(nf * 0.99 + rms * 0.01);
                            }
                        }
                        onset_hits = if voiced { onset_hits + 1 } else { 0 };
                        if pre_active {
                            pre_buf.extend_from_slice(&c);
                            if voiced {
                                pre_voiced += n;
                            }
                            // 能量误触发 / Silero 一直没确认：超过 2.5s 丢弃预听写，清掉临时文本
                            if pre_buf.len() > (SR as f64 * 2.5) as usize {
                                if pre_shown {
                                    let _ = tx.send(Event::Partial(sid, String::new()));
                                }
                                pre_active = false;
                                pre_buf.clear();
                                pre_voiced = 0;
                                pre_preview_at = None;
                                pre_shown = false;
                                onset_hits = 0;
                            }
                        } else if onset_hits >= onset_n && noise_floor.is_some() {
                            // 能量门槛先过：立刻开始“预听写”，不等 Silero 的 0.3s 最小语音长度
                            let hits = onset_hits;
                            pre_active = true;
                            pre_buf = preroll.clone();
                            pre_voiced = n * hits;
                            pre_preview_at = None;
                            pre_shown = false;
                            onset_hits = 0;
                        }
                        if det {
                            in_speech = true;
                            // 预听写已经攒了从能量触发开始的音频，直接沿用，避免丢掉开头
                            buf = if pre_active && !pre_buf.is_empty() { pre_buf.clone() } else { preroll.clone() };
                            preroll.clear();
                            silence_samples = 0;
                            silero_hold_n = 0;
                            vad_ended = false;
                            last_preview_len = if pre_shown { buf.len() } else { 0 };
                            last_preview_at = if pre_shown { pre_preview_at } else { None };
                            pre_active = false;
                            pre_buf.clear();
                            pre_voiced = 0;
                            pre_preview_at = None;
                            pre_shown = false;
                            onset_hits = 0;
                        } else if pre_active
                            && !stopping
                            && preview_enabled
                            && pre_voiced >= (SR * 150 / 1000)
                            && pre_buf.len() >= (SR / 2)
                        {
                            let now = Instant::now();
                            let gap = p.preview_interval_s.clamp(0.25, 1.0);
                            let gate = match pre_preview_at {
                                None => true,
                                Some(t) => now.duration_since(t).as_secs_f64() >= gap,
                            };
                            if gate {
                                pre_preview_at = Some(now);
                                let pv = rec.decode(&pre_buf);
                                if !pv.is_empty() && pv != seg_preview {
                                    seg_preview = pv.clone();
                                    pre_shown = true;
                                    let _ = tx.send(Event::Partial(sid, pv));
                                }
                            }
                        }
                    } else {
                        buf.extend_from_slice(&c);
                        vad_ended = !det;
                        if vad_ended {
                            silero_hold_n += n;
                        } else {
                            silero_hold_n = 0;
                        }
                    }
                } else if !in_speech {
                    preroll.extend_from_slice(&c);
                    if preroll.len() > preroll_n {
                        let cutn = preroll.len() - preroll_n;
                        preroll.drain(..cutn);
                    }
                    if let Some(nf) = noise_floor {
                        if rms < thr * 1.4 {
                            noise_floor = Some(nf * 0.99 + rms * 0.01);
                        }
                    }
                    onset_hits = if voiced { onset_hits + 1 } else { 0 };
                    if onset_hits >= onset_n && noise_floor.is_some() {
                        in_speech = true;
                        onset_hits = 0;
                        buf = preroll.clone();
                        preroll.clear();
                        silence_samples = 0;
                        last_preview_len = 0;
                        seg_preview.clear();
                    }
                } else {
                    buf.extend_from_slice(&c);
                    if rms > thr * 0.7 {
                        silence_samples = 0;
                    } else {
                        silence_samples += n;
                    }
                }
            }
        }

        if in_speech {
            // 队列是否已空（停录且没有待处理块 → 需要收尾）
            let mut queue_empty = pending.is_empty();
            if queue_empty && !disconnected {
                match rx.try_recv() {
                    Ok(extra) => {
                        pending.push_back(extra);
                        queue_empty = false;
                    }
                    Err(_) => {}
                }
            }
            let end_of_stream = stopping && queue_empty;

            let mut cut: Option<(usize, bool)> = None;
            if use_silero {
                // Silero 内部按 0.35s（自适应模式）先报结束，外层再补足到目标静音时长：
                // 安静环境目标约 560ms，正常 800ms，嘈杂环境约 920ms。
                let hold_need = sil_n.saturating_sub(silero_internal_n);
                if vad_ended && (!p.adaptive_silence || silero_hold_n >= hold_need) {
                    // 末尾多保留 0.18s 尾音再切，避免把最后一个字吃掉。
                    let keep_tail = (SR as f64 * 0.18) as usize;
                    let drop_n = sil_n.saturating_sub(keep_tail);
                    let c = buf.len().saturating_sub(drop_n);
                    cut = Some((c.min(buf.len()), true));
                } else if buf.len() >= max_n {
                    cut = Some((cut_point(&buf, SR), false));
                } else if end_of_stream {
                    cut = Some((buf.len(), true));
                }
            } else if silence_samples >= sil_n {
                let v = buf.len() as i64 - silence_samples as i64 + (SR as f64 * 0.18) as i64;
                let c = v.max((min_n / 2) as i64) as usize;
                cut = Some((c.min(buf.len()), true));
            } else if buf.len() >= max_n {
                cut = Some((cut_point(&buf, SR), false));
            } else if end_of_stream {
                cut = Some((buf.len(), true));
            }

            if let Some((c, final_cut)) = cut {
                let seg: Vec<f32> = buf[..c].to_vec();
                if final_cut {
                    // 收尾切段：只保留最后 0.35s 作为下一段 pre-roll，不再整段复制 rest
                    let rest_len = buf.len() - c;
                    if rest_len > preroll_n {
                        let start = buf.len() - preroll_n;
                        preroll = buf[start..].to_vec();
                    } else {
                        preroll = buf[c..].to_vec();
                    }
                    buf.clear();
                    in_speech = false;
                    silence_samples = 0;
                    vad_ended = false;
                    silero_hold_n = 0;
                } else {
                    let rest: Vec<f32> = buf[c..].to_vec();
                    buf = rest;
                    silence_samples = 0;
                    vad_ended = false;
                    silero_hold_n = 0;
                }
                seg_preview.clear();
                last_preview_len = 0;
                if seg.len() >= min_n {
                    let text = rec.decode(&seg);
                    let dur = seg.len() as f64 / SR as f64;
                    if p.log_text {
                        common::log(format!("[{}] segment {:.2}s -> {:?}", tag, dur, text));
                    } else {
                        common::log(format!("[{}] segment {:.2}s -> {} chars (text hidden)", tag, dur, text.chars().count()));
                    }
                    if !text.is_empty() {
                        tx.send(Event::Final(sid, text));
                    }
                }
            } else if !stopping
                && preview_enabled
                && silence_samples < (SR * 300 / 1000)
                && buf.len() >= (SR / 2)
                && buf.len() >= last_preview_len + preview_step
            {
                // 说话越长，单次预览解码越慢：按音频长度自适应拉长预览间隔
                // （下限取 config 的 preview_interval_s，默认 0.5s；最长约 1.8s），降低实时预览的 CPU 占用、
                // 也减少长句收尾时恰逢预览解码导致的等待；
                // 并且一旦按下停止键就不再解码预览，保证最终结果的收尾速度。
                let now = Instant::now();
                let buf_secs = buf.len() as f64 / SR as f64;
                // 超过 15s 的连续长句不再实时预览（只做最终整段解码），避免长预览解码占用 CPU、
                // 也避免停止键刚好撞上一次长预览解码导致收尾等待。
                let too_long = buf_secs > 15.0;
                let base_gap = p.preview_interval_s.clamp(0.25, 2.0);
                let min_gap = base_gap.max((buf_secs * 0.12).min(2.2));
                let gate = match last_preview_at {
                    None => true,
                    Some(t) => now.duration_since(t).as_secs_f64() >= min_gap,
                };
                if gate && !too_long {
                    last_preview_at = Some(now);
                    last_preview_len = buf.len();
                    let pv = rec.decode(&buf);
                    if !pv.is_empty() && pv != seg_preview {
                        seg_preview = pv.clone();
                        tx.send(Event::Partial(sid, pv));
                    }
                }
            }
        }

        if stopping && !in_speech && pending.is_empty() {
            let mut done = true;
            if !disconnected {
                match rx.try_recv() {
                    Ok(extra) => {
                        pending.push_back(extra);
                        done = false;
                    }
                    Err(_) => {}
                }
            }
            if done {
                // 双门槛：只过了能量门槛、Silero 还没来得及确认就松键的短词，
                // 这里把预听写缓冲直接收尾，避免短词被吞掉。
                if pre_active {
                    let seg = std::mem::take(&mut pre_buf);
                    if seg.len() >= min_n {
                        let text = rec.decode(&seg);
                        let dur = seg.len() as f64 / SR as f64;
                        if p.log_text {
                            common::log(format!("[{}] short segment {:.2}s -> {:?}", tag, dur, text));
                        } else {
                            common::log(format!(
                                "[{}] short segment {:.2}s -> {} chars (text hidden)",
                                tag,
                                dur,
                                text.chars().count()
                            ));
                        }
                        if !text.is_empty() {
                            tx.send(Event::Final(sid, text));
                        }
                    }
                }
                break;
            }
        }
    }
    common::log(format!("[{}] session end", tag));
    tx.send(Event::Done(sid));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::EventTx;
    use std::sync::atomic::AtomicI32;
    use std::sync::mpsc;

    fn read_wav_mono16k(path: &std::path::Path) -> Vec<f32> {
        let b = std::fs::read(path).expect("read wav");
        let mut pos = 12usize;
        let mut tag = 1u16;
        let mut channels = 1usize;
        let mut bits = 16u16;
        while pos + 8 <= b.len() {
            let id = &b[pos..pos + 4];
            let sz = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let body = pos + 8;
            if id == b"fmt " && sz >= 16 {
                tag = u16::from_le_bytes([b[body], b[body + 1]]);
                channels = u16::from_le_bytes([b[body + 2], b[body + 3]]) as usize;
                bits = u16::from_le_bytes([b[body + 14], b[body + 15]]);
            } else if id == b"data" {
                let end = (body + sz).min(b.len());
                let raw = &b[body..end];
                let mono: Vec<f32> = if tag == 3 && bits == 32 {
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

    /// 可选实测：设置 FY_TEST_SESSION_WAV 和 WINH_PAYLOAD 后运行
    /// `cargo test --release --bin voice_input silero_session_env -- --nocapture`
    #[test]
    fn silero_session_env() {
        let Ok(wav) = std::env::var("FY_TEST_SESSION_WAV") else {
            return;
        };
        let cfg = Config::default();
        let (rec, _) = Recognizer::load(&cfg).expect("load recognizer");
        let rec = Arc::new(rec);
        let mut samples = read_wav_mono16k(std::path::Path::new(&wav));
        samples.extend(std::iter::repeat(0.0f32).take(16000 * 2));
        for mode in ["silero", "energy"] {
            let mut p = SessionParams::from_cfg(&cfg);
            p.vad_engine = mode.to_string();
            p.live_preview = false;
            let (ctx_tx, rx) = mpsc::channel::<Vec<f32>>();
            let (ev_tx, ev_rx) = mpsc::channel::<Event>();
            let stop = Arc::new(AtomicBool::new(false));
            let level = Arc::new(AtomicI32::new(0));
            let worker = {
                let rec = rec.clone();
                let p = p.clone();
                let stop = stop.clone();
                let tx = EventTx::new(ev_tx, std::ptr::null_mut());
                thread::spawn(move || run_worker(rec, p, rx, stop, tx, 1, level))
            };
            for c in samples.chunks(480) {
                let _ = ctx_tx.send(c.to_vec());
            }
            drop(ctx_tx);
            stop.store(true, Ordering::SeqCst);
            let mut finals = Vec::new();
            for ev in ev_rx.iter() {
                if let Event::Final(_, t) = ev {
                    finals.push(t);
                }
            }
            worker.join().expect("worker");
            eprintln!("session mode={} finals={:?}", mode, finals);
            assert!(!finals.is_empty(), "{} 模式没有输出识别结果", mode);
            let all: String = finals.concat();
            assert!(all.chars().count() >= 5, "{} 模式识别结果过短: {:?}", mode, all);
        }
    }
}