/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;

use app_units::Au;
use atomic_refcell::AtomicRefCell;
use euclid::{Point2D, Rect, Size2D};
use resvg::usvg;
use rustc_hash::FxHashMap;
use style_traits::CSSPixel;
use base64::Engine as _;
use cssparser::Parser;
use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use layout_api::SVGElementData;
use servo_url::ServoUrl;
use style::attr::{AttrValue, parse_double};
use style::parser::ParserContext;
use style::properties::{PropertyDeclaration, PropertyDeclarationId};
use style::str::char_is_whitespace;
use style::stylesheets::Origin;
use style::values::specified::LengthPercentage;
use style_traits::ParsingMode;
use uuid::Uuid;
use xml5ever::serialize::TraversalScope;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::SVGSVGElementBinding::SVGSVGElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::bindings::root::{DomRoot, LayoutDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::console::Console;
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{
    ChildrenMutation, CloneChildrenFlag, Node, NodeDamage, NodeTraits, UnbindContext,
};
use crate::dom::svg::svganimatedlength::SVGAnimatedLength;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;
use crate::dom::svg::svglength::SVGLength;
use crate::dom::svg::svgmatrix::SVGMatrix;
use crate::dom::svg::svgnumber::SVGNumber;
use crate::dom::svg::svgangle::SVGAngle;
use crate::dom::svg::svgpoint::SVGPoint;
use crate::dom::svg::svgrect::SVGRect;

/// Geometry relative to the replaced SVG's content origin. Scrolling and
/// repositioning the outer box do not require reparsing the graphics tree.
#[derive(MallocSizeOf)]
struct GraphicsBounds {
    size: Size2D<Au, CSSPixel>,
    rects: FxHashMap<usize, Rect<Au, CSSPixel>>,
}

#[dom_struct]
pub(crate) struct SVGSVGElement {
    svggraphicselement: SVGGraphicsElement,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    #[no_trace]
    uuid: Uuid,
    viewbox_ratio: Cell<Option<f32>>,
    #[no_trace]
    graphics_bounds: AtomicRefCell<Option<GraphicsBounds>>,
    // The XML source of subtree rooted at this SVG element, serialized into
    // a base64 encoded `data:` url. This is cached to avoid recomputation
    // on each layout and must be invalidated when the subtree changes.
    #[no_trace]
    cached_serialized_data_url: AtomicRefCell<Option<Result<ServoUrl, ()>>>,
}

impl SVGSVGElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGSVGElement {
        SVGSVGElement {
            x: Default::default(),
            y: Default::default(),
            width: Default::default(),
            height: Default::default(),
            svggraphicselement: SVGGraphicsElement::new_inherited(local_name, prefix, document),
            uuid: Uuid::new_v4(),
            viewbox_ratio: Default::default(),
            graphics_bounds: Default::default(),
            cached_serialized_data_url: Default::default(),
        }
    }

    #[cfg_attr(crown, allow(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGSVGElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGSVGElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }

    fn image_copy(&self, cx: &mut JSContext) -> Option<DomRoot<Node>> {
        let document_fragment = self.owner_document().CreateDocumentFragment(cx);
        let cloned_node = Node::clone(
            cx,
            self.upcast(),
            None,
            CloneChildrenFlag::CloneChildren,
            None,
        );
        if document_fragment
            .upcast::<Node>()
            .AppendChild(cx, &cloned_node)
            .is_err()
        {
            error!("Unable to clone SVG tree");
            return None;
        }
        self.resolve_presentation_variables(cx, &cloned_node);
        self.process_use_elements(cx, &cloned_node);
        Some(cloned_node)
    }

    fn collect_graphics_bounds(
        &self,
        cx: &mut JSContext,
        size: Size2D<Au, CSSPixel>,
    ) -> Option<GraphicsBounds> {
        let copy = self.image_copy(cx)?;
        let root = copy.downcast::<Element>()?;
        for (name, value) in [
            (local_name!("width"), size.width),
            (local_name!("height"), size.height),
        ] {
            root.set_attribute(
                cx,
                &name,
                AttrValue::String(value.to_f32_px().to_string().into()),
            );
        }

        // Keep fragment references intact. Only the private measurement copy
        // needs identifiers for anonymous shapes and groups.
        let mut keys = FxHashMap::default();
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
            keys.entry(id).or_insert(key);
        }
        let xml: String = copy.xml_serialize(TraversalScope::IncludeNode).ok()?.into();
        let mut resolvers = usvg::Resolvers::default();
        // A geometry query must not open external resources or decode images.
        resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
        resolvers.image_href.resolve_data = Box::new(|_, _, _, _| None);
        let tree = usvg::Tree::from_str(&xml, &usvg::Options::default(), &resolvers).ok()?;
        let mut rects = FxHashMap::default();
        let mut pending = vec![tree.root()];
        while let Some(group) = pending.pop() {
            for node in group.children() {
                if let usvg::Node::Group(child) = node {
                    pending.push(child);
                }
                if let Some(key) = keys.get(node.id())
                    && let Some(bounds) = node.abs_bounding_box()
                {
                    rects.insert(
                        *key,
                        Rect::new(
                            Point2D::new(Au::from_f32_px(bounds.x()), Au::from_f32_px(bounds.y())),
                            Size2D::new(
                                Au::from_f32_px(bounds.width()),
                                Au::from_f32_px(bounds.height()),
                            ),
                        ),
                    );
                }
            }
        }
        Some(GraphicsBounds { size, rects })
    }

    pub(crate) fn graphics_client_rect(
        &self,
        cx: &mut JSContext,
        node: &Node,
    ) -> Option<Rect<Au, CSSPixel>> {
        let viewport = self.upcast::<Node>().content_box(cx)?;
        if viewport.is_empty() {
            return None;
        }
        if self
            .graphics_bounds
            .borrow()
            .as_ref()
            .is_none_or(|cache| cache.size != viewport.size)
        {
            let bounds = self.collect_graphics_bounds(cx, viewport.size)?;
            *self.graphics_bounds.borrow_mut() = Some(bounds);
        }
        let cache = self.graphics_bounds.borrow();
        let rect = cache.as_ref()?.rects.get(&node.to_opaque().0)?;
        Some(rect.translate(viewport.origin.to_vector()))
    }

    /// Returns whether layout must consume a new serialization result.
    pub(crate) fn serialize_and_cache_subtree(&self, cx: &mut JSContext) -> bool {
        let Some(cloned_node) = self.image_copy(cx) else {
            *self.cached_serialized_data_url.borrow_mut() = Some(Err(()));
            return true;
        };
        let Ok(xml_source) = cloned_node.xml_serialize(TraversalScope::IncludeNode) else {
            *self.cached_serialized_data_url.borrow_mut() = Some(Err(()));
            return true;
        };

        let xml_source: String = xml_source.into();
        let base64_encoded_source = base64::engine::general_purpose::STANDARD.encode(xml_source);
        let data_url = format!("data:image/svg+xml;base64,{base64_encoded_source}");
        match ServoUrl::parse(&data_url) {
            Ok(url) => {
                if matches!(&*self.cached_serialized_data_url.borrow(), Some(Ok(old)) if old == &url)
                {
                    return false;
                }
                if self.cached_serialized_data_url.borrow().is_some() {
                    self.invalidate_cached_serialized_subtree_and_rasterization_result(cx.no_gc());
                }
                *self.cached_serialized_data_url.borrow_mut() = Some(Ok(url));
            },
            Err(error) => error!("Unable to parse serialized SVG data url: {error}"),
        };
        true
    }

    // The standalone SVG rasterizer cannot see custom properties
    // inherited from the embedding document. Keep the live attributes
    // intact and materialize their computed values on the image copy.
    fn resolve_presentation_variables(&self, cx: &mut JSContext, copy: &Node) {
        let document = self.owner_document();
        let original = self.upcast::<Node>().traverse_preorder(ShadowIncluding::No);
        for (source, target) in original.zip(copy.traverse_preorder(ShadowIncluding::No)) {
            let Some(svg) = source.downcast::<SVGElement>() else {
                continue;
            };
            let source = svg.upcast::<Element>();
            let Some(target) = target.downcast::<Element>() else {
                continue;
            };
            let attributes = source.attrs().borrow();
            let Some(hints) = attributes.presentational_hints() else {
                continue;
            };
            let values: Vec<_> = {
                let guard = document.style_shared_author_lock().read();
                hints
                    .read_with(&guard)
                    .declarations()
                    .iter()
                    .filter_map(|declaration| {
                        if !matches!(declaration, PropertyDeclaration::WithVariables(_)) {
                            return None;
                        }
                        let PropertyDeclarationId::Longhand(id) = declaration.id() else {
                            return None;
                        };
                        let style = source.style_without_reflow()?;
                        let value = style.computed_value_to_string(declaration.id());
                        Some((LocalName::from(id.name()), value))
                    })
                    .collect()
            };
            drop(attributes);
            for (name, value) in values {
                target.set_attribute(cx, &name, AttrValue::String(value.into()));
            }
        }
    }

    fn process_use_elements(&self, cx: &mut JSContext, root_node: &Node) {
        for node in root_node.traverse_preorder(ShadowIncluding::No) {
            if let Some(element) = node.downcast::<Element>()
                && element.local_name() == &local_name!("use")
            {
                self.process_single_use_element(cx, element, root_node)
            }
        }
    }

    fn process_single_use_element(
        &self,
        cx: &mut JSContext,
        use_element: &Element,
        root_node: &Node,
    ) {
        let href = use_element.get_string_attribute(&local_name!("href"));
        let Some(id_string) = href.str().strip_prefix("#").map(DOMString::from) else {
            return;
        };

        let document = self.upcast::<Node>().owner_doc();
        let Some(referenced_element) = document.GetElementById(cx, id_string) else {
            return;
        };
        let referenced_node = referenced_element.upcast::<Node>();

        // Don't use this node if it doesn't have an `<svg>` ancestor.
        if !referenced_node
            .inclusive_ancestors_unrooted(cx.no_gc(), ShadowIncluding::No)
            .any(|ancestor| ancestor.is::<SVGSVGElement>())
        {
            return;
        };

        // Don't use this node if it already exists within the same `<svg>` element.
        if referenced_node
            .inclusive_ancestors_unrooted(cx.no_gc(), ShadowIncluding::No)
            .any(|ancestor| *ancestor == self.upcast())
        {
            return;
        };

        let cloned_node = Node::clone(
            cx,
            referenced_node,
            None,
            CloneChildrenFlag::CloneChildren,
            None,
        );
        let _ = root_node.AppendChild(cx, &cloned_node);
    }

    pub(crate) fn invalidate_cached_descendants(&self, no_gc: &NoGC) {
        *self.graphics_bounds.borrow_mut() = None;
        if self.cached_serialized_data_url.borrow().is_some() {
            self.invalidate_cached_serialized_subtree_and_rasterization_result(no_gc);
        }
    }

    fn invalidate_cached_serialized_subtree_and_rasterization_result(&self, no_gc: &NoGC) {
        *self.graphics_bounds.borrow_mut() = None;
        let owner_window = self.owner_window();
        owner_window
            .image_cache()
            .evict_rasterized_image(&self.uuid);
        if let Some(Ok(url)) = &*self.cached_serialized_data_url.borrow() {
            owner_window.layout_mut().remove_cached_image(url);
            owner_window.image_cache().evict_completed_image(
                url,
                owner_window.origin().immutable(),
                &None,
            );
        }

        *self.cached_serialized_data_url.borrow_mut() = None;
        self.upcast::<Node>().dirty(no_gc, NodeDamage::Other);
    }

    /// <https://www.w3.org/TR/SVG11/coords.html#ViewBoxAttribute>
    pub fn ratio_from_view_box(&self, view_box: Option<&DOMString>) -> Option<f32> {
        let (width, height) = self.view_box_dimensions(view_box?)?;
        Some(width / height)
    }

    pub(crate) fn view_box_dimensions(&self, view_box: &DOMString) -> Option<(f32, f32)> {
        let view_box_str = view_box.str();
        let mut iter = view_box_str
            .split(|c| char_is_whitespace(c) || c == ',')
            .filter(|part| !part.is_empty());
        let _min_x = iter.next().and_then(|string| parse_double(string).ok())?;
        let _min_y = iter.next().and_then(|string| parse_double(string).ok())?;

        let width = iter.next().and_then(|string| parse_double(string).ok())?;
        if width == 0f64 {
            return None;
        }
        let height = iter.next().and_then(|string| parse_double(string).ok())?;
        if height == 0f64 {
            return None;
        }
        if width < 0f64 || height < 0f64 {
            Console::error_to_console(
                &self.global(),
                "ViewBox does not have valid dimension".into(),
            );
            return None;
        }

        if iter.next().is_none() {
            Some((width as f32, height as f32))
        } else {
            None
        }
    }
}

impl<'dom> LayoutDom<'dom, SVGSVGElement> {
    pub(crate) fn data(self) -> SVGElementData<'dom> {
        let svg_id = self.unsafe_get().uuid;
        let element = self.upcast::<Element>();
        let width = element.get_attr_for_layout(&ns!(), &local_name!("width"));
        let height = element.get_attr_for_layout(&ns!(), &local_name!("height"));
        let view_box_ratio = self.unsafe_get().viewbox_ratio.get();
        SVGElementData {
            source: self
                .unsafe_get()
                .cached_serialized_data_url
                .borrow()
                .clone(),
            width,
            height,
            view_box_ratio,
            svg_id,
        }
    }
}

impl SVGSVGElementMethods<crate::DomTypeHolder> for SVGSVGElement {
    fn X(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.x
            .or_init(|| SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("x")))
    }

    fn Y(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.y
            .or_init(|| SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("y")))
    }

    fn Width(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.width.or_init(|| {
            SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("width"))
        })
    }

    fn Height(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.height.or_init(|| {
            SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("height"))
        })
    }

    fn CreateSVGPoint(&self, cx: &mut JSContext) -> DomRoot<SVGPoint> {
        SVGPoint::new(cx, &self.global())
    }

    fn CreateSVGMatrix(&self, cx: &mut JSContext) -> DomRoot<SVGMatrix> {
        SVGMatrix::new(cx, &self.global())
    }

    fn CreateSVGRect(&self, cx: &mut JSContext) -> DomRoot<SVGRect> {
        SVGRect::new(cx, &self.global())
    }

    fn CreateSVGAngle(&self, cx: &mut JSContext) -> DomRoot<SVGAngle> {
        SVGAngle::new(cx, &self.global(), None, false)
    }

    fn CreateSVGNumber(&self, cx: &mut JSContext) -> DomRoot<SVGNumber> {
        SVGNumber::new(cx, &self.global())
    }

    fn CreateSVGLength(&self, cx: &mut JSContext) -> DomRoot<SVGLength> {
        SVGLength::standalone(cx, &self.global())
    }
}

impl VirtualMethods for SVGSVGElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
    }

    fn attribute_mutated(
        &self,
        cx: &mut js::context::JSContext,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        self.super_type()
            .unwrap()
            .attribute_mutated(cx, attr, mutation);

        self.invalidate_cached_serialized_subtree_and_rasterization_result(cx.no_gc());
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        match attr.local_name() {
            &local_name!("width") | &local_name!("height") => true,
            _ => self
                .super_type()
                .unwrap()
                .attribute_affects_presentational_hints(attr),
        }
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match *name {
            local_name!("width") | local_name!("height") => {
                let value = &value.str();
                let parser = &mut Parser::new(value);
                let doc = self.owner_document();
                let url = doc.url().into_url().into();
                let context = ParserContext::new(
                    Origin::Author,
                    &url,
                    None,
                    ParsingMode::ALLOW_UNITLESS_LENGTH,
                    doc.quirks_mode(),
                    /* namespaces = */ Default::default(),
                    None,
                    None,
                    /* attr_taint = */ Default::default(),
                );
                let val = LengthPercentage::parse_quirky(
                    &context,
                    parser,
                    style::values::specified::AllowQuirks::Always,
                );
                AttrValue::LengthPercentage(value.to_string(), val.ok())
            },

            local_name!("viewBox") => {
                let viewbox_ratio = self.ratio_from_view_box(Some(&value));
                self.viewbox_ratio.set(viewbox_ratio);
                self.super_type()
                    .unwrap()
                    .parse_plain_attribute(name, value)
            },
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }

    fn children_changed(&self, cx: &mut JSContext, mutation: &ChildrenMutation) {
        if let Some(super_type) = self.super_type() {
            super_type.children_changed(cx, mutation);
        }

        self.invalidate_cached_serialized_subtree_and_rasterization_result(cx.no_gc());
    }

    fn unbind_from_tree(&self, cx: &mut js::context::JSContext, context: &UnbindContext<'_>) {
        if let Some(s) = self.super_type() {
            s.unbind_from_tree(cx, context);
        }

        self.invalidate_cached_serialized_subtree_and_rasterization_result(cx.no_gc());
    }
}
