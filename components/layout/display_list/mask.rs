/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! CSS mask layers, <https://drafts.fxtf.org/css-masking-1/#positioned-masks>.
//!
//! WebRender can only clip with a single, non-repeating image, of which it uses the red
//! channel. All layers of a box are thus combined into one image that has the coverage of
//! the border box. The images are kept for as long as display lists use them.

use euclid::Point2D;
use net_traits::image_cache::{Image as CachedImage, ImageCache};
use paint_api::{CrossProcessPaintApi, SerializableImageData};
use pixels::{FilterQuality, PixelFormat, RasterImage, scale_rgba8_image};
use rustc_hash::FxHashMap;
use servo_base::generic_channel::GenericSharedMemory;
use servo_url::ServoUrl;
use style::properties::ComputedValues;
use style::values::computed::image::Image;
use style::values::computed::{MaskComposite, MaskMode};
use style::values::specified::background::{BackgroundClip as Clip, BackgroundOrigin as Origin};
use url::Position;
use webrender_api::units::{DeviceIntSize, LayoutPoint, LayoutRect};
use webrender_api::{
    BorderRadius, ColorF, ExtendMode, GradientStop, ImageDescriptor, ImageDescriptorFlags,
    ImageFormat, ImageKey,
};

use super::background::{TileLayout, TileStyle, get_cyclic, layout_tiles};
use super::conversions::ToWebRender;
use super::gradient::{self, GradientDescription};
use super::{BuilderForBoxFragment, DisplayListBuilder, offset_radii, rgba};
use crate::context::ResolvedImage;
use crate::replaced::NaturalSizes;

/// Larger masks are scaled up by WebRender.
const MAXIMUM_PIXELS: f32 = 4096.0 * 1024.0;
const MAXIMUM_DIMENSION: f32 = 8192.0;

/// The number of display lists for which an unused image is kept. The renderer might still
/// show the previous one while it prepares a new one.
const UNUSED_DISPLAY_LISTS: u32 = 3;

/// The mask images of a document.
pub(crate) struct MaskImages {
    paint_api: CrossProcessPaintApi,
    images: FxHashMap<Vec<u32>, UsedImage>,
    display_list_count: u32,
}

struct UsedImage {
    key: ImageKey,
    last_used: u32,
}

impl MaskImages {
    pub(crate) fn new(paint_api: CrossProcessPaintApi) -> Self {
        Self {
            paint_api,
            images: Default::default(),
            display_list_count: 0,
        }
    }

    fn get_or_create(&mut self, mask: &Mask, image_cache: &dyn ImageCache) -> Option<ImageKey> {
        let display_list_count = self.display_list_count;
        let description = mask.describe();
        if let Some(image) = self.images.get_mut(&description) {
            image.last_used = display_list_count;
            return Some(image.key);
        }

        let key = image_cache.get_image_key()?;
        let (size, coverage) = mask.rasterize();
        self.paint_api.add_image(
            key,
            ImageDescriptor {
                size,
                stride: None,
                format: ImageFormat::R8,
                offset: 0,
                flags: ImageDescriptorFlags::empty(),
            },
            SerializableImageData::Raw(GenericSharedMemory::from_vec(coverage)),
            false,
        );
        self.images.insert(
            description,
            UsedImage {
                key,
                last_used: display_list_count,
            },
        );
        Some(key)
    }

    /// To be called after sending a display list.
    pub(crate) fn remove_unused(&mut self) {
        let paint_api = &self.paint_api;
        let display_list_count = self.display_list_count;
        self.display_list_count = display_list_count.wrapping_add(1);
        self.images.retain(|_, image| {
            let keep = display_list_count.wrapping_sub(image.last_used) < UNUSED_DISPLAY_LISTS;
            if !keep {
                paint_api.delete_image(image.key);
            }
            keep
        });
    }

    pub(crate) fn remove_all(&mut self) {
        for (_, image) in self.images.drain() {
            self.paint_api.delete_image(image.key);
        }
    }
}

/// How to clip a box and its contents to its mask.
pub(super) struct MaskClip {
    pub image: ImageKey,
    pub rect: LayoutRect,
    /// The curved edge of the painting area of the mask.
    pub rounded_edge: Option<(LayoutRect, BorderRadius)>,
}

pub(super) enum BoxMask {
    None,
    /// Nothing is visible, for example because the image is still loading.
    Hidden,
    Clip(MaskClip),
}

/// Whether some layer is an image. References to `<mask>` elements are not supported, and
/// ignoring them is better than hiding the box.
pub(crate) fn has_supported_mask_layer(images: &[Image], document_url: &ServoUrl) -> bool {
    images.iter().any(|image| match image {
        Image::None => false,
        Image::Url(url) => url.url().is_none_or(|url| {
            url.fragment().is_none() ||
                url[..Position::AfterQuery] != document_url.as_url()[..Position::AfterQuery]
        }),
        _ => true,
    })
}

pub(super) fn build(
    fragment_builder: &BuilderForBoxFragment,
    builder: &DisplayListBuilder,
    style: &ComputedValues,
) -> BoxMask {
    let svg = style.get_svg();
    let images = &svg.mask_image.0;
    if !has_supported_mask_layer(images, &builder.image_resolver.document_url) {
        return BoxMask::None;
    }
    let border_rect = fragment_builder.border_rect;
    if border_rect.is_empty() {
        return BoxMask::Hidden;
    }

    let scale = builder.device_pixel_ratio.get();
    let node = fragment_builder.fragment.base.tag.map(|tag| tag.node);
    // Relative to the box, so that it can move without needing a new image.
    let relative = |rect: &LayoutRect| {
        let round = |value: f32| (value * 64.0).round() / 64.0;
        let rect = rect.translate(-border_rect.min.to_vector());
        LayoutRect::new(
            Point2D::new(round(rect.min.x), round(rect.min.y)),
            Point2D::new(round(rect.max.x), round(rect.max.y)),
        )
    };
    let clip_rect = |clip: &Clip| match clip {
        Clip::ContentBox => *fragment_builder.content_rect(),
        Clip::PaddingBox => *fragment_builder.padding_rect(),
        _ => border_rect,
    };

    let layers: Vec<_> = images
        .iter()
        .enumerate()
        .map(|(index, image)| {
            let painting_area = relative(&clip_rect(get_cyclic(&svg.mask_clip.0, index)));
            let positioning_area = relative(&match get_cyclic(&svg.mask_origin.0, index) {
                Origin::ContentBox => *fragment_builder.content_rect(),
                Origin::PaddingBox => *fragment_builder.padding_rect(),
                Origin::BorderBox => border_rect,
            });
            let tiles = |natural_sizes| {
                layout_tiles(
                    painting_area,
                    positioning_area,
                    natural_sizes,
                    TileStyle {
                        size: get_cyclic(&svg.mask_size.0, index),
                        repeat: get_cyclic(&svg.mask_repeat.0, index),
                        position_x: get_cyclic(&svg.mask_position_x.0, index),
                        position_y: get_cyclic(&svg.mask_position_y.0, index),
                    },
                )
            };
            let mut layer = Layer {
                source: Source::Empty,
                tiles: TileLayout::default(),
                painting_area,
                // The source of images is always their alpha channel, only `<mask>` elements
                // default to luminance.
                luminance: *get_cyclic(&svg.mask_mode.0, index) == MaskMode::Luminance,
                composite: *get_cyclic(&svg.mask_composite.0, index),
            };
            match builder.image_resolver.resolve_image(node, image) {
                Ok(ResolvedImage::Color(color)) => {
                    if let Some(tiles) = tiles(NaturalSizes::empty()) {
                        layer.tiles = tiles;
                        layer.source =
                            Source::Color(layer.coverage(rgba(style.resolve_color(color))));
                    }
                },
                Ok(ResolvedImage::Gradient(gradient)) => {
                    if let Some(tiles) = tiles(NaturalSizes::empty()) {
                        layer.source = Source::Gradient(gradient::describe(
                            style,
                            gradient,
                            tiles.tile_size,
                        ));
                        layer.tiles = tiles;
                    }
                },
                Ok(ResolvedImage::Image { image, size, .. }) => {
                    if let Some(tiles) =
                        tiles(
                            NaturalSizes::from_width_and_height(size.width, size.height)
                                .zoomed(style),
                        )
                    {
                        let size = (tiles.tile_size * scale).round().to_i32();
                        let size = DeviceIntSize::new(size.width.max(1), size.height.max(1));
                        let image = match image {
                            CachedImage::Raster(image) => Some((*image).clone()),
                            CachedImage::Vector(image) => node.and_then(|node| {
                                builder.image_resolver.rasterize_vector_image(
                                    image.id,
                                    size,
                                    node,
                                    image.svg_id,
                                )
                            }),
                        };
                        if let Some(image) = image &&
                            let Some(key) = image.id
                        {
                            layer.source = Source::Image { image, key, size };
                        }
                        layer.tiles = tiles;
                    }
                },
                // Images that are missing or cannot be shown count as transparent black.
                Err(_) => {},
            }
            layer
        })
        .collect();

    if layers
        .iter()
        .all(|layer| matches!(layer.source, Source::Empty))
    {
        return BoxMask::Hidden;
    }

    let size = relative(&border_rect).size() * scale;
    let shrink = (MAXIMUM_PIXELS / size.area()).sqrt().min(1.0);
    let dimension = |size: f32| (size * shrink).round().clamp(1.0, MAXIMUM_DIMENSION) as usize;
    let mask = Mask {
        layers,
        rect: relative(&border_rect),
        width: dimension(size.width),
        height: dimension(size.height),
    };
    let resolver = &builder.image_resolver;
    let Some(image) = resolver
        .mask_images
        .lock()
        .get_or_create(&mask, &*resolver.image_cache)
    else {
        return BoxMask::Hidden;
    };

    // The edges are only curved if this is the same for all layers.
    let clips = &svg.mask_clip.0;
    let clip = clips[0];
    let radii = fragment_builder.border_radius();
    let rounded_edge = (!radii.is_zero() && clips.iter().all(|other| *other == clip)).then(|| {
        let fragment = &fragment_builder.fragment;
        let radii = match clip {
            Clip::ContentBox => {
                offset_radii(radii, -(fragment.border() + fragment.padding()).to_webrender())
            },
            Clip::PaddingBox => offset_radii(radii, -fragment.border().to_webrender()),
            _ => radii,
        };
        (clip_rect(&clip), radii)
    });
    BoxMask::Clip(MaskClip {
        image,
        rect: border_rect,
        rounded_edge,
    })
}

struct Mask {
    /// The first layer is the topmost one.
    layers: Vec<Layer>,
    rect: LayoutRect,
    /// The size of the image, unless the mask is the same along a whole axis.
    width: usize,
    height: usize,
}

struct Layer {
    source: Source,
    tiles: TileLayout,
    painting_area: LayoutRect,
    luminance: bool,
    composite: MaskComposite,
}

enum Source {
    Empty,
    Color(f32),
    Gradient(GradientDescription),
    Image {
        image: RasterImage,
        key: ImageKey,
        /// The size of a tile in device pixels.
        size: DeviceIntSize,
    },
}

impl Layer {
    fn coverage(&self, color: ColorF) -> f32 {
        if self.luminance {
            luminance(color.r, color.g, color.b) * color.a
        } else {
            color.a
        }
    }
}

/// <https://drafts.fxtf.org/css-masking-1/#MaskValues>
fn luminance(r: f32, g: f32, b: f32) -> f32 {
    0.2125 * r + 0.7154 * g + 0.0721 * b
}

impl Mask {
    /// Everything the image depends on.
    fn describe(&self) -> Vec<u32> {
        let mut words = vec![self.width as u32, self.height as u32];
        let mut push = |values: &[f32]| words.extend(values.iter().map(|value| value.to_bits()));
        let rect = |rect: &LayoutRect| [rect.min.x, rect.min.y, rect.max.x, rect.max.y];
        push(&rect(&self.rect));
        for layer in &self.layers {
            let tiles = &layer.tiles;
            push(&rect(&layer.painting_area));
            push(&rect(&tiles.bounds));
            push(&tiles.tile_size.to_array());
            push(&tiles.tile_spacing.to_array());
            push(&[
                layer.luminance as u32 as f32,
                match layer.composite {
                    MaskComposite::Add => 0.0,
                    MaskComposite::Subtract => 1.0,
                    MaskComposite::Intersect => 2.0,
                    MaskComposite::Exclude => 3.0,
                },
            ]);
            match &layer.source {
                Source::Empty => push(&[0.0]),
                Source::Color(coverage) => push(&[1.0, *coverage]),
                Source::Gradient(gradient) => {
                    let (kind, geometry, stops, extend_mode) = match gradient {
                        GradientDescription::Linear {
                            start,
                            end,
                            stops,
                            extend_mode,
                        } => (2.0, [start.x, start.y, end.x, end.y], stops, extend_mode),
                        GradientDescription::Radial {
                            center,
                            radii,
                            stops,
                            extend_mode,
                        } => (
                            3.0,
                            [center.x, center.y, radii.width, radii.height],
                            stops,
                            extend_mode,
                        ),
                        GradientDescription::Conic {
                            center,
                            angle,
                            stops,
                            extend_mode,
                        } => (4.0, [center.x, center.y, *angle, 0.0], stops, extend_mode),
                    };
                    push(&[kind, stops.len() as f32]);
                    push(&[(*extend_mode == ExtendMode::Repeat) as u32 as f32]);
                    push(&geometry);
                    for stop in stops {
                        push(&[stop.offset, layer.coverage(stop.color)]);
                    }
                },
                Source::Image { key, size, .. } => {
                    push(&[5.0, size.width as f32, size.height as f32]);
                    push(&[f32::from_bits(key.0.0), f32::from_bits(key.1)]);
                },
            }
        }
        words
    }

    fn rasterize(&self) -> (DeviceIntSize, Vec<u8>) {
        let painters: Vec<_> = self
            .layers
            .iter()
            .map(|layer| LayerPainter::new(layer, self))
            .collect();
        // Fades usually need a single row or column.
        let width = match painters.iter().all(LayerPainter::is_uniform_horizontally) {
            true => 1,
            false => self.width,
        };
        let height = match painters.iter().all(LayerPainter::is_uniform_vertically) {
            true => 1,
            false => self.height,
        };

        let mut coverage = Vec::with_capacity(width * height);
        let mut row = vec![0.0; width];
        let mut source = vec![0.0; width];
        for y in 0..height {
            for (index, painter) in painters.iter().enumerate().rev() {
                painter.paint_row(y, &mut source);
                if index + 1 == painters.len() {
                    std::mem::swap(&mut row, &mut source);
                    continue;
                }
                let composite = self.layers[index].composite;
                for (below, source) in row.iter_mut().zip(&source) {
                    *below = match composite {
                        MaskComposite::Add => source + *below * (1.0 - source),
                        MaskComposite::Subtract => source * (1.0 - *below),
                        MaskComposite::Intersect => source * *below,
                        MaskComposite::Exclude => {
                            source * (1.0 - *below) + *below * (1.0 - source)
                        },
                    };
                }
            }
            coverage.extend(
                row.iter()
                    .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8),
            );
        }
        (DeviceIntSize::new(width as i32, height as i32), coverage)
    }
}

struct LayerPainter<'a> {
    source: PaintSource<'a>,
    /// For every column and row of the image, the position in the tile that is there.
    columns: Vec<Option<f32>>,
    rows: Vec<Option<f32>>,
}

enum PaintSource<'a> {
    Empty,
    Color(f32),
    Gradient(&'a GradientDescription, CoverageRamp),
    Image {
        width: usize,
        height: usize,
        coverage: Vec<u8>,
        /// The number of image pixels per layout unit.
        scale: (f32, f32),
    },
}

impl<'a> LayerPainter<'a> {
    fn new(layer: &'a Layer, mask: &Mask) -> Self {
        let tiles = &layer.tiles;
        let positions = |count: usize,
                         mask_range: (f32, f32),
                         painting_range: (f32, f32),
                         bounds: (f32, f32),
                         tile_size: f32,
                         tile_spacing: f32| {
            let step = (mask_range.1 - mask_range.0) / count as f32;
            (0..count)
                .map(|index| {
                    let position = mask_range.0 + (index as f32 + 0.5) * step;
                    if position < painting_range.0.max(bounds.0) ||
                        position >= painting_range.1.min(bounds.1)
                    {
                        return None;
                    }
                    let position = (position - bounds.0) % (tile_size + tile_spacing);
                    (position < tile_size).then_some(position)
                })
                .collect()
        };
        let (rect, area, bounds) = (&mask.rect, &layer.painting_area, &tiles.bounds);
        Self {
            columns: positions(
                mask.width,
                (rect.min.x, rect.max.x),
                (area.min.x, area.max.x),
                (bounds.min.x, bounds.max.x),
                tiles.tile_size.width,
                tiles.tile_spacing.width,
            ),
            rows: positions(
                mask.height,
                (rect.min.y, rect.max.y),
                (area.min.y, area.max.y),
                (bounds.min.y, bounds.max.y),
                tiles.tile_size.height,
                tiles.tile_spacing.height,
            ),
            source: match &layer.source {
                Source::Empty => PaintSource::Empty,
                Source::Color(coverage) => PaintSource::Color(*coverage),
                Source::Gradient(gradient) => {
                    let (GradientDescription::Linear {
                        stops, extend_mode, ..
                    } |
                    GradientDescription::Radial {
                        stops, extend_mode, ..
                    } |
                    GradientDescription::Conic {
                        stops, extend_mode, ..
                    }) = gradient;
                    PaintSource::Gradient(gradient, CoverageRamp::new(layer, stops, *extend_mode))
                },
                Source::Image { image, size, .. } => {
                    let (width, height, coverage) = image_coverage(image, *size, layer.luminance);
                    PaintSource::Image {
                        width,
                        height,
                        coverage,
                        scale: (
                            width as f32 / tiles.tile_size.width,
                            height as f32 / tiles.tile_size.height,
                        ),
                    }
                },
            },
        }
    }

    fn is_uniform_horizontally(&self) -> bool {
        self.columns.iter().all(Option::is_some) &&
            match &self.source {
                PaintSource::Color(_) => true,
                PaintSource::Gradient(GradientDescription::Linear { start, end, .. }, _) => {
                    (start.x - end.x).abs() < 0.01
                },
                _ => false,
            }
    }

    fn is_uniform_vertically(&self) -> bool {
        self.rows.iter().all(Option::is_some) &&
            match &self.source {
                PaintSource::Color(_) => true,
                PaintSource::Gradient(GradientDescription::Linear { start, end, .. }, _) => {
                    (start.y - end.y).abs() < 0.01
                },
                _ => false,
            }
    }

    fn paint_row(&self, y: usize, row: &mut [f32]) {
        let Some(y) = self.rows[y] else {
            row.fill(0.0);
            return;
        };
        let mut fill = |coverage: &dyn Fn(f32) -> f32| {
            for (value, x) in row.iter_mut().zip(&self.columns) {
                *value = x.map_or(0.0, coverage);
            }
        };
        match &self.source {
            PaintSource::Empty => fill(&|_| 0.0),
            PaintSource::Color(coverage) => fill(&|_| *coverage),
            PaintSource::Gradient(gradient, ramp) => match gradient {
                GradientDescription::Linear { start, end, .. } => {
                    let line = *end - *start;
                    let line = line / line.square_length().max(f32::MIN_POSITIVE);
                    fill(&|x| ramp.at((LayoutPoint::new(x, y) - *start).dot(line)))
                },
                GradientDescription::Radial { center, radii, .. } => fill(&|x| {
                    let radius = |distance: f32, radius: f32| distance / radius.max(1e-6);
                    ramp.at(radius(x - center.x, radii.width)
                        .hypot(radius(y - center.y, radii.height)))
                }),
                GradientDescription::Conic { center, angle, .. } => fill(&|x| {
                    let direction = (x - center.x).atan2(center.y - y);
                    ramp.at(((direction - angle) / std::f32::consts::TAU).rem_euclid(1.0))
                }),
            },
            PaintSource::Image {
                width,
                height,
                coverage,
                scale,
            } => {
                // Interpolate between the centers of the nearest pixels.
                let neighbors = |position: f32, count: usize| {
                    let position = (position - 0.5).clamp(0.0, (count - 1) as f32);
                    let first = position as usize;
                    (first, (first + 1).min(count - 1), position.fract())
                };
                let (top, bottom, y_weight) = neighbors(y * scale.1, *height);
                let (top, bottom) = (&coverage[top * width..], &coverage[bottom * width..]);
                fill(&|x| {
                    let (left, right, x_weight) = neighbors(x * scale.0, *width);
                    let mix = |a: f32, b: f32, weight: f32| a + (b - a) * weight;
                    let in_row = |row: &[u8]| mix(row[left] as f32, row[right] as f32, x_weight);
                    mix(in_row(top), in_row(bottom), y_weight) / 255.0
                })
            },
        }
    }
}

/// Return the size and the coverage of an image, which is not much larger than its tile.
fn image_coverage(
    image: &RasterImage,
    tile_size: DeviceIntSize,
    use_luminance: bool,
) -> (usize, usize, Vec<u8>) {
    let frame = image.first_frame();
    let (width, height) = (frame.width, frame.height);
    let channels = match image.format {
        PixelFormat::K8 => 1,
        PixelFormat::KA8 => 2,
        PixelFormat::RGB8 => 3,
        PixelFormat::RGBA8 | PixelFormat::BGRA8 => 4,
    };
    // The colors are already multiplied by the alpha channel.
    let coverage = frame.bytes.chunks_exact(channels).map(|pixel| {
        if !use_luminance {
            return match image.format {
                PixelFormat::K8 | PixelFormat::RGB8 => 255,
                PixelFormat::KA8 => pixel[1],
                PixelFormat::RGBA8 | PixelFormat::BGRA8 => pixel[3],
            };
        }
        let [r, g, b] = match image.format {
            PixelFormat::K8 | PixelFormat::KA8 => [pixel[0]; 3],
            PixelFormat::RGB8 | PixelFormat::RGBA8 => [pixel[0], pixel[1], pixel[2]],
            PixelFormat::BGRA8 => [pixel[2], pixel[1], pixel[0]],
        };
        luminance(r as f32, g as f32, b as f32).round() as u8
    });

    let new_width = width.min(tile_size.width as u32);
    let new_height = height.min(tile_size.height as u32);
    if (new_width, new_height) != (width, height) {
        let pixels: Vec<_> = coverage.clone().flat_map(|value| [value; 4]).collect();
        if let Some(pixels) = scale_rgba8_image(
            euclid::Size2D::new(width, height),
            &pixels,
            euclid::Size2D::new(new_width, new_height),
            FilterQuality::Low,
        ) {
            return (
                new_width as usize,
                new_height as usize,
                pixels.into_iter().step_by(4).collect(),
            );
        }
    }
    (width as usize, height as usize, coverage.collect())
}

/// The coverage along a gradient line.
struct CoverageRamp {
    stops: Vec<(f32, f32)>,
    repeats: bool,
}

impl CoverageRamp {
    fn new(layer: &Layer, stops: &[GradientStop], extend_mode: ExtendMode) -> Self {
        Self {
            stops: stops
                .iter()
                .map(|stop| (stop.offset, layer.coverage(stop.color)))
                .collect(),
            repeats: extend_mode == ExtendMode::Repeat,
        }
    }

    fn at(&self, mut offset: f32) -> f32 {
        let (Some(first), Some(last)) = (self.stops.first(), self.stops.last()) else {
            return 0.0;
        };
        if self.repeats && last.0 > first.0 {
            offset = first.0 + (offset - first.0).rem_euclid(last.0 - first.0);
        }
        // At a hard edge, the last stop that has this offset applies.
        let next = self.stops.partition_point(|stop| stop.0 <= offset);
        if next == 0 {
            return first.1;
        }
        let Some(end) = self.stops.get(next) else {
            return last.1;
        };
        let start = &self.stops[next - 1];
        start.1 + (end.1 - start.1) * (offset - start.0) / (end.0 - start.0)
    }
}
