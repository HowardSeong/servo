/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSMatrixComponentBinding::CSSMatrixComponentMethods;
use crate::dom::bindings::root::{DomRoot, MutDom};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;

use crate::dom::bindings::codegen::Bindings::CSSMatrixComponentBinding::CSSMatrixComponentOptions;
use crate::dom::types::{CSSTransformComponent, DOMMatrix, DOMMatrixReadOnly, Window};
use script_bindings::inheritance::Castable;
#[dom_struct]
pub(crate) struct CSSMatrixComponent {
    component: CSSTransformComponent,
    matrix: MutDom<DOMMatrix>,
}
impl CSSMatrixComponentMethods<crate::DomTypeHolder> for CSSMatrixComponent {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        matrix: &DOMMatrixReadOnly,
        options: &CSSMatrixComponentOptions,
    ) -> DomRoot<Self> {
        let copy = DOMMatrix::from_readonly(window.upcast(), matrix, cx);
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                component: CSSTransformComponent::new_inherited(
                    options.is2D.unwrap_or(matrix.is2D()),
                ),
                matrix: MutDom::new(&copy),
            }),
            window,
            proto,
        )
    }
    fn Matrix(&self) -> DomRoot<DOMMatrix> {
        self.matrix.get()
    }
    fn SetMatrix(&self, value: &DOMMatrix) {
        self.matrix.set(value)
    }
}
