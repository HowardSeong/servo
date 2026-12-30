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
use style::values::computed::transform::{Matrix, TransformOperation};
use style::values::generics::transform::GenericTransform;

#[derive(Debug, MallocSizeOf)]
pub(crate) struct ForeignObject {
    info: BaseFragmentInfo,
    style: ServoArc<ComputedValues>,
    flow: BlockFormattingContext,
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
            info.flags.insert(crate::fragment_tree::FragmentFlags::IS_SVG_FOREIGN_OBJECT);
            objects.push(Self {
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
    ) -> Option<(Fragment, PhysicalRect<Au>)> {
        let (vw, vh) = (size.width.to_f32_px(), size.height.to_f32_px());
        let [_, _, w, h] = self.viewport.unwrap_or([0., 0., vw, vh]);
        // Resolve CSS geometry, including presentation attributes, in SVG user units.
        use style::values::computed::Size;
        let resolve = |length: &Size, basis| match length {
            Size::LengthPercentage(value) => value.0.to_used_value(basis).to_f32_px(),
            _ => 0.,
        };
        let horizontal = Au::from_f32_px(w);
        let vertical = Au::from_f32_px(h);
        let x = self.style.get_x().to_used_value(horizontal).to_f32_px();
        let y = self.style.get_y().to_used_value(vertical).to_f32_px();
        let width = resolve(self.style.get_width(), horizontal);
        let height = resolve(self.style.get_height(), vertical);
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
