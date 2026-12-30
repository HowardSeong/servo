/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::csstransformcomponent::require;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericBaseType as Base;
use crate::dom::bindings::codegen::Bindings::CSSSkewYBinding::CSSSkewYMethods;
use crate::dom::bindings::root::{DomRoot, MutDom};
use crate::dom::types::{CSSNumericValue, CSSTransformComponent, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::error::{ErrorResult, Fallible};
use script_bindings::reflector::reflect_dom_object_with_proto;
#[dom_struct]
pub(crate) struct CSSSkewY {
    component: CSSTransformComponent,
    ay: MutDom<CSSNumericValue>,
}

impl CSSSkewYMethods<crate::DomTypeHolder> for CSSSkewY {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        ay: &CSSNumericValue,
    ) -> Fallible<DomRoot<Self>> {
        let two_dimensional = true;
        require(ay, Some(Base::Angle), false)?;
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                component: CSSTransformComponent::new_inherited(two_dimensional),
                ay: MutDom::new(ay),
            }),
            window,
            proto,
        ))
    }
    fn Ay(&self) -> DomRoot<CSSNumericValue> {
        self.ay.get()
    }
    fn SetAy(&self, value: &CSSNumericValue) -> ErrorResult {
        require(value, Some(Base::Angle), false)?;
        self.ay.set(value);
        Ok(())
    }
}
