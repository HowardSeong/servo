/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::SVGRectBinding::SVGRectMethods;
use crate::dom::bindings::codegen::UnionTypes::TrustedHTMLOrTrustedScriptOrTrustedScriptURLOrString as TrustedTypeOrString;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use std::cell::Cell;

#[dom_struct]
pub(crate) struct SVGRect {
    reflector_: Reflector,
    element: Option<Dom<Element>>,
    readonly: bool,
    #[ignore_malloc_size_of = "Inline rectangle components"]
    values: Cell<[f32; 4]>,
}

impl SVGRect {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        Self::create(cx, global, None, false)
    }

    pub(crate) fn for_view_box(
        cx: &mut JSContext,
        element: &Element,
        readonly: bool,
    ) -> DomRoot<Self> {
        Self::create(cx, &element.global(), Some(element), readonly)
    }

    fn create(
        cx: &mut JSContext,
        global: &GlobalScope,
        element: Option<&Element>,
        readonly: bool,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                element: element.map(Dom::from_ref),
                readonly,
                values: Cell::new([0.; 4]),
            }),
            global,
        )
    }

    fn components(&self) -> [f32; 4] {
        let Some(element) = &self.element else {
            return self.values.get();
        };
        element
            .GetAttribute("viewBox".into())
            .and_then(|value| SVGSVGElement::parse_view_box(&value))
            .unwrap_or_default()
    }

    fn set_component(&self, cx: &mut JSContext, index: usize, value: Finite<f32>) -> Fallible<()> {
        if self.readonly {
            return Err(Error::NoModificationAllowed(None));
        }
        let mut values = self.components();
        values[index] = *value;
        let Some(element) = &self.element else {
            self.values.set(values);
            return Ok(());
        };
        let [x, y, width, height] = values;
        element.SetAttribute(
            cx,
            "viewBox".into(),
            TrustedTypeOrString::String(format!("{x} {y} {width} {height}").into()),
        )
    }
}

impl SVGRectMethods<crate::DomTypeHolder> for SVGRect {
    fn X(&self) -> Finite<f32> {
        Finite::wrap(self.components()[0])
    }

    fn SetX(&self, cx: &mut JSContext, value: Finite<f32>) -> Fallible<()> {
        self.set_component(cx, 0, value)
    }
    fn Y(&self) -> Finite<f32> {
        Finite::wrap(self.components()[1])
    }

    fn SetY(&self, cx: &mut JSContext, value: Finite<f32>) -> Fallible<()> {
        self.set_component(cx, 1, value)
    }
    fn Width(&self) -> Finite<f32> {
        Finite::wrap(self.components()[2])
    }

    fn SetWidth(&self, cx: &mut JSContext, value: Finite<f32>) -> Fallible<()> {
        self.set_component(cx, 2, value)
    }
    fn Height(&self) -> Finite<f32> {
        Finite::wrap(self.components()[3])
    }

    fn SetHeight(&self, cx: &mut JSContext, value: Finite<f32>) -> Fallible<()> {
        self.set_component(cx, 3, value)
    }
}
