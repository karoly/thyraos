//! Integer neural-network layers in plain Rust, with the arithmetic
//! the eIQ Neutron accelerator defines: the reference every accelerated
//! layer is checked against bit for bit, and on a core with no
//! accelerator the layer itself.
//!
//! The arithmetic follows chapter 20 of the MCX N reference manual
//! (Rev. 7): 8-bit inputs and weights, a 32-bit accumulator, a
//! per-channel rescale of `Round((accumulator * scale) >> shift)` with
//! a 10-bit scale and a 6-bit shift, then the activation. What the
//! manual leaves open is decided here and written down: the rescale
//! rounds to nearest with ties away from zero, and ReLU applies to the
//! rescaled value before the output zero point is added. Each is a bet
//! the accelerator settles, and the tests fence the choice made so a
//! change to it is deliberate.
//!
//! A zero-dependency leaf, host-tested: `cargo test -p thyra-nn`.

#![cfg_attr(not(test), no_std)]

/// The extent of an activation tensor. Storage is height-major, then
/// width, then channel: the element at `(y, x, c)` is at
/// `(y * w + x) * c_count + c`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub h: usize,
    pub w: usize,
    pub c: usize,
}

impl Shape {
    /// Elements in a tensor of this shape.
    pub const fn len(&self) -> usize {
        self.h * self.w * self.c
    }
}

/// Why a layer refused to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A kernel dimension or the stride is zero.
    EmptyKernel,
    /// The kernel, with padding, does not fit the input even once.
    KernelLargerThanInput,
    /// A slice is not the length the shape implies; the field names it.
    WrongLength(&'static str),
    /// A scale above 10 bits or a shift above 6 bits, which the
    /// accelerator cannot hold.
    RescaleOutOfRange,
}

/// The largest scale factor, 10 bits.
pub const SCALE_MAX: u16 = 1023;
/// The largest downshift, 6 bits.
pub const SHIFT_MAX: u8 = 63;

/// The per-channel rescale, the manual's `Round((acc * scale) >> shift)`
/// with the rounding decided as nearest, ties away from zero. The
/// product needs 41 bits, so it is taken in 64.
pub fn rescale(acc: i32, scale: u16, shift: u8) -> i32 {
    let product = acc as i64 * scale as i64;
    let rounded = if shift == 0 {
        product
    } else {
        let half = 1i64 << (shift - 1);
        if product >= 0 {
            (product + half) >> shift
        } else {
            -((-product + half) >> shift)
        }
    };
    rounded.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// A two-dimensional convolution over an 8-bit tensor, one output
/// channel per filter, with the accelerator's rescale and activation
/// fused behind it. A fully connected layer is the same thing over a
/// one by one input with a one by one kernel.
#[derive(Clone, Copy, Debug)]
pub struct Conv2d<'a> {
    pub input: Shape,
    /// Filters, and so output channels.
    pub out_channels: usize,
    /// Kernel height and width.
    pub kh: usize,
    pub kw: usize,
    /// Step between output pixels, the same both ways.
    pub stride: usize,
    /// Pixels of padding on every side; a padded pixel holds the input
    /// zero point, so it contributes nothing.
    pub pad: usize,
    /// Filter weights, filter-major, then kernel row, kernel column,
    /// input channel: `out_channels * kh * kw * input.c` values.
    pub weights: &'a [i8],
    /// One bias per filter, in accumulator units.
    pub bias: &'a [i32],
    /// One 10-bit scale per filter.
    pub scale: &'a [u16],
    /// One 6-bit downshift per filter.
    pub shift: &'a [u8],
    /// The input's zero point (asymmetric 8-bit input).
    pub in_zero: i32,
    /// The output's zero point, added after the activation.
    pub out_zero: i32,
    /// Clamp the rescaled value at zero before the zero point.
    pub relu: bool,
}

impl Conv2d<'_> {
    /// The output's extent for this input, kernel, stride and padding.
    pub fn out_shape(&self) -> Result<Shape, Error> {
        if self.kh == 0 || self.kw == 0 || self.stride == 0 {
            return Err(Error::EmptyKernel);
        }
        let padded_h = self.input.h + 2 * self.pad;
        let padded_w = self.input.w + 2 * self.pad;
        if padded_h < self.kh || padded_w < self.kw {
            return Err(Error::KernelLargerThanInput);
        }
        Ok(Shape {
            h: (padded_h - self.kh) / self.stride + 1,
            w: (padded_w - self.kw) / self.stride + 1,
            c: self.out_channels,
        })
    }

    /// Multiply-accumulates one run performs, padding included.
    pub fn macs(&self) -> Result<u64, Error> {
        let out = self.out_shape()?;
        Ok(out.len() as u64 * (self.kh * self.kw * self.input.c) as u64)
    }

    fn check(&self, input_len: usize, out_len: usize) -> Result<Shape, Error> {
        let out = self.out_shape()?;
        if input_len != self.input.len() {
            return Err(Error::WrongLength("input"));
        }
        if self.weights.len() != self.out_channels * self.kh * self.kw * self.input.c {
            return Err(Error::WrongLength("weights"));
        }
        if self.bias.len() != self.out_channels {
            return Err(Error::WrongLength("bias"));
        }
        if self.scale.len() != self.out_channels {
            return Err(Error::WrongLength("scale"));
        }
        if self.shift.len() != self.out_channels {
            return Err(Error::WrongLength("shift"));
        }
        if out_len != out.len() {
            return Err(Error::WrongLength("output"));
        }
        if self.scale.iter().any(|&s| s > SCALE_MAX) || self.shift.iter().any(|&s| s > SHIFT_MAX) {
            return Err(Error::RescaleOutOfRange);
        }
        Ok(out)
    }

    /// Run the layer: `input` holds `self.input`, `out` receives
    /// `self.out_shape()`.
    pub fn run(&self, input: &[i8], out: &mut [i8]) -> Result<Shape, Error> {
        let os = self.check(input.len(), out.len())?;
        let ic = self.input.c;
        let kernel = self.kh * self.kw * ic;
        for oy in 0..os.h {
            for ox in 0..os.w {
                for oc in 0..self.out_channels {
                    let filter = &self.weights[oc * kernel..(oc + 1) * kernel];
                    let mut acc = self.bias[oc];
                    for ky in 0..self.kh {
                        let iy = (oy * self.stride + ky) as isize - self.pad as isize;
                        if iy < 0 || iy as usize >= self.input.h {
                            continue;
                        }
                        for kx in 0..self.kw {
                            let ix = (ox * self.stride + kx) as isize - self.pad as isize;
                            if ix < 0 || ix as usize >= self.input.w {
                                continue;
                            }
                            let pixel = ((iy as usize) * self.input.w + ix as usize) * ic;
                            let taps = &filter[(ky * self.kw + kx) * ic..(ky * self.kw + kx + 1) * ic];
                            for (x, w) in input[pixel..pixel + ic].iter().zip(taps) {
                                acc += (*x as i32 - self.in_zero) * *w as i32;
                            }
                        }
                    }
                    let mut r = rescale(acc, self.scale[oc], self.shift[oc]);
                    if self.relu && r < 0 {
                        r = 0;
                    }
                    out[(oy * os.w + ox) * os.c + oc] = (r + self.out_zero).clamp(-128, 127) as i8;
                }
            }
        }
        Ok(os)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scale and shift that multiply by exactly one.
    const UNITY: (u16, u8) = (512, 9);

    fn one_filter<'a>(input: Shape, kh: usize, kw: usize, pad: usize, stride: usize, weights: &'a [i8], bias: &'a [i32]) -> Conv2d<'a> {
        static SCALE: [u16; 1] = [UNITY.0];
        static SHIFT: [u8; 1] = [UNITY.1];
        Conv2d {
            input,
            out_channels: 1,
            kh,
            kw,
            stride,
            pad,
            weights,
            bias,
            scale: &SCALE,
            shift: &SHIFT,
            in_zero: 0,
            out_zero: 0,
            relu: false,
        }
    }

    #[test]
    fn rescale_rounds_to_nearest_ties_away_from_zero() {
        assert_eq!(rescale(3, 512, 10), 2); // 1.5
        assert_eq!(rescale(-3, 512, 10), -2);
        assert_eq!(rescale(5, 512, 10), 3); // 2.5
        assert_eq!(rescale(1, 512, 10), 1); // 0.5
        assert_eq!(rescale(1, 256, 10), 0); // 0.25
        assert_eq!(rescale(-1, 256, 10), 0);
        assert_eq!(rescale(7, 1023, 0), 7161); // no shift, no rounding
        assert_eq!(rescale(i32::MAX, 1023, 0), i32::MAX); // clamps
        assert_eq!(rescale(i32::MIN, 1023, 0), i32::MIN);
    }

    #[test]
    fn a_unity_one_by_one_filter_passes_the_input_through() {
        let input = [1i8, -2, 3, -128, 127, 0];
        let mut out = [0i8; 6];
        let conv = one_filter(Shape { h: 2, w: 3, c: 1 }, 1, 1, 0, 1, &[1], &[0]);
        assert_eq!(conv.run(&input, &mut out), Ok(Shape { h: 2, w: 3, c: 1 }));
        assert_eq!(out, input);
    }

    #[test]
    fn a_three_by_three_box_filter_sums_the_neighbourhood_with_padding() {
        let input = [1i8, 2, 3, 4, 5, 6, 7, 8, 9];
        let mut out = [0i8; 9];
        let conv = one_filter(Shape { h: 3, w: 3, c: 1 }, 3, 3, 1, 1, &[1; 9], &[0]);
        conv.run(&input, &mut out).unwrap();
        assert_eq!(out, [12, 21, 16, 27, 45, 33, 24, 39, 28]);
    }

    #[test]
    fn stride_two_halves_the_output() {
        let input = [1i8; 16];
        let mut out = [0i8; 4];
        let conv = one_filter(Shape { h: 4, w: 4, c: 1 }, 2, 2, 0, 2, &[1; 4], &[0]);
        assert_eq!(conv.run(&input, &mut out), Ok(Shape { h: 2, w: 2, c: 1 }));
        assert_eq!(out, [4; 4]);
    }

    #[test]
    fn channels_accumulate_into_each_filter() {
        // Two input channels, two filters: the first sums them, the
        // second takes their difference.
        let input = [10i8, 3, 20, 5];
        let mut out = [0i8; 4];
        let conv = Conv2d {
            input: Shape { h: 1, w: 2, c: 2 },
            out_channels: 2,
            kh: 1,
            kw: 1,
            stride: 1,
            pad: 0,
            weights: &[1, 1, 1, -1],
            bias: &[0, 0],
            scale: &[UNITY.0; 2],
            shift: &[UNITY.1; 2],
            in_zero: 0,
            out_zero: 0,
            relu: false,
        };
        conv.run(&input, &mut out).unwrap();
        assert_eq!(out, [13, 7, 25, 15]);
    }

    #[test]
    fn zero_points_shift_the_input_and_the_output() {
        let input = [1i8, 1, 1, 1];
        let mut out = [0i8; 4];
        let mut conv = one_filter(Shape { h: 2, w: 2, c: 1 }, 1, 1, 0, 1, &[1], &[0]);
        conv.in_zero = 1;
        conv.out_zero = -5;
        conv.run(&input, &mut out).unwrap();
        assert_eq!(out, [-5; 4]);
    }

    #[test]
    fn the_output_saturates_at_eight_bits() {
        let input = [1i8, 1];
        let mut out = [0i8; 2];
        let mut conv = one_filter(Shape { h: 1, w: 2, c: 1 }, 1, 1, 0, 1, &[1], &[1000]);
        conv.run(&input, &mut out).unwrap();
        assert_eq!(out, [127, 127]);
        conv.bias = &[-1000];
        conv.run(&input, &mut out).unwrap();
        assert_eq!(out, [-128, -128]);
    }

    #[test]
    fn relu_clamps_before_the_output_zero_point() {
        let input = [-4i8, 4];
        let mut out = [0i8; 2];
        let mut conv = one_filter(Shape { h: 1, w: 2, c: 1 }, 1, 1, 0, 1, &[1], &[0]);
        conv.relu = true;
        conv.out_zero = 3;
        conv.run(&input, &mut out).unwrap();
        assert_eq!(out, [3, 7]);
    }

    #[test]
    fn the_bench_layer_counts_its_multiply_accumulates() {
        let conv = Conv2d {
            input: Shape { h: 16, w: 16, c: 8 },
            out_channels: 16,
            kh: 3,
            kw: 3,
            stride: 1,
            pad: 1,
            weights: &[],
            bias: &[],
            scale: &[],
            shift: &[],
            in_zero: 0,
            out_zero: 0,
            relu: false,
        };
        assert_eq!(conv.macs(), Ok(16 * 16 * 16 * 3 * 3 * 8));
    }

    #[test]
    fn a_wrong_length_is_named() {
        let mut out = [0i8; 4];
        let conv = one_filter(Shape { h: 2, w: 2, c: 1 }, 1, 1, 0, 1, &[1], &[0]);
        assert_eq!(conv.run(&[0; 3], &mut out), Err(Error::WrongLength("input")));
        assert_eq!(conv.run(&[0; 4], &mut out[..3]), Err(Error::WrongLength("output")));
        let mut conv = one_filter(Shape { h: 2, w: 2, c: 1 }, 1, 1, 0, 1, &[1, 1], &[0]);
        assert_eq!(conv.run(&[0; 4], &mut out), Err(Error::WrongLength("weights")));
        conv.weights = &[1];
        conv.scale = &[1024];
        assert_eq!(conv.run(&[0; 4], &mut out), Err(Error::RescaleOutOfRange));
        conv.scale = &[1];
        conv.shift = &[64];
        assert_eq!(conv.run(&[0; 4], &mut out), Err(Error::RescaleOutOfRange));
        conv.shift = &[0];
        conv.stride = 0;
        assert_eq!(conv.out_shape(), Err(Error::EmptyKernel));
        conv.stride = 1;
        conv.kh = 5;
        assert_eq!(conv.out_shape(), Err(Error::KernelLargerThanInput));
    }
}
