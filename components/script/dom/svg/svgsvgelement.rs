/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;

use app_units::Au;
use atomic_refcell::AtomicRefCell;
use base64::Engine as _;
use cssparser::Parser;
use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use layout_api::{BoxAreaType, SVGElementData};
use servo_url::ServoUrl;
use style::attr::{AttrValue, parse_double};
use style::parser::ParserContext;
use style::properties::generated::LonghandId;
use style::properties::{PropertyDeclaration, PropertyDeclarationId};
use style::str::char_is_whitespace;
use style::stylesheets::Origin;
use style::values::specified::LengthPercentage;
use style_traits::ParsingMode;
use uuid::Uuid;
use xml5ever::serialize::TraversalScope;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::SVGSVGElementBinding::SVGSVGElementMethods;
use crate::dom::bindings::codegen::UnionTypes::TrustedHTMLOrTrustedScriptOrTrustedScriptURLOrString as TrustedTypeOrString;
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
use crate::dom::svg::svgangle::SVGAngle;
use crate::dom::svg::svganimatedlength::SVGAnimatedLength;
use crate::dom::svg::svganimatedrect::SVGAnimatedRect;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;
use crate::dom::svg::svglength::SVGLength;
use crate::dom::svg::svgmatrix::SVGMatrix;
use crate::dom::svg::svgnumber::SVGNumber;
use crate::dom::svg::svgpoint::SVGPoint;
use crate::dom::svg::svgrect::SVGRect;

mod bounds;
mod paint;
mod presentation;
use self::bounds::GraphicsBounds;

#[dom_struct]
pub(crate) struct SVGSVGElement {
    svggraphicselement: SVGGraphicsElement,
    view_box: MutNullableDom<SVGAnimatedRect>,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    #[no_trace]
    uuid: Uuid,
    viewbox_ratio: Cell<Option<f32>>,
    #[no_trace]
    paint_viewport: Cell<Option<(Au, Au)>>,
    uses_text_fonts: Cell<bool>,
    #[no_trace]
    graphics_bounds: AtomicRefCell<Option<GraphicsBounds>>,
    // Serialized SVG paint runs, indexed by the number of preceding HTML subtrees.
    #[no_trace]
    cached_paint_sources: AtomicRefCell<Option<Result<Vec<(layout_api::SVGPaintLayer, ServoUrl)>, ()>>>,
}

impl SVGSVGElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGSVGElement {
        SVGSVGElement {
            view_box: Default::default(),
            x: Default::default(),
            y: Default::default(),
            width: Default::default(),
            height: Default::default(),
            svggraphicselement: SVGGraphicsElement::new_inherited(local_name, prefix, document),
            uuid: Uuid::new_v4(),
            viewbox_ratio: Default::default(),
            paint_viewport: Default::default(),
            uses_text_fonts: Cell::new(false),
            graphics_bounds: Default::default(),
            cached_paint_sources: Default::default(),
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

    fn image_copy(&self, cx: &mut JSContext, for_paint: bool) -> Option<DomRoot<Node>> {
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
        self.uses_text_fonts.set(false);
        self.resolve_document_context(cx, &cloned_node, for_paint);
        self.process_use_elements(cx, &cloned_node);
        Some(cloned_node)
    }

    /// Returns whether layout must consume a new serialization result.
    pub(crate) fn serialize_and_cache_subtree(&self, cx: &mut JSContext) -> bool {
        let Some(cloned_node) = self.image_copy(cx, true) else {
            *self.cached_paint_sources.borrow_mut() = Some(Err(()));
            return true;
        };
        // Use the final CSS content box, after flex/grid sizing. Query the
        // just-completed layout without starting a nested reflow.
        let viewport = self
            .owner_window()
            .box_area_query_without_reflow(self.upcast(), BoxAreaType::Content, true)
            .map(|rect| (rect.size.width, rect.size.height));
        self.paint_viewport.set(viewport);
        if let Some((width, height)) = viewport {
            let root = cloned_node.downcast::<Element>().unwrap();
            for (name, length) in [(local_name!("width"), width), (local_name!("height"), height)] {
                root.set_attribute(
                    cx,
                    &name,
                    AttrValue::String(length.to_f32_px().to_string().into()),
                );
            }
        }
        let user_size = self.upcast::<Element>().GetAttribute("viewBox".into())
            .and_then(|value| self.view_box_dimensions(&value))
            .or_else(|| viewport.map(|(w, h)| (w.to_f32_px(), h.to_f32_px())));
        let sources = paint::paint_sources(cx, &cloned_node, self.upcast(), user_size);
        if self.cached_paint_sources.borrow().as_ref() == Some(&sources) {
            return false;
        }
        if self.cached_paint_sources.borrow().is_some() {
            self.invalidate_cached_serialized_subtree_and_rasterization_result(cx.no_gc());
        }
        *self.cached_paint_sources.borrow_mut() = Some(sources);
        true
    }

    // SVG text is painted from a serialized image. It therefore bypasses
    // the inline layout pass that requests matching web font subsets.
    fn request_text_fonts(&self, source: &Element) {
        use icu_locale_core::LanguageIdentifier;
        self.uses_text_fonts.set(true);
        let Some(style) = source.style_without_reflow() else {
            return;
        };
        if style.get_display().is_none() {
            return;
        }
        let context = self.owner_window().font_context();
        let font = style.get_font();
        let language = LanguageIdentifier::try_from_locale_bytes(font._x_lang.0.as_bytes())
            .unwrap_or(LanguageIdentifier::UNKNOWN)
            .language;
        let group = context.font_group(servo_arc::Arc::new(font.clone()));
        let text: String = source.upcast::<Node>().child_text_content().into();
        let mut characters = text.chars().peekable();
        let mut requested = rustc_hash::FxHashSet::default();
        while let Some(character) = characters.next() {
            let next = characters.peek().copied();
            if requested.insert((character, next)) {
                let _ = group.find_by_codepoint(&context, character, next, language);
            }
        }
    }

    /// Returns whether this image contains text.
    pub(crate) fn invalidate_text_fonts(&self, no_gc: &NoGC) -> bool {
        let uses_text_fonts = self.uses_text_fonts.get();
        if uses_text_fonts {
            self.invalidate_cached_descendants(no_gc);
        }
        uses_text_fonts
    }

    // The standalone SVG rasterizer cannot see custom properties
    // inherited from the embedding document. Keep the live attributes
    // intact and materialize their computed values on the image copy.
    fn resolve_document_context(&self, cx: &mut JSContext, copy: &Node, for_paint: bool) {
        let document = self.owner_document();
        let has_style_sheet = copy.traverse_preorder(ShadowIncluding::No).any(|node| {
            node.is::<crate::dom::svg::svgstyleelement::SVGStyleElement>()
        });
        let original = self.upcast::<Node>().traverse_preorder(ShadowIncluding::No);
        for (source, target) in original.zip(copy.traverse_preorder(ShadowIncluding::No)) {
            let Some(svg) = source.downcast::<SVGElement>() else {
                continue;
            };
            let source = svg.upcast::<Element>();
            let Some(target) = target.downcast::<Element>() else {
                continue;
            };
            let parent = (!std::ptr::eq(source, self.upcast::<Element>()))
                .then(|| source.upcast::<Node>().GetParentElement())
                .flatten();
            presentation::write_computed_style(
                cx,
                source,
                parent.as_deref(),
                target,
                has_style_sheet,
                for_paint,
            );
            // Keep paint boundaries in step with the flat-tree walk in
            // layout, including groups hidden by an external stylesheet.
            if for_paint && matches!(&**source.local_name(), "g" | "a" | "foreignObject") &&
                let Some(style) = source.style_without_reflow()
            {
                let display = LocalName::from("display");
                if style.get_display().is_none() {
                    target.set_attribute(cx, &display, AttrValue::String("none".into()));
                } else if target.GetAttribute("display".into()).is_some_and(|v| v.str() == "none") {
                    target.remove_attribute_by_name(cx, &display);
                }
            }
            if let Some(image) =
                source.downcast::<crate::dom::svg::svgimageelement::SVGImageElement>()
            {
                image.resolve_image_copy(cx, target, for_paint);
            }
            if matches!(&**source.local_name(), "text" | "tspan" | "textPath") {
                self.request_text_fonts(source);
                // The standalone SVG has no access to stylesheets outside the
                // SVG subtree. Use the same resolved font for paint and geometry.
                if let Some(style) = source.style_without_reflow() {
                    for property in [
                        LonghandId::FontFamily,
                        LonghandId::FontSize,
                        LonghandId::FontStyle,
                        LonghandId::FontWeight,
                        LonghandId::FontVariantLigatures,
                        LonghandId::LetterSpacing,
                        LonghandId::WordSpacing,
                        LonghandId::Direction,
                        LonghandId::WritingMode,
                        LonghandId::TextOrientation,
                    ] {
                        let value = style
                            .computed_value_to_string(PropertyDeclarationId::Longhand(property));
                        target.set_attribute(
                            cx,
                            &LocalName::from(property.name()),
                            AttrValue::String(value.into()),
                        );
                    }
                    if style.get_display().is_none() {
                        target.set_attribute(
                            cx,
                            &LocalName::from("display"),
                            AttrValue::String("none".into()),
                        );
                    }
                }
            }
            // Both object geometry and rasterization consume this copy. usvg
            // otherwise uses its own default locale instead of navigator.language.
            if source.has_attribute(&LocalName::from("systemLanguage"))
                && let Some(tags) = source.GetAttribute("systemLanguage".into())
            {
                let language = crate::dom::navigatorinfo::Language();
                let language = language.str();
                let matches = tags.str().split(',').any(|tag| {
                    let tag = tag.trim_ascii();
                    tag.get(..language.len())
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&language))
                        && (tag.len() == language.len()
                            || tag.as_bytes().get(language.len()) == Some(&b'-'))
                });
                if matches {
                    target.RemoveAttribute(cx, "systemLanguage".into());
                } else {
                    let _ = target.SetAttribute(
                        cx,
                        "systemLanguage".into(),
                        TrustedTypeOrString::String(DOMString::new()),
                    );
                }
            }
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
        if self.cached_paint_sources.borrow().is_some() {
            self.invalidate_cached_serialized_subtree_and_rasterization_result(no_gc);
        }
    }

    fn invalidate_cached_serialized_subtree_and_rasterization_result(&self, no_gc: &NoGC) {
        *self.graphics_bounds.borrow_mut() = None;
        let owner_window = self.owner_window();
        if let Some(Ok(sources)) = &*self.cached_paint_sources.borrow() {
            for (position, url) in sources {
                let id = layout_api::SVGElementData::layer_id(self.uuid, *position);
                owner_window.image_cache().evict_rasterized_image(&id);
                owner_window.layout_mut().remove_cached_image(url);
                owner_window.image_cache().evict_completed_image(
                    url, owner_window.origin().immutable(), &None,
                );
            }
        }

        *self.cached_paint_sources.borrow_mut() = None;
        self.upcast::<Node>().dirty(no_gc, NodeDamage::Other);
    }

    /// <https://www.w3.org/TR/SVG11/coords.html#ViewBoxAttribute>
    pub fn ratio_from_view_box(&self, view_box: Option<&DOMString>) -> Option<f32> {
        let (width, height) = self.view_box_dimensions(view_box?)?;
        Some(width / height)
    }

    pub(crate) fn view_box_dimensions(&self, view_box: &DOMString) -> Option<(f32, f32)> {
        let [_, _, width, height] = Self::parse_view_box(view_box)?;
        if width < 0. || height < 0. {
            Console::error_to_console(
                &self.global(),
                "ViewBox does not have valid dimension".into(),
            );
        }
        (width > 0. && height > 0.).then_some((width, height))
    }

    // Zero dimensions suppress painting, but remain observable in the DOM.
    pub(crate) fn parse_view_box(view_box: &DOMString) -> Option<[f32; 4]> {
        let text = view_box.str();
        let mut parts = text
            .split(|c| char_is_whitespace(c) || c == ',')
            .filter(|part| !part.is_empty());
        let mut values = [0.; 4];
        for value in &mut values {
            *value = parse_double(parts.next()?).ok()? as f32;
            if !value.is_finite() {
                return None;
            }
        }
        parts.next().is_none().then_some(values)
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
                .cached_paint_sources
                .borrow()
                .clone(),
            width,
            height,
            viewport: self.unsafe_get().paint_viewport.get(),
            view_box_ratio,
            svg_id,
        }
    }
}

impl SVGSVGElementMethods<crate::DomTypeHolder> for SVGSVGElement {
    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__getElementById>
    fn GetElementById(&self, id: DOMString) -> Option<DomRoot<Element>> {
        if id.is_empty() {
            return None;
        }
        // A document-wide id lookup can select a duplicate outside this SVG.
        self.upcast::<Node>()
            .traverse_preorder(ShadowIncluding::No)
            .skip(1)
            .filter_map(DomRoot::downcast::<Element>)
            .find(|element| element.get_id().is_some_and(|value| &*value == &*id))
    }

    fn ViewBox(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedRect> {
        self.view_box
            .or_init(|| SVGAnimatedRect::new(cx, self.upcast()))
    }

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
        if attr.local_name() == &local_name!("viewBox")
            && matches!(mutation, AttributeMutation::Removed)
        {
            self.viewbox_ratio.set(None);
        }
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
