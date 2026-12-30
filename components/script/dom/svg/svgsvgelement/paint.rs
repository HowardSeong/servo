// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;
use rustc_hash::FxHashMap;

fn image_url(root: &Node) -> Result<ServoUrl, ()> {
    let xml: String = root
        .xml_serialize(TraversalScope::IncludeNode)
        .map_err(|_| ())?
        .into();
    let data = base64::engine::general_purpose::STANDARD.encode(xml);
    ServoUrl::parse(&format!("data:image/svg+xml;base64,{data}")).map_err(|_| ())
}

// Each run of adjacent SVG graphics shares an image. HTML is laid out
// separately, so a later run must not be painted beneath earlier HTML.
pub(super) fn paint_sources(cx: &mut JSContext, root: &Node) -> Result<Vec<(usize, ServoUrl)>, ()> {
    if !root
        .traverse_preorder(ShadowIncluding::No)
        .any(|node| node.is::<crate::dom::svg::svgforeignobjectelement::SVGForeignObjectElement>())
    {
        return Ok(vec![(0, image_url(root)?)]);
    }
    let mut runs: Vec<(usize, Vec<DomRoot<Node>>)> = Vec::new();
    let mut resources = Vec::new();
    let mut count = 0;
    let mut stack = vec![root.children()];
    while let Some(children) = stack.last_mut() {
        let Some(node) = children.next() else {
            stack.pop();
            continue;
        };
        let Some(element) = node.downcast::<Element>() else {
            continue;
        };
        match &**element.local_name() {
            "defs" | "style" | "linearGradient" | "radialGradient" | "clipPath" | "mask"
            | "filter" | "pattern" | "marker" | "symbol" => resources.push(node),
            "title" | "desc" | "metadata" | "script" => {},
            "g" | "a" | "foreignObject" => {
                if element
                    .GetAttribute("display".into())
                    .is_some_and(|v| v.str() == "none")
                {
                    continue;
                }
                if element.local_name() == &local_name!("foreignObject") {
                    count += 1;
                } else {
                    stack.push(node.children());
                }
            },
            _ => {
                if runs.last().is_none_or(|(index, _)| *index != count) {
                    runs.push((count, Vec::new()));
                }
                runs.last_mut().unwrap().1.push(node);
            },
        }
    }
    let mut sources = Vec::with_capacity(runs.len());
    for (index, nodes) in runs {
        let layer = Node::clone(cx, root, None, CloneChildrenFlag::DoNotCloneChildren, None);
        let mut groups = FxHashMap::default();
        groups.insert(root.to_opaque().0, layer.clone());
        for node in resources.iter().chain(&nodes) {
            // Retain the group chain for inherited paint, transforms and clips.
            let mut missing = Vec::new();
            let mut parent = node.GetParentNode().ok_or(())?;
            while !groups.contains_key(&parent.to_opaque().0) {
                missing.push(parent.clone());
                parent = parent.GetParentNode().ok_or(())?;
            }
            let mut target = groups[&parent.to_opaque().0].clone();
            for ancestor in missing.into_iter().rev() {
                let group = Node::clone(
                    cx,
                    &ancestor,
                    None,
                    CloneChildrenFlag::DoNotCloneChildren,
                    None,
                );
                target.AppendChild(cx, &group).map_err(|_| ())?;
                groups.insert(ancestor.to_opaque().0, group.clone());
                target = group;
            }
            let child = Node::clone(cx, node, None, CloneChildrenFlag::CloneChildren, None);
            target.AppendChild(cx, &child).map_err(|_| ())?;
        }
        sources.push((index, image_url(&layer)?));
    }
    Ok(sources)
}
