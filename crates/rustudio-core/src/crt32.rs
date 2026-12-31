//! Roblox's single-precision trigonometry, bit for bit.
//!
//! A Roblox client takes `sinf`, `cosf`, `asinf`, `acosf` and `atan2f` from the
//! Windows C runtime, whose float functions follow AMD's libm (its FMA3 code
//! path on current CPUs). Rust's `f32` methods call the platform's libm, which
//! rounds a different way wherever the exact value lies near half a float step,
//! so CFrame constructors, Euler and axis-angle decompositions and slerps came
//! out a float step off (REE's recorded Roblox output:
//! tools/parity/expected/cframe_order.txt `trig`, `many` and `lerp`,
//! euler_lock.txt `k8` and `k18`, datatype_edges.txt `euler`). The functions
//! below are those algorithms; they reproduce all of those lines.
//!
//! The algorithms and constants are AMD's libm:
//!
//! > Copyright (c) 2002-2019 Advanced Micro Devices, Inc.
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining a
//! > copy of this Software and associated documentation files (the "Software"),
//! > to deal in the Software without restriction, including without limitation
//! > the rights to use, copy, modify, merge, publish, distribute, sublicense,
//! > and/or sell copies of the Software, and to permit persons to whom the
//! > Software is furnished to do so, subject to the following conditions:
//! >
//! > The above copyright notice and this permission notice shall be included in
//! > all copies or substantial portions of the Software.
//! >
//! > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! > IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! > FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! > AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! > LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
//! > FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
//! > DEALINGS IN THE SOFTWARE.

/// The quiet not-a-number these functions return outside their domain.
const INDEFINITE: u32 = 0xffc0_0000;

const PIBY4: f64 = f64::from_bits(0x3fe9_21fb_5444_2d18);
const PIBY2: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
const PI: f64 = f64::from_bits(0x4009_21fb_5444_2d18);
const TWO_BY_PI: f64 = f64::from_bits(0x3fe4_5f30_6dc9_c883);
/// pi/2 split: its leading 33 bits and the rest.
const PIBY2_1: f64 = f64::from_bits(0x3ff9_21fb_5440_0000);
const PIBY2_1TAIL: f64 = f64::from_bits(0x3dd0_b461_1a62_6331);
const ONE_SIXTH: f64 = f64::from_bits(0x3fc5_5555_5555_5555);
const TWO_TO_NEG_7: f64 = f64::from_bits(0x3f80_0000_0000_0000);
const TWO_TO_NEG_13: f64 = f64::from_bits(0x3f20_0000_0000_0000);
/// From here up sinf and cosf reduce the argument exactly instead of by `PIBY2_1`.
const SIN_LARGE: f64 = f64::from_bits(0x4170_008a_c000_0000);
const COS_LARGE: f64 = f64::from_bits(0x41e9_21fb_6000_0000);

/// Taylor terms of cos past `1 - x^2/2`: x^4 .. x^10.
const COS_C: [f64; 4] = [
    f64::from_bits(0x3fa5_5555_5555_5555),
    f64::from_bits(0xbf56_c16c_16c1_6c16),
    f64::from_bits(0x3efa_01a0_1a01_a019),
    f64::from_bits(0xbe92_7e4f_b778_9f5c),
];
/// Taylor terms of sin past x: x^3 .. x^9.
const SIN_S: [f64; 4] = [
    f64::from_bits(0xbfc5_5555_5555_5555),
    f64::from_bits(0x3f81_1111_1111_1111),
    f64::from_bits(0xbf2a_01a0_1a01_a01a),
    f64::from_bits(0x3ec7_1de3_a556_c734),
];

/// sin on [-pi/4, pi/4], Horner's rule with fused steps.
#[inline]
fn sin_piby4(x: f64) -> f64 {
    let x2 = x * x;
    let p = x2.mul_add(SIN_S[3], SIN_S[2]);
    let p = p.mul_add(x2, SIN_S[1]);
    let p = p.mul_add(x2, SIN_S[0]);
    p.mul_add(x * x2, x)
}

/// cos on [-pi/4, pi/4]: `1 - x^2/2`, then the higher terms fused onto it.
#[inline]
fn cos_piby4(x: f64) -> f64 {
    let x2 = x * x;
    let head = 1.0 - x2 * 0.5;
    let p = x2.mul_add(COS_C[3], COS_C[2]);
    let p = p.mul_add(x2, COS_C[1]);
    let p = p.mul_add(x2, COS_C[0]);
    p.mul_add(x2 * x2, head)
}

/// `|x|` (above pi/4, below the large threshold) as `r + n pi/2`: the region `n & 3` and `r`.
#[inline]
fn reduce(ax: f64) -> (i32, f64) {
    let scaled = ax.mul_add(TWO_BY_PI, 0.5);
    // A truncating conversion that overflows reads i32::MIN, as the x86 instruction does.
    let n = if scaled < 2_147_483_648.0 { scaled as i32 } else { i32::MIN };
    let nd = f64::from(n);
    let head = (-nd).mul_add(PIBY2_1, ax);
    (n & 3, head - nd * PIBY2_1TAIL)
}

/// Not-a-number in, the same not-a-number made quiet; an infinity, the indefinite one.
#[inline]
fn special(x: f32) -> f32 {
    if x.is_nan() { f32::from_bits(x.to_bits() | 0x0040_0000) } else { f32::from_bits(INDEFINITE) }
}

/// `sinf`
pub fn sin(x: f32) -> f32 {
    if !x.is_finite() {
        return special(x);
    }
    let xd = f64::from(x);
    let ax = xd.abs();
    if ax <= PIBY4 {
        if ax >= TWO_TO_NEG_7 {
            return sin_piby4(xd) as f32;
        }
        if ax >= TWO_TO_NEG_13 {
            return (-(xd * xd * xd)).mul_add(ONE_SIXTH, xd) as f32;
        }
        return x;
    }
    if ax >= SIN_LARGE {
        return xd.sin() as f32;
    }
    let (region, r) = reduce(ax);
    let v = if region & 1 == 1 { cos_piby4(r) } else { sin_piby4(r) };
    (if (region >= 2) != x.is_sign_negative() { -v } else { v }) as f32
}

/// `cosf`
pub fn cos(x: f32) -> f32 {
    if !x.is_finite() {
        return special(x);
    }
    let ax = f64::from(x).abs();
    if ax <= PIBY4 {
        if ax >= TWO_TO_NEG_7 {
            return cos_piby4(ax) as f32;
        }
        if ax >= TWO_TO_NEG_13 {
            return (-(ax * 0.5)).mul_add(ax, 1.0) as f32;
        }
        return 1.0;
    }
    if ax >= COS_LARGE {
        return ax.cos() as f32;
    }
    let (region, r) = reduce(ax);
    let v = if region & 1 == 1 { sin_piby4(r) } else { cos_piby4(r) };
    (if region == 1 || region == 2 { -v } else { v }) as f32
}

/// `(asin(x) - x) / x^3` on [0, 0.5] (in `r = x^2`): `r` times a rational minimax
/// approximation, its steps fused.
#[inline]
fn asin_ratio(r: f32) -> f32 {
    let c = |bits: u32| f32::from_bits(bits);
    let p = (-c(0x3b81_ce6b)).mul_add(r, c(0xbc5b_3fe1));
    let p = p.mul_add(r, c(0xbd67_8bdd));
    let p = p.mul_add(r, c(0x3e3c_94dc));
    (r * p) / (-c(0x3f56_1f0d)).mul_add(r, c(0x3f8d_6fa5))
}

/// For `|x|` in [0.5, 1): `r = (1 - |x|) / 2`, `s = sqrt(r)` and `s1`, s with its low 16 bits cleared.
#[inline]
fn half_turn_terms(y: f32) -> (f32, f32, f32, f32) {
    let r = 0.5 * (1.0 - y);
    let s = r.sqrt();
    let s1 = f32::from_bits(s.to_bits() & 0xffff_0000);
    let c = (-s1).mul_add(s1, r) / (s + s1);
    (r, s, s1, c)
}

/// `asinf`
pub fn asin(x: f32) -> f32 {
    const PIBY2_F: f32 = f32::from_bits(0x3fc9_0fdb);
    const PIBY2_TAIL: f32 = f32::from_bits(0x33a2_2168);
    const HPIBY2_HEAD: f32 = f32::from_bits(0x3f49_0fda);
    if x.is_nan() {
        return special(x);
    }
    let xexp = ((x.to_bits() >> 23) & 0xff) as i32 - 127;
    if xexp < -14 {
        return x;
    }
    if xexp >= 0 {
        return if x == 1.0 {
            PIBY2_F
        } else if x == -1.0 {
            -PIBY2_F
        } else {
            f32::from_bits(INDEFINITE)
        };
    }
    let y = x.abs();
    let v = if xexp >= -1 {
        let (r, s, s1, c) = half_turn_terms(y);
        let u = asin_ratio(r);
        let p = (2.0 * s).mul_add(u, -(PIBY2_TAIL - 2.0 * c));
        let q = HPIBY2_HEAD - 2.0 * s1;
        HPIBY2_HEAD - (p - q)
    } else {
        y.mul_add(asin_ratio(y * y), y)
    };
    if x.is_sign_negative() { -v } else { v }
}

/// `acosf`
pub fn acos(x: f32) -> f32 {
    const PIBY2_F: f32 = f32::from_bits(0x3fc9_0fdb);
    const PIBY2_TAIL: f64 = f64::from_bits(0x3c91_a626_3314_5c07);
    if x.is_nan() {
        return special(x);
    }
    let xexp = ((x.to_bits() >> 23) & 0xff) as i32 - 127;
    if xexp < -26 {
        return PIBY2_F;
    }
    if xexp >= 0 {
        return if x == 1.0 {
            0.0
        } else if x == -1.0 {
            PI as f32
        } else {
            f32::from_bits(INDEFINITE)
        };
    }
    let y = x.abs();
    if xexp >= -1 {
        let (r, s, s1, c) = half_turn_terms(y);
        let u = asin_ratio(r);
        if x.is_sign_negative() {
            return 2.0f64.mul_add(-(f64::from(s) + (f64::from(s * u) - PIBY2_TAIL)), PI) as f32;
        }
        return 2.0 * s1 + (2.0 * s).mul_add(u, 2.0 * c);
    }
    let u = asin_ratio(y * y);
    (PIBY2 - (f64::from(x) - (PIBY2_TAIL - f64::from(x * u)))) as f32
}

/// `atan(j / 256)` for j = 16 ..= 256.
const ATAN_JBY256: [u64; 241] = [
    0x3faff55bb72cfde9, 0x3fb0f99ea71d52a6, 0x3fb1f86dbf082d58, 0x3fb2f719318a4a9a, 0x3fb3f59f0e7c559d, 0x3fb4f3fd677292fb,
    0x3fb5f2324fd2d7b2, 0x3fb6f03bdcea4b0c, 0x3fb7ee182602f10e, 0x3fb8ebc54478fb28, 0x3fb9e94153cfdcf1, 0x3fbae68a71c722b8,
    0x3fbbe39ebe6f07c3, 0x3fbce07c5c3cca32, 0x3fbddd21701eba6e, 0x3fbed98c2190043a, 0x3fbfd5ba9aac2f6d, 0x3fc068d584212b3d,
    0x3fc0e6adccf40881, 0x3fc1646541060850, 0x3fc1e1fafb043726, 0x3fc25f6e171a535c, 0x3fc2dcbdb2fba1ff, 0x3fc359e8edeb99a3,
    0x3fc3d6eee8c6626c, 0x3fc453cec6092a9e, 0x3fc4d087a9da4f17, 0x3fc54d18ba11570a, 0x3fc5c9811e3ec269, 0x3fc645bfffb3aa73,
    0x3fc6c1d4898933d8, 0x3fc73dbde8a7d201, 0x3fc7b97b4bce5b02, 0x3fc8350be398ebc7, 0x3fc8b06ee2879c28, 0x3fc92ba37d050271,
    0x3fc9a6a8e96c8626, 0x3fca217e601081a5, 0x3fca9c231b403279, 0x3fcb1696574d780b, 0x3fcb90d7529260a2, 0x3fcc0ae54d768466,
    0x3fcc84bf8a742e6d, 0x3fccfe654e1d5395, 0x3fcd77d5df205736, 0x3fcdf110864c9d9d, 0x3fce6a148e96ec4d, 0x3fcee2e1451d980c,
    0x3fcf5b75f92c80dd, 0x3fcfd3d1fc40dbe4, 0x3fd025fa510665b5, 0x3fd061eea03d6290, 0x3fd09dc597d86362, 0x3fd0d97ee509acb3,
    0x3fd1151a362431c9, 0x3fd150973a9ce546, 0x3fd18bf5a30bf178, 0x3fd1c735212dd883, 0x3fd2025567e47c95, 0x3fd23d562b381041,
    0x3fd278372057ef45, 0x3fd2b2f7fd9b5fe2, 0x3fd2ed987a823cfe, 0x3fd328184fb58951, 0x3fd362773707ebcb, 0x3fd39cb4eb76157b,
    0x3fd3d6d129271134, 0x3fd410cbad6c7d32, 0x3fd44aa436c2af09, 0x3fd4845a84d0c21b, 0x3fd4bdee586890e6, 0x3fd4f75f73869978,
    0x3fd530ad9951cd49, 0x3fd569d88e1b4cd7, 0x3fd5a2e0175e0f4e, 0x3fd5dbc3fbbe768d, 0x3fd614840309cfe1, 0x3fd64d1ff635c1c5,
    0x3fd685979f5fa6fd, 0x3fd6bdeac9cbd76c, 0x3fd6f61941e4def0, 0x3fd72e22d53aa2a9, 0x3fd7660752817501, 0x3fd79dc6899118d1,
    0x3fd7d5604b63b3f7, 0x3fd80cd46a14b1d0, 0x3fd84422b8df95d7, 0x3fd87b4b0c1ebedb, 0x3fd8b24d394a1b25, 0x3fd8e92916f5cde8,
    0x3fd91fde7cd0c662, 0x3fd9566d43a34907, 0x3fd98cd5454d6b18, 0x3fd9c3165cc58107, 0x3fd9f93066168001, 0x3fda2f233e5e530b,
    0x3fda64eec3cc23fc, 0x3fda9a92d59e98cf, 0x3fdad00f5422058b, 0x3fdb056420ae9343, 0x3fdb3a911da65c6c, 0x3fdb6f962e737efb,
    0x3fdba473378624a5, 0x3fdbd9281e528191, 0x3fdc0db4c94ec9ef, 0x3fdc42191ff11eb6, 0x3fdc76550aad71f8, 0x3fdcaa6872f3631b,
    0x3fdcde53432c1350, 0x3fdd121566b7f2ad, 0x3fdd45aec9ec862b, 0x3fdd791f5a1226f4, 0x3fddac670561bb4f, 0x3fdddf85bb026974,
    0x3fde127b6b0744af, 0x3fde4548066cf51a, 0x3fde77eb7f175a34, 0x3fdeaa65c7cf28c4, 0x3fdedcb6d43f8434, 0x3fdf0ede98f393cf,
    0x3fdf40dd0b541417, 0x3fdf72b221a4e495, 0x3fdfa45dd3029258, 0x3fdfd5e0175fdf83, 0x3fe0039c73c1a40b, 0x3fe01c341e82422d,
    0x3fe034b709250488, 0x3fe04d25314342e5, 0x3fe0657e94db30cf, 0x3fe07dc3324e9b38, 0x3fe095f30861a58f, 0x3fe0ae0e1639866c,
    0x3fe0c6145b5b43da, 0x3fe0de05d7aa6f7c, 0x3fe0f5e28b67e295, 0x3fe10daa77307a0d, 0x3fe1255d9bfbd2a8, 0x3fe13cfbfb1b056e,
    0x3fe1548596376469, 0x3fe16bfa6f5137e1, 0x3fe1835a88be7c13, 0x3fe19aa5e5299f99, 0x3fe1b1dc87904284, 0x3fe1c8fe7341f64f,
    0x3fe1e00babdefeb3, 0x3fe1f7043557138a, 0x3fe20de813e823b1, 0x3fe224b74c1d192a, 0x3fe23b71e2cc9e6a, 0x3fe25217dd17e501,
    0x3fe268a940696da6, 0x3fe27f261273d1b3, 0x3fe2958e59308e30, 0x3fe2abe21aded073, 0x3fe2c2215e024465, 0x3fe2d84c2961e48b,
    0x3fe2ee628406cbca, 0x3fe30464753b090a, 0x3fe31a52048874be, 0x3fe3302b39b78856, 0x3fe345f01cce37bb, 0x3fe35ba0b60eccce,
    0x3fe3713d0df6c503, 0x3fe386c52d3db11e, 0x3fe39c391cd41719, 0x3fe3b198e5e2564a, 0x3fe3c6e491c78dc4, 0x3fe3dc1c2a188504,
    0x3fe3f13fb89e96f4, 0x3fe4064f47569f48, 0x3fe41b4ae06fea41, 0x3fe430328e4b26d5, 0x3fe445065b795b55, 0x3fe459c652badc7f,
    0x3fe46e727efe4715, 0x3fe4830aeb5f7bfd, 0x3fe4978fa3269ee1, 0x3fe4ac00b1c71762, 0x3fe4c05e22de94e4, 0x3fe4d4a8023414e8,
    0x3fe4e8de5bb6ec04, 0x3fe4fd013b7dd17e, 0x3fe51110adc5ed81, 0x3fe5250cbef1e9fa, 0x3fe538f57b89061e, 0x3fe54ccaf0362c8f,
    0x3fe5608d29c70c34, 0x3fe5743c352b33b9, 0x3fe587d81f732fba, 0x3fe59b60f5cfab9d, 0x3fe5aed6c5909517, 0x3fe5c2399c244260,
    0x3fe5d58987169b18, 0x3fe5e8c6941043cf, 0x3fe5fbf0d0d5cc49, 0x3fe60f084b46e05e, 0x3fe6220d115d7b8d, 0x3fe634ff312d1f3b,
    0x3fe647deb8e20b8f, 0x3fe65aabb6c07b02, 0x3fe66d663923e086, 0x3fe6800e4e7e2857, 0x3fe692a40556fb6a, 0x3fe6a5276c4b0575,
    0x3fe6b798920b3d98, 0x3fe6c9f7855c3198, 0x3fe6dc44551553ae, 0x3fe6ee7f10204aef, 0x3fe700a7c5784633, 0x3fe712be84295198,
    0x3fe724c35b4fae7b, 0x3fe736b65a172dff, 0x3fe748978fba8e0f, 0x3fe75a670b82d8d8, 0x3fe76c24dcc6c6c0, 0x3fe77dd112ea22c7,
    0x3fe78f6bbd5d315e, 0x3fe7a0f4eb9c19a2, 0x3fe7b26cad2e50fd, 0x3fe7c3d311a6092b, 0x3fe7d528289fa093, 0x3fe7e66c01c114fd,
    0x3fe7f79eacb97898, 0x3fe808c03940694a, 0x3fe819d0b7158a4c, 0x3fe82ad036000005, 0x3fe83bbec5cdee22, 0x3fe84c9c7653f7ea,
    0x3fe85d69576cc2c5, 0x3fe86e2578f87ae5, 0x3fe87ed0eadc5a2a, 0x3fe88f6bbd023118, 0x3fe89ff5ff57f1f7, 0x3fe8b06fc1cf3dfe,
    0x3fe8c0d9145cf49d, 0x3fe8d13206f8c4ca, 0x3fe8e17aa99cc05d, 0x3fe8f1b30c44f167, 0x3fe901db3eeef187, 0x3fe911f35199833b,
    0x3fe921fb54442d18,
];

/// `atan2f`, in double precision from the float arguments.
pub fn atan2(fy: f32, fx: f32) -> f32 {
    const THREE_PIBY4: f64 = f64::from_bits(0x4002_d97c_7f33_21d2);
    if fx.is_nan() {
        return special(fx);
    }
    if fy.is_nan() {
        return special(fy);
    }
    let (x, y) = (f64::from(fx), f64::from(fy));
    let (xneg, yneg) = (x.is_sign_negative(), y.is_sign_negative());
    let signed = |v: f64| (if yneg { -v } else { v }) as f32;
    if y == 0.0 {
        return if xneg { signed(PI) } else { fy };
    }
    if x == 0.0 && yneg {
        return -PIBY2 as f32;
    }
    let exponent = |v: f64| ((v.to_bits() >> 52) & 0x7ff) as i32;
    let diffexp = exponent(y) - exponent(x);
    if diffexp > 26 {
        return signed(PIBY2);
    }
    if diffexp < -13 && !xneg {
        // atan(y / x) is y / x to float precision (subnormal results rounded once, from the double quotient).
        return if diffexp < -150 { if yneg { -0.0 } else { 0.0 } } else { (y / x) as f32 };
    }
    if diffexp < -26 && xneg {
        return signed(PI);
    }
    if x.is_infinite() && y.is_infinite() {
        return signed(if xneg { THREE_PIBY4 } else { PIBY4 });
    }
    let (mut u, mut v) = (x.abs(), y.abs());
    let swap = u < v;
    if swap {
        std::mem::swap(&mut u, &mut v);
    }
    let vbyu = v / u;
    let mut q = if vbyu > 0.0625 {
        let index = (256.0 * vbyu + 0.5) as i32;
        let fi = f64::from(index);
        let r = (256.0 * v - fi * u) / (256.0 * u + fi * v);
        let s = r * r;
        f64::from_bits(ATAN_JBY256[index as usize - 16]) + r - r * s * 0.333_333_333_332_240_955_22
    } else if vbyu < 1.0e-4 {
        vbyu
    } else {
        let s = vbyu * vbyu;
        vbyu - vbyu
            * s
            * (0.333_333_333_333_331_705_00 - s * (0.199_999_999_993_932_234_05 - s * 0.142_857_135_618_071_690_30))
    };
    if swap {
        q = PIBY2 - q;
    }
    if xneg {
        q = PI - q;
    }
    signed(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(input, Roblox's result)` pairs from REE's recorded Roblox output, each where a correctly
    /// rounded result or the platform libm rounds the other way.
    #[test]
    fn matches_roblox_last_bits() {
        // cframe_order.txt `trig`: CFrame.Angles(0, A, 0)'s R00 and R02.
        for (a, sin_a, cos_a) in [
            (-0.651295364_f32, -0.606217146_f32, 0.795299172_f32),
            (0.48682332, 0.467820644, 0.883823454),
            (-2.33957767, -0.718758464, -0.695259869),
            (2.35872865, 0.70531261, -0.708896399),
            (-1.0096271, -0.846633434, 0.532176495),
            (0.753655374, 0.684308827, 0.729192317),
        ] {
            assert_eq!(sin(a).to_bits(), sin_a.to_bits(), "sin {a}");
            assert_eq!(cos(a).to_bits(), cos_a.to_bits(), "cos {a}");
        }
        // euler_lock.txt k8 / k18: ToEulerAnglesXYZ's asin of 1 - k 2^-24.
        assert_eq!(asin(1.0 - 8.0 * f32::EPSILON / 2.0), 1.56981969);
        assert_eq!(asin(1.0 - 18.0 * f32::EPSILON / 2.0), 1.56933141);
        // datatype_edges.txt `euler yxz-minus-pi/2`: ToEulerAngles(ZXY)'s X.
        assert_eq!(asin(-0.87758261), -1.07079649);
        // cframe_order.txt `many 79` and `many 131`: ToAxisAngle's angle.
        assert_eq!(acos(-0.581592262), 2.19148088);
        assert_eq!(acos(0.84314394), 0.567692518);
    }

    #[test]
    fn edges() {
        assert_eq!(atan2(0.0, -1.0), std::f32::consts::PI);
        assert!(atan2(-0.0, 1.0).is_sign_negative());
        assert_eq!(atan2(1.0, 0.0), std::f32::consts::FRAC_PI_2);
        assert_eq!(atan2(1.0, 1.0), std::f32::consts::FRAC_PI_4);
        assert_eq!(sin(0.0).to_bits(), 0);
        assert!(sin(-0.0).is_sign_negative());
        assert_eq!(cos(0.0), 1.0);
        assert_eq!(asin(1.0), std::f32::consts::FRAC_PI_2);
        assert_eq!(acos(-1.0), std::f32::consts::PI);
        assert!(asin(1.5).is_nan() && acos(f32::NAN).is_nan() && sin(f32::INFINITY).is_nan());
        // Large arguments stay within a float step of the exact value.
        assert!((sin(1.0e9) - (1.0e9f64).sin() as f32).abs() <= 1.2e-7);
    }
}
