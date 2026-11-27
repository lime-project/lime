//! Apple Lossless (ALAC) encoder, written from the published bitstream
//! format (Apple's ALAC is Apache-2.0; no code is copied here).
//!
//! Each packet is one frame of up to [`FRAME_LEN`] samples per channel:
//! one element (SCE for mono, CPE for stereo) followed by an END tag.
//! Stereo uses the ALAC "mix" (weighted mid/side) decorrelation; every
//! channel uses the ALAC adaptive LPC predictor (coefficients estimated per
//! frame by least squares, then adapted sample-by-sample exactly as the
//! decoder will) and adaptive Golomb-Rice residual coding with zero runs.
//! A frame that would not compress is written verbatim ("escape").

/// Samples per channel per packet (Apple's default).
pub const FRAME_LEN: usize = 4096;

/// Rice parameters as in Apple's reference encoder defaults.
const PB0: u32 = 40;
const MB0: u32 = 10;
const KB0: u32 = 14;
const MAX_RUN: u16 = 255;
/// Coefficient precision (fractional bits).
const DENSHIFT: u32 = 9;
/// Per-channel adaptation rate field (pb = (4 * PB0) >> 2 = PB0).
const PB_FACTOR: u32 = 4;
/// Stereo mix weights are tried in `0..=MAX_MIXRES`, with this many bits.
const MIX_BITS: u32 = 2;
const MAX_MIXRES: i32 = 4;
/// LPC orders tried per channel.
const ORDERS: [usize; 2] = [4, 8];

/// MSB-first bit writer.
#[derive(Default)]
pub(crate) struct BitWriter {
    pub buf: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    #[inline]
    pub fn put(&mut self, bits: u32, v: u32) {
        debug_assert!(bits <= 32);
        if bits == 0 {
            return;
        }
        let v = if bits == 32 { v as u64 } else { (v as u64) & ((1u64 << bits) - 1) };
        self.acc = (self.acc << bits) | v;
        self.n += bits;
        while self.n >= 8 {
            self.n -= 8;
            self.buf.push((self.acc >> self.n) as u8);
        }
    }

    pub fn bit_len(&self) -> usize {
        self.buf.len() * 8 + self.n as usize
    }

    pub fn align(&mut self) {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put(pad, 0);
        }
    }

    pub fn clear(&mut self) {
        self.buf.clear();
        self.acc = 0;
        self.n = 0;
    }

    pub fn append(&mut self, other: &BitWriter) {
        for &b in &other.buf {
            self.put(8, b as u32);
        }
        if other.n > 0 {
            self.put(other.n, (other.acc & ((1u64 << other.n) - 1)) as u32);
        }
    }
}

#[inline]
fn sign_extend(v: i32, bits: u32) -> i32 {
    let s = 32 - bits;
    v.wrapping_shl(s) >> s
}

#[inline]
fn lg3a(x: u32) -> u32 {
    31 - ((x >> 9) + 3).leading_zeros()
}

/// One adaptive Golomb-Rice code word (escape after 9 prefix ones).
#[inline]
fn put_rice(w: &mut BitWriter, n: u32, k: u32, max_bits: u32) {
    let m = (1u32 << k) - 1;
    let q = n / m;
    if q >= 9 {
        w.put(9, 0x1ff);
        w.put(max_bits, n);
        return;
    }
    // q ones then a zero.
    w.put(q + 1, ((1u32 << q) - 1) << 1);
    if k > 1 {
        let r = n - q * m;
        if r == 0 {
            w.put(k - 1, 0);
        } else {
            w.put(k, r + 1);
        }
    }
}

/// Entropy-code one channel's residuals (`pred_bits` = escape width).
fn put_residuals(w: &mut BitWriter, res: &[i32], pred_bits: u32) {
    let pb = (PB_FACTOR * PB0) >> 2;
    let n = res.len();
    let mut mb = MB0;
    let mut toggle = 0u32;
    let mut i = 0;
    while i < n {
        let r = res[i];
        let val = ((r << 1) ^ (r >> 31)) as u32;
        let k = lg3a(mb).min(KB0);
        put_rice(w, val - toggle, k, pred_bits);
        if val > 0xffff {
            mb = 0xffff;
        } else {
            mb -= (pb * mb) >> 9;
            mb += pb * val;
        }
        toggle = 0;
        i += 1;
        if mb < 128 && i < n {
            let k = (mb.leading_zeros() - 24 + ((mb + 16) >> 6)).min(KB0);
            let mut z = 0usize;
            while i + z < n && res[i + z] == 0 && z < 0xffff {
                z += 1;
            }
            put_rice(w, z as u32, k, 16);
            if z < 0xffff {
                toggle = 1;
            }
            mb = 0;
            i += z;
        }
    }
}

/// The ALAC predictor run forwards: residuals of `y` given starting
/// coefficients (adapted in place exactly as the decoder will).
fn predict_residuals(y: &[i32], coefs: &mut [i32], pred_bits: u32, out: &mut Vec<i32>) {
    let order = coefs.len();
    let n = y.len();
    out.clear();
    out.resize(n, 0);
    if n == 0 {
        return;
    }
    out[0] = y[0];
    if order == 0 {
        out.copy_from_slice(y);
        return;
    }
    for i in 1..(order + 1).min(n) {
        out[i] = sign_extend(y[i].wrapping_sub(y[i - 1]), pred_bits);
    }
    let shift = DENSHIFT;
    let round = (1i32 << shift) >> 1;
    for i in order + 1..n {
        let past0 = y[i - order - 1];
        let hist = &y[i - order..i];
        let mut sum = 0i32;
        for (c, &s) in coefs.iter().rev().zip(hist) {
            sum = sum.wrapping_add(c.wrapping_mul(s - past0));
        }
        let val = sum.wrapping_add(round) >> shift;
        let mut res = sign_extend(y[i].wrapping_sub(past0).wrapping_sub(val), pred_bits);
        out[i] = res;
        if res > 0 {
            for (j, (c, &s)) in coefs.iter_mut().rev().zip(hist).enumerate() {
                let v = past0 - s;
                let sign = v.signum();
                *c -= sign;
                res -= (1 + j as i32) * ((sign * v) >> shift);
                if res <= 0 {
                    break;
                }
            }
        } else if res < 0 {
            for (j, (c, &s)) in coefs.iter_mut().rev().zip(hist).enumerate() {
                let v = past0 - s;
                let sign = v.signum();
                *c += sign;
                res -= (1 + j as i32) * ((-sign * v) >> shift);
                if res >= 0 {
                    break;
                }
            }
        }
    }
}

/// Least-squares coefficients for ALAC's predictor form
/// `y[i] - y[i-p-1] ≈ Σ c_k (y[i-1-k] - y[i-p-1])`, quantised to DENSHIFT.
fn estimate_coefs(y: &[i32], order: usize) -> Vec<i32> {
    let n = y.len();
    let mut a = vec![0f64; order * order];
    let mut b = vec![0f64; order];
    let mut d = vec![0f64; order];
    for i in order + 1..n {
        let p0 = y[i - order - 1] as f64;
        for k in 0..order {
            d[k] = y[i - 1 - k] as f64 - p0;
        }
        let t = y[i] as f64 - p0;
        for r in 0..order {
            b[r] += d[r] * t;
            let dr = d[r];
            for c in r..order {
                a[r * order + c] += dr * d[c];
            }
        }
    }
    for r in 0..order {
        for c in 0..r {
            a[r * order + c] = a[c * order + r];
        }
    }
    // Ridge for stability (silence, pure tones).
    let tr: f64 = (0..order).map(|i| a[i * order + i]).sum::<f64>() / order as f64;
    for i in 0..order {
        a[i * order + i] += tr * 1e-9 + 1e-9;
    }
    let sol = solve_spd(&mut a, &mut b, order).unwrap_or_else(|| vec![0.0; order]);
    let scale = (1i32 << DENSHIFT) as f64;
    sol.iter().map(|&c| (c * scale).round().clamp(-32768.0, 32767.0) as i32).collect()
}

/// Cholesky solve of a symmetric positive-definite system (in place).
fn solve_spd(a: &mut [f64], b: &mut [f64], n: usize) -> Option<Vec<f64>> {
    for j in 0..n {
        let mut s = a[j * n + j];
        for k in 0..j {
            s -= a[j * n + k] * a[j * n + k];
        }
        if s <= 0.0 || !s.is_finite() {
            return None;
        }
        let l = s.sqrt();
        a[j * n + j] = l;
        for i in j + 1..n {
            let mut s = a[i * n + j];
            for k in 0..j {
                s -= a[i * n + k] * a[j * n + k];
            }
            a[i * n + j] = s / l;
        }
    }
    let mut x = vec![0f64; n];
    for i in 0..n {
        let mut s = b[i];
        for k in 0..i {
            s -= a[i * n + k] * x[k];
        }
        x[i] = s / a[i * n + i];
    }
    for i in (0..n).rev() {
        let mut s = x[i];
        for k in i + 1..n {
            s -= a[k * n + i] * x[k];
        }
        x[i] = s / a[i * n + i];
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

/// Encoded form of one channel: header coefficients + residual bits.
struct ChannelCode {
    coefs: Vec<i32>,
    bits: BitWriter,
}

/// Choose the best predictor order for one channel and code it.
fn code_channel(y: &[i32], pred_bits: u32, scratch: &mut Vec<i32>) -> ChannelCode {
    let mut best: Option<ChannelCode> = None;
    for &order in ORDERS.iter() {
        // The decoder's warm-up needs at least order+1 samples.
        let order = if y.len() > order + 1 { order } else { 0 };
        let start = if order == 0 { Vec::new() } else { estimate_coefs(y, order) };
        let mut adapt = start.clone();
        predict_residuals(y, &mut adapt, pred_bits, scratch);
        let mut w = BitWriter::default();
        put_residuals(&mut w, scratch, pred_bits);
        if best.as_ref().is_none_or(|b| w.bit_len() < b.bits.bit_len()) {
            best = Some(ChannelCode { coefs: start, bits: w });
        }
        if order == 0 {
            break;
        }
    }
    best.expect("at least one order")
}

fn put_channel_header(w: &mut BitWriter, c: &ChannelCode) {
    w.put(4, 0); // mode
    w.put(4, DENSHIFT);
    w.put(3, PB_FACTOR);
    w.put(5, c.coefs.len() as u32);
    for &k in &c.coefs {
        w.put(16, k as u32);
    }
}

/// Streaming ALAC encoder for 1 or 2 channels at 16..=24 bits.
pub struct AlacEncoder {
    channels: usize,
    bits: u32,
    max_frame_bytes: u32,
    scratch: Vec<i32>,
}

impl AlacEncoder {
    pub fn new(channels: usize, bits: u32) -> Self {
        assert!((1..=2).contains(&channels), "ALAC encoder: 1 or 2 channels");
        assert!((8..=24).contains(&bits), "ALAC encoder: 8..=24 bits");
        Self { channels, bits, max_frame_bytes: 0, scratch: Vec::new() }
    }

    /// The 24-byte ALACSpecificConfig ("magic cookie").
    pub fn cookie(&self, sample_rate: u32, avg_bitrate: u32) -> [u8; 24] {
        let mut c = [0u8; 24];
        c[0..4].copy_from_slice(&(FRAME_LEN as u32).to_be_bytes());
        c[4] = 0; // compatible version
        c[5] = self.bits as u8;
        c[6] = PB0 as u8;
        c[7] = MB0 as u8;
        c[8] = KB0 as u8;
        c[9] = self.channels as u8;
        c[10..12].copy_from_slice(&MAX_RUN.to_be_bytes());
        c[12..16].copy_from_slice(&self.max_frame_bytes.to_be_bytes());
        c[16..20].copy_from_slice(&avg_bitrate.to_be_bytes());
        c[20..24].copy_from_slice(&sample_rate.to_be_bytes());
        c
    }

    /// Encode one packet from interleaved samples (LSB-aligned, within
    /// `bits`); `samples.len() / channels` must be in `1..=FRAME_LEN`, and only
    /// the last packet of a stream may be short.
    pub fn encode_frame(&mut self, samples: &[i32], out: &mut Vec<u8>) {
        let ch = self.channels;
        let n = samples.len() / ch;
        assert!((1..=FRAME_LEN).contains(&n) && samples.len() == n * ch);
        let partial = n != FRAME_LEN;
        let shift = if self.bits >= 24 { 8 } else { 0 };
        let pred_bits = self.bits - shift + (ch == 2) as u32;

        let mut w = BitWriter::default();
        w.put(3, if ch == 2 { 1 } else { 0 });
        w.put(4, 0);
        w.put(12, 0);
        w.put(1, partial as u32);
        w.put(2, shift / 8);
        w.put(1, 0);
        if partial {
            w.put(32, n as u32);
        }

        let hi = |x: i32| x >> shift;
        if ch == 1 {
            let y: Vec<i32> = samples.iter().map(|&x| hi(x)).collect();
            w.put(8, 0);
            w.put(8, 0);
            let c = code_channel(&y, pred_bits, &mut self.scratch);
            put_channel_header(&mut w, &c);
            if shift > 0 {
                for &x in samples {
                    w.put(shift, x as u32);
                }
            }
            w.append(&c.bits);
        } else {
            let l: Vec<i32> = samples.iter().step_by(2).map(|&x| hi(x)).collect();
            let r: Vec<i32> = samples.iter().skip(1).step_by(2).map(|&x| hi(x)).collect();
            let mixres = choose_mix(&l, &r);
            let (mixbits, (u, v)) = if mixres == 0 {
                (0, (l.clone(), r.clone()))
            } else {
                (MIX_BITS, mix(&l, &r, mixres))
            };
            w.put(8, mixbits);
            w.put(8, mixres as u32);
            let cu = code_channel(&u, pred_bits, &mut self.scratch);
            let cv = code_channel(&v, pred_bits, &mut self.scratch);
            put_channel_header(&mut w, &cu);
            put_channel_header(&mut w, &cv);
            if shift > 0 {
                for &x in samples {
                    w.put(shift, x as u32);
                }
            }
            w.append(&cu.bits);
            w.append(&cv.bits);
        }
        w.put(3, 7);
        w.align();

        // Escape to verbatim samples when prediction does not pay.
        let raw_bits = 23 + if partial { 32 } else { 0 } + n * ch * self.bits as usize + 3;
        if w.bit_len() >= raw_bits {
            w.clear();
            w.put(3, if ch == 2 { 1 } else { 0 });
            w.put(4, 0);
            w.put(12, 0);
            w.put(1, partial as u32);
            w.put(2, 0);
            w.put(1, 1);
            if partial {
                w.put(32, n as u32);
            }
            for &x in samples {
                w.put(self.bits, x as u32);
            }
            w.put(3, 7);
            w.align();
        }
        self.max_frame_bytes = self.max_frame_bytes.max(w.buf.len() as u32);
        out.extend_from_slice(&w.buf);
    }
}

/// u = r + (w·(l−r) >> MIX_BITS), v = l − r.
fn mix(l: &[i32], r: &[i32], mixres: i32) -> (Vec<i32>, Vec<i32>) {
    let m2 = 1i32 << MIX_BITS;
    let u = l.iter().zip(r).map(|(&a, &b)| (mixres * a + (m2 - mixres) * b) >> MIX_BITS).collect();
    let v = l.iter().zip(r).map(|(&a, &b)| a - b).collect();
    (u, v)
}

/// Pick the mix weight minimising a cheap 2nd-order prediction cost.
fn choose_mix(l: &[i32], r: &[i32]) -> i32 {
    let n = l.len();
    if n < 3 {
        return 0;
    }
    let cost = |a: &dyn Fn(usize) -> i64| -> i64 {
        let mut s = 0i64;
        let mut i = 2;
        while i < n {
            s += (a(i) - 2 * a(i - 1) + a(i - 2)).abs();
            i += 2;
        }
        s
    };
    let lr = cost(&|i| l[i] as i64) + cost(&|i| r[i] as i64);
    let mut best = (lr, 0);
    let sv = cost(&|i| (l[i] - r[i]) as i64);
    for mixres in 1..=MAX_MIXRES {
        let m2 = 1i64 << MIX_BITS;
        let mr = mixres as i64;
        let su = cost(&|i| (mr * l[i] as i64 + (m2 - mr) * r[i] as i64) >> MIX_BITS);
        if su + sv < best.0 {
            best = (su + sv, mixres);
        }
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rice_roundtrip_shapes() {
        // put_rice must produce codes the documented reader decodes.
        for k in 1..=14u32 {
            for &n in &[0u32, 1, 2, 3, 7, 100, 5000, 65535] {
                let mut w = BitWriter::default();
                put_rice(&mut w, n, k, 16);
                w.align();
                // Decode by hand.
                let bits: Vec<u8> = w.buf.iter().flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1)).collect();
                let mut p = 0;
                let mut q = 0;
                while q < 9 && bits[p] == 1 {
                    q += 1;
                    p += 1;
                }
                let read = |p: &mut usize, c: u32| {
                    let mut v = 0u32;
                    for _ in 0..c {
                        v = (v << 1) | bits[*p] as u32;
                        *p += 1;
                    }
                    v
                };
                let got = if q >= 9 {
                    read(&mut p, 16)
                } else {
                    p += 1; // terminating zero
                    let m = (1u32 << k) - 1;
                    if k == 1 {
                        q
                    } else {
                        let s = read(&mut p, k - 1);
                        if s > 0 {
                            q * m + (s << 1) + read(&mut p, 1) - 1
                        } else {
                            q * m
                        }
                    }
                };
                assert_eq!(got, n, "k={k} n={n}");
            }
        }
    }
}
