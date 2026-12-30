/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::csstransformcomponent::require;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericBaseType as Base;
use crate::dom::bindings::codegen::Bindings::CSSTranslateBinding::CSSTranslateMethods;
use crate::dom::bindings::root::{DomRoot, MutDom};
use crate::dom::types::CSSUnitValue;
use crate::dom::types::{CSSNumericValue, CSSTransformComponent, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::error::{ErrorResult, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::num::Finite;
use script_bindings::reflector::reflect_dom_object_with_proto;
#[dom_struct]
pub(crate) struct CSSTranslate {
    component: CSSTransformComponent,
    x: MutDom<CSSNumericValue>,
    y: MutDom<CSSNumericValue>,
    z: MutDom<CSSNumericValue>,
}

impl CSSTranslateMethods<crate::DomTypeHolder> for CSSTranslate {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        x: &CSSNumericValue,
        y: &CSSNumericValue,
        z: Option<&CSSNumericValue>,
    ) -> Fallible<DomRoot<Self>> {
        let two_dimensional = z.is_none();
        require(x, Some(Base::Length), true)?;
        require(y, Some(Base::Length), true)?;
        let default_z;
        let z = match z {
            Some(value) => value,
            None => {
                default_z = CSSUnitValue::new(cx, window, None, Finite::new(0.).unwrap(), "px");
                default_z.upcast::<CSSNumericValue>()
            },
        };
        require(z, Some(Base::Length), false)?;
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                component: CSSTransformComponent::new_inherited(two_dimensional),
                x: MutDom::new(x),
                y: MutDom::new(y),
                z: MutDom::new(z),
            }),
            window,
            proto,
        ))
    }
    fn X(&self) -> DomRoot<CSSNumericValue> {
        self.x.get()
    }
    fn SetX(&self, value: &CSSNumericValue) -> ErrorResult {
        require(value, Some(Base::Length), true)?;
        self.x.set(value);
        Ok(())
    }
    fn Y(&self) -> DomRoot<CSSNumericValue> {
        self.y.get()
    }
    fn SetY(&self, value: &CSSNumericValue) -> ErrorResult {
        require(value, Some(Base::Length), true)?;
        self.y.set(value);
        Ok(())
    }
    fn Z(&self) -> DomRoot<CSSNumericValue> {
        self.z.get()
    }
    fn SetZ(&self, value: &CSSNumericValue) -> ErrorResult {
        require(value, Some(Base::Length), false)?;
        self.z.set(value);
        Ok(())
    }
}
