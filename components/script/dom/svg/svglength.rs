/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::SVGLengthBinding::SVGLengthMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use crate::dom::bindings::reflector::DomGlobal;
use script_bindings::reflector::{Reflector, reflect_dom_object};

#[dom_struct]
pub(crate) struct SVGLength {
    reflector_: Reflector,
    element: Dom<Element>,
    #[no_trace]
    name: LocalName,
    read_only: bool,
}

// Indices correspond to the SVG_LENGTHTYPE constants. Relative units need a
// viewport or font context and must not silently convert to user units.
const UNITS: [&str; 11] = ["?", "", "%", "em", "ex", "px", "cm", "mm", "in", "pt", "pc"];

fn parse_length(input: &str) -> Option<(f32, usize)> {
    let input = input.trim();
    for (index, suffix) in UNITS.iter().enumerate().skip(1) {
        if let Some(number) = input.strip_suffix(suffix) {
            if let Ok(number) = number.parse::<f32>() {
                if number.is_finite() {
                    return Some((number, index));
                }
            }
        }
    }
    None
}

fn scale(unit: usize) -> Fallible<f32> {
    match unit {
        1 | 5 => Ok(1.0),
        6 => Ok(96.0 / 2.54),
        7 => Ok(96.0 / 25.4),
        8 => Ok(96.0),
        9 => Ok(96.0 / 72.0),
        10 => Ok(16.0),
        _ => Err(Error::NotSupported(None)),
    }
}

impl SVGLength {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &Element,
        name: LocalName,
        read_only: bool,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
                read_only,
            }),
            &*element.global(),
        )
    }

    fn specified(&self) -> (f32, usize) {
        parse_length(&self.element.get_string_attribute(&self.name).str()).unwrap_or((0.0, 1))
    }

    fn write(&self, cx: &mut JSContext, number: f32, unit: usize) -> Fallible<()> {
        if self.read_only {
            return Err(Error::NoModificationAllowed(None));
        }
        if !number.is_finite() {
            return Err(Error::NotSupported(None));
        }
        self.element.set_string_attribute(
            cx,
            &self.name,
            format!("{}{}", number, UNITS[unit]).into(),
        );
        Ok(())
    }
}

impl SVGLengthMethods<crate::DomTypeHolder> for SVGLength {
    fn UnitType(&self) -> u16 {
        self.specified().1 as u16
    }
    fn GetValue(&self) -> Fallible<Finite<f32>> {
        let (number, unit) = self.specified();
        Finite::new(number * scale(unit)?).ok_or(Error::NotSupported(None))
    }
    fn SetValue(&self, cx: &mut JSContext, value: Finite<f32>) -> Fallible<()> {
        let unit = self.specified().1;
        self.write(cx, *value / scale(unit)?, unit)
    }
    fn ValueInSpecifiedUnits(&self) -> Finite<f32> {
        Finite::wrap(self.specified().0)
    }
    fn SetValueInSpecifiedUnits(&self, cx: &mut JSContext, value: Finite<f32>) -> Fallible<()> {
        self.write(cx, *value, self.specified().1)
    }
    fn ValueAsString(&self) -> DOMString {
        let (number, unit) = self.specified();
        format!("{}{}", number, UNITS[unit]).into()
    }
    fn SetValueAsString(&self, cx: &mut JSContext, value: DOMString) -> Fallible<()> {
        let (number, unit) = parse_length(&value.str()).ok_or(Error::Syntax(None))?;
        self.write(cx, number, unit)
    }
}
