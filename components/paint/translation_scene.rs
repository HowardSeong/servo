/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Retain a WebRender scene across translation-only updates. Layout still
//! produces current geometry, hit-test metadata and paint timing records.
use webrender_api::units::LayoutTransform;
use webrender_api::{
    BuiltDisplayList, DisplayListBuilder, PipelineId, PropertyBinding, PropertyBindingKey,
    PropertyValue, ReferenceFrameKind, ReferenceTransformBinding, SpatialTreeItem, TransformStyle,
};

pub(crate) struct TranslationScene {
    pub binding: PropertyValue<LayoutTransform>,
    items: Vec<u8>,
    spatial: Vec<SpatialTreeItem>,
    clips: usize,
    nodes: usize,
}

impl TranslationScene {
    pub fn release_comparison_data(&mut self) {
        // Keep the property until the installed scene is replaced. Otherwise
        // a zoom or caret update would reset it to its initial translation.
        self.items = Vec::new();
        self.spatial = Vec::new();
    }

    /// None means the existing scene can use the new dynamic value.
    pub fn prepare(
        previous: &mut Option<Box<Self>>,
        last_position: &mut Option<(f32, f32)>,
        pipeline: PipelineId,
        list: BuiltDisplayList,
        next_key: impl FnOnce() -> PropertyBindingKey<LayoutTransform>,
    ) -> Option<BuiltDisplayList> {
        // Avoid copying small, cheap lists and limit retained data per active root.
        let old = previous.take();
        let last = last_position.take();
        if !(16_384..=1_048_576).contains(&list.items_data().len())
            || !(3..=64).contains(&list.total_spatial_nodes())
        {
            return Some(list);
        }
        let mut spatial = Vec::new();
        list.iter_spatial_tree(|item| spatial.push(*item));
        let mut translation = None;
        for (index, item) in spatial.iter_mut().enumerate() {
            let SpatialTreeItem::ReferenceFrame(descriptor) = item else {
                continue;
            };
            let frame = &mut descriptor.reference_frame;
            let ReferenceTransformBinding::Static {
                binding: PropertyBinding::Value(value),
            } = frame.transform
            else {
                return Some(list);
            };
            if translation.is_some()
                || frame.transform_style != TransformStyle::Flat
                || !matches!(
                    frame.kind,
                    ReferenceFrameKind::Transform {
                        paired_with_perspective: false,
                        ..
                    }
                )
                || !value.m41.is_finite()
                || !value.m42.is_finite()
                || value != LayoutTransform::translation(value.m41, value.m42, 0.)
            {
                return Some(list);
            }
            translation = Some((index, value));
            frame.transform = ReferenceTransformBinding::Static {
                binding: PropertyBinding::Value(LayoutTransform::identity()),
            };
        }
        let Some((index, value)) = translation else {
            return Some(list);
        };
        // A static transform on a page updating other content each frame
        // should not require retaining and re-encoding a new list each time.
        let position = (value.m41, value.m42);
        *last_position = Some(position);
        if last == Some(position) {
            return Some(list);
        }
        if let Some(mut scene) = old
            && scene.nodes == list.total_spatial_nodes()
            && scene.clips == list.total_clip_nodes()
            && scene.spatial == spatial
            && scene.items == list.items_data()
        {
            scene.binding.value = value;
            *previous = Some(scene);
            return None;
        }

        // Re-encode only the spatial records using WebRender's public builder.
        // Preserve all original display items, ids, counts and timestamps.
        let key = next_key();
        let mut builder = DisplayListBuilder::new(pipeline);
        builder.begin();
        for (position, mut item) in spatial.iter().copied().enumerate() {
            if position == index
                && let SpatialTreeItem::ReferenceFrame(ref mut descriptor) = item
            {
                descriptor.reference_frame.transform = ReferenceTransformBinding::Static {
                    binding: PropertyBinding::Binding(key, value),
                };
            }
            builder.push_spatial_tree_item(&item);
        }
        *previous = Some(Box::new(Self {
            binding: PropertyValue { key, value },
            items: list.items_data().to_vec(),
            spatial,
            clips: list.total_clip_nodes(),
            nodes: list.total_spatial_nodes(),
        }));
        let (mut payload, descriptor) = list.into_data();
        payload.spatial_tree = builder.end().1.into_data().0.spatial_tree;
        Some(BuiltDisplayList::from_data(payload, descriptor))
    }
}

#[cfg(test)]
mod tests {
    use webrender_api::units::{LayoutPoint, LayoutRect, LayoutSize};
    use webrender_api::{ClipChainId, PrimitiveFlags, SpatialId};

    use super::*;

    const PIPELINE: PipelineId = PipelineId(4, 5);

    fn list(matrix: LayoutTransform, tag: u64, origin: f32, count: usize) -> BuiltDisplayList {
        let mut builder = DisplayListBuilder::new(PIPELINE);
        builder.begin();
        let id = builder.push_reference_frame(
            LayoutPoint::new(origin, 0.),
            SpatialId::root_scroll_node(PIPELINE),
            TransformStyle::Flat,
            PropertyBinding::Value(matrix),
            ReferenceFrameKind::Transform {
                is_2d_scale_translation: false,
                should_snap: false,
                paired_with_perspective: false,
            },
        );
        for index in 0..count {
            builder.push_hit_test(
                LayoutRect::from_origin_and_size(
                    LayoutPoint::new(index as f32, 0.),
                    LayoutSize::new(1., 1.),
                ),
                ClipChainId::INVALID,
                id,
                PrimitiveFlags::default(),
                (tag, 0),
            );
        }
        builder.pop_reference_frame();
        builder.end().1
    }

    #[test]
    fn only_translation_can_reuse_scene() {
        let mut previous = None;
        let mut last = None;
        let initial = LayoutTransform::translation(15., 12., 0.);
        let moved = LayoutTransform::translation(16., 12., 0.);
        let key = PropertyBindingKey::new(53);
        let original = list(initial, 1, 10., 1024);
        let bytes = original.items_data().to_vec();
        let installed =
            TranslationScene::prepare(&mut previous, &mut last, PIPELINE, original, || key)
                .expect("first frame needs a scene");
        assert_eq!(installed.items_data(), bytes);
        let mut transforms = Vec::new();
        installed.iter_spatial_tree(|item| {
            if let SpatialTreeItem::ReferenceFrame(info) = item {
                transforms.push(info.reference_frame.transform);
            }
        });
        assert_eq!(
            transforms,
            [ReferenceTransformBinding::Static {
                binding: PropertyBinding::Binding(key, initial),
            }]
        );
        assert!(
            TranslationScene::prepare(
                &mut previous,
                &mut last,
                PIPELINE,
                list(moved, 1, 10., 1024),
                || key
            )
            .is_none()
        );
        let scene = previous.as_mut().expect("retain the original binding");
        assert_eq!(scene.binding.value, moved);
        scene.release_comparison_data();
        assert!(scene.items.is_empty() && scene.spatial.is_empty());
        assert_eq!(scene.binding.value, moved);
        assert!(
            TranslationScene::prepare(
                &mut previous,
                &mut last,
                PIPELINE,
                list(moved, 2, 10., 1024),
                || key
            )
            .is_some()
        );
        assert!(previous.is_none());
        for (matrix, tag, origin) in [(initial, 1, 10.), (moved, 2, 10.), (initial, 2, 11.)] {
            assert!(
                TranslationScene::prepare(
                    &mut previous,
                    &mut last,
                    PIPELINE,
                    list(matrix, tag, origin, 1024),
                    || key
                )
                .is_some()
            );
        }
    }

    #[test]
    fn bypass_scales_and_out_of_budget_lists() {
        for (matrix, count) in [
            (LayoutTransform::scale(2., 1., 1.), 1024),
            (LayoutTransform::identity(), 1),
            (LayoutTransform::identity(), 65_536),
        ] {
            let mut cache = None;
            let original = list(matrix, 0, 0., count);
            assert!(
                TranslationScene::prepare(&mut cache, &mut None, PIPELINE, original, || {
                    PropertyBindingKey::new(1)
                })
                .is_some()
            );
            assert!(cache.is_none());
        }
    }
}
