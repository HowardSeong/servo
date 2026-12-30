/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::svg::svgforeignobjectelement::SVGForeignObjectElement;
use crate::dom::svg::svggelement::SVGGElement;
use crate::dom::svg::svgrectelement::SVGRectElement;
use crate::event_loop::svg_font::SvgFontResolver;
use app_units::Au;
use euclid::{Point2D, Rect, Size2D};
use resvg::usvg;
use rustc_hash::FxHashMap;
use style_traits::CSSPixel;

use super::SVGSVGElement;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::SVGAnimatedLengthBinding::SVGAnimatedLengthMethods;
use crate::dom::bindings::codegen::Bindings::SVGGraphicsElementBinding::SVGBoundingBoxOptions;
use crate::dom::bindings::codegen::Bindings::SVGLengthBinding::SVGLengthMethods;
use crate::dom::bindings::codegen::Bindings::SVGUseElementBinding::SVGUseElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::characterdata::CharacterData;
use crate::dom::element::Element;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svgtextcontentelement::{GlyphCell, TextUnit};
use crate::dom::text::Text;
use crate::dom::svg::svguseelement::SVGUseElement;
use html5ever::{LocalName, local_name};
use js::context::JSContext;
use layout_api::BoxAreaType;
use style::attr::AttrValue;
use style::computed_values::visibility::T as Visibility;
use style::values::computed::PointerEvents;
use xml5ever::serialize::TraversalScope;

#[derive(Clone, Copy, MallocSizeOf)]
struct GraphicsTransform {
    coefficients: [f32; 6],
}

/// Geometry relative to the replaced SVG's content origin. Scrolling and
/// repositioning the outer box do not require reparsing the graphics tree.
#[derive(MallocSizeOf)]
pub(super) struct GraphicsBounds {
    size: Option<Size2D<Au, CSSPixel>>,
    transforms: FxHashMap<usize, GraphicsTransform>,
    rects: FxHashMap<usize, GraphicsRect>,
    text_units: Vec<TextUnit>,
    #[ignore_malloc_size_of = "usvg path storage is shared through Arc"]
    paths: FxHashMap<usize, Box<usvg::Path>>,
    text_ranges: FxHashMap<usize, (usize, usize)>,
}

#[derive(Clone, Copy, MallocSizeOf)]
struct GraphicsRect {
    viewport: Rect<Au, CSSPixel>,
    local: [f32; 4],
    stroke: [f32; 4],
    #[ignore_malloc_size_of = "inline coordinates"]
    clip: Option<[f32; 4]>,
}

impl GraphicsRect {
    fn from_bounds(viewport: usvg::Rect, local: usvg::Rect, stroke: Option<usvg::Rect>) -> Self {
        let values = |rect: usvg::Rect| [rect.x(), rect.y(), rect.width(), rect.height()];
        Self {
            viewport: Rect::new(
                Point2D::new(Au::from_f32_px(viewport.x()), Au::from_f32_px(viewport.y())),
                Size2D::new(
                    Au::from_f32_px(viewport.width()),
                    Au::from_f32_px(viewport.height()),
                ),
            ),
            local: values(local),
            stroke: values(stroke.unwrap_or(local)),
            clip: None,
        }
    }
}

fn union_bounds([x, y, w, h]: [f32; 4], [u, v, a, b]: [f32; 4]) -> [f32; 4] {
    let left = x.min(u);
    let top = y.min(v);
    [
        left,
        top,
        (x + w).max(u + a) - left,
        (y + h).max(v + b) - top,
    ]
}

fn intersect_bounds([x, y, w, h]: [f32; 4], [u, v, a, b]: [f32; 4]) -> [f32; 4] {
    let left = x.max(u);
    let top = y.max(v);
    let width = (x + w).min(u + a) - left;
    let height = (y + h).min(v + b) - top;
    if width <= 0.0 || height <= 0.0 {
        return [0.0; 4];
    }
    [left, top, width, height]
}

// Clip paths combine their children's silhouettes. Intersect each child's
// clip before taking the union, then apply any clip on the clipPath itself.
fn clip_bounds(clip: &usvg::ClipPath, depth: usize) -> Option<usvg::Rect> {
    fn group_bounds(group: &usvg::Group, depth: usize) -> Option<usvg::Rect> {
        if depth == 0 {
            return None;
        }
        let bounds = group
            .children()
            .iter()
            .filter_map(|child| {
                if let usvg::Node::Group(nested) = child {
                    group_bounds(nested, depth - 1)?.transform(nested.transform())
                } else {
                    child.bounding_box()
                }
            })
            .reduce(|a, b| a.join(&b).unwrap_or(a))?;
        match group.clip_path() {
            Some(other) => bounds.intersect(&clip_bounds(other, depth - 1)?),
            None => Some(bounds),
        }
    }
    let bounds = group_bounds(clip.root(), depth)?.transform(clip.transform())?;
    match clip.clip_path() {
        Some(other) => bounds.intersect(&clip_bounds(other, depth - 1)?),
        None => Some(bounds),
    }
}

fn legacy_clip(element: &Element, origin: [f32; 4]) -> Option<[f32; 4]> {
    let value: String = element.GetAttribute("clip".into())?.into();
    let args = value.trim().strip_prefix("rect(")?.strip_suffix(')')?;
    let mut lengths = svgtypes::LengthListParser::from(args);
    let mut offsets = [0.0; 4];
    for offset in &mut offsets {
        let length = lengths.next()?.ok()?;
        if !matches!(
            length.unit,
            svgtypes::LengthUnit::None | svgtypes::LengthUnit::Px
        ) {
            return None;
        }
        *offset = length.number as f32;
    }
    let [top, right, bottom, left] = offsets;
    lengths.next().is_none().then_some([
        origin[0] + left,
        origin[1] + top,
        right - left,
        bottom - top,
    ])
}

impl GraphicsBounds {
    // Match rendered SVG characters to DOM UTF-16 offsets. XML whitespace
    // collapses before shaping, so a source unit may have no rendered cell.
    fn consume_unit(&self, cursor: &mut usize, limit: usize, value: u16) -> Option<bool> {
        let normalized = match value {
            9 | 10 | 13 => 32,
            other => other,
        };
        if *cursor < limit && self.text_units.get(*cursor)?.code_unit == normalized {
            *cursor += 1;
            Some(true)
        } else if normalized == 32 {
            Some(false)
        } else {
            None
        }
    }

    fn source_interval(&self, node: &Node, start: u32, end: u32) -> Option<(usize, usize, usize)> {
        let parent = node.GetParentNode()?;
        let &(mut cursor, limit) = self.text_ranges.get(&parent.to_opaque().0)?;
        for child in parent.children() {
            if let Some(&(_, after)) = self.text_ranges.get(&child.to_opaque().0) {
                cursor = after;
                continue;
            }
            let Some(text) = child.downcast::<Text>() else {
                continue;
            };
            let data = text.upcast::<CharacterData>().data();
            let selected = &*child == node;
            let mut first = cursor;
            for (index, value) in data.encode_utf16().enumerate() {
                if selected && index == end as usize {
                    break;
                }
                self.consume_unit(&mut cursor, limit, value)?;
                if selected && index < start as usize {
                    first = cursor;
                }
            }
            if !selected {
                continue;
            }
            return Some((first, cursor, limit));
        }
        None
    }

    /// Sample the requested regions of a path at the query point in its own coordinate
    /// system. Testing the bounding box alone would include holes and corners.
    fn path_contains(path: &usvg::Path, x: f32, y: f32, events: PointerEvents) -> bool {
        use resvg::tiny_skia::{FillRule, Paint, Pixmap, Transform};
        let mut pixel = Pixmap::new(1, 1).unwrap();
        let paint = Paint {
            anti_alias: false,
            ..Paint::default()
        };
        let transform = Transform::from_translate(0.5 - x, 0.5 - y);
        use PointerEvents::{Auto, Fill, Painted, Stroke, Visiblefill, Visiblepainted, Visiblestroke};
        let painted = matches!(events, Auto | Visiblepainted | Painted);
        if !matches!(events, Stroke | Visiblestroke) && (!painted || path.fill().is_some()) {
            let rule = match path.hit_rule {
                usvg::FillRule::EvenOdd => FillRule::EvenOdd,
                usvg::FillRule::NonZero => FillRule::Winding,
            };
            pixel.fill_path(path.data(), &paint, rule, transform, None);
        }
        if !matches!(events, Fill | Visiblefill) {
            if let Some(stroke) = path.stroke() {
                pixel.stroke_path(path.data(), &paint, &stroke.to_tiny_skia(), transform, None);
            } else if !painted && let Some(outline) = &path.unpainted_outline {
                pixel.stroke_path(path.data(), &paint, outline, transform, None);
            }
        }
        pixel.pixels()[0].alpha() != 0
    }
}

impl SVGSVGElement {
    fn parse_geometry(&self, xml: &str) -> Option<usvg::Tree> {
        let fonts = SvgFontResolver::new(self.owner_window().font_context());
        let mut resolvers = usvg::Resolvers {
            font: &fonts,
            ..Default::default()
        };
        // A geometry query must not open external resources or decode images.
        resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
        resolvers.image_href.resolve_data = Box::new(|_, _, _, _| None);
        usvg::Tree::from_str(xml, &usvg::Options { hit_geometry: true, ..Default::default() }, &resolvers).ok()
    }

    fn collect_graphics_bounds(
        &self,
        cx: &mut JSContext,
        size: Option<Size2D<Au, CSSPixel>>,
    ) -> Option<GraphicsBounds> {
        let copy = self.image_copy(cx, false)?;
        let root = copy.downcast::<Element>()?;
        if let Some(size) = size {
            for (name, value) in [
                (local_name!("width"), size.width),
                (local_name!("height"), size.height),
            ] {
                root.set_attribute(
                    cx,
                    &name,
                    // usvg requires a nonempty raster viewport even when the
                    // caller only needs a shape's unscaled user-space bounds.
                    AttrValue::String(value.to_f32_px().max(f32::EPSILON).to_string().into()),
                );
            }
        }
        // Keep fragment references intact. Only the private measurement copy
        // needs identifiers for anonymous shapes and groups.
        let mut keys = FxHashMap::default();
        let mut replaced = Vec::new();
        let mut clip_targets = FxHashMap::default();
        let mut clip_links = Vec::new();
        let clip_name = LocalName::from("clip-path");
        let mut viewports = Vec::new();
        let original = self.upcast::<Node>().traverse_preorder(ShadowIncluding::No);
        for (source, clone) in original.zip(copy.traverse_preorder(ShadowIncluding::No)) {
            let Some(element) = clone.downcast::<Element>() else {
                continue;
            };
            if !source.is::<SVGElement>() {
                continue;
            }
            let key = source.to_opaque().0;
            let id = match element.get_id() {
                Some(id) if !id.is_empty() => id.to_string(),
                _ => {
                    let id = format!("servo-{}-{}", self.uuid, keys.len());
                    element.set_attribute(
                        cx,
                        &local_name!("id"),
                        AttrValue::Atom(id.as_str().into()),
                    );
                    id
                },
            };
            if &**element.local_name() == "clipPath" {
                let nonempty = clone.children().any(|child| child.is::<SVGElement>());
                clip_targets.insert(id.clone(), nonempty);
            }
            if let Some(value) = element.GetAttribute("clip-path".into()) {
                let value: String = value.into();
                if let Ok(reference) = svgtypes::FuncIRI::from_str(&value) {
                    clip_links.push((key, DomRoot::from_ref(element), reference.0.to_owned()));
                }
            }
            if matches!(&**element.local_name(), "image" | "foreignObject") {
                replaced.push(DomRoot::from_ref(element));
            }
            if source.is::<SVGSVGElement>() && key != self.upcast::<Node>().to_opaque().0 {
                viewports.push((clone, key));
            } else {
                keys.entry(id).or_insert(key);
            }
        }
        // An empty clip can remove the object from the paint tree. Preserve
        // the unclipped geometry on the measurement copy for getBBox().
        let mut empty_clips = rustc_hash::FxHashSet::default();
        for (key, element, reference) in clip_links {
            if !clip_targets.get(&reference).copied().unwrap_or(false) {
                element.remove_attribute_by_name(cx, &clip_name);
                empty_clips.insert(key);
            }
        }
        // Replaced elements occupy their positioning rectangle, independent
        // of the intrinsic image ratio or the foreign document's contents.
        for element in replaced {
            let rect = SVGRectElement::new(
                cx,
                LocalName::from("rect"),
                None,
                &self.owner_document(),
                None,
            );
            let shape = rect.upcast::<Element>();
            for name in [
                "id",
                "x",
                "y",
                "width",
                "height",
                "transform",
                "display",
                "style",
                "class",
                "clip-path",
            ] {
                if let Some(value) = element.GetAttribute(name.into()) {
                    let parsed = if name == "id" {
                        AttrValue::Atom(value.into())
                    } else {
                        AttrValue::String(value.into())
                    };
                    shape.set_attribute(cx, &LocalName::from(name), parsed);
                }
            }
            let node = element.upcast::<Node>();
            node.GetParentNode()?
                .ReplaceChild(cx, shape.upcast(), node)
                .ok()?;
        }
        // usvg assigns a nested SVG's id to the clipping group outside
        // its viewBox, and drops it when overflow is visible. An empty
        // marker identifies the user-space group without reparenting any
        // authored children (which would change child selector matching).
        let mut markers = FxHashMap::default();
        for (viewport, key) in viewports {
            // Preserve a group even for an identity mapping with visible
            // overflow. Flattening would include unrelated sibling bounds.
            let element = viewport.downcast::<Element>()?;
            // usvg supplies a separate viewport group when both dimensions
            // are explicit and clipping is enabled. Its object bounds are
            // measured before clipping, including any overflow.
            for name in [local_name!("width"), local_name!("height")] {
                if !element.has_attribute(&name) {
                    element.set_attribute(cx, &name, AttrValue::String("100%".into()));
                }
            }
            element.set_attribute(
                cx,
                &LocalName::from("overflow"),
                AttrValue::String("hidden".into()),
            );
            let group =
                SVGGElement::new(cx, LocalName::from("g"), None, &self.owner_document(), None);
            let id = format!("servo-{}-viewport-{}", self.uuid, markers.len());
            group.upcast::<Element>().set_attribute(
                cx,
                &local_name!("id"),
                AttrValue::Atom(id.as_str().into()),
            );
            viewport.AppendChild(cx, group.upcast()).ok()?;
            markers.insert(id, key);
        }
        let xml: String = copy.xml_serialize(TraversalScope::IncludeNode).ok()?.into();
        let tree = self.parse_geometry(&xml)?;
        let coefficients = |t: usvg::Transform| GraphicsTransform {
            coefficients: [t.sx, t.ky, t.kx, t.sy, t.tx, t.ty],
        };
        let mut transforms = FxHashMap::default();
        let mut rects = FxHashMap::default();
        let mut text_units = Vec::new();
        let mut paths = FxHashMap::default();
        let mut text_ranges = FxHashMap::<usize, (usize, usize)>::default();
        let mut pending = vec![tree.root()];
        while let Some(group) = pending.pop() {
            for node in group.children() {
                if let usvg::Node::Group(child) = node {
                    pending.push(child);
                }
                if let usvg::Node::Text(text) = node {
                    // A tspan may cross positioning chunks or contain other
                    // spans. Combine shaped glyph cells before transforming
                    // into viewport space, preserving the local getBBox.
                    let mut spans = FxHashMap::<usize, usvg::Rect>::default();
                    // Each ancestor covers a contiguous range in logical order.
                    // Store the advances once, even for deeply nested tspans.
                    let text_start = text_units.len();
                    let mut source = text
                        .chunks()
                        .iter()
                        .flat_map(|chunk| chunk.text().encode_utf16());
                    for span in text.layouted() {
                        let start = text_units.len();
                        text_units.extend(span.advances.iter().map(|&advance| TextUnit {
                            advance,
                            painted: span.fill.is_some() || span.stroke.is_some(),
                            visible: span.visible,
                            code_unit: source.next().unwrap_or_default(),
                            cell: None,
                        }));
                        for cell in &span.cells {
                            let offset = start + cell.offset;
                            let geometry = GlyphCell::from_layout(cell);
                            for unit in &mut text_units[offset..offset + cell.units] {
                                unit.cell = Some(geometry);
                            }
                        }
                        for id in &span.tspan_ids {
                            if let Some(key) = keys.get(id) {
                                text_ranges
                                    .entry(*key)
                                    .and_modify(|range| range.1 = text_units.len())
                                    .or_insert((start, text_units.len()));
                                let cells = span.cell_bounds.to_rect();
                                spans
                                    .entry(*key)
                                    .and_modify(|bounds| {
                                        *bounds = bounds.join(&cells).unwrap_or(*bounds)
                                    })
                                    .or_insert(cells);
                            }
                        }
                    }
                    if let Some(key) = keys.get(node.id()) {
                        text_ranges.insert(*key, (text_start, text_units.len()));
                    }
                    for (key, local) in spans {
                        if let Some(bounds) = local.transform(text.abs_transform()) {
                            transforms.insert(key, coefficients(text.abs_transform()));
                            rects.insert(key, GraphicsRect::from_bounds(bounds, local, None));
                        }
                    }
                }
                if let Some(key) = markers.get(node.id()) {
                    transforms.insert(*key, coefficients(group.abs_transform()));
                    if let Some(bounds) = group.abs_bounding_box()
                        && let Some(local) = group.bounding_box()
                    {
                        rects.insert(
                            *key,
                            GraphicsRect::from_bounds(bounds, local, group.stroke_bounding_box()),
                        );
                    }
                    continue;
                }
                if let Some(key) = keys.get(node.id()) {
                    transforms.insert(*key, coefficients(node.abs_transform()));
                    if let usvg::Node::Path(path) = node {
                        paths.insert(*key, path.clone());
                    }
                }
                if let Some(key) = keys.get(node.id())
                    && let Some(bounds) = node.abs_bounding_box()
                    && let Some(local) = node.bounding_box()
                {
                    let mut rect =
                        GraphicsRect::from_bounds(bounds, local, node.stroke_bounding_box());
                    // usvg keeps named groups but wraps a clipped shape in
                    // an anonymous group whose clip uses the shape's axes.
                    let clip = match node {
                        usvg::Node::Group(child) => child.clip_path(),
                        _ if group.id().is_empty() => group.clip_path(),
                        _ => None,
                    };
                    rect.clip = clip.map(|clip| {
                        clip_bounds(clip, 64)
                            .map(|r| [r.x(), r.y(), r.width(), r.height()])
                            .unwrap_or_default()
                    });
                    if empty_clips.contains(key) {
                        rect.clip = Some([0.0; 4]);
                    }
                    rects.insert(*key, rect);
                }
            }
        }
        // usvg wraps the scene in an anonymous group when it applies a
        // root transform or viewBox. Its local bounds exclude this mapping.
        let scene = tree.root();
        let user_space = match scene.children() {
            [usvg::Node::Group(group)]
                if group.id().is_empty()
                    && (root.GetAttribute("viewBox".into()).is_some()
                        || root.GetAttribute("transform".into()).is_some()) =>
            {
                group.as_ref()
            },
            _ => scene,
        };
        if let Some(bounds) = scene.abs_bounding_box()
            && let Some(local) = user_space.bounding_box()
        {
            rects.insert(
                self.upcast::<Node>().to_opaque().0,
                GraphicsRect::from_bounds(bounds, local, user_space.stroke_bounding_box()),
            );
        }
        transforms.insert(
            self.upcast::<Node>().to_opaque().0,
            coefficients(user_space.abs_transform()),
        );
        Some(GraphicsBounds {
            size,
            rects,
            text_units,
            paths,
            text_ranges,
            transforms,
        })
    }

    fn ensure_geometry(&self, cx: &mut JSContext, require_visible_viewport: bool) -> Option<()> {
        // An SVG resource document loaded by <object> has no layout box.
        // Preserve its own width, height and viewBox for user-space queries.
        if !self.owner_document().has_browsing_context() {
            return if require_visible_viewport {
                None
            } else {
                self.ensure_geometry_for_size(cx, None)
            };
        }
        let viewport =
            self.owner_window()
                .box_area_query(cx, self.upcast(), BoxAreaType::Content, true)?;
        if require_visible_viewport && viewport.is_empty() {
            return None;
        }
        self.ensure_geometry_for_size(cx, Some(viewport.size))
    }

    // ResizeObserver reads the completed layout, without flushing styles or
    // including stroke, transforms, or the viewport's screen position.
    pub(crate) fn graphics_size_after_layout(
        &self,
        cx: &mut JSContext,
        node: &Node,
    ) -> Option<(f64, f64)> {
        let viewport = self.owner_window().box_area_query_without_reflow(
            self.upcast(),
            BoxAreaType::Content,
            true,
        )?;
        self.ensure_geometry_for_size(cx, Some(viewport.size))?;
        let cache = self.graphics_bounds.borrow();
        let rects = &cache.as_ref()?.rects;
        // A direct SVG child of foreignObject starts a CSS viewport. The
        // image tree records its containing rectangle, not the nested CSS box.
        if node.is::<SVGSVGElement>()
            && let Some(parent) = node.GetParentNode()
            && parent.is::<SVGForeignObjectElement>()
        {
            use style::values::computed::{Length, Size};
            let container = rects.get(&parent.to_opaque().0)?;
            let style = node.downcast::<Element>()?.style_without_reflow()?;
            let position = style.get_position();
            let resolve = |size: &Size, basis: f32| match size {
                Size::LengthPercentage(value) => {
                    f64::from(value.0.resolve(Length::new(basis)).px())
                },
                _ => f64::from(basis),
            };
            return Some((
                resolve(position.get_width(), container.local[2]),
                resolve(position.get_height(), container.local[3]),
            ));
        }
        let rect = rects.get(&node.to_opaque().0)?;
        Some((f64::from(rect.local[2]), f64::from(rect.local[3])))
    }

    fn ensure_geometry_for_size(
        &self,
        cx: &mut JSContext,
        size: Option<Size2D<Au, CSSPixel>>,
    ) -> Option<()> {
        if self
            .graphics_bounds
            .borrow()
            .as_ref()
            .is_none_or(|cache| cache.size != size)
        {
            let bounds = self.collect_graphics_bounds(cx, size)?;
            *self.graphics_bounds.borrow_mut() = Some(bounds);
        }
        Some(())
    }

    pub(crate) fn with_text_units<T>(
        &self,
        cx: &mut JSContext,
        node: &Node,
        measure: impl FnOnce(&[TextUnit]) -> T,
    ) -> Option<T> {
        self.ensure_geometry(cx, false)?;
        let cache = self.graphics_bounds.borrow();
        let geometry = cache.as_ref()?;
        let &(start, end) = geometry.text_ranges.get(&node.to_opaque().0)?;
        Some(measure(&geometry.text_units[start..end]))
    }

    /// Locate the original DOM node of an addressable character. Only
    /// descend into spans whose logical range contains the requested unit.
    pub(crate) fn text_source_position(
        &self,
        node: &Node,
        index: u32,
    ) -> Option<(DomRoot<Node>, u32)> {
        let cache = self.graphics_bounds.borrow();
        let geometry = cache.as_ref()?;
        let &(mut cursor, mut limit) = geometry.text_ranges.get(&node.to_opaque().0)?;
        let target = cursor.checked_add(index as usize)?;
        let mut parent = DomRoot::from_ref(node);
        'descend: while target < limit {
            for child in parent.children() {
                if let Some(&(start, after)) = geometry.text_ranges.get(&child.to_opaque().0) {
                    if (start..after).contains(&target) {
                        parent = child;
                        cursor = start;
                        limit = after;
                        continue 'descend;
                    }
                    cursor = after;
                    continue;
                }
                if let Some(text) = child.downcast::<Text>() {
                    let data = text.upcast::<CharacterData>().data();
                    for (offset, value) in data.encode_utf16().enumerate() {
                        let current = cursor;
                        if geometry.consume_unit(&mut cursor, limit, value)? && current == target {
                            return Some((child.clone(), offset as u32));
                        }
                    }
                }
            }
            break;
        }
        None
    }

    /// SVG text has no individual layout fragments. Read its shaped,
    /// whitespace-normalized units using the same offsets as Range rectangles.
    pub(crate) fn selected_text(&self, node: &Node, start: u32, end: u32) -> Option<String> {
        let cache = self.graphics_bounds.borrow();
        let geometry = cache.as_ref()?;
        let (first, after, _) = geometry.source_interval(node, start, end)?;
        let units: Vec<_> = geometry
            .text_units
            .get(first..after)?
            .iter()
            .map(|unit| unit.code_unit)
            .collect();
        Some(String::from_utf16_lossy(&units))
    }

    /// Match DOM offsets to the logical UTF-16 stream after SVG whitespace
    /// processing. Nested spans already have absolute ranges in that stream.
    pub(crate) fn text_range_rect(
        &self,
        cx: &mut JSContext,
        node: &Node,
        start: u32,
        end: u32,
    ) -> Option<Rect<Au, CSSPixel>> {
        let parent = node.GetParentNode()?;
        let transform = self.graphics_transform(cx, &parent, true)?;
        let cache = self.graphics_bounds.borrow();
        let geometry = cache.as_ref()?;
        let (first, cursor, limit) = geometry.source_interval(node, start, end)?;
        let units = &geometry.text_units[..limit];
        let (range, caret) = if first < cursor {
            (first..cursor, None)
        } else if start != end {
            return None;
        } else if cursor < limit {
            (cursor..cursor + 1, Some(false))
        } else {
            (cursor.checked_sub(1)?..cursor, Some(true))
        };
        let mut left = f64::INFINITY;
        let mut top = f64::INFINITY;
        let mut right = f64::NEG_INFINITY;
        let mut bottom = f64::NEG_INFINITY;
        for cell in units.get(range)?.iter().filter_map(|unit| unit.cell) {
            for [x, y] in cell.corners(caret) {
                let point = transform.transform_point2d(Point2D::new(x, y))?;
                left = left.min(point.x);
                top = top.min(point.y);
                right = right.max(point.x);
                bottom = bottom.max(point.y);
            }
        }
        left.is_finite().then(|| {
            Rect::new(
                Point2D::new(Au::from_f64_px(left), Au::from_f64_px(top)),
                Size2D::new(Au::from_f64_px(right - left), Au::from_f64_px(bottom - top)),
            )
        })
    }

    /// HTML inside a foreignObject has layout boxes of its own. SVG graphics
    /// painted later in the outer viewport can still cover those boxes.
    pub(crate) fn foreign_object_context(node: &Node) -> Option<(DomRoot<Node>, DomRoot<SVGSVGElement>)> {
        let object = node.inclusive_ancestors(ShadowIncluding::No)
            .find(|ancestor| ancestor.is::<SVGForeignObjectElement>())?;
        let viewport = object.ancestors().find_map(|ancestor| ancestor.downcast::<SVGSVGElement>().map(DomRoot::from_ref))?;
        Some((object, viewport))
    }

    /// A replaced inline SVG has one layout box, but individual painted
    /// descendants are pointer targets. Resolve them in reverse paint order.
    pub(crate) fn graphics_hits(
        &self,
        cx: &mut JSContext,
        x: f32,
        y: f32,
        first_only: bool,
    ) -> Vec<DomRoot<Node>> {
        use euclid::default::Transform3D;

        let mut hits = Vec::new();
        if self.ensure_geometry(cx, true).is_none() {
            return hits;
        }
        let Some(viewport) = self.owner_window()
            .content_transform_after_reflow(self.upcast())
            .and_then(|transform| transform.inverse())
            .and_then(|inverse| inverse.transform_point2d(Point2D::new(x, y)))
        else {
            return hits;
        };
        let cache = self.graphics_bounds.borrow();
        let Some(geometry) = cache.as_ref() else {
            return hits;
        };
        let root = self.upcast::<Node>();
        let Some(last) = root.descending_last_children().last() else {
            return hits;
        };
        let preceding = last.preceding_nodes(root);
        for node in std::iter::once(last).chain(preceding) {
            // Layout already tests the foreignObject box and its HTML descendants
            // against the clip chain. Its measurement rectangle would restore
            // targets outside curved clips and ignore CSS stacking order.
            if node.is::<SVGForeignObjectElement>() {
                continue;
            }
            let key = node.to_opaque().0;
            if !geometry.paths.contains_key(&key) && !geometry.text_ranges.contains_key(&key) {
                continue;
            }
            let Some(style) = node.downcast::<Element>().and_then(Element::style_without_reflow) else {
                continue;
            };
            let events = style.get_inherited_ui().pointer_events;
            let requires_visibility = matches!(
                events,
                PointerEvents::Auto | PointerEvents::Visiblepainted | PointerEvents::Visiblefill |
                    PointerEvents::Visiblestroke | PointerEvents::Visible
            );
            if events == PointerEvents::None ||
                (requires_visibility && style.get_inherited_box().visibility != Visibility::Visible)
            {
                continue;
            }
            // An unpainted stroke can extend outside the painted bounds.
            let include_outline = matches!(
                events,
                PointerEvents::All | PointerEvents::Stroke | PointerEvents::Visible |
                    PointerEvents::Visiblestroke
            );
            // Discard distant paths before matrix inversion and raster sampling.
            if let Some(path) = geometry.paths.get(&key) {
                if !(include_outline && path.unpainted_outline.is_some()) &&
                    let Some(bounds) = path.abs_stroke_bounding_box() &&
                    (viewport.x < bounds.left() || viewport.x > bounds.right() ||
                        viewport.y < bounds.top() || viewport.y > bounds.bottom())
                {
                    continue;
                }
            }
            let Some(transform) = geometry.transforms.get(&key) else {
                continue;
            };
            let [a, b, c, d, e, f] = transform.coefficients;
            let Some(point) = Transform3D::new_2d(a, b, c, d, e, f)
                .inverse()
                .and_then(|inverse| inverse.transform_point2d(viewport))
            else {
                continue;
            };
            if let Some([left, top, width, height]) = geometry.rects.get(&key).and_then(|r| r.clip) &&
                (point.x < left || point.y < top || point.x >= left + width || point.y >= top + height)
            {
                continue;
            }
            let inside = if let Some(path) = geometry.paths.get(&key) {
                GraphicsBounds::path_contains(path, point.x, point.y, events)
            } else if let Some(&(start, end)) = geometry.text_ranges.get(&key) {
                geometry.text_units[start..end].iter().any(|unit| {
                    (!requires_visibility || unit.visible) &&
                        (unit.painted || !matches!(events, PointerEvents::Auto | PointerEvents::Painted | PointerEvents::Visiblepainted)) &&
                        unit.cell.and_then(|cell| cell.caret_end(point.x.into(), point.y.into())).is_some()
                })
            } else {
                false
            };
            if inside {
                hits.push(node);
                if first_only {
                    break;
                }
            }
        }
        hits
    }

    pub(crate) fn caret_position_at(
        &self,
        cx: &mut JSContext,
        x: f64,
        y: f64,
    ) -> Option<(DomRoot<Node>, u32)> {
        self.ensure_geometry(cx, true)?;
        let candidates: Vec<_> = {
            let cache = self.graphics_bounds.borrow();
            let geometry = cache.as_ref()?;
            self.upcast::<Node>()
                .traverse_preorder(ShadowIncluding::No)
                .filter(|node| {
                    let key = node.to_opaque().0;
                    geometry.text_ranges.contains_key(&key) || geometry.paths.contains_key(&key)
                })
                .collect()
        };
        for parent in candidates.into_iter().rev() {
            let key = parent.to_opaque().0;
            let Some(point) = self
                .graphics_transform(cx, &parent, true)
                .and_then(|matrix| matrix.inverse())
                .and_then(|inverse| inverse.transform_point2d(Point2D::new(x, y)))
            else {
                continue;
            };
            let cache = self.graphics_bounds.borrow();
            let geometry = cache.as_ref()?;
            if let Some(path) = geometry.paths.get(&key) {
                if path.is_visible() && GraphicsBounds::path_contains(path, point.x as f32, point.y as f32, PointerEvents::Auto) {
                    return Some((parent, 0));
                }
                continue;
            }
            let &(mut cursor, limit) = geometry.text_ranges.get(&key)?;
            for child in parent.children() {
                if let Some(&(_, after)) = geometry.text_ranges.get(&child.to_opaque().0) {
                    cursor = after;
                    continue;
                }
                let Some(text) = child.downcast::<Text>() else {
                    continue;
                };
                let data = text.upcast::<CharacterData>().data();
                let mut offset = 0;
                for ch in data.chars() {
                    let current = cursor;
                    let mut matched = false;
                    for value in ch.encode_utf16(&mut [0; 2]) {
                        matched |= geometry.consume_unit(&mut cursor, limit, *value)?;
                    }
                    let width = ch.len_utf16() as u32;
                    if matched
                        && let Some(end) = geometry.text_units[current]
                            .cell
                            .and_then(|cell| cell.caret_end(point.x, point.y))
                    {
                        return Some((child.clone(), offset + if end { width } else { 0 }));
                    }
                    offset += width;
                }
            }
        }
        None
    }

    fn graphics_rect(
        &self,
        cx: &mut JSContext,
        node: &Node,
        require_visible_viewport: bool,
    ) -> Option<GraphicsRect> {
        self.ensure_geometry(cx, require_visible_viewport)?;
        let cache = self.graphics_bounds.borrow();
        let rect = cache.as_ref()?.rects.get(&node.to_opaque().0)?;
        Some(*rect)
    }

    pub(crate) fn graphics_transform(
        &self,
        cx: &mut JSContext,
        node: &Node,
        screen: bool,
    ) -> Option<euclid::default::Transform3D<f64>> {
        use euclid::default::Transform3D;
        self.ensure_geometry(cx, false)?;
        let cache = self.graphics_bounds.borrow();
        let geometry = cache.as_ref()?;
        let mut local = Transform3D::<f64>::identity();
        // Empty groups can be absent from the paint tree. Accumulate their
        // transforms up to the first ancestor with a resolved viewport.
        for ancestor in node.inclusive_ancestors(ShadowIncluding::No) {
            if let Some(transform) = geometry.transforms.get(&ancestor.to_opaque().0) {
                let [a, b, c, d, e, f] = transform.coefficients.map(f64::from);
                local = local.then(&Transform3D::new_2d(a, b, c, d, e, f));
                break;
            }
            if let Some(element) = ancestor.downcast::<Element>()
                && let Some(value) = element.GetAttribute("transform".into())
                && let Ok(t) = value.parse::<svgtypes::Transform>()
            {
                local = local.then(&Transform3D::new_2d(t.a, t.b, t.c, t.d, t.e, t.f));
            }
        }
        if !screen {
            // getCTM includes the nearest ancestor viewport's own mapping,
            // but excludes everything above that viewport.
            if let Some(viewport) = node
                .ancestors()
                .find(|ancestor| ancestor.is::<SVGSVGElement>())
                && viewport.to_opaque().0 != self.upcast::<Node>().to_opaque().0
            {
                let parent = viewport.GetParentNode()?;
                let transform = geometry.transforms.get(&parent.to_opaque().0)?;
                let [a, b, c, d, e, f] = transform.coefficients.map(f64::from);
                let outside = Transform3D::new_2d(a, b, c, d, e, f);
                local = local.then(&outside.inverse()?);
            }
            return Some(local);
        }
        let mut css = self
            .owner_window()
            .content_transform_after_reflow(self.upcast())?
            .cast::<f64>();
        // Trigonometric evaluation of CSS quarter turns can leave a tiny
        // residual for sin(pi) or cos(pi/2). Preserve authored SVG scales.
        for component in [&mut css.m11, &mut css.m12, &mut css.m21, &mut css.m22] {
            if component.abs() < 4. * f64::EPSILON {
                *component = 0.;
            }
        }
        Some(local.then(&css))
    }

    /// Geometry in the outer viewport's local content space, preserving
    /// SVG transforms while excluding CSS transforms and ancestor scrolling.
    pub(crate) fn graphics_viewport_area(
        &self,
        cx: &mut JSContext,
        node: &Node,
    ) -> Option<BoxAreaType> {
        Some(BoxAreaType::ContentRelative(
            self.graphics_rect(cx, node, true)?.viewport,
        ))
    }

    pub(crate) fn graphics_client_rect(
        &self,
        cx: &mut JSContext,
        node: &Node,
    ) -> Option<Rect<Au, CSSPixel>> {
        let area = self.graphics_viewport_area(cx, node)?;
        // Transform the shape itself. Translating by the outer SVG's
        // transformed bounding rectangle loses rotations and reflections.
        self.owner_window()
            .box_area_query_without_reflow(self.upcast(), area, false)
    }

    pub(crate) fn graphics_user_bounds(
        &self,
        cx: &mut JSContext,
        node: &Node,
        options: &SVGBoundingBoxOptions,
    ) -> Option<[f32; 4]> {
        let (fill, stroke) = (options.fill, options.stroke);
        if let Some(rect) = self.graphics_rect(cx, node, false) {
            let mut result = if stroke { rect.stroke } else { rect.local };
            if fill && stroke {
                result = union_bounds(rect.local, rect.stroke);
            }
            if options.markers {
                let cache = self.graphics_bounds.borrow();
                let marker = cache
                    .as_ref()?
                    .paths
                    .get(&node.to_opaque().0)
                    .and_then(|path| path.marker_bounds());
                if let Some(bounds) = marker {
                    result = union_bounds(
                        result,
                        [bounds.x(), bounds.y(), bounds.width(), bounds.height()],
                    );
                } else if !fill && !stroke {
                    return None;
                }
            }
            if options.clipped {
                let element = node.downcast::<Element>()?;
                if let Some(clip) = rect.clip {
                    result = intersect_bounds(result, clip);
                }
                if let Some(clip) = legacy_clip(element, rect.local) {
                    result = intersect_bounds(result, clip);
                }
                if result == [0.0; 4] {
                    return Some(result);
                }
            }
            // usvg represents <use> positioning as a group transform. Its
            // x/y are geometry in the referencing element's user space.
            if let Some(instance) = node.downcast::<SVGUseElement>() {
                for (axis, length) in [instance.X(cx), instance.Y(cx)].into_iter().enumerate() {
                    if let Ok(value) = length.BaseVal(cx).GetValue(cx) {
                        result[axis] += *value;
                    }
                }
            }
            return Some(result);
        }
        if !fill && !stroke {
            return None;
        }
        let element = node.downcast::<Element>()?;
        let name = &**element.local_name();
        // The paint tree drops paths with no drawable segments. SVG still
        // defines a point at the last move or the sole vertex.
        let single_point = match name {
            "polygon" | "polyline" => {
                let points: String = element.GetAttribute("points".into())?.into();
                let mut vertices = svgtypes::PointsParser::from(points.as_str());
                let first = vertices.next()?;
                vertices.next().is_none().then_some(first)
            },
            "path" => {
                let data: String = element.GetAttribute("d".into())?.into();
                let mut last = None;
                for segment in svgtypes::SimplifyingPathParser::from(data.as_str()) {
                    if let Ok(svgtypes::SimplePathSegment::MoveTo { x, y }) = segment {
                        last = Some((x, y));
                    } else {
                        last = None;
                        break;
                    }
                }
                last
            },
            _ => None,
        };
        if let Some((x, y)) = single_point {
            let (x, y) = (x as f32, y as f32);
            return (x.is_finite() && y.is_finite()).then_some([x, y, 0., 0.]);
        }

        // A shape inside a definition or a hidden ancestor still has its
        // own user-space bounds. Measure it separately without contributing
        // to the painted parent's bounds or client rects.
        if !matches!(
            name,
            "rect" | "circle" | "ellipse" | "line" | "path" | "polygon" | "polyline" | "g"
        ) {
            return None;
        }
        let viewport =
            self.owner_window()
                .box_area_query(cx, self.upcast(), BoxAreaType::Content, true)?;
        let shape = Node::clone(
            cx,
            node,
            None,
            crate::dom::node::CloneChildrenFlag::CloneChildren,
            None,
        );
        let target = shape.downcast::<Element>()?;
        target.set_attribute(cx, &local_name!("id"), AttrValue::Atom("measured".into()));
        let xml = shape.xml_serialize(TraversalScope::IncludeNode).ok()?;
        let document = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}">{}</svg>"#,
            viewport.size.width.to_f32_px().max(f32::EPSILON),
            viewport.size.height.to_f32_px().max(f32::EPSILON),
            String::from(xml)
        );
        let tree = self.parse_geometry(&document)?;
        let graphic = tree.node_by_id("measured")?;
        let rect = if stroke {
            graphic.stroke_bounding_box()?
        } else {
            graphic.bounding_box()?
        };
        Some([rect.x(), rect.y(), rect.width(), rect.height()])
    }
}
