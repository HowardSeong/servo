/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::io::Cursor;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;
use std::{cmp, fmt};

use image::codecs::{bmp, gif, ico, jpeg, png, webp};
use image::metadata::LoopCount;
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageResult, Limits};
use log::debug;

use crate::cur_decoder::RustIcoDecoder;
use crate::streamed_animation::{MAXIMUM_DECODED_ANIMATION_SIZE, StreamedAnimation};
use crate::{
    DecodedRasterImage, ImageCodec, ImageFrame, ImageMetadata, PixelFormat, Repeat,
    detect_image_format, rgba8_premultiply_inplace,
};

/// Image formats supported by Servo
#[derive(Debug)]
pub enum ImageFormat {
    Gif,
    Jpeg,
    Png,
    WebP,
    Bmp,
    Ico,
    Cur,
}

impl fmt::Display for ImageFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self)
    }
}

enum GenericImageDecoder<'a> {
    Apng(Box<png::ApngDecoder<Cursor<&'a [u8]>>>),
    Png(Box<png::PngDecoder<Cursor<&'a [u8]>>>),
    Gif(Box<gif::GifDecoder<Cursor<&'a [u8]>>>),
    Webp(Box<webp::WebPDecoder<Cursor<&'a [u8]>>>),
    Jpeg(Box<jpeg::JpegDecoder<Cursor<&'a [u8]>>>),
    Bmp(Box<bmp::BmpDecoder<Cursor<&'a [u8]>>>),
    Ico(Box<ico::IcoDecoder<Cursor<&'a [u8]>>>),
    Cur(Box<RustIcoDecoder>),
}

impl<'a> std::fmt::Debug for GenericImageDecoder<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Apng(_) => f.debug_tuple("Apng").finish(),
            Self::Png(_) => f.debug_tuple("Png").finish(),
            Self::Gif(_) => f.debug_tuple("Gif").finish(),
            Self::Webp(_) => f.debug_tuple("Webp").finish(),
            Self::Jpeg(_) => f.debug_tuple("Jpeg").finish(),
            Self::Bmp(_) => f.debug_tuple("Bmp").finish(),
            Self::Ico(_) => f.debug_tuple("Ico").finish(),
            Self::Cur(_) => f.debug_tuple("Cur").finish(),
        }
    }
}

impl<'a> GenericImageDecoder<'a> {
    fn is_animated(&self) -> bool {
        match &self {
            GenericImageDecoder::Apng(_) | GenericImageDecoder::Gif(_) => true,
            GenericImageDecoder::Webp(decoder) => decoder.has_animation(),
            GenericImageDecoder::Png(_) |
            GenericImageDecoder::Jpeg(_) |
            GenericImageDecoder::Bmp(_) |
            GenericImageDecoder::Cur(_) |
            GenericImageDecoder::Ico(_) => false,
        }
    }
}

/// Notice that we implement methods that are implemented by default. However, these methods are necessary as the default implementation
/// will return not correct defaults.
impl<'a> image::ImageDecoder for GenericImageDecoder<'a> {
    fn dimensions(&self) -> (u32, u32) {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.dimensions(),
            GenericImageDecoder::Gif(d) => d.dimensions(),
            GenericImageDecoder::Webp(d) => d.dimensions(),
            GenericImageDecoder::Jpeg(d) => d.dimensions(),
            GenericImageDecoder::Bmp(d) => d.dimensions(),
            GenericImageDecoder::Ico(d) => d.dimensions(),
            GenericImageDecoder::Cur(d) => d.dimensions(),
        }
    }

    fn color_type(&self) -> image::ColorType {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.color_type(),
            GenericImageDecoder::Gif(d) => d.color_type(),
            GenericImageDecoder::Webp(d) => d.color_type(),
            GenericImageDecoder::Jpeg(d) => d.color_type(),
            GenericImageDecoder::Bmp(d) => d.color_type(),
            GenericImageDecoder::Ico(d) => d.color_type(),
            GenericImageDecoder::Cur(d) => d.color_type(),
        }
    }

    fn read_image(self, buf: &mut [u8]) -> ImageResult<()>
    where
        Self: Sized,
    {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.read_image(buf),
            GenericImageDecoder::Gif(d) => d.read_image(buf),
            GenericImageDecoder::Webp(d) => d.read_image(buf),
            GenericImageDecoder::Jpeg(d) => d.read_image(buf),
            GenericImageDecoder::Bmp(d) => d.read_image(buf),
            GenericImageDecoder::Ico(d) => d.read_image(buf),
            GenericImageDecoder::Cur(d) => d.read_image(buf),
        }
    }

    fn read_image_boxed(self: Box<Self>, buf: &mut [u8]) -> ImageResult<()> {
        match *self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Gif(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Webp(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Jpeg(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Bmp(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Ico(d) => d.read_image_boxed(buf),
            GenericImageDecoder::Cur(d) => d.read_image_boxed(buf),
        }
    }

    fn icc_profile(&mut self) -> ImageResult<Option<Vec<u8>>> {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.icc_profile(),
            GenericImageDecoder::Gif(d) => d.icc_profile(),
            GenericImageDecoder::Webp(d) => d.icc_profile(),
            GenericImageDecoder::Jpeg(d) => d.icc_profile(),
            GenericImageDecoder::Bmp(d) => d.icc_profile(),
            GenericImageDecoder::Ico(d) => d.icc_profile(),
            GenericImageDecoder::Cur(d) => d.icc_profile(),
        }
    }

    fn exif_metadata(&mut self) -> ImageResult<Option<Vec<u8>>> {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.exif_metadata(),
            GenericImageDecoder::Gif(d) => d.exif_metadata(),
            GenericImageDecoder::Webp(d) => d.exif_metadata(),
            GenericImageDecoder::Jpeg(d) => d.exif_metadata(),
            GenericImageDecoder::Bmp(d) => d.exif_metadata(),
            GenericImageDecoder::Ico(d) => d.exif_metadata(),
            GenericImageDecoder::Cur(d) => d.exif_metadata(),
        }
    }

    fn xmp_metadata(&mut self) -> ImageResult<Option<Vec<u8>>> {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.xmp_metadata(),
            GenericImageDecoder::Gif(d) => d.xmp_metadata(),
            GenericImageDecoder::Webp(d) => d.xmp_metadata(),
            GenericImageDecoder::Jpeg(d) => d.xmp_metadata(),
            GenericImageDecoder::Bmp(d) => d.xmp_metadata(),
            GenericImageDecoder::Ico(d) => d.xmp_metadata(),
            GenericImageDecoder::Cur(d) => d.xmp_metadata(),
        }
    }

    fn iptc_metadata(&mut self) -> ImageResult<Option<Vec<u8>>> {
        match self {
            GenericImageDecoder::Apng(_) => {
                unreachable!("Animated image should never go into non-animated values")
            },
            GenericImageDecoder::Png(d) => d.iptc_metadata(),
            GenericImageDecoder::Gif(d) => d.iptc_metadata(),
            GenericImageDecoder::Webp(d) => d.iptc_metadata(),
            GenericImageDecoder::Jpeg(d) => d.iptc_metadata(),
            GenericImageDecoder::Bmp(d) => d.iptc_metadata(),
            GenericImageDecoder::Ico(d) => d.iptc_metadata(),
            GenericImageDecoder::Cur(d) => d.iptc_metadata(),
        }
    }
}

/// See documentation on impl `image::ImageDecoder`
impl<'a> AnimationDecoder<'a> for GenericImageDecoder<'a> {
    fn into_frames(self) -> image::Frames<'a> {
        match self {
            GenericImageDecoder::Apng(decoder) => decoder.into_frames(),
            GenericImageDecoder::Gif(decoder) => decoder.into_frames(),
            GenericImageDecoder::Webp(decoder) => decoder.into_frames(),
            _ => unreachable!("Should never decode these images with animated decoder"),
        }
    }

    fn loop_count(&self) -> LoopCount {
        match self {
            GenericImageDecoder::Apng(decoder) => decoder.loop_count(),
            GenericImageDecoder::Gif(decoder) => decoder.loop_count(),
            GenericImageDecoder::Webp(decoder) => decoder.loop_count(),
            _ => unreachable!("Should never decode these images with animated decoder"),
        }
    }
}

fn decode_static_image(mut image_decoder: impl ImageDecoder) -> Option<DecodedRasterImage> {
    let orientation = image_decoder.orientation();

    let Ok(mut dynamic_image) = DynamicImage::from_decoder(image_decoder) else {
        debug!("Image decoding error");
        return None;
    };

    if let Ok(orientation) = orientation {
        dynamic_image.apply_orientation(orientation);
    }

    // Without an alpha channel every pixel is opaque, so premultiplying would change nothing.
    let has_alpha = dynamic_image.color().has_alpha();
    let mut rgba = dynamic_image.into_rgba8();

    // Store pre-multiplied data as that prevents having to do conversions of the data at later
    // times. This does cause an issue with some canvas APIs. See:
    // https://github.com/servo/servo/issues/40257
    let is_opaque = !has_alpha || rgba8_premultiply_inplace(&mut rgba);

    let frame = ImageFrame {
        delay: None,
        byte_range: 0..rgba.len(),
        width: rgba.width(),
        height: rgba.height(),
    };
    Some(DecodedRasterImage {
        metadata: ImageMetadata {
            width: rgba.width(),
            height: rgba.height(),
        },
        format: PixelFormat::RGBA8,
        frames: vec![frame],
        bytes: rgba.into_vec(),
        is_opaque,
        loop_count: None,
        streamed_animation: None,
    })
}

/// Whether this is a GIF without a loop count, which is played a single time. The decoder reports
/// such an image as repeating forever.
fn plays_once(encoded: &[u8]) -> bool {
    const LOOP_EXTENSIONS: [&[u8]; 2] = [b"\x21\xff\x0bNETSCAPE2.0", b"\x21\xff\x0bANIMEXTS1.0"];
    matches!(detect_image_format(encoded), Ok(ImageFormat::Gif)) &&
        !encoded
            .windows(LOOP_EXTENSIONS[0].len())
            .any(|bytes| LOOP_EXTENSIONS.contains(&bytes))
}

/// The frames of an animated image that own its encoded data.
pub(crate) fn owned_animation_frames(encoded: Arc<[u8]>) -> Option<image::Frames<'static>> {
    let format = detect_image_format(&encoded).ok()?;
    let reader = Cursor::new(encoded);
    Some(match format {
        ImageFormat::Png => png::PngDecoder::with_limits(reader, Limits::default())
            .ok()?
            .apng()
            .ok()?
            .into_frames(),
        ImageFormat::Gif => gif::GifDecoder::new(reader).ok()?.into_frames(),
        ImageFormat::WebP => webp::WebPDecoder::new(reader).ok()?.into_frames(),
        _ => return None,
    })
}

fn decode_animated_image<'a, T>(
    animated_image_decoder: T,
    encoded: &[u8],
) -> Option<DecodedRasterImage>
where
    T: AnimationDecoder<'a>,
{
    let mut width = 0;
    let mut height = 0;

    // This uses `map_while`, because the first non-decodable frame seems to
    // send the frame iterator into an infinite loop. See
    // <https://github.com/image-rs/image/issues/2442>.
    let mut frame_data = vec![];
    let mut total_number_of_bytes = 0;
    let mut is_opaque = true;
    let loop_count = match animated_image_decoder.loop_count() {
        LoopCount::Finite(repeat_time) => Repeat::Finite(repeat_time),
        LoopCount::Infinite if plays_once(encoded) => Repeat::Finite(NonZeroU32::MIN),
        LoopCount::Infinite => Repeat::Infinite,
    };
    let mut frames: Vec<ImageFrame> = animated_image_decoder
        .into_frames()
        .map_while(|decoded_frame| {
            let mut animated_frame = match decoded_frame {
                Ok(decoded_frame) => decoded_frame,
                Err(error) => {
                    debug!("decode Animated frame error: {error}");
                    return None;
                },
            };

            // Store pre-multiplied data as that prevents having to do conversions of the data at later
            // times. This does cause an issue with some canvas APIs. See:
            // https://github.com/servo/servo/issues/40257
            is_opaque = rgba8_premultiply_inplace(animated_frame.buffer_mut()) && is_opaque;

            let frame_start = total_number_of_bytes;
            total_number_of_bytes += animated_frame.buffer().len();

            // The image size should be at least as large as the largest frame.
            let frame_width = animated_frame.buffer().width();
            let frame_height = animated_frame.buffer().height();
            width = cmp::max(width, frame_width);
            height = cmp::max(height, frame_height);

            let frame = ImageFrame {
                byte_range: frame_start..total_number_of_bytes,
                delay: Some(Duration::from(animated_frame.delay())),
                width: frame_width,
                height: frame_height,
            };

            // Large animations are decoded again during playback. Going through all of the frames
            // here still tells how many of them are valid, how long they last and their opacity.
            if total_number_of_bytes > MAXIMUM_DECODED_ANIMATION_SIZE {
                frame_data.truncate(1);
            }
            if frame_data.is_empty() || total_number_of_bytes <= MAXIMUM_DECODED_ANIMATION_SIZE {
                frame_data.push(animated_frame);
            }

            Some(frame)
        })
        .collect();

    if frames.is_empty() {
        debug!("Animated Image decoding error");
        return None;
    }

    let mut streamed_animation = None;
    if frame_data.len() < frames.len() {
        let first_range = frames[0].byte_range.clone();
        total_number_of_bytes = first_range.len();
        streamed_animation = Some(Arc::new(StreamedAnimation::new(
            encoded,
            frames.len(),
            total_number_of_bytes,
        )));
        for frame in &mut frames {
            frame.byte_range = first_range.clone();
        }
    }

    // Coalesce the frame data into one single shared memory region.
    let mut bytes = Vec::with_capacity(total_number_of_bytes);
    for frame in frame_data {
        bytes.extend_from_slice(frame.buffer());
    }

    Some(DecodedRasterImage {
        metadata: ImageMetadata { width, height },
        frames,
        format: PixelFormat::RGBA8,
        bytes,
        is_opaque,
        loop_count: Some(loop_count),
        streamed_animation,
    })
}

/// Images without any color table are often used as placeholders. Like in other browsers all of
/// their colors are black, but the decoder only accepts them with a table.
fn decode_gif_without_color_table(buffer: &[u8]) -> Option<DecodedRasterImage> {
    const HEADER_SIZE: usize = 13;
    const FLAGS_OFFSET: usize = 10;
    const HAS_COLOR_TABLE: u8 = 0x80;
    const LARGEST_TABLE: u8 = 0x07;

    let (header, rest) = buffer.split_at_checked(HEADER_SIZE)?;
    if header[FLAGS_OFFSET] & HAS_COLOR_TABLE != 0 {
        return None;
    }
    let mut with_table = header.to_vec();
    with_table[FLAGS_OFFSET] |= HAS_COLOR_TABLE | LARGEST_TABLE;
    with_table.resize(HEADER_SIZE + 3 * 256, 0);
    with_table.extend_from_slice(rest);

    let decoder = gif::GifDecoder::new(Cursor::new(&with_table[..])).ok()?;
    decode_animated_image(decoder, &with_table)
}

/// An image that ends without any valid frame is a transparent one in other browsers. Some of the
/// smallest placeholders are such images.
fn empty_gif(buffer: &[u8]) -> Option<DecodedRasterImage> {
    const TRAILER: u8 = 0x3b;
    const SIZE_WITH_IMAGE_DESCRIPTOR: usize = 23;
    const MAXIMUM_SIZE: u32 = 64;

    let size = buffer.get(6..10)?;
    let width = u32::from(u16::from_le_bytes([size[0], size[1]]));
    let height = u32::from(u16::from_le_bytes([size[2], size[3]]));
    let is_placeholder = (1..=MAXIMUM_SIZE).contains(&width) &&
        (1..=MAXIMUM_SIZE).contains(&height) &&
        (buffer.last() == Some(&TRAILER) || (SIZE_WITH_IMAGE_DESCRIPTOR..32).contains(&buffer.len()));
    if !is_placeholder {
        return None;
    }
    let bytes = vec![0; (width * height * 4) as usize];
    Some(DecodedRasterImage {
        metadata: ImageMetadata { width, height },
        frames: vec![ImageFrame {
            delay: None,
            byte_range: 0..bytes.len(),
            width,
            height,
        }],
        format: PixelFormat::RGBA8,
        bytes,
        is_opaque: false,
        loop_count: None,
        streamed_animation: None,
    })
}

#[derive(Default)]
pub struct DefaultImageCodec;

impl DefaultImageCodec {
    fn make_decoder<'a>(
        format: ImageFormat,
        buffer: &'a [u8],
    ) -> ImageResult<GenericImageDecoder<'a>> {
        let reader = Cursor::new(buffer);
        let decoder = match format {
            ImageFormat::Png => {
                let limits = Limits::default();
                let png_decoder = png::PngDecoder::with_limits(reader, limits)?;
                if png_decoder.is_apng().unwrap_or_default() {
                    let decoder = png_decoder.apng()?;
                    GenericImageDecoder::Apng(Box::new(decoder))
                } else {
                    GenericImageDecoder::Png(Box::new(png_decoder))
                }
            },
            ImageFormat::Gif => GenericImageDecoder::Gif(Box::new(gif::GifDecoder::new(reader)?)),
            ImageFormat::WebP => {
                GenericImageDecoder::Webp(Box::new(webp::WebPDecoder::new(reader)?))
            },
            ImageFormat::Jpeg => {
                GenericImageDecoder::Jpeg(Box::new(jpeg::JpegDecoder::new(reader)?))
            },
            ImageFormat::Bmp => GenericImageDecoder::Bmp(Box::new(bmp::BmpDecoder::new(reader)?)),
            ImageFormat::Ico => GenericImageDecoder::Ico(Box::new(ico::IcoDecoder::new(reader)?)),
            ImageFormat::Cur => GenericImageDecoder::Cur(Box::new(RustIcoDecoder::new(reader)?)),
        };
        Ok(decoder)
    }
}

impl ImageCodec for DefaultImageCodec {
    fn decode_image(&self, buffer: &[u8]) -> Option<DecodedRasterImage> {
        let image_fmt_result = detect_image_format(buffer);
        match image_fmt_result {
            Err(msg) => {
                debug!("{}", msg);
                None
            },
            Ok(format) => {
                let is_gif = matches!(format, ImageFormat::Gif);
                let Ok(image_decoder) = Self::make_decoder(format, buffer) else {
                    return is_gif.then(|| empty_gif(buffer)).flatten();
                };

                if image_decoder.is_animated() {
                    decode_animated_image(image_decoder, buffer).or_else(|| {
                        is_gif
                            .then(|| {
                                decode_gif_without_color_table(buffer).or_else(|| empty_gif(buffer))
                            })
                            .flatten()
                    })
                } else {
                    decode_static_image(image_decoder)
                }
            },
        }
    }
}
