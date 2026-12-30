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
        pipeline: PipelineId,
        list: BuiltDisplayList,
        next_key: impl FnOnce() -> PropertyBindingKey<LayoutTransform>,
    ) -> Option<BuiltDisplayList> {
        // Avoid copying small, cheap lists and limit retained data per active root.
        let old = previous.take();
        if !(16_384..=1_048_576).contains(&list.items_data().len()) ||
            !(3..=64).contains(&list.total_spatial_nodes())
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
            } = frame.transform else {
                return Some(list);
            };
            if translation.is_some() ||
                frame.transform_style != TransformStyle::Flat ||
                !matches!(frame.kind, ReferenceFrameKind::Transform { paired_with_perspective: false, .. }) ||
                !value.m41.is_finite() || !value.m42.is_finite() ||
                value != LayoutTransform::translation(value.m41, value.m42, 0.)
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
        if let Some(mut scene) = old &&
            scene.nodes == list.total_spatial_nodes() &&
            scene.clips == list.total_clip_nodes() &&
            scene.spatial == spatial &&
            scene.items == list.items_data()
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
            if position == index && let SpatialTreeItem::ReferenceFrame(ref mut descriptor) = item {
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
