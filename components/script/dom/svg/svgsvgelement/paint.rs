// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;
use layout_api::SVGPaintLayer;
use rustc_hash::FxHashMap;

fn image_url(root: &Node) -> Result<ServoUrl, ()> {
    let xml: String = root
        .xml_serialize(TraversalScope::IncludeNode)
        .map_err(|_| ())?
        .into();
    xml_url(xml)
}

fn xml_url(xml: String) -> Result<ServoUrl, ()> {
    let data = base64::engine::general_purpose::STANDARD.encode(xml);
    ServoUrl::parse(&format!("data:image/svg+xml;base64,{data}")).map_err(|_| ())
}

// Each run of adjacent SVG graphics shares an image. HTML is laid out
// separately, so a later run must not be painted beneath earlier HTML.
pub(super) fn paint_sources(
    cx: &mut JSContext,
    root: &Node,
    original: &Node,
    user_size: Option<(f32, f32)>,
) -> Result<Vec<(SVGPaintLayer, ServoUrl)>, ()> {
    if !root
        .traverse_preorder(ShadowIncluding::No)
        .any(|node| node.is::<crate::dom::svg::svgforeignobjectelement::SVGForeignObjectElement>())
    {
        return Ok(vec![(SVGPaintLayer::Graphics(0), image_url(root)?)]);
    }
    let mut runs: Vec<(usize, Vec<DomRoot<Node>>)> = Vec::new();
    let mut resources = Vec::new();
    let mut count = 0;
    let mut masks = FxHashMap::default();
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
                    if let Some(value) = element.GetAttribute("mask".into())
                        && let Ok(reference) = svgtypes::FuncIRI::from_str(&value.str())
                    {
                        masks.insert(node.to_opaque().0, (count, reference.0.to_owned()));
                    }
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
        sources.push((SVGPaintLayer::Graphics(index), image_url(&layer)?));
    }
    if !masks.is_empty()
        && let Some((w, h)) = user_size
    {
        let definitions = mask_definitions(&resources)?;
        // image_copy preserves tree order and only appends external use targets.
        let live = original.traverse_preorder(ShadowIncluding::No);
        for (source, copy) in live.zip(root.traverse_preorder(ShadowIncluding::No)) {
            let Some((index, id)) = masks.remove(&copy.to_opaque().0) else {
                continue;
            };
            let Some(style) = source
                .downcast::<Element>()
                .and_then(|el| el.style_without_reflow())
            else {
                continue;
            };
            let rect = SVGElementData::foreign_object_rect(&style, w, h);
            if let Some(url) = definitions.render(&id, rect)? {
                sources.push((SVGPaintLayer::ForeignObjectMask(index), url));
            }
        }
    }
    Ok(sources)
}

struct MaskDefinitions {
    ids: rustc_hash::FxHashSet<String>,
    xml: String,
}

fn mask_definitions(resources: &[DomRoot<Node>]) -> Result<MaskDefinitions, ()> {
    let mut ids = rustc_hash::FxHashSet::default();
    let mut xml = String::new();
    for resource in resources {
        for node in resource.traverse_preorder(ShadowIncluding::No) {
            if let Some(el) = node.downcast::<Element>()
                && &**el.local_name() == "mask"
                && let Some(id) = el.GetAttribute("id".into())
            {
                ids.insert(id.into());
            }
        }
        let text: String = resource
            .xml_serialize(TraversalScope::IncludeNode)
            .map_err(|_| ())?
            .into();
        xml.push_str(&text);
    }
    Ok(MaskDefinitions { ids, xml })
}

impl MaskDefinitions {
    // Render a white surface through the mask. Its premultiplied alpha is the
    // coverage of the HTML subtree, including partial luminance and gradients.
    fn render(&self, id: &str, rect: [f32; 4]) -> Result<Option<ServoUrl>, ()> {
        let [x, y, w, h] = rect;
        if w <= 0. || h <= 0. || !rect.iter().all(|v| v.is_finite()) || !self.ids.contains(id) {
            return Ok(None);
        }
        // Only interpolate local, unquoted CSS identifiers into the XML.
        if !id
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        {
            return Ok(None);
        }
        let xml = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="{x} {y} {w} {h}"><defs>{}</defs><rect x="{x}" y="{y}" width="{w}" height="{h}" fill="white" mask="url(#{id})"/></svg>"#,
            self.xml
        );
        xml_url(xml).map(Some)
    }
}
