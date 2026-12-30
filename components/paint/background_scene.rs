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
