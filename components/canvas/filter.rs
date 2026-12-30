/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use servo_canvas_traits::canvas::{CanvasFilter, ShadowOptions};

// The Filter Effects approximation uses three boxes. For even widths, shift
// the first two boxes in opposite directions and use an odd final width.
// Keep the intermediate sums to avoid rounding or clipping the blur halo.
fn blur(data: &mut [u8], width: usize, sigma: f32) {
    if sigma <= 0. || data.is_empty() {
        return;
    }
    let height = data.len() / 4 / width;
    let diameter = (sigma * 3. * (2. * std::f32::consts::PI).sqrt() / 4.).round() as usize;
    if diameter <= 1 {
        gaussian(data, width, height, sigma);
        return;
    }
    // The peak weight of the convolution cannot exceed 1 / diameter per axis.
    if diameter as f64 > (510. * (width * height) as f64).sqrt() {
        data.fill(0);
        return;
    }
    let last = diameter | 1;
    let padding = (2 * diameter + last - 3) / 2;
    let divisor = (diameter as u64).pow(2) * last as u64;
    let mut line = vec![[0_u64; 4]; width.max(height) + 2 * padding];
    for (count, length, stride, step) in [(height, width, width, 1), (width, height, 1, width)] {
        for index in 0..count {
            let offset = |i| 4 * (index * stride + i * step);
            let mut n = length + 2 * padding;
            line[..n].fill([0; 4]);
            for i in 0..length {
                for c in 0..4 {
                    line[i + padding][c] = data[offset(i) + c] as u64;
                }
            }
            for window in [diameter, diameter, last] {
                let mut sum = [0u64; 4];
                for pixel in &line[..window - 1] {
                    for c in 0..4 {
                        sum[c] += pixel[c];
                    }
                }
                n -= window - 1;
                for i in 0..n {
                    for c in 0..4 {
                        sum[c] += line[i + window - 1][c];
                        let old = line[i][c];
                        line[i][c] = sum[c];
                        sum[c] -= old;
                    }
                }
            }
            for i in 0..length {
                for c in 0..4 {
                    data[offset(i) + c] = ((line[i][c] + divisor / 2) / divisor) as u8;
                }
            }
        }
    }
}

// Subpixel radii need a sampled Gaussian instead of an integer box width.
fn gaussian(data: &mut [u8], width: usize, height: usize, sigma: f32) {
    let radius = (3. * sigma).ceil() as usize;
    let weights: Vec<_> = (0..=radius)
        .map(|i| (-0.5 * (i as f32 / sigma).powi(2)).exp())
        .collect();
    let scale = 2. * weights.iter().sum::<f32>() - 1.;
    let mut line = vec![[0u8; 4]; width.max(height)];
    for (count, length, stride, step) in [(height, width, width, 1), (width, height, 1, width)] {
        for index in 0..count {
            let offset = |i| 4 * (index * stride + i * step);
            for i in 0..length {
                line[i].copy_from_slice(&data[offset(i)..offset(i) + 4]);
            }
            for i in 0..length {
                for c in 0..4 {
                    let sum: f32 = (i.saturating_sub(radius)..=(i + radius).min(length - 1))
                        .map(|j| line[j][c] as f32 * weights[i.abs_diff(j)])
                        .sum();
                    data[offset(i) + c] = (sum / scale).round() as u8;
                }
            }
        }
    }
}

fn shadow(data: &mut [u8], width: usize, x: f32, y: f32, sigma: f32, color: [f32; 4]) {
    if data.is_empty() {
        return;
    }
    let mut source = data.to_owned();
    blur(&mut source, width, sigma);
    let height = data.len() / 4 / width;
    if x.abs() >= width as f32 || y.abs() >= height as f32 {
        return;
    }
    for (index, pixel) in data.chunks_exact_mut(4).enumerate() {
        let sx = (index % width) as isize - x.round() as isize;
        let sy = (index / width) as isize - y.round() as isize;
        if sx < 0 || sy < 0 || sx as usize >= width || sy as usize >= height {
            continue;
        }
        let alpha = source[4 * (sy as usize * width + sx as usize) + 3] as f32
            * color[3]
            * (1. - pixel[3] as f32 / 255.);
        for c in 0..3 {
            pixel[c] = (pixel[c] as f32 + alpha * color[c]).round() as u8;
        }
        pixel[3] = (pixel[3] as f32 + alpha).round() as u8;
    }
}

// Component transfer uses a byte lookup table in unpremultiplied sRGB.
// Quantize before multiplying by the new alpha, including for opacity.
fn transfer(data: &mut [u8], alpha_only: bool, transform: impl Fn(f32) -> f32) {
    let table: [u8; 256] = std::array::from_fn(|i| transform(i as f32) as u8);
    for pixel in data.chunks_exact_mut(4) {
        let alpha = pixel[3] as u32;
        if alpha == 0 {
            continue;
        }
        if alpha_only {
            pixel[3] = table[alpha as usize];
        }
        let new_alpha = pixel[3] as u32;
        for byte in &mut pixel[..3] {
            let channel = (*byte as u32 * 255 + alpha / 2) / alpha;
            let value = if alpha_only {
                channel
            } else {
                table[channel.min(255) as usize] as u32
            };
            *byte = ((value * new_alpha + 127) / 255) as u8;
        }
    }
}

pub(super) fn apply(data: &mut [u8], width: usize, filters: &[CanvasFilter]) {
    use CanvasFilter::*;
    for &filter in filters {
        match filter {
            Brightness(v) => {
                transfer(data, false, |n| n * v);
                continue;
            },
            Contrast(v) => {
                transfer(data, false, |n| (n - 127.5) * v + 127.5);
                continue;
            },
            Invert(v) => {
                transfer(data, false, |n| n + (255. - 2. * n) * v);
                continue;
            },
            Opacity(v) => {
                transfer(data, true, |n| n * v);
                continue;
            },
            Blur(sigma) => {
                blur(data, width, sigma);
                continue;
            },
            DropShadow { x, y, blur, color } => {
                shadow(data, width, x, y, blur, color);
                continue;
            },
            _ => {},
        }
        let (sin, cos) = if let HueRotate(angle) = filter {
            angle.sin_cos()
        } else {
            (0., 1.)
        };
        for pixel in data.chunks_exact_mut(4) {
            let alpha = pixel[3] as f32;
            if alpha == 0. {
                continue;
            }
            // Operate in premultiplied sRGB. Scale affine offsets by alpha.
            let [r, g, b] = [pixel[0] as f32, pixel[1] as f32, pixel[2] as f32];
            let rgb = [r, g, b];
            let result = match filter {
                Grayscale(v) => {
                    let gray = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    rgb.map(|n| n + v * (gray - n))
                },
                Saturate(v) => {
                    let gray = 0.213 * r + 0.715 * g + 0.072 * b;
                    rgb.map(|n| gray + v * (n - gray))
                },
                Sepia(v) => {
                    let tint = [
                        0.393 * r + 0.769 * g + 0.189 * b,
                        0.349 * r + 0.686 * g + 0.168 * b,
                        0.272 * r + 0.534 * g + 0.131 * b,
                    ];
                    std::array::from_fn(|i| rgb[i] + v * (tint[i] - rgb[i]))
                },
                HueRotate(_) => {
                    let gray = 0.213 * r + 0.715 * g + 0.072 * b;
                    let rotated = [b - gray, 0.143 * r + 0.140 * g - 0.283 * b, gray - r];
                    std::array::from_fn(|i| gray + cos * (rgb[i] - gray) + sin * rotated[i])
                },
                _ => unreachable!(),
            };
            for i in 0..3 {
                pixel[i] = result[i].clamp(0., alpha).round() as u8;
            }
        }
    }
}

pub(super) fn tint_shadow(data: &mut [u8], width: usize, options: &ShadowOptions) {
    blur(data, width, (options.blur * 0.5) as f32);
    let color = options.color.into_srgb_legacy();
    let channels = [color.components.0, color.components.1, color.components.2];
    for pixel in data.chunks_exact_mut(4) {
        let alpha = pixel[3] as f32 * color.alpha;
        for i in 0..3 {
            pixel[i] = (channels[i] * alpha).round() as u8;
        }
        pixel[3] = alpha.round() as u8;
    }
}
