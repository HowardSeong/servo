/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSVariableReferenceValueBinding::CSSVariableReferenceValueMethods;
use crate::dom::types::{CSSUnparsedValue, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::reflector::{Reflector, reflect_dom_object_with_proto};
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::USVString;

#[dom_struct]
pub(crate) struct CSSVariableReferenceValue {
    reflector: Reflector,
    variable: DomRefCell<String>,
    fallback: Option<Dom<CSSUnparsedValue>>,
}

fn validate(name: &str) -> ErrorResult {
    if !name.starts_with("--") {
        return Err(Error::Type(c"Invalid CSS variable name".to_owned()));
    }
    Ok(())
}

impl CSSVariableReferenceValueMethods<crate::DomTypeHolder> for CSSVariableReferenceValue {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        variable: USVString,
        fallback: Option<&CSSUnparsedValue>,
    ) -> Fallible<DomRoot<Self>> {
        validate(&variable.0)?;
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                variable: DomRefCell::new(variable.0),
                fallback: fallback.map(Dom::from_ref),
            }),
            window,
            proto,
        ))
    }
    fn Variable(&self) -> USVString {
        USVString(self.variable.borrow().clone())
    }
    fn SetVariable(&self, variable: USVString) -> ErrorResult {
        validate(&variable.0)?;
        *self.variable.borrow_mut() = variable.0;
        Ok(())
    }
    fn GetFallback(&self) -> Option<DomRoot<CSSUnparsedValue>> {
        self.fallback.as_ref().map(Dom::as_rooted)
    }
}
