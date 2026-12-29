/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::csp::{GlobalCspReporting, Violation};
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::node::node::NodeTraits;
use crate::dom::node::{BindContext, UnbindContext};
use crate::dom::performanceresourcetiming::InitiatorType;
use crate::event_loop::document_loader::DocumentLoader;
use crate::fetch::fetch::{RequestWithGlobalScope, create_a_potential_cors_request};
use crate::fetch::network_listener::{self, FetchResponseListener, ResourceTimingListener};
use bytes::Bytes;
use content_security_policy::Destination;
use net_traits::fetch::fetch_controller::FetchController;
use net_traits::request::RequestId;
use net_traits::{FetchMetadata, NetworkError, ResourceFetchTiming};
use servo_url::ServoUrl;
use std::cell::Cell;
use std::default::Default;
use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use pixels::RasterImage;
use script_bindings::cell::DomRefCell;
use script_bindings::dom::UnrootedDom;
use servo_arc::Arc;
use style::attr::{AttrValue, LengthOrPercentageOrAuto};

use crate::dom::bindings::codegen::Bindings::HTMLObjectElementBinding::HTMLObjectElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, LayoutDom, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::html::htmlformelement::{FormControl, HTMLFormElement};
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::validation::Validatable;
use crate::dom::validitystate::{ValidityState, ValidityStateData};

#[dom_struct]
pub(crate) struct HTMLObjectElement {
    htmlelement: HTMLElement,
    #[no_trace]
    #[conditional_malloc_size_of]
    image: DomRefCell<Option<Arc<RasterImage>>>,
    form_owner: MutNullableDom<HTMLFormElement>,
    validity_state: ValidityStateData,
    svg_document: MutNullableDom<Document>,
    generation: Cell<u64>,
    #[no_trace]
    #[ignore_malloc_size_of = "Network handle"]
    controller: DomRefCell<Option<FetchController>>,
}

impl HTMLObjectElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> HTMLObjectElement {
        HTMLObjectElement {
            htmlelement: HTMLElement::new_inherited(local_name, prefix, document),
            image: DomRefCell::new(None),
            form_owner: Default::default(),
            validity_state: Default::default(),
            svg_document: Default::default(),
            generation: Cell::new(0),
            controller: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<HTMLObjectElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(HTMLObjectElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl HTMLObjectElement {
    fn invalidate_resource(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.svg_document.set(None);
        if let Some(mut controller) = self.controller.take() {
            controller.abort();
        }
    }

    // Initial support is limited to inactive same-origin SVG documents.
    fn process_data_url(&self, cx: &mut JSContext) {
        self.invalidate_resource();
        if !self
            .upcast::<Node>()
            .is_connected_with_browsing_context(cx.no_gc())
        {
            return;
        }
        let element = self.upcast::<Element>();
        let document = self.owner_document();
        let Some(data) = element.get_attribute_string_value(&local_name!("data")) else {
            return;
        };
        let declared = element
            .get_attribute_string_value(&local_name!("type"))
            .unwrap_or_default();
        if data.trim().is_empty()
            || (!declared.is_empty() && !declared.eq_ignore_ascii_case("image/svg+xml"))
        {
            return;
        }
        let Ok(url) = document.base_url().join(&data) else {
            return;
        };
        if !matches!(url.scheme(), "http" | "https")
            || document.origin().immutable() != &url.origin()
        {
            return;
        }
        let global = self.global();
        let request = create_a_potential_cors_request(
            Some(document.webview_id()),
            url.clone(),
            Destination::Object,
            None,
            Some(true),
            global.get_referrer(),
        )
        .with_global_scope(&global);
        let listener = ObjectDocumentListener {
            element: Trusted::new(self),
            generation: self.generation.get(),
            url,
            svg_url: None,
            payload: Vec::new(),
        };
        *self.controller.borrow_mut() = Some(FetchController::new(
            request.id,
            false,
            global.core_resource_thread(),
        ));
        document.fetch_background(request, listener);
    }
}

struct ObjectDocumentListener {
    element: Trusted<HTMLObjectElement>,
    generation: u64,
    url: ServoUrl,
    svg_url: Option<ServoUrl>,
    payload: Vec<u8>,
}

impl FetchResponseListener for ObjectDocumentListener {
    fn process_request_body(&mut self, _: &GlobalScope, _: RequestId) {}

    fn process_response(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        response: Result<FetchMetadata, NetworkError>,
    ) {
        let Ok(response) = response else { return };
        let metadata = response.metadata();
        let Some(content_type) = metadata.content_type.clone() else {
            return;
        };
        let mime: mime::Mime = content_type.into_inner().into();
        if metadata.status.is_success()
            && mime.essence_str() == "image/svg+xml"
            && self.url.origin() == metadata.final_url.origin()
        {
            self.svg_url = Some(metadata.final_url.clone());
        }
    }

    fn process_response_chunk(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        data: Bytes,
    ) {
        if self.svg_url.is_some() {
            self.payload.extend_from_slice(&data);
        }
    }

    fn process_response_eof(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        _: RequestId,
        status: Result<(), NetworkError>,
        timing: ResourceFetchTiming,
    ) {
        network_listener::submit_timing(cx, global, &self, &status, &timing);
        let element = self.element.root();
        if element.generation.get() != self.generation {
            return;
        }
        element.controller.take();
        let document = element.owner_document();
        let svg = self
            .svg_url
            .filter(|url| {
                status.is_ok() && document.origin().immutable() == &url.origin()
            })
            .and_then(|url| {
                let markup = str::from_utf8(&self.payload).ok()?;
                let loader = DocumentLoader::new(&document.loader());
                let parsed = crate::dom::document::domparser::parse_inactive_xml(
                    cx,
                    &document,
                    url,
                    "image/svg+xml".parse().unwrap(),
                    loader,
                    markup.trim_start_matches('\u{feff}').into(),
                );
                use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
                let root = parsed.GetDocumentElement()?;
                (root.local_name() == &local_name!("svg") && root.namespace() == &ns!(svg))
                    .then_some(parsed)
            });
        if element.generation.get() != self.generation {
            return;
        }
        element.svg_document.set(svg.as_deref());
        let event = if svg.is_some() {
            atom!("load")
        } else {
            atom!("error")
        };
        element.upcast::<EventTarget>().fire_event(cx, event);
    }

    fn process_csp_violations(
        &mut self,
        cx: &mut JSContext,
        global: &GlobalScope,
        _: RequestId,
        violations: Vec<Violation>,
    ) {
        global.report_csp_violations(cx, violations, None, None);
    }

    fn should_invoke(&self) -> bool {
        self.element.root().generation.get() == self.generation
    }
}

impl ResourceTimingListener for ObjectDocumentListener {
    fn resource_timing_information(&self) -> (InitiatorType, ServoUrl) {
        (
            InitiatorType::LocalName(local_name!("object")),
            self.url.clone(),
        )
    }
}

impl HTMLObjectElementMethods<crate::DomTypeHolder> for HTMLObjectElement {
    fn GetContentDocument(&self) -> Option<DomRoot<Document>> {
        let document = self.svg_document.get()?;
        let owner = self.owner_document();
        let same_origin = owner.origin().same_origin_domain(&document.origin());
        same_origin.then_some(document)
    }

    fn GetSVGDocument(&self) -> Option<DomRoot<Document>> {
        self.GetContentDocument()
    }

    // <https://html.spec.whatwg.org/multipage/#dom-object-data>
    make_url_getter!(Data, "data");
    make_url_setter!(SetData, "data");

    // <https://html.spec.whatwg.org/multipage/#dom-object-name>
    make_getter!(Name, "name");
    make_atomic_setter!(SetName, "name");

    // https://html.spec.whatwg.org/multipage/#dom-object-type
    make_getter!(Type, "type");

    // https://html.spec.whatwg.org/multipage/#dom-object-type
    make_setter!(SetType, "type");

    // https://html.spec.whatwg.org/multipage/#dom-object-usemap
    make_getter!(UseMap, "usemap");

    // https://html.spec.whatwg.org/multipage/#dom-object-usemap
    make_setter!(SetUseMap, "usemap");

    // <https://html.spec.whatwg.org/multipage/#dom-object-width>
    make_getter!(Width, "width");
    // <https://html.spec.whatwg.org/multipage/#dom-object-width>
    make_dimension_setter!(SetWidth, "width");

    // <https://html.spec.whatwg.org/multipage/#dom-object-height>
    make_getter!(Height, "height");
    // <https://html.spec.whatwg.org/multipage/#dom-object-height>
    make_dimension_setter!(SetHeight, "height");

    // https://html.spec.whatwg.org/multipage/#dom-object-hspace
    make_dimension_uint_getter!(Hspace, "hspace");
    // https://html.spec.whatwg.org/multipage/#dom-object-hspace
    make_dimension_uint_setter!(SetHspace, "hspace");

    // https://html.spec.whatwg.org/multipage/#dom-object-vspace
    make_dimension_uint_getter!(Vspace, "vspace");
    // https://html.spec.whatwg.org/multipage/#dom-object-vspace
    make_dimension_uint_setter!(SetVspace, "vspace");

    /// <https://html.spec.whatwg.org/multipage/#dom-fae-form>
    fn GetForm(&self) -> Option<DomRoot<HTMLFormElement>> {
        self.form_owner()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-willvalidate>
    fn WillValidate(&self, no_gc: &NoGC) -> bool {
        self.is_instance_validatable(no_gc)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-validity>
    fn Validity(&self, cx: &mut JSContext) -> DomRoot<ValidityState> {
        self.validity_state(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-checkvalidity>
    fn CheckValidity(&self, cx: &mut JSContext) -> bool {
        self.check_validity(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-reportvalidity>
    fn ReportValidity(&self, cx: &mut JSContext) -> bool {
        self.report_validity(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-validationmessage>
    fn ValidationMessage(&self, cx: &mut JSContext) -> DOMString {
        self.validation_message(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-setcustomvalidity>
    fn SetCustomValidity(&self, cx: &mut JSContext, error: DOMString) {
        self.set_custom_error_message(cx, error);
    }
}

impl Validatable for HTMLObjectElement {
    fn as_element(&self) -> &Element {
        self.upcast()
    }

    fn validity_data(&self) -> &ValidityStateData {
        &self.validity_state
    }

    fn is_instance_validatable(&self, _no_gc: &NoGC) -> bool {
        // https://html.spec.whatwg.org/multipage/#the-object-element%3Abarred-from-constraint-validation
        false
    }
}

impl VirtualMethods for HTMLObjectElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<HTMLElement>() as &dyn VirtualMethods)
    }

    fn bind_to_tree(&self, cx: &mut JSContext, context: &BindContext) {
        self.super_type().unwrap().bind_to_tree(cx, context);
        self.process_data_url(cx);
    }

    fn unbind_from_tree(&self, cx: &mut JSContext, context: &UnbindContext) {
        self.invalidate_resource();
        self.super_type().unwrap().unbind_from_tree(cx, context);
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
        match *attr.local_name() {
            local_name!("data") | local_name!("type") => self.process_data_url(cx),
            local_name!("form") => {
                self.form_attribute_mutated(cx, mutation);
            },
            _ => {},
        }
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match *name {
            local_name!("width")
            | local_name!("height")
            | local_name!("hspace")
            | local_name!("vspace") => AttrValue::from_dimension(value.into()),
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        match attr.local_name() {
            &local_name!("width")
            | &local_name!("height")
            | &local_name!("hspace")
            | &local_name!("vspace") => true,
            _ => self
                .super_type()
                .unwrap()
                .attribute_affects_presentational_hints(attr),
        }
    }
}

impl FormControl for HTMLObjectElement {
    fn form_owner(&self) -> Option<DomRoot<HTMLFormElement>> {
        self.form_owner.get()
    }

    fn form_owner_unrooted<'a>(&self, no_gc: &'a NoGC) -> Option<UnrootedDom<'a, HTMLFormElement>> {
        self.form_owner.get_unrooted(no_gc)
    }

    fn set_form_owner(&self, _cx: &mut JSContext, form: Option<&HTMLFormElement>) {
        self.form_owner.set(form);
    }

    fn to_html_element(&self) -> &HTMLElement {
        self.upcast::<HTMLElement>()
    }
}

impl LayoutDom<'_, HTMLObjectElement> {
    pub(crate) fn width(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("width"))
    }

    pub(crate) fn height(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("height"))
    }

    pub(crate) fn margin_right_left(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("hspace"))
    }

    pub(crate) fn margin_top_bottom(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("vspace"))
    }
}
