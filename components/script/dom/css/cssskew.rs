/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::csstransformcomponent::require;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericBaseType as Base;
use crate::dom::bindings::codegen::Bindings::CSSSkewBinding::CSSSkewMethods;
use crate::dom::bindings::root::{DomRoot, MutDom};
use crate::dom::types::{CSSNumericValue, CSSTransformComponent, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::error::{ErrorResult, Fallible};
use script_bindings::reflector::reflect_dom_object_with_proto;
#[dom_struct]
pub(crate) struct CSSSkew {
    component: CSSTransformComponent,
    ax: MutDom<CSSNumericValue>,
    ay: MutDom<CSSNumericValue>,
}

impl CSSSkewMethods<crate::DomTypeHolder> for CSSSkew {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        ax: &CSSNumericValue,
        ay: &CSSNumericValue,
    ) -> Fallible<DomRoot<Self>> {
        let two_dimensional = true;
        require(ax, Some(Base::Angle), false)?;
        require(ay, Some(Base::Angle), false)?;
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                component: CSSTransformComponent::new_inherited(two_dimensional),
                ax: MutDom::new(ax),
                ay: MutDom::new(ay),
            }),
            window,
            proto,
        ))
    }
    fn Ax(&self) -> DomRoot<CSSNumericValue> {
        self.ax.get()
    }
    fn SetAx(&self, value: &CSSNumericValue) -> ErrorResult {
        require(value, Some(Base::Angle), false)?;
        self.ax.set(value);
        Ok(())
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
