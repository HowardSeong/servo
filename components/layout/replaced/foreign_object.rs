// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;
use crate::PropagatedBoxTreeData;
use crate::containing_block::ContainingBlockSize;
use crate::dom_traversal::{NodeAndStyleInfo, NonReplacedContents};
use crate::flow::{BlockFormattingContext, BlockFormattingContextKind};
use crate::fragment_tree::{BoxFragment, PhysicalBoxSides};
use crate::positioned::PositioningContext;
use euclid::default::Transform2D;
use style::values::computed::basic_shape::{BasicShape, ClipPath, InsetRect};
use style::values::computed::transform::{Matrix, TransformOperation};
use style::values::computed::url::ComputedUrl;
use style::values::generics::basic_shape::ShapeGeometryBox;
use style::values::generics::rect::Rect;
use style::values::generics::transform::GenericTransform;

#[derive(Clone, Debug, MallocSizeOf)]
struct RectClip {
    geometry: ServoArc<ComputedValues>,
    normalized: bool,
}

impl RectClip {
    fn collect(root: ServoLayoutNode<'_>) -> std::collections::HashMap<String, Self> {
        // Descendants of display:none may have no computed style.
        let primary = |node: ServoLayoutNode<'_>| {
            node.as_element()?
                .style_data()?
                .element_data
                .borrow()
                .styles
                .get_primary()
                .cloned()
        };
        let mut clips = std::collections::HashMap::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let Some(element) = node.as_element() else {
                continue;
            };
            match &**element.local_name() {
                "svg" | "defs" | "g" => stack.extend(node.flat_tree_children()),
                "clipPath" => {
                    let Some(id) = element.attribute_as_str(&web_atoms::ns!(), &"id".into()) else {
                        continue;
                    };
                    let mut children = node
                        .flat_tree_children()
                        .filter(|n| n.as_element().is_some());
                    let Some(child) = children.next() else {
                        continue;
                    };
                    if children.next().is_some()
                        || &**child.as_element().unwrap().local_name() != "rect"
                    {
                        continue;
                    }
                    let (Some(geometry), Some(path)) = (primary(child), primary(node)) else {
                        continue;
                    };
                    if !geometry.get_transform().0.is_empty() || !path.get_transform().0.is_empty()
                    {
                        continue;
                    }
                    let normalized = element
                        .attribute_as_str(&web_atoms::ns!(), &"clipPathUnits".into())
                        == Some("objectBoundingBox");
                    clips.insert(
                        id.to_owned(),
                        Self {
                            geometry,
                            normalized,
                        },
                    );
                },
                _ => {},
            }
        }
        clips
    }

    // Convert SVG coordinates to a CSS inset on the fragment only. Both
    // painting and hit testing then use the same transformed clip chain.
    fn resolve(&self, [x, y, width, height]: [f32; 4], [vw, vh]: [f32; 2]) -> ClipPath {
        use style::values::computed::{Length, LengthPercentage, Size};
        let (sx, sy, ox, oy, bx, by) = if self.normalized {
            (width, height, 0., 0., 1., 1.)
        } else {
            (1., 1., x, y, vw, vh)
        };
        let extent = |size: &Size, basis| match size {
            Size::LengthPercentage(value) => value.0.resolve(Length::new(basis)).px(),
            _ => 0.,
        };
        let rect = &self.geometry;
        let left = rect.get_x().resolve(Length::new(bx)).px() * sx - ox;
        let top = rect.get_y().resolve(Length::new(by)).px() * sy - oy;
        let w = extent(rect.get_width(), bx);
        let h = extent(rect.get_height(), by);
        let right = width - left - w * sx;
        let bottom = height - top - h * sy;
        use style::values::computed::NonNegativeLengthPercentageOrAuto as Radius;
        use style::values::generics::NonNegative;
        use style::values::generics::border::{BorderCornerRadius, BorderRadius};
        let radius = |value: &Radius, basis| match value {
            Radius::LengthPercentage(value) => Some(value.0.resolve(Length::new(basis)).px()),
            Radius::Auto => None,
        };
        let rx = radius(rect.get_rx(), bx);
        let ry = radius(rect.get_ry(), by);
        let px = |v| LengthPercentage::new_length(Length::new(v));
        let corner = BorderCornerRadius::new(
            NonNegative(px(rx.or(ry).unwrap_or(0.).min(w * 0.5) * sx)),
            NonNegative(px(ry.or(rx).unwrap_or(0.).min(h * 0.5) * sy)),
        );
        ClipPath::Shape(
            Box::new(BasicShape::Rect(InsetRect {
                rect: Rect(px(top), px(right), px(bottom), px(left)),
                round: BorderRadius::new(corner.clone(), corner.clone(), corner.clone(), corner),
            })),
            ShapeGeometryBox::ElementDependent,
        )
    }
}

#[derive(Debug, MallocSizeOf)]
pub(crate) struct ForeignObject {
    info: BaseFragmentInfo,
    style: ServoArc<ComputedValues>,
    flow: BlockFormattingContext,
    clip: Option<RectClip>,
    pub(super) mask: Option<VectorImage>,
    matrix: [f32; 6],
    #[ignore_malloc_size_of = "inline viewBox coordinates"]
    viewport: Option<[f32; 4]>,
    #[ignore_malloc_size_of = "plain SVG alignment flags"]
    aspect: svgtypes::AspectRatio,
}

impl ForeignObject {
    pub(super) fn collect(root: ServoLayoutNode<'_>, context: &LayoutContext) -> Vec<Self> {
        let Some(svg) = root.as_element() else {
            return Vec::new();
        };
        let viewport = svg
            .attribute_as_str(&web_atoms::ns!(), &"viewBox".into())
            .and_then(|value| value.parse::<svgtypes::ViewBox>().ok())
            .map(|v| [v.x as f32, v.y as f32, v.w as f32, v.h as f32]);
        let aspect = svg
            .attribute_as_str(&web_atoms::ns!(), &"preserveAspectRatio".into())
            .and_then(|value| value.parse::<svgtypes::AspectRatio>().ok())
            .unwrap_or_default();
        let mut objects = Vec::new();
        let clips = std::cell::LazyCell::new(|| RectClip::collect(root));
        // Preserve document order even when adjacent objects have different group depths.
        let mut stack = Vec::new();
        fn push_children<'dom>(
            parent: ServoLayoutNode<'dom>,
            matrix: Transform2D<f32>,
            stack: &mut Vec<(ServoLayoutNode<'dom>, Transform2D<f32>)>,
        ) {
            let first = stack.len();
            stack.extend(parent.flat_tree_children().map(|child| (child, matrix)));
            stack[first..].reverse();
        }
        push_children(root, Transform2D::<f32>::identity(), &mut stack);
        while let Some((node, inherited)) = stack.pop() {
            let Some(element) = node.as_element() else {
                continue;
            };
            let tag = &**element.local_name();
            if !matches!(tag, "g" | "a" | "foreignObject") {
                continue;
            }
            let style = node.style(&context.style_context);
            if style.get_display().is_none() {
                continue;
            }
            let matrix = style
                .get_transform()
                .to_transform_3d_matrix(None)
                .map(|(m, _)| Transform2D::new(m.m11, m.m12, m.m21, m.m22, m.m41, m.m42))
                .unwrap_or_default()
                .then(&inherited);
            if tag != "foreignObject" {
                push_children(node, matrix, &mut stack);
                continue;
            }
            let info = NodeAndStyleInfo::new(node, style.clone());
            let flow = BlockFormattingContext::construct(
                context,
                &info,
                NonReplacedContents::OfElement,
                PropagatedBoxTreeData::default(),
                false,
                BlockFormattingContextKind::new(&info),
            );
            let mut info = BaseFragmentInfo::from(&info);
            info.flags
                .insert(crate::fragment_tree::FragmentFlags::IS_SVG_FOREIGN_OBJECT);
            let clip = match &style.get_svg().clip_path {
                ClipPath::Url(ComputedUrl::Fragment(data)) => data
                    .0
                    .strip_prefix('#')
                    .and_then(|id| clips.get(id))
                    .cloned(),
                _ => None,
            };
            objects.push(Self {
                clip,
                mask: None,
                info,
                style,
                flow,
                viewport,
                aspect,
                matrix: matrix.to_array(),
            });
        }
        objects
    }

    fn view_transform(&self, width: f32, height: f32) -> Transform2D<f32> {
        use svgtypes::Align::*;
        let Some([x, y, w, h]) = self.viewport else {
            return Transform2D::identity();
        };
        let (sx, sy) = (width / w, height / h);
        let align = self.aspect.align;
        if align == None {
            return Transform2D::translation(-x, -y).then_scale(sx, sy);
        }
        let scale = if self.aspect.slice {
            sx.max(sy)
        } else {
            sx.min(sy)
        };
        let ax = match align {
            XMinYMin | XMinYMid | XMinYMax => 0.,
            XMaxYMin | XMaxYMid | XMaxYMax => 1.,
            _ => 0.5,
        };
        let ay = match align {
            XMinYMin | XMidYMin | XMaxYMin => 0.,
            XMinYMax | XMidYMax | XMaxYMax => 1.,
            _ => 0.5,
        };
        Transform2D::new(
            scale,
            0.,
            0.,
            scale,
            ax * (width - w * scale) - x * scale,
            ay * (height - h * scale) - y * scale,
        )
    }

    pub(super) fn layout(
        &self,
        context: &LayoutContext,
        size: PhysicalSize<Au>,
        svg_node: style::dom::OpaqueNode,
    ) -> Option<(Fragment, PhysicalRect<Au>)> {
        let (vw, vh) = (size.width.to_f32_px(), size.height.to_f32_px());
        let [_, _, w, h] = self.viewport.unwrap_or([0., 0., vw, vh]);
        let [x, y, width, height] = SVGElementData::foreign_object_rect(&self.style, w, h);
        if width <= 0. || height <= 0. || w <= 0. || h <= 0. {
            return None;
        }
        let [a, b, c, d, e, f] = self.matrix;
        let matrix = Transform2D::translation(x, y)
            .then(&Transform2D::new(a, b, c, d, e, f))
            .then(&self.view_transform(vw, vh));
        if !matrix.is_invertible() || !matrix.to_array().iter().all(|v| v.is_finite()) {
            return None;
        }
        let [a, b, c, d, tx, ty] = matrix.to_array();
        let mut style = (*self.style).clone();
        if let Some(clip) = &self.clip {
            style
                .mutate_svg()
                .set_clip_path(clip.resolve([x, y, width, height], [w, h]));
        }
        // SVG coordinates already include the local transform. Undo the CSS box's
        // origin adjustment so the display list applies the combined matrix once.
        if (a, b, c, d) != (1., 0., 0., 1.) || !style.get_transform().0.is_empty() {
            let origin = &style.get_box().transform_origin;
            let ox = origin
                .horizontal
                .to_used_value(Au::from_f32_px(width))
                .to_f32_px();
            let oy = origin
                .vertical
                .to_used_value(Au::from_f32_px(height))
                .to_f32_px();
            let e = (a - 1.) * ox + c * oy;
            let f = b * ox + (d - 1.) * oy;
            style.mutate_box().set_transform(GenericTransform(
                vec![TransformOperation::Matrix(Matrix { a, b, c, d, e, f })].into(),
            ));
        }
        let style = ServoArc::new(style);
        let size = PhysicalSize::new(Au::from_f32_px(width), Au::from_f32_px(height));
        let logical = LogicalVec2::from_physical_size(&size, style.writing_mode);
        let containing = ContainingBlock {
            style: &style,
            size: ContainingBlockSize::new(logical.inline, SizeConstraint::Definite(logical.block)),
        };
        let mut positioning = PositioningContext::default();
        let layout = self.flow.layout(
            context,
            &mut positioning,
            &containing,
            &LazySize::from(logical.block),
            None,
        );
        let mut fragment = BoxFragment::new(
            self.info,
            style,
            layout.fragments,
            size,
            PhysicalBoxSides::zero(),
            layout.specific_layout_info,
        );
        if let Some(mask) = &self.mask {
            let scale = context.style_context.device_pixel_ratio();
            let raster_size = Size2D::new(
                size.width.scale_by(scale.0).to_px(),
                size.height.scale_by(scale.0).to_px(),
            );
            fragment.ensure_rare_data().svg_mask = context
                .image_resolver
                .rasterize_vector_image(mask.id, raster_size, svg_node, mask.svg_id)
                .and_then(|image| image.id);
        }
        positioning.layout_collected_children(context, &mut fragment);
        Some((
            Fragment::Box(Arc::new(fragment)),
            PhysicalRect::new(
                PhysicalPoint::new(Au::from_f32_px(tx), Au::from_f32_px(ty)),
                size,
            ),
        ))
    }
}
