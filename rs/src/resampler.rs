//! 抗混叠流式重采样（与 Python 版逐行等价）：
//! 95 阶 Hamming 窗 sinc 低通（截止 7.2kHz）+ 分数位置线性插值，输入任意长度块输出 16k。

pub const TARGET_SR: u32 = 16000;
const TAPS: usize = 95;

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

fn design_lowpass(cutoff_hz: f64, sr: f64) -> Vec<f32> {
    let fc = cutoff_hz / sr;
    let mid = (TAPS - 1) as f64 / 2.0;
    let mut h = vec![0.0f64; TAPS];
    let mut sum = 0.0f64;
    for (n, item) in h.iter_mut().enumerate() {
        let arg = 2.0 * fc * (n as f64 - mid);
        let w = 0.54 - 0.46 * (2.0 * std::f64::consts::PI * n as f64 / (TAPS - 1) as f64).cos();
        *item = sinc(arg) * (2.0 * fc) * w;
        sum += *item;
    }
    h.iter().map(|v| (v / sum) as f32).collect()
}

pub struct Resampler {
    src: f64,
    dst: f64,
    identity: bool,
    step: f64,
    pos: f64,
    buf: Vec<f32>,
    taps: Vec<f32>,
    hist: Vec<f32>,
}

impl Resampler {
    pub fn new(src_sr: u32, dst_sr: u32) -> Self {
        let src = src_sr as f64;
        let dst = dst_sr as f64;
        let identity = (src - dst).abs() < 1.0;
        if identity {
            return Resampler {
                src,
                dst,
                identity: true,
                step: 1.0,
                pos: 0.0,
                buf: Vec::new(),
                taps: Vec::new(),
                hist: Vec::new(),
            };
        }
        let cutoff = 0.45 * src.min(dst);
        Resampler {
            src,
            dst,
            identity: false,
            step: src / dst,
            pos: 0.0,
            buf: Vec::new(),
            taps: design_lowpass(cutoff, src),
            hist: vec![0.0f32; TAPS - 1],
        }
    }

    pub fn is_identity(&self) -> bool {
        self.identity
    }

    pub fn process(&mut self, x: &[f32]) -> Vec<f32> {
        if self.identity {
            return x.to_vec();
        }
        if x.is_empty() {
            return Vec::new();
        }
        // 拼上历史样本做 valid 卷积
        let mut xin = Vec::with_capacity(self.hist.len() + x.len());
        xin.extend_from_slice(&self.hist);
        xin.extend_from_slice(x);
        let taps = &self.taps;
        let ylen = xin.len() + 1 - TAPS; // xin.len() >= TAPS-1 恒成立
        let mut y = Vec::with_capacity(ylen);
        for k in 0..ylen {
            let seg = &xin[k..k + TAPS];
            // 4 路独立累加器：打破串行浮点依赖，便于编译器自动向量化（FMA/SSE），重采样 CPU 占用更低
            let mut a0 = 0.0f32;
            let mut a1 = 0.0f32;
            let mut a2 = 0.0f32;
            let mut a3 = 0.0f32;
            let mut j = 0usize;
            while j + 4 <= TAPS {
                a0 += seg[j] * taps[j];
                a1 += seg[j + 1] * taps[j + 1];
                a2 += seg[j + 2] * taps[j + 2];
                a3 += seg[j + 3] * taps[j + 3];
                j += 4;
            }
            let mut acc = (a0 + a1) + (a2 + a3);
            while j < TAPS {
                acc += seg[j] * taps[j];
                j += 1;
            }
            y.push(acc);
        }
        self.hist.clear();
        self.hist.extend_from_slice(&xin[xin.len() - (TAPS - 1)..]);
        self.buf.extend_from_slice(&y);

        if self.pos > (self.buf.len() as f64 - 1.0) {
            return Vec::new();
        }
        let n_out = ((self.buf.len() as f64 - 1.0 - self.pos) / self.step).floor() as i64 + 1;
        if n_out <= 0 {
            return Vec::new();
        }
        let n_out = n_out as usize;
        let mut out = Vec::with_capacity(n_out);
        let blen = self.buf.len();
        for k in 0..n_out {
            let idx = self.pos + k as f64 * self.step;
            let i0 = idx.floor() as usize;
            if i0 + 1 >= blen {
                out.push(self.buf[i0.min(blen - 1)]);
            } else {
                let frac = (idx - i0 as f64) as f32;
                let a = self.buf[i0];
                let b = self.buf[i0 + 1];
                out.push(a + (b - a) * frac);
            }
        }
        let next_pos = self.pos + n_out as f64 * self.step;
        let mut keep = next_pos.floor() as i64;
        if keep < 0 {
            keep = 0;
        }
        let keep = (keep as usize).min(self.buf.len());
        self.buf.drain(..keep);
        self.pos = next_pos - keep as f64;
        out
    }
}

/// 把一段 16k 语音电平拉齐，和 Python 版一致
pub fn normalize(samples: &mut [f32]) {
    if samples.is_empty() {
        return;
    }
    let mut peak = 0.0f32;
    let mut sumsq = 0.0f64;
    for &s in samples.iter() {
        let a = s.abs();
        if a > peak {
            peak = a;
        }
        sumsq += (s as f64) * (s as f64);
    }
    if peak < 1e-4 {
        return;
    }
    let rms = (sumsq / samples.len() as f64).sqrt();
    let gain = (0.07 / rms.max(1e-6)).min(0.92 / peak as f64).min(12.0);
    if gain > 1.15 {
        let g = gain as f32;
        for s in samples.iter_mut() {
            *s *= g;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_exact() {
        // 44.1k 1 秒 → 16k 应该正好 16000 采样
        let mut rs = Resampler::new(44100, 16000);
        let x = vec![0.1f32; 44100];
        let mut total = 0usize;
        let mut chunks = 0;
        for c in x.chunks(1323) {
            total += rs.process(c).len();
            chunks += 1;
        }
        assert!(chunks > 30);
        assert!((total as i64 - 16000).abs() <= 1, "got {}", total);
    }

    #[test]
    fn length_exact_48k() {
        let mut rs = Resampler::new(48000, 16000);
        let x = vec![0.0f32; 48000];
        let mut total = 0usize;
        for c in x.chunks(1440) {
            total += rs.process(c).len();
        }
        assert!((total as i64 - 16000).abs() <= 1, "got {}", total);
    }

    #[test]
    fn anti_alias() {
        // 12kHz 正弦（在 44.1k 下合法）经重采样后应被大幅衰减，而不是混叠成 4kHz
        let sr = 44100.0f64;
        let n = 44100usize;
        let x: Vec<f32> = (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * 12000.0 * i as f64 / sr).sin() as f32)
            .collect();
        let mut rs = Resampler::new(44100, 16000);
        let mut y = Vec::new();
        for c in x.chunks(1323) {
            y.extend(rs.process(c));
        }
        // 跳过过渡带
        let tail = &y[2000..y.len() - 2000];
        let rms = (tail.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / tail.len() as f64).sqrt();
        let db = 20.0 * rms.log10();
        assert!(db < -40.0, "12kHz attenuation only {} dB", db);
    }
}