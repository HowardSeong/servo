/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::JSContext;
use js::rust::HandleObject;
use net_traits::image_cache::{Image, RasterizationResult};
use script_bindings::cell::DomRefCell;
use style::Atom;
use style::attr::AttrValue;
use webrender_api::units::DeviceIntSize;

use crate::dom::bindings::codegen::Bindings::HTMLImageElementBinding::HTMLImageElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element, ElementCreator};
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::htmlimageelement::HTMLImageElement;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{BindContext, Node, NodeTraits, UnbindContext};
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;

/// <https://svgwg.org/svg2-draft/embedded.html#Placement>
const DEFAULT_WIDTH: u32 = 300;
const DEFAULT_HEIGHT: u32 = 150;

#[dom_struct]
pub(crate) struct SVGImageElement {
    svggraphicselement: SVGGraphicsElement,
    loader: MutNullableDom<HTMLImageElement>,
    raster_url: DomRefCell<Option<String>>,
}

impl SVGImageElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGImageElement {
        SVGImageElement {
            loader: Default::default(),
            raster_url: Default::default(),
            svggraphicselement: SVGGraphicsElement::new_inherited(local_name, prefix, document),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGImageElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGImageElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }

    /// <https://svgwg.org/svg2-draft/linking.html#processingURL>
    fn fetch_image_resource(&self, cx: &mut JSContext) {
        self.detach_loader();
        // Serialization and geometry work on detached copies. Only the live
        // element may initiate a request or dispatch events.
        if !self.upcast::<Node>().is_connected() {
            return;
        }
        let element = self.upcast::<Element>();
        let Some(href) = element
            .get_attribute_string_value(&local_name!("href"))
            .or_else(|| {
                element.get_attribute_string_value_with_namespace(&ns!(xlink), &local_name!("href"))
            })
        else {
            return;
        };
        let loader = HTMLImageElement::new(
            cx,
            local_name!("img"),
            None,
            &self.owner_document(),
            None,
            ElementCreator::ScriptCreated,
        );
        if let Some(mode) = element.get_attribute_string_value(&local_name!("crossorigin")) {
            loader.SetCrossOrigin(cx, Some(mode.into()));
        }
        self.loader.set(Some(&loader));
        loader.set_svg_owner(Some(self));
        loader.SetSrc(cx, USVString(href));
    }

    fn detach_loader(&self) {
        if let Some(loader) = self.loader.get() {
            loader.set_svg_owner(None);
            self.loader.set(None);
        }
        self.raster_url.borrow_mut().take();
    }

    pub(crate) fn image_finished(
        &self,
        cx: &mut JSContext,
        loader: &HTMLImageElement,
        event: Atom,
    ) {
        if self.loader.get().as_deref() != Some(loader) {
            return;
        }
        // The standalone rasterizer cannot fetch document URLs. Encode only
        // the decoded pixels from the accepted request, once per response.
        if event == atom!("load")
            && let Some(image) = loader.image_data()
        {
            let mut snapshot = match image {
                Image::Raster(raster) => raster.as_snapshot(),
                Image::Vector(vector) => {
                    let window = self.owner_window();
                    let cache = window.image_cache();
                    let size = DeviceIntSize::new(
                        loader.NaturalWidth() as i32,
                        loader.NaturalHeight() as i32,
                    );
                    match cache.rasterize_vector_image(vector.id, size, None) {
                        RasterizationResult::Image(raster) => raster.as_snapshot(),
                        RasterizationResult::PendingRasterization => {
                            let owner = Trusted::new(self);
                            let request = Trusted::new(loader);
                            let tasks = window
                                .as_global_scope()
                                .task_manager()
                                .networking_task_source()
                                .to_sendable();
                            cache.add_rasterization_complete_listener(
                                window.pipeline_id(), vector.id, size, Box::new(move |_| {
                                    let owner = owner.clone();
                                    let request = request.clone();
                                    tasks.queue(task!(svg_image_rasterized: move |cx| {
                                        owner.root().image_finished(cx, &request.root(), atom!("load"));
                                    }));
                                }),
                            );
                            return;
                        },
                        RasterizationResult::InvalidSvgParameters => {
                            self.image_finished(cx, loader, atom!("error"));
                            return;
                        },
                    }
                },
            };
            let mut url = String::from("data:image/png;base64,");
            let mut encoder = base64::write::EncoderStringWriter::from_consumer(
                &mut url,
                &base64::engine::general_purpose::STANDARD,
            );
            if snapshot
                .encode_for_mime_type(&pixels::EncodedImageType::Png, None, &mut encoder)
                .is_err()
            {
                self.image_finished(cx, loader, atom!("error"));
                return;
            }
            encoder.into_inner();
            *self.raster_url.borrow_mut() = Some(url);
        }
        self.upcast::<SVGElement>()
            .invalidate_enclosing_images(cx.no_gc());
        self.upcast::<EventTarget>().fire_event(cx, event);
    }

    pub(super) fn resolve_image_copy(&self, cx: &mut JSContext, target: &Element, for_paint: bool) {
        // Do not hand an unverified data URL (including an xlink fallback)
        // to usvg while a request is pending or after CSP/CORS rejection.
        target.remove_attribute(cx, &ns!(), &local_name!("href"));
        target.remove_attribute(cx, &ns!(xlink), &local_name!("href"));
        let Some(loader) = self.loader.get() else {
            return;
        };
        let (width, height) = (loader.NaturalWidth() as f64, loader.NaturalHeight() as f64);
        if width == 0.0 || height == 0.0 {
            return;
        }
        if for_paint && let Some(url) = self.raster_url.borrow().as_ref() {
            target.set_attribute(cx, &local_name!("href"), AttrValue::String(url.clone()));
        }
        // Preserve relative units for the SVG layout engine. Only resolve
        // auto dimensions when the other axis has a known pixel length.
        let dimension = |name: &LocalName| {
            let raw = target.get_attribute_string_value(name).unwrap_or_default();
            let value = raw.trim();
            if value.is_empty() || value == "auto" || value.starts_with('-') {
                return Some(None);
            }
            let size = value
                .strip_suffix("px")
                .unwrap_or(value)
                .parse::<f64>()
                .ok()?;
            size.is_finite().then_some(Some(size))
        };
        let (Some(specified_width), Some(specified_height)) = (
            dimension(&local_name!("width")),
            dimension(&local_name!("height")),
        ) else {
            return;
        };
        if specified_width.is_none() {
            target.set_attribute(
                cx,
                &local_name!("width"),
                AttrValue::String(
                    (specified_height.unwrap_or(height) * width / height).to_string(),
                ),
            );
        }
        if specified_height.is_none() {
            target.set_attribute(
                cx,
                &local_name!("height"),
                AttrValue::String((specified_width.unwrap_or(width) * height / width).to_string()),
            );
        }
    }
}

impl VirtualMethods for SVGImageElement {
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
        if (attr.local_name() == &local_name!("href")
            && (attr.namespace() == &ns!()
                || (attr.namespace() == &ns!(xlink)
                    && !self.upcast::<Element>().has_attribute(&local_name!("href")))))
            || (attr.local_name() == &local_name!("crossorigin") && attr.namespace() == &ns!())
        {
            self.fetch_image_resource(cx);
        }
    }

    fn bind_to_tree(&self, cx: &mut JSContext, context: &BindContext) {
        self.super_type().unwrap().bind_to_tree(cx, context);
        if context.tree_connected {
            self.fetch_image_resource(cx);
        }
    }

    fn unbind_from_tree(&self, cx: &mut JSContext, context: &UnbindContext<'_>) {
        self.super_type().unwrap().unbind_from_tree(cx, context);
        self.detach_loader();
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
            local_name!("width") => AttrValue::from_u32(value.into(), DEFAULT_WIDTH),
            local_name!("height") => AttrValue::from_u32(value.into(), DEFAULT_HEIGHT),
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }
}
