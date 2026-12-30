/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Allow one background to change without sending unchanged drawing commands
//! through scene building. The binding is always live while its scene is
//! installed, even after a hidden view releases its comparison buffers.
use webrender_api::{BuiltDisplayList, DisplayListPayload};

pub(crate) struct BackgroundScene {
    data: DisplayListPayload,
    clips: usize,
    nodes: usize,
}

impl BackgroundScene {
    pub fn prepare(
        previous: &mut Option<Box<Self>>,
        list: BuiltDisplayList,
    ) -> Option<BuiltDisplayList> {
        let old = previous.take();
        let clips = list.total_clip_nodes();
        let nodes = list.total_spatial_nodes();
        let (data, descriptor) = list.into_data();
        if (16_384..=1_048_576).contains(&(data.items_data.len() + data.spatial_tree.len())) {
            if let Some(scene) = old &&
                scene.nodes == nodes &&
                scene.clips == clips &&
                scene.data.items_data == data.items_data &&
                scene.data.spatial_tree == data.spatial_tree
            {
                log::debug!("Reusing background scene");
                *previous = Some(scene);
                return None;
            }

            *previous = Some(Box::new(Self {
                data: data.clone(),
                clips,
                nodes,
            }));
        }
        Some(BuiltDisplayList::from_data(data, descriptor))
    }
}

#[cfg(test)]
mod tests {
    use webrender_api::units::{LayoutPoint, LayoutRect, LayoutSize, LayoutTransform};
    use webrender_api::{
        ClipChainId, ColorF, CommonItemProperties, DisplayListBuilder, PipelineId, PrimitiveFlags,
        PropertyBinding, PropertyBindingKey, ReferenceFrameKind, SpatialId, TransformStyle,
    };

    use super::*;

    fn list(key: u64, x: f32, tag: u64, count: usize) -> BuiltDisplayList {
        let pipeline = PipelineId(3, 2);
        let mut builder = DisplayListBuilder::new(pipeline);
        builder.begin();
        let spatial_id = builder.push_reference_frame(
            LayoutPoint::new(x, 0.),
            SpatialId::root_scroll_node(pipeline),
            TransformStyle::Flat,
            PropertyBinding::Value(LayoutTransform::identity()),
            ReferenceFrameKind::Transform {
                is_2d_scale_translation: false,
                should_snap: false,
                paired_with_perspective: false,
            },
        );
        let rect = LayoutRect::from_origin_and_size(LayoutPoint::zero(), LayoutSize::new(8., 4.));
        let common = CommonItemProperties {
            clip_rect: rect,
            spatial_id,
            clip_chain_id: ClipChainId::INVALID,
            flags: PrimitiveFlags::default(),
        };
        builder.push_rect_with_animation(
            &common,
            rect,
            PropertyBinding::Binding(PropertyBindingKey::new(key), ColorF::WHITE),
        );
        for _ in 0..count {
            builder.push_hit_test(rect, common.clip_chain_id, spatial_id, common.flags, (tag, 0));
        }
        builder.pop_reference_frame();
        builder.end().1
    }

    #[test]
    fn reuse_requires_matching_items_binding_and_spatial_data() {
        let mut previous = None;
        for (key, x, tag) in [(3, 0., 0), (4, 0., 0), (4, 1., 0), (4, 1., 1)] {
            let frame = list(key, x, tag, 1024);
            let bytes = frame.items_data().to_vec();
            let installed = BackgroundScene::prepare(&mut previous, frame).unwrap();
            assert_eq!(installed.items_data(), bytes);
            assert!(BackgroundScene::prepare(&mut previous, list(key, x, tag, 1024)).is_none());
        }
    }

    #[test]
    fn out_of_budget_replacements_drop_stale_comparisons() {
        let mut previous = None;
        for count in [1, 65_536] {
            assert!(BackgroundScene::prepare(&mut previous, list(3, 0., 0, 1024)).is_some());
            assert!(previous.is_some());
            assert!(BackgroundScene::prepare(&mut previous, list(3, 0., 0, count)).is_some());
            assert!(previous.is_none());
        }
    }
}
