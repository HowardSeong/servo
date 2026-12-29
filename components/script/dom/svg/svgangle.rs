/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::SVGAngleBinding::SVGAngleMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use dom_struct::dom_struct;
use html5ever::{LocalName, ns};
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use std::cell::Cell;

// Turns can appear in markup but have no corresponding WebIDL constant.
const SUFFIXES: [&str; 6] = ["", "", "deg", "rad", "grad", "turn"];
const DEGREES: [f64; 6] = [0., 1., 1., 180. / std::f64::consts::PI, 0.9, 360.];

fn parse_angle(text: &str) -> Option<(f32, usize)> {
    let mut parser = cssparser::Parser::new(text);
    let (value, unit) = match parser.next().ok()? {
        cssparser::Token::Number { value, .. } => (*value, 1),
        cssparser::Token::Dimension { value, unit, .. } => (
            *value,
            SUFFIXES
                .iter()
                .position(|suffix| unit.eq_ignore_ascii_case(suffix))?,
        ),
        _ => return None,
    };
    (parser.is_exhausted() && value.is_finite()).then_some((value, unit))
}

fn convert(value: f32, source: usize, target: usize) -> f32 {
    // Clamp only after conversion, so an intermediate degree value can exceed f32.
    (f64::from(value) * DEGREES[source] / DEGREES[target])
        .clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
}

fn serialize(value: f32, unit: usize) -> String {
    let number = if value == 0. { 0. } else { value };
    format!("{}{}", number, SUFFIXES[unit])
}

#[dom_struct]
pub(crate) struct SVGAngle {
    reflector_: Reflector,
    marker: Option<Dom<Element>>,
    detached: Cell<(f32, usize)>,
    read_only: bool,
}

impl SVGAngle {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        marker: Option<&Element>,
        read_only: bool,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                marker: marker.map(Dom::from_ref),
                detached: Cell::new((0., 1)),
                read_only,
            }),
            global,
        )
    }
    fn specified(&self) -> (f32, usize) {
        let Some(marker) = &self.marker else {
            return self.detached.get();
        };
        parse_angle(
            &marker
                .get_string_attribute(&LocalName::from("orient"))
                .str(),
        )
        .unwrap_or((0., 1))
    }
    fn ensure_writable(&self) -> Fallible<()> {
        if self.read_only {
            return Err(Error::NoModificationAllowed(None));
        }
        Ok(())
    }
    fn write(&self, cx: &mut JSContext, value: f32, unit: usize) -> Fallible<()> {
        self.ensure_writable()?;
        if let Some(marker) = &self.marker {
            let name = LocalName::from("orient");
            let parsed = marker.parse_attribute(&ns!(), &name, serialize(value, unit).into());
            marker.set_attribute(cx, &name, parsed);
        } else {
            self.detached.set((value, unit));
        }
        Ok(())
    }
    fn checked_unit(&self, unit: u16) -> Fallible<usize> {
        self.ensure_writable()?;
        if !(1..=4).contains(&unit) {
            return Err(Error::NotSupported(None));
        }
        Ok(usize::from(unit))
    }
}
impl SVGAngleMethods<crate::DomTypeHolder> for SVGAngle {
    fn UnitType(&self) -> u16 {
        let unit = self.specified().1;
        if unit > 4 { 0 } else { unit as u16 }
    }
    fn Value(&self) -> Finite<f32> {
        let (number, unit) = self.specified();
        Finite::wrap(convert(number, unit, 1))
    }
    fn SetValue(&self, cx: &mut JSContext, value: Finite<f32>) -> Fallible<()> {
        let unit = self.specified().1;
        self.write(cx, convert(*value, 1, unit), unit)
    }
    fn ValueInSpecifiedUnits(&self) -> Finite<f32> {
        Finite::wrap(self.specified().0)
    }
    fn SetValueInSpecifiedUnits(&self, cx: &mut JSContext, value: Finite<f32>) -> Fallible<()> {
        self.write(cx, *value, self.specified().1)
    }
    fn ValueAsString(&self) -> DOMString {
        let (number, unit) = self.specified();
        serialize(number, unit).into()
    }
    fn SetValueAsString(&self, cx: &mut JSContext, value: DOMString) -> Fallible<()> {
        self.ensure_writable()?;
        let (number, unit) = parse_angle(&value.str()).ok_or(Error::Syntax(None))?;
        self.write(cx, number, unit)
    }
    fn NewValueSpecifiedUnits(
        &self,
        cx: &mut JSContext,
        unit: u16,
        value: Finite<f32>,
    ) -> Fallible<()> {
        self.write(cx, *value, self.checked_unit(unit)?)
    }
    fn ConvertToSpecifiedUnits(&self, cx: &mut JSContext, unit: u16) -> Fallible<()> {
        let target = self.checked_unit(unit)?;
        let (number, source) = self.specified();
        self.write(cx, convert(number, source, target), target)
    }
}
